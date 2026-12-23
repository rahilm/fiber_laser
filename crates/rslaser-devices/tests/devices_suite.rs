//! Comprehensive test suite for `rslaser-devices`:
//! - `RtuCodec`, `StdModbusCodec`, `Ftc61Codec`, `RawCodec`
//! - `OnBoardFollower` + `CalibrationTable` (`calib.csv`) + `FollowerModel`
//! - `IpgLaser` & `RaycusLaser` + `\r\n;` injection defense + multi-controller `EmissionGuard`
//! - `AutoFocus` + `AFSimulator` & `EtherCatBridge` + `EcSimulator`
//! - XHC wireless HID `Pendant` (20 PIDs, XOR checksum, model `0x26C` LED remap, dead-man)

use parking_lot::Mutex;
use rslaser_devices::{
    AFSimulator, AutoFocus, CalibrationTable, CardRegAccess, CodecError, EXT_CARD_MODBUS,
    EcSimulator, EtherCatBridge, FTC61_MODBUS, FakeHidDevice, FollowerModel, Ftc61Codec, HidDevice,
    IPG_RAW, IpgCommands, IpgLaser, LaserClient, LaserError, LaserSimulator, NetTransport,
    OnBoardFollower, PIDS, Pendant, PendantEvent, PendantJogController, PendantJogMapper,
    PendantStatus, RAYCUS_RAW, RaycusCommands, RaycusLaser, SERIAL_MODBUS, STD_MODBUS, VID,
    check_emission, checksum_ok, day_sync_report, decode_input, encode_std_modbus, fid_report,
    ipg_emits, join_u32, led_mask, make_checksum, output_report, raw_reports, raycus_status_ok,
    register_emission_guard, rtu_crc, set_emission_guard, split_u32, unregister_emission_guard,
    utc_day, utc_day_from_unix,
};
use rslaser_supervisor::ControllerError;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

fn hex(s: &str) -> Vec<u8> {
    let clean: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..clean.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn rtu_std_ftc61_and_raw_codecs_roundtrip() {
    assert_eq!(rtu_crc(&hex("010300000002")), [0xC4, 0x0B]);

    let enc = SERIAL_MODBUS.encode(&[3, 1000, 28]).unwrap();
    let mut expected = hex("010303e8001c");
    expected.extend_from_slice(&rtu_crc(&expected));
    assert_eq!(enc, expected);

    let pair = split_u32(&[0x1234_5678]);
    let mut vec = vec![0x10u32, 101, 2];
    vec.extend(pair.iter().map(|&w| w as u32));
    let f = EXT_CARD_MODBUS.encode(&vec).unwrap();
    assert_eq!(&f[..f.len() - 2], hex("0210006500020456781234"));
    assert_eq!(EXT_CARD_MODBUS.decode_request(&f).unwrap(), vec);

    let rep = SERIAL_MODBUS.encode_reply(&[3, 0x1111, 0x2222]);
    assert_eq!(
        SERIAL_MODBUS.decode(&rep).unwrap(),
        vec![3, 4, 0x1111, 0x2222]
    );
    assert_eq!(
        SERIAL_MODBUS
            .decode(&SERIAL_MODBUS.encode_reply(&[0x83, 2]))
            .unwrap(),
        vec![0x83, 2]
    );
    let mut bad = rep.clone();
    *bad.last_mut().unwrap() ^= 1;
    assert!(matches!(SERIAL_MODBUS.decode(&bad), Err(CodecError { .. })));
    assert!(EXT_CARD_MODBUS.decode(&rep).is_err());

    let b26 = SERIAL_MODBUS
        .encode(&[0x26, 0x0102_0304, 3, 9, 8, 7])
        .unwrap();
    assert_eq!(&b26[..b26.len() - 2], hex("0126040302010300090807"));

    assert_eq!(join_u32(&split_u32(&[-5, 7]), true), vec![-5, 7]);

    let std_r = encode_std_modbus(0x03, 0x0010, &[], Some(2));
    assert_eq!(std_r, hex("000000000006000300100002"));
    let std_w = encode_std_modbus(0x10, 5, &[1, 2], None);
    assert_eq!(&std_w[4..6], &[0x00, 0x0A]);
    assert_eq!(
        STD_MODBUS.decode_request(&std_w).unwrap(),
        vec![0x10, 5, 2, 1, 2]
    );
    assert_eq!(
        STD_MODBUS
            .decode(&STD_MODBUS.encode_reply(&[3, 7, 8]))
            .unwrap(),
        vec![3, 4, 7, 8]
    );

    let tun = FTC61_MODBUS.encode(&[3, 1000, 2]).unwrap();
    let rtu = SERIAL_MODBUS.encode(&[3, 1000, 2]).unwrap();
    assert_eq!(&tun[..8], &[0, 0, 0, 0, 0, (rtu.len() + 4) as u8, 0, 0x21]);
    assert_eq!(Ftc61Codec::tunnel_payload(&tun).unwrap(), rtu);
    let tr = Ftc61Codec::encode_tunnel_reply(&[1, 2, 3]);
    assert_eq!(FTC61_MODBUS.decode(&tr).unwrap(), vec![0x20, 3, 1, 2, 3]);

    assert_eq!(IPG_RAW.encode(b"EMON\r").unwrap(), b"EMON\r");
    assert!(RAYCUS_RAW.encode(&[0x1B, 0x4F]).is_err());
    assert!(IPG_RAW.decode(b"ok").is_err());
}

struct MockFollowerCard {
    commands: Mutex<Vec<Vec<u32>>>,
    props: Mutex<BTreeMap<u32, u32>>,
    commits: Mutex<Vec<u32>>,
    downloads: Mutex<Vec<(u32, Vec<u8>)>>,
    status: Mutex<Vec<u32>>,
    curve: Mutex<Vec<i64>>,
}

impl MockFollowerCard {
    fn new() -> Arc<Self> {
        let mut st = vec![0u32; 18];
        st[2] = 0x8000_0010;
        st[4] = 0x8000;
        st[5] = 800;
        Arc::new(Self {
            commands: Mutex::new(Vec::new()),
            props: Mutex::new(BTreeMap::new()),
            commits: Mutex::new(Vec::new()),
            downloads: Mutex::new(Vec::new()),
            status: Mutex::new(st),
            curve: Mutex::new(Vec::new()),
        })
    }
}

struct MockCardHandle(Arc<MockFollowerCard>);

impl CardRegAccess for MockCardHandle {
    fn read_reg(&self, addr: u32) -> Result<u32, ControllerError> {
        if addr == 12000 {
            let len = self.0.curve.lock().len();
            return Ok(len.saturating_sub(1) as u32);
        }
        Ok(0)
    }
    fn read_regs(&self, addr: u32, count: u16) -> Result<Vec<u32>, ControllerError> {
        if addr == 10000 {
            return Ok(self.0.status.lock().clone());
        }
        if addr == 10004 {
            return Ok(vec![self.0.status.lock()[4], 0]);
        }
        if addr == 11000 {
            return Ok(vec![0u32; count as usize]);
        }
        if addr >= 12002 {
            let curve = self.0.curve.lock();
            let flat: Vec<u32> = curve.iter().map(|&v| v as u32).collect();
            let start = (addr - 12002) as usize;
            let end = (start + count as usize).min(flat.len());
            return Ok(flat[start..end].to_vec());
        }
        Ok(vec![0u32; count as usize])
    }
    fn write_reg(&self, addr: u32, value: u32) -> Result<(), ControllerError> {
        if addr == 101 {
            self.0.commands.lock().push(vec![value]);
            if value == 107 {
                self.0.status.lock()[3] = 107;
            } else if value == 101 {
                self.0.status.lock()[3] = 0;
            }
        } else if addr == 150 {
            self.0.commits.lock().push(value);
        } else if addr >= 11000 {
            self.0.props.lock().insert(addr - 11000, value);
        }
        Ok(())
    }
    fn write_regs(&self, addr: u32, values: &[u32]) -> Result<(), ControllerError> {
        if addr == 101 {
            self.0.commands.lock().push(values.to_vec());
        }
        Ok(())
    }
    fn command(&self, words: &[u32]) -> Result<(), ControllerError> {
        self.0.commands.lock().push(words.to_vec());
        Ok(())
    }
    fn write_bytes_at(&self, addr: u32, data: &[u8]) -> Result<(), ControllerError> {
        self.0.downloads.lock().push((addr, data.to_vec()));
        Ok(())
    }
}

#[test]
fn onboard_follower_and_calibration_table_roundtrip() {
    let card = MockFollowerCard::new();
    let zf = OnBoardFollower::new(MockCardHandle(card.clone()));
    zf.follow(true, 800).unwrap();
    assert_eq!(*card.commands.lock().last().unwrap(), vec![118, 4, 1, 800]);
    let st = zf.status().unwrap();
    assert!(st.homed() && st.flag() && zf.flag_10004().unwrap());
    assert!((st.value("signal_height_mm").unwrap() - 0.8).abs() < 1e-6);
    assert_eq!(zf.read_props().unwrap().len(), 41);
    zf.signal_correction().unwrap();
    assert_eq!(*card.commands.lock().last().unwrap(), vec![118, 7]);
    zf.calibrate().unwrap();
    assert!(zf.status().unwrap().calibrating());
    zf.cancel_calibration().unwrap();
    assert!(!zf.status().unwrap().calibrating());
    zf.write_prop(3, 250, true).unwrap();
    assert_eq!(card.props.lock()[&6], 250);
    assert_eq!(*card.commits.lock(), vec![9999]);
    zf.factory_reset().unwrap();
    assert_eq!(*card.commits.lock().last().unwrap(), 5555);
    zf.download(0, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9], 4).unwrap();
    let addrs: Vec<u32> = card.downloads.lock().iter().map(|(a, _)| *a).collect();
    assert_eq!(addrs, vec![0, 4, 8]);

    // Chunked curve read (> 200 regs)
    let mut curve_flat = vec![413023i64, 0];
    for h in (0..50000).step_by(200) {
        curve_flat.push(h);
        curve_flat.push(406000 + h);
    }
    *card.curve.lock() = curve_flat;
    let curve = zf.read_calibration_curve().unwrap();
    assert_eq!(curve.reference, 413023);
    assert_eq!(curve.points.len(), 250);

    // Calibration table roundtrip + atomic save/load
    let text = "413023, 0\r\n0, 406507\r\n0, 409718\r\n101, 410429\r\n201, 410740\r\n";
    let t = CalibrationTable::parse(text);
    assert_eq!(t.dumps(), text);
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("calib.csv");
    t.save(&p).unwrap();
    assert_eq!(CalibrationTable::load(&p).unwrap().points, t.points);
    assert!((t.height_for(410585).unwrap() - 151.0).abs() < 1.0);

    let fm = FollowerModel::default();
    assert!(fm.raw() > 406507);
}

#[test]
fn laser_commands_injection_defense_and_multi_controller_guard() {
    assert_eq!(IpgCommands::emission_on(), b"EMON\r");
    assert_eq!(IpgCommands::emission_off(), b"EMOFF\r");
    assert_eq!(IpgCommands::set_current(55), b"SDC55\r");
    assert_eq!(RaycusCommands::emission_on(), b"\x1bO\r");
    assert_eq!(RaycusCommands::emission_off(), b"\x1bS\r");
    assert_eq!(RaycusCommands::set_power(80), b"\x1bCP\x50\r");
    assert!(RaycusCommands::set_power(101).is_empty());
    assert_eq!(RaycusCommands::set_pulse(5000, 50, 50), vec![0u8; 18]);
    assert!(RaycusCommands::set_pulse(49, 50, 50).is_empty());
    let mut status14 = vec![0u8; 14];
    status14[0] = 0xAA;
    status14[1] = 0x55;
    status14[12] = 0x55;
    status14[13] = 0xAA;
    assert!(raycus_status_ok(&status14));
    assert!(!raycus_status_ok(&[0u8; 14]));

    // Multi-controller emission guard: all registered guards must allow!
    let sim = LaserSimulator::new("ipg");
    let las = IpgLaser::new(sim.loopback());
    set_emission_guard(None);
    unregister_emission_guard("real");
    unregister_emission_guard("rig");
    assert!(check_emission(true, None).is_err());
    register_emission_guard("rig", Arc::new(|_on| Ok(())));
    register_emission_guard(
        "real",
        Arc::new(|_on| Err(LaserError("real machine disarmed".into()))),
    );
    assert!(las.emission(true).is_err());
    assert!(las.send(b"STA\rEMON\r", true).is_err());
    assert!(las.query("STA\rEMON").is_err());
    assert!(las.query("STA\nEMON").is_err());
    assert!(las.query("STA;EMON").is_err());
    assert!(las.query("ABN").is_err());
    assert!(las.query("EEABC").is_err());
    assert!(!sim.emission());
    // Off always passes
    assert!(las.emission(false).is_ok());

    // Now arm real machine
    register_emission_guard("real", Arc::new(|_on| Ok(())));
    assert!(las.emission(true).is_ok());
    assert!(sim.emission());
    assert_eq!(las.query("STA").unwrap(), "STA: 4");
    las.set_current(42.4).unwrap();
    assert!((sim.current() - 42.0).abs() < 1e-6);
    assert!(ipg_emits("STA; emod", &["EMON", "EMOD", "ELE"]));
    las.emission(false).unwrap();
    assert!(!sim.emission());
    // Clean up global guards
    unregister_emission_guard("real");
    unregister_emission_guard("rig");

    // Bound guard overrides global registry
    let las_r = RaycusLaser::new(LaserSimulator::new("raycus").loopback());
    las_r.bind_guard(Some(Arc::new(|_on| Err(LaserError("bound deny".into())))));
    assert!(las_r.emission(true).is_err());
    assert!(las_r.send(b"\x1bO\r", true).is_err());

    // Raycus over UDP with retry
    let rsim = LaserSimulator::new("raycus");
    rsim.set_drop(2);
    let mut srv = rsim.serve("127.0.0.1", 0, "udp").unwrap();
    let bound_allow: rslaser_devices::EmissionGuardFn = Arc::new(|_on| Ok(()));
    let rlas = RaycusLaser::new(Arc::new(NetTransport::new(
        "127.0.0.1",
        srv.port,
        "udp",
        100,
        5,
        1,
        10,
    )));
    rlas.bind_guard(Some(bound_allow));
    rlas.emission(true).unwrap();
    rlas.set_power(30.0).unwrap();
    assert!(rsim.emission() && rsim.power() == 30);
    rlas.close();
    srv.stop();
}

#[test]
fn autofocus_and_ethercat_roundtrip() {
    let af_sim = AFSimulator::new();
    for i in 0..14u16 {
        af_sim.set_status(i, i as i64 * 1000 - 3);
    }
    let af = AutoFocus::new(af_sim.rtu.loopback());
    assert_eq!(af.read_status().unwrap().len(), 14);
    af.move_to(-1.5, 20.0).unwrap();
    assert!((af.position_mm().unwrap() - (-1.5)).abs() < 1e-6);
    af.home().unwrap();
    assert!(af.homed().unwrap() && af.position_mm().unwrap() == 0.0);
    af.set_origin_offset(1200).unwrap();
    assert_eq!(af_sim.rtu.get_u32(2020, true), 1200);
    assert_eq!(af_sim.rtu.get_u32(100, true), 8888);
    assert!(af.set_origin_offset(20000).is_err());

    af_sim.rtu.set_readable(Arc::new(|a| a < 5000));
    assert_eq!(af.read_reg(6000).unwrap_err().code, 502);

    let ec_sim = EcSimulator::new(false);
    let mut ec = EtherCatBridge::new(ec_sim.rtu.loopback(), false);
    ec.rtu.write_delay_ms = 0;
    ec.jog(10.0, 2.5).unwrap();
    ec.home(true).unwrap();
    ec.stop().unwrap();
    assert_eq!(
        ec_sim.commands(),
        vec![vec![4, 10000, 2500], vec![2, 1], vec![1]]
    );

    let ec_hi = EcSimulator::new(true);
    let mut srv = ec_hi.rtu.serve("127.0.0.1", 0, "udp").unwrap();
    let e2 = EtherCatBridge::new(
        Arc::new(NetTransport::new(
            "127.0.0.1",
            srv.port,
            "udp",
            200,
            3,
            1,
            10,
        )),
        true,
    );
    e2.pulse_jog(100, 4000).unwrap();
    assert_eq!(ec_hi.rtu.requests().last().unwrap()[1], 50101);
    assert_eq!(ec_hi.position(), 4000);
    e2.close();
    srv.stop();
}

struct FakeJogCtl {
    log: Mutex<Vec<String>>,
}

impl PendantJogController for FakeJogCtl {
    fn jog_start(&self, axis: &str, direction: i32, fast: bool) {
        self.log
            .lock()
            .push(format!("start:{axis}:{direction}:{fast}"));
    }
    fn jog_stop(&self, axis: Option<&str>) {
        self.log
            .lock()
            .push(format!("stop:{}", axis.unwrap_or("all")));
    }
    fn jog_keepalive(&self) {
        self.log.lock().push("alive".into());
    }
}

#[test]
fn pendant_pids_checksum_26c_remap_and_deadman_on_hid_error() {
    assert_eq!(VID, 0x10CE);
    assert_eq!(PIDS.len(), 20);
    assert_eq!(utc_day_from_unix(1_704_067_200), 1); // 2024-01-01T00:00:00Z

    let rep = [4u8, 0x33, 0x13, 0, 0, make_checksum(0x33, 0x13, 18)];
    let ev = decode_input(&rep, Some(18)).unwrap();
    assert_eq!(ev.key(), 0x13);
    assert!(ev.down());
    assert!(checksum_ok(&rep, 18));
    assert!(decode_input(&[5, 0x33, 0x13, 0, 0, rep[5]], Some(18)).is_none());

    assert_eq!(day_sync_report(Some(7)), hex("06fefd07ffff0000").as_slice());
    assert_eq!(
        output_report(0x10, 0x01, Some(7), 0),
        hex("06fefd0710010000").as_slice()
    );
    // Model 0x26C (PID 0xEB7E) LED bit remap
    let remapped = output_report(0b1011_0111, 0b0001_0001, Some(7), 0x26C);
    assert_eq!(remapped[4], 0x40);
    assert_eq!(remapped[5], 0x02 | 0x40 | 0x10 | 0x08 | 0x80 | 0x20 | 0x01);

    assert_eq!(
        fid_report(0x1234, Some(7)),
        hex("06fafb0734120000").as_slice()
    );
    let chunks = raw_reports(&[0, 1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(
        chunks,
        vec![[6, 0, 1, 2, 3, 4, 5, 6], [6, 7, 8, 0, 0, 0, 0, 0]]
    );
    let st = PendantStatus::parse(&[6, 0x68, 0x92, 0, 5, 0x60, 1, 0]);
    assert_eq!(st.dev_id, 0x9268);
    assert_eq!(st.channel, 5);
    assert!(st.poor_signal());
    assert_eq!(st.fid, 1);
    assert_eq!(led_mask(1, 0x9268), 0x01);
    assert_eq!(led_mask(1, 0x1000), 0x10);

    // FakeHidDevice keymap + Fn + bad checksum ignored
    let dev = FakeHidDevice::new(0x1000, 0x20, Some(utc_day()));
    let ctl = Arc::new(FakeJogCtl {
        log: Mutex::new(Vec::new()),
    });
    let homes = Arc::new(Mutex::new(0usize));
    let homes_c = Arc::clone(&homes);
    let dev_dyn: Arc<dyn HidDevice> = Arc::new(dev.clone());
    let pend = Pendant::new(None, Some((dev_dyn.clone(), dev_dyn)));
    assert!(pend.open());
    let pend_c = Arc::clone(&pend);
    let mapper = PendantJogMapper::new(
        ctl.clone(),
        Arc::new(|| false),
        Some(Arc::new(move |m| {
            pend_c.set_leds(m, 1);
        })),
        {
            let p = Arc::clone(&pend);
            Arc::new(move || p.status().dev_id)
        },
    );
    mapper.set_action(
        "home",
        Arc::new(move || {
            *homes_c.lock() += 1;
        }),
    );
    let mapper_c = Arc::clone(&mapper);
    pend.set_on_event(Some(Arc::new(move |e| {
        mapper_c.handle(e);
    })));
    dev.press(0x13, 0, 0, false);
    dev.press(0, 0, 0, false);
    dev.press(0x0D, 0, 0, false);
    dev.press(0, 0, 0, false);
    dev.press(0x0E, 0, 0, false);
    dev.press(0x0B, 0x07, 0, false);
    dev.press(0x12, 0, 0, true);
    for _ in 0..7 {
        let _ = pend.poll(10);
    }
    assert_eq!(
        *ctl.log.lock(),
        vec!["start:X:1:false", "stop:X", "start:Z:-1:true", "stop:Z",]
    );
    assert_eq!(*homes.lock(), 1);
    assert_eq!(
        pend.bad_reports.load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    // Busy only honours Stop (0x0A)
    let stops = Arc::new(Mutex::new(0usize));
    let stops_c = Arc::clone(&stops);
    let m_busy = PendantJogMapper::new(ctl.clone(), Arc::new(|| true), None, Arc::new(|| 0));
    m_busy.set_action(
        "stop",
        Arc::new(move || {
            *stops_c.lock() += 1;
        }),
    );
    assert!(
        m_busy
            .handle(PendantEvent {
                key1: 0x13,
                key2: 0,
                aux: 0
            })
            .is_none()
    );
    m_busy.handle(PendantEvent {
        key1: 0x0A,
        key2: 0,
        aux: 0,
    });
    assert_eq!(*stops.lock(), 1);

    // Dead-man: HID read error stops active jog immediately
    let ctl2 = Arc::new(FakeJogCtl {
        log: Mutex::new(Vec::new()),
    });
    let mapper2 = PendantJogMapper::new(ctl2.clone(), Arc::new(|| false), None, Arc::new(|| 0));
    mapper2.set_jogging_for_test(Some("X"));
    let bad_dev = FakeHidDevice::new(0x1000, 0x20, Some(utc_day()));
    bad_dev.set_fail_reads(true);
    let bad_dyn: Arc<dyn HidDevice> = Arc::new(bad_dev);
    let pend2 = Pendant::new(None, Some((bad_dyn.clone(), bad_dyn)));
    mapper2.attach(&pend2);
    pend2.start();
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while std::time::Instant::now() < deadline {
        if ctl2.log.lock().iter().any(|s| s == "stop:X") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    pend2.close();
    assert!(ctl2.log.lock().iter().any(|s| s == "stop:X"));
}
