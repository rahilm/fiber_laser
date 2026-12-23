use proptest::prelude::*;
use rslaser_hal::{
    ArtifactMetadata, AuxDeviceBinding, AuxDeviceKind, AuxHealth, AuxiliaryDevice,
    AuxiliaryDeviceBus, BufferBoundModel, Clock, Cmd, CompiledArtifact, DatagramTransport,
    DriverCommandClassifier, DuplexKind, EmissionGuardFn, EndpointLockGuard, EndpointUri,
    ExecutionParadigm, HalError, InterlockRole, JobRunMode, KinematicModel, MachineProfile,
    ManualClock, PreemptSignal, SealedTransport, SerialFlow, SerialParity, SimDatagramTransport,
    SimStreamPair, StartGateToken, StreamTransport,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

#[test]
fn endpoint_uri_parse_display_round_trip_all_schemes() {
    let cases = [
        EndpointUri::Udp {
            host: "192.168.1.10".into(),
            port: 502,
            local_port: Some(40200),
        },
        EndpointUri::Tcp {
            host: "::1".into(),
            port: 502,
        },
        EndpointUri::Serial {
            path: "/dev/ttyACM0".into(),
            baud: 230_400,
            data_bits: 8,
            parity: SerialParity::Even,
            stop_bits: 2,
            flow_control: SerialFlow::Hardware,
            rs485_rts_toggle: true,
        },
        EndpointUri::UsbBulk {
            vid: 0x0483,
            pid: 0x5740,
            serial: Some("SN-123".into()),
            interface: 1,
            ep_out: Some(0x01),
            ep_in: Some(0x81),
        },
        EndpointUri::UsbHid {
            vid: 0x1209,
            pid: 0x0001,
            serial: Some("HID-9".into()),
            interface: Some(2),
        },
        EndpointUri::EtherCat {
            interface: "eth0".into(),
            slave_pos: 3,
        },
        EndpointUri::Ipc {
            path: "/run/rslaser/driver.sock".into(),
        },
        EndpointUri::Sim {
            instance_id: "bench-1".into(),
        },
    ];

    for ep in &cases {
        let s = ep.display_uri();
        let parsed = EndpointUri::parse_uri(&s).unwrap_or_else(|e| panic!("failed '{s}': {e}"));
        assert_eq!(&parsed, ep, "round-trip mismatch for '{s}'");
    }

    assert!(EndpointUri::parse_uri("no-scheme").is_err());
    assert!(EndpointUri::parse_uri("ftp://example.com:21").is_err());
    assert!(EndpointUri::parse_uri("tcp://127.0.0.1:0").is_err());
    assert!(EndpointUri::parse_uri("serial:///dev/ttyUSB0?baud=0").is_err());
    assert!(EndpointUri::parse_uri("serial:///dev/ttyUSB0?data_bits=9").is_err());
    assert!(EndpointUri::parse_uri("serial:///dev/ttyUSB0?stop_bits=3").is_err());
    assert!(EndpointUri::parse_uri("ethercat://eth0").is_err());

    // Alternate aliases accepted on parse.
    let usb_alias = EndpointUri::parse_uri("usb-bulk://0x0483:0x5740?ep_out=1&ep_in=129").unwrap();
    assert_eq!(
        usb_alias,
        EndpointUri::UsbBulk {
            vid: 0x0483,
            pid: 0x5740,
            serial: None,
            interface: 0,
            ep_out: Some(1),
            ep_in: Some(0x81),
        }
    );
    let hid_alias = EndpointUri::parse_uri("hid://1209:0001").unwrap();
    assert_eq!(
        hid_alias,
        EndpointUri::UsbHid {
            vid: 0x1209,
            pid: 0x0001,
            serial: None,
            interface: None,
        }
    );
}

#[test]
fn canonical_lock_key_normalizes_host_com_and_serial_settings() {
    let udp_a = EndpointUri::parse_uri("udp://localhost:502?local_port=50001").unwrap();
    let udp_b = EndpointUri::parse_uri("udp://127.0.0.1:502?local_port=50002").unwrap();
    assert_eq!(udp_a.canonical_lock_key(), "udp://127.0.0.1:502");
    assert_eq!(udp_a.canonical_lock_key(), udp_b.canonical_lock_key());

    let tcp_a = EndpointUri::parse_uri("tcp://LOCALHOST:23").unwrap();
    let tcp_b = EndpointUri::parse_uri("tcp://127.0.0.1:23").unwrap();
    assert_eq!(tcp_a.canonical_lock_key(), "tcp://127.0.0.1:23");
    assert_eq!(tcp_a.canonical_lock_key(), tcp_b.canonical_lock_key());

    let com_a = EndpointUri::parse_uri("serial://com3?baud=9600").unwrap();
    let com_b = EndpointUri::parse_uri("serial://COM3?baud=115200&parity=even").unwrap();
    let com_c = EndpointUri::parse_uri(r"serial://\\.\com3?baud=57600&flow=hw").unwrap();
    assert_eq!(com_a.canonical_lock_key(), "serial://COM3");
    assert_eq!(com_a.canonical_lock_key(), com_b.canonical_lock_key());
    assert_eq!(com_b.canonical_lock_key(), com_c.canonical_lock_key());

    let s1 = EndpointUri::parse_uri("serial:///dev/ttyUSB0?baud=9600&parity=none").unwrap();
    let s2 =
        EndpointUri::parse_uri("serial:///dev/ttyUSB0?baud=115200&parity=odd&stop_bits=2").unwrap();
    assert_eq!(s1.canonical_lock_key(), s2.canonical_lock_key());

    let dir = tempfile::tempdir().unwrap();
    assert_eq!(s1.lock_file_path(dir.path()), s2.lock_file_path(dir.path()));
}

#[cfg(unix)]
#[test]
fn canonical_lock_key_resolves_unix_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let real_dev = dir.path().join("ttyACM0");
    std::fs::write(&real_dev, b"").unwrap();
    let by_id = dir.path().join("usb-LaserCtrl-if00");
    std::os::unix::fs::symlink(&real_dev, &by_id).unwrap();

    let ep_real = EndpointUri::serial_8n1(real_dev.to_string_lossy(), 115_200);
    let ep_link = EndpointUri::serial_8n1(by_id.to_string_lossy(), 9600);
    assert_eq!(ep_real.canonical_lock_key(), ep_link.canonical_lock_key());
    assert_eq!(
        ep_real.lock_file_path(dir.path()),
        ep_link.lock_file_path(dir.path())
    );
}

#[test]
fn endpoint_lock_guard_contention_and_drop_release() {
    let dir = tempfile::tempdir().unwrap();
    let ep1 = EndpointUri::parse_uri("serial://com7?baud=115200").unwrap();
    let ep2 = EndpointUri::parse_uri("serial://COM7?baud=9600").unwrap();
    let other = EndpointUri::parse_uri("serial://COM8?baud=115200").unwrap();

    let guard = EndpointLockGuard::acquire(&ep1, dir.path()).expect("first acquire");
    assert!(guard.is_held());
    assert!(guard.path().exists());

    match EndpointLockGuard::acquire(&ep2, dir.path()) {
        Err(HalError::EndpointLocked {
            lock_key, owner, ..
        }) => {
            assert_eq!(lock_key, "serial://COM7");
            let note = owner.expect("owner JSON note recorded");
            assert!(note.contains("serial://COM7"));
        }
        Err(e) => panic!("expected EndpointLocked, got {e:?}"),
        Ok(_) => panic!("second lock on same canonical endpoint must fail"),
    }

    let other_guard = EndpointLockGuard::acquire(&other, dir.path()).expect("distinct endpoint");
    drop(guard);
    drop(other_guard);

    let reacquired = EndpointLockGuard::acquire(&ep2, dir.path()).expect("reacquire after drop");
    assert!(reacquired.is_held());
}

#[test]
fn preempt_signal_aborts_write_preemptible_mid_transfer_and_allows_priority_halt() {
    let clock = ManualClock::default_clock();
    let (mut host, mut dev) = SimStreamPair::new(clock);
    let preempt = Arc::new(PreemptSignal::new());

    let chunks_seen = Arc::new(AtomicUsize::new(0));
    let preempt_cb = Arc::clone(&preempt);
    let chunks_cb = Arc::clone(&chunks_seen);
    host.set_on_tx_chunk(Some(Arc::new(move |_chunk| {
        if chunks_cb.fetch_add(1, Ordering::AcqRel) == 0 {
            preempt_cb.trigger();
        }
    })));

    let start_epoch = preempt.epoch();
    let payload = b"G1 X100 Y100 F1200\nG1 X200 Y200 F1200\nG1 X300 Y300 F1200\n";
    let res = host.write_preemptible(payload, 16, &preempt);
    assert!(matches!(res, Err(HalError::Preempted)));
    assert_eq!(chunks_seen.load(Ordering::Acquire), 1);
    assert!(preempt.is_preempted(start_epoch));
    assert_eq!(host.tx_history().len(), 1);
    assert_eq!(host.tx_history()[0].len(), 16);
    assert_eq!(host.stats().preemptions, 1);

    // Operator clear lowers latch, but monotonic epoch still rejects stale workers.
    preempt.clear_for_operator();
    assert!(preempt.is_preempted(start_epoch));
    let fresh_epoch = preempt.epoch();
    assert!(!preempt.is_preempted(fresh_epoch));

    // Re-trigger preemption and verify priority halt bytes bypass PreemptSignal immediately.
    preempt.trigger();
    host.write_priority_halt(&[0x18])
        .expect("0x18 real-time reset");
    host.write_priority_halt(b"!").expect("feed-hold");

    let received = dev.drain_tx_bytes();
    assert!(received.is_empty());
    let mut got = vec![0u8; 64];
    let n = dev.read_some(&mut got, Duration::from_millis(10)).unwrap();
    got.truncate(n);
    assert_eq!(&got[..16], &payload[..16]);
    assert_eq!(&got[16..], &[0x18, b'!']);

    // Verify bounded line reading and link-down error.
    host.inject_rx_bytes(b"ok\n<Idle|MPos:0,0,0>\n");
    let line1 = host
        .read_line_bounded(64, Duration::from_millis(10))
        .unwrap();
    assert_eq!(line1.as_deref(), Some(b"ok\n".as_slice()));
    let line2 = host
        .read_line_bounded(64, Duration::from_millis(10))
        .unwrap();
    assert_eq!(line2.as_deref(), Some(b"<Idle|MPos:0,0,0>\n".as_slice()));

    host.set_link_down(true);
    assert!(matches!(
        host.write_priority_halt(&[0x18]),
        Err(HalError::LinkDown(_))
    ));
}

#[test]
fn sim_datagram_fault_injection_link_down_loss_and_manual_clock_latency() {
    let clock = ManualClock::new(100.0, 0.005);
    let (mut host, mut dev) = SimDatagramTransport::new_pair(Arc::clone(&clock) as Arc<dyn Clock>);

    // Packet loss: drop every 2nd packet.
    host.set_loss_every_n(Some(2));
    for i in 0u8..4 {
        host.send(&[i]).unwrap();
    }
    assert_eq!(host.stats().dropped_frames, 2);
    let tx = host.drain_tx();
    assert_eq!(tx, vec![vec![0], vec![2]]);

    // Simulated latency with ManualClock.
    host.set_loss_every_n(None);
    host.set_latency_s(0.050);
    let t0 = clock.monotonic();
    host.send(b"ping").unwrap();
    assert_eq!(dev.recv(Duration::from_millis(20)).unwrap(), None);
    assert!((clock.monotonic() - (t0 + 0.020)).abs() < 1e-6);

    let pkt = dev.recv(Duration::from_millis(40)).unwrap();
    assert_eq!(pkt.as_deref(), Some(b"ping".as_slice()));
    assert!((clock.monotonic() - (t0 + 0.050)).abs() < 1e-6);

    // Link down fails both send and recv.
    host.set_link_down(true);
    assert!(matches!(host.send(b"x"), Err(HalError::LinkDown(_))));
    assert!(matches!(
        host.recv(Duration::from_millis(5)),
        Err(HalError::LinkDown(_))
    ));
    assert_eq!(host.stats().errors, 2);

    // SealedTransport closes inner transport before releasing guard.
    let dir = tempfile::tempdir().unwrap();
    let ep = EndpointUri::Sim {
        instance_id: "dgram-seal".into(),
    };
    let guard = EndpointLockGuard::acquire(&ep, dir.path()).unwrap();
    let mut sealed = SealedTransport::from_datagram(ep.clone(), DuplexKind::Sim, Box::new(host))
        .with_lock(guard);
    assert!(sealed.is_open());
    assert!(EndpointLockGuard::acquire(&ep, dir.path()).is_err());
    sealed.close();
    assert!(!sealed.is_open());
    assert!(EndpointLockGuard::acquire(&ep, dir.path()).is_ok());
}

#[test]
fn machine_profile_toml_and_json_round_trips() {
    let mut fscut =
        MachineProfile::fscut_default("fscut-1", "Main Fiber 6kW", "192.168.1.100", 502);
    let mut aux_params = BTreeMap::new();
    aux_params.insert("baud_index".to_string(), toml::Value::Integer(4));
    aux_params.insert("alarm_temp_c".to_string(), toml::Value::Float(32.5));
    fscut.aux_devices.push(AuxDeviceBinding {
        id: "chiller-1".into(),
        name: "Dual-Loop Chiller".into(),
        kind: AuxDeviceKind::Chiller,
        unit_id: Some(1),
        interlock_role: InterlockRole::ChillerOk,
        required: true,
        poll_interval_ms: 500,
        timeout_ms: 200,
        endpoint: EndpointUri::serial_8n1("/dev/ttyUSB1", 9600),
        params: aux_params,
    });

    let profiles = [
        fscut,
        MachineProfile::grblhal_default(
            "grbl-1",
            "Bench Diode",
            EndpointUri::serial_8n1("/dev/ttyACM0", 115_200),
        ),
        MachineProfile::ruida_default("ruida-1", "CO2 130W", "192.168.1.150", 50200),
        MachineProfile::galvo_default(
            "galvo-1",
            "MOPA 60W",
            EndpointUri::UsbBulk {
                vid: 0x0958,
                pid: 0x0101,
                serial: Some("GLV-001".into()),
                interface: 0,
                ep_out: Some(0x02),
                ep_in: Some(0x82),
            },
        ),
    ];

    for profile in &profiles {
        let toml_str = profile
            .to_toml_string()
            .unwrap_or_else(|e| panic!("TOML encode failed for {}: {e}", profile.id));
        let from_toml = MachineProfile::from_toml_str(&toml_str)
            .unwrap_or_else(|e| panic!("TOML decode failed for {}: {e}\n{toml_str}", profile.id));
        assert_eq!(
            &from_toml, profile,
            "TOML round-trip mismatch for {}",
            profile.id
        );

        let json_str = profile
            .to_json_string()
            .unwrap_or_else(|e| panic!("JSON encode failed for {}: {e}", profile.id));
        let from_json = MachineProfile::from_json_str(&json_str)
            .unwrap_or_else(|e| panic!("JSON decode failed for {}: {e}", profile.id));
        assert_eq!(
            &from_json, profile,
            "JSON round-trip mismatch for {}",
            profile.id
        );
    }

    // AutonomousSpool serde round-trip (Cow<'static, str> borrowed -> owned).
    let model = BufferBoundModel::AutonomousSpool {
        warning: std::borrow::Cow::Borrowed("controller continues running if link drops"),
    };
    let json = serde_json::to_string(&model).unwrap();
    let decoded: BufferBoundModel = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, model);

    // Quick sanity check on exported paradigm/kinematic variants.
    assert_eq!(
        ExecutionParadigm::GalvoScanList,
        ExecutionParadigm::GalvoScanList
    );
    assert!(matches!(
        profiles[3].kinematics,
        KinematicModel::Galvo2d { .. }
    ));
}

struct DummyClassifier;

impl DriverCommandClassifier for DummyClassifier {
    fn driver_kind(&self) -> &str {
        "dummy"
    }

    fn classify_raw(&self, raw_cmd: &[u8], _guarded_outputs: &[u32]) -> Cmd {
        match raw_cmd {
            b"!" | &[0x18] => Cmd::HALT,
            b"?" => Cmd::READ,
            _ => Cmd::fail_closed(),
        }
    }
}

#[test]
fn compiled_artifact_downcast_and_fail_closed_cmd_and_token() {
    #[derive(Debug, PartialEq)]
    struct NativeProgram(Vec<u32>);

    let meta = ArtifactMetadata::minimal("fscut", JobRunMode::Cut);
    let art = CompiledArtifact::new(meta, NativeProgram(vec![3000, 1, 2]));
    assert!(art.is::<NativeProgram>());
    assert!(!art.is::<String>());
    assert_eq!(
        art.downcast_ref::<NativeProgram>(),
        Some(&NativeProgram(vec![3000, 1, 2]))
    );

    let err = art
        .downcast::<String>()
        .expect_err("type mismatch must err");
    assert!(matches!(err, HalError::ArtifactTypeMismatch { .. }));

    let art2 = CompiledArtifact::new(
        ArtifactMetadata::minimal("grblhal", JobRunMode::DryRun),
        vec!["G0 X0 Y0".to_string()],
    );
    let lines = art2.downcast::<Vec<String>>().expect("matching downcast");
    assert_eq!(lines, vec!["G0 X0 Y0"]);

    // Exact Cmd bit values matching rslaser-machine::safety::Cmd.
    assert_eq!(Cmd::NONE.bits(), 0);
    assert_eq!(Cmd::READ.bits(), 1);
    assert_eq!(Cmd::HALT.bits(), 2);
    assert_eq!(Cmd::IO.bits(), 4);
    assert_eq!(Cmd::MOTION.bits(), 8);
    assert_eq!(Cmd::EMISSION.bits(), 16);
    assert_eq!(Cmd::CONFIG.bits(), 32);
    assert_eq!((Cmd::MOTION | Cmd::EMISSION).label(), "MOTION|EMISSION");

    let cls = DummyClassifier;
    assert_eq!(cls.classify_raw(&[0x18], &[]), Cmd::HALT);
    assert_eq!(cls.classify_raw(b"?", &[]), Cmd::READ);
    assert_eq!(
        cls.classify_raw(b"UNKNOWN_OP", &[]),
        Cmd::EMISSION | Cmd::MOTION
    );
    assert_eq!(
        Cmd::or_fail_closed::<&str>(Err("parse error")),
        Cmd::EMISSION | Cmd::MOTION
    );
    assert_eq!(cls.describe_raw(&[0x18, 0x21]), "2 bytes [18 21]");

    // Move-only StartGateToken check.
    let token = StartGateToken::mint_for_gate(42, true);
    let consume = |t: StartGateToken| (t.generation(), t.emits());
    assert_eq!(consume(token), (42, true));
}

struct MockAux {
    binding: AuxDeviceBinding,
    connected: bool,
    healthy: bool,
    interlock_ok: bool,
    shutdown_called: Arc<AtomicBool>,
    guard: Option<EmissionGuardFn>,
}

impl AuxiliaryDevice for MockAux {
    fn binding(&self) -> &AuxDeviceBinding {
        &self.binding
    }

    fn connect(&mut self) -> Result<(), HalError> {
        self.connected = true;
        Ok(())
    }

    fn disconnect(&mut self) {
        self.connected = false;
    }

    fn poll(&mut self, clock: &dyn Clock) -> Result<AuxHealth, HalError> {
        Ok(AuxHealth {
            id: self.binding.id.clone(),
            kind: self.binding.kind.clone(),
            connected: self.connected,
            healthy: self.healthy,
            interlock_ok: self.interlock_ok,
            last_poll_s: clock.monotonic(),
            summary: if self.interlock_ok {
                "ok".into()
            } else {
                "flow lost".into()
            },
            readings: BTreeMap::new(),
            alarms: Vec::new(),
        })
    }

    fn safe_shutdown(&mut self) -> Result<(), HalError> {
        self.shutdown_called.store(true, Ordering::Release);
        Ok(())
    }

    fn set_emission_guard(&mut self, guard: Option<EmissionGuardFn>) {
        self.guard = guard;
    }
}

#[test]
fn auxiliary_device_bus_interlocks_and_shutdown() {
    let clock = ManualClock::default_clock();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut bus = AuxiliaryDeviceBus::new();
    bus.set_emission_guard(Some(Arc::new(|| {
        Err(HalError::SafetyRefused("disarmed".into()))
    })));
    bus.register(Box::new(MockAux {
        binding: AuxDeviceBinding {
            id: "chiller".into(),
            name: "Chiller".into(),
            kind: AuxDeviceKind::Chiller,
            unit_id: Some(1),
            interlock_role: InterlockRole::ChillerOk,
            required: true,
            poll_interval_ms: 500,
            timeout_ms: 200,
            endpoint: EndpointUri::serial_8n1("/dev/ttyUSB0", 9600),
            params: BTreeMap::new(),
        },
        connected: false,
        healthy: true,
        interlock_ok: false,
        shutdown_called: Arc::clone(&shutdown),
        guard: None,
    }));

    assert_eq!(bus.len(), 1);
    let conn = bus.connect_all();
    assert!(conn[0].1.is_ok());

    let health = bus.poll_all(clock.as_ref());
    let errs = bus
        .check_interlocks(&health)
        .expect_err("interlock tripped");
    assert!(errs[0].contains("flow lost"));

    let shut = bus.safe_shutdown_all();
    assert!(shut[0].1.is_ok());
    assert!(shutdown.load(Ordering::Acquire));
    bus.disconnect_all();
}

proptest! {
    #[test]
    fn endpoint_udp_and_serial_round_trip_and_baud_invariant_lock_key(
        octet1 in 1u8..224,
        octet2 in 0u8..255,
        port in 1u16..=65535,
        local_port in proptest::option::of(1u16..=65535),
        baud_a in 1200u32..=921_600,
        baud_b in 1200u32..=921_600,
        com_num in 1u16..=256,
    ) {
        let udp = EndpointUri::Udp {
            host: format!("192.168.{octet1}.{octet2}"),
            port,
            local_port,
        };
        let reparsed = EndpointUri::parse_uri(&udp.display_uri()).unwrap();
        prop_assert_eq!(reparsed, udp.clone());
        let udp_no_lp = EndpointUri::Udp {
            host: format!("192.168.{octet1}.{octet2}"),
            port,
            local_port: None,
        };
        prop_assert_eq!(udp.canonical_lock_key(), udp_no_lp.canonical_lock_key());

        let sa = EndpointUri::serial_8n1(format!("com{com_num}"), baud_a);
        let sb = EndpointUri::serial_8n1(format!("COM{com_num}"), baud_b);
        prop_assert_eq!(EndpointUri::parse_uri(&sa.display_uri()).unwrap(), sa.clone());
        prop_assert_eq!(sa.canonical_lock_key(), sb.canonical_lock_key());
        prop_assert_eq!(sa.canonical_lock_key(), format!("serial://COM{com_num}"));
    }
}
