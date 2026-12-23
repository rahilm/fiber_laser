//! Standalone, zero-import reference codec of the MCC100 wire format (port of
//! `rebuild/tests/wire_reference.py`), cross-checking `rslaser_protocol` byte-for-byte.
//!
//! Nothing inside `mod ref_wire` imports `rslaser_protocol`: the CRC is a bitwise loop and every
//! constant is restated directly from `docs/re/protocol.md`.

use proptest::prelude::*;
use rslaser_protocol::enums::{Func, Op, SysCmd};
use rslaser_protocol::frames::{
    self as F, CrcOrder, Request, Response, build_fifo_frames, check_reply, crc16_modbus,
    decode_request, decode_response, encode_end, encode_reg_wait, encode_reg_write, encode_request,
    encode_response, encode_step, encode_wait, output_bit, parse_dataex, parse_fifo_items,
    parse_hex, ports_of_sub_mask, sub_masks_of_ports,
};

/// Deliberately independent reference module (no `rslaser_protocol` imports).
mod ref_wire {
    pub const HEADER: usize = 8;
    pub const MAX_DATAGRAM: usize = 0x5A8;
    pub const READ: u8 = 0x30;
    pub const WRITE: u8 = 0x40;
    pub const BYTES: u8 = 0x20;
    pub const BYTES2: u8 = 0x21;
    pub const BYTES_AT: u8 = 0x26;
    pub const EXC: u8 = 0x80;

    pub const STEP_OP: u16 = 3000;
    pub const STEP_HEADER: u32 = 0x80BB8;
    pub const MARK_OP: u16 = 3001;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Frame {
        pub tid: u16,
        pub crc: u16,
        pub crc_order: Option<&'static str>,
        pub length: u16,
        pub unit: u8,
        pub func: u8,
        pub addr: Option<u32>,
        pub count: Option<u16>,
        pub values: Vec<u32>,
        pub exception: Option<u8>,
    }

    pub fn crc16(data: &[u8]) -> u16 {
        let mut crc: u16 = 0xFFFF;
        for &b in data {
            crc ^= b as u16;
            for _ in 0..8 {
                let lsb = crc & 1;
                crc >>= 1;
                if lsb != 0 {
                    crc ^= 0xA001;
                }
            }
        }
        crc
    }

    fn crc_order(frame: &[u8]) -> Option<&'static str> {
        let c = crc16(&frame[4..]);
        let got = [frame[2], frame[3]];
        if got == [(c >> 8) as u8, (c & 0xFF) as u8] {
            Some("big")
        } else if got == [(c & 0xFF) as u8, (c >> 8) as u8] {
            Some("little")
        } else {
            None
        }
    }

    fn head(frame: &[u8]) -> Result<Frame, String> {
        if frame.len() < HEADER {
            return Err(format!("{} bytes: shorter than 8-byte header", frame.len()));
        }
        let tid = u16::from_be_bytes([frame[0], frame[1]]);
        let crc = u16::from_be_bytes([frame[2], frame[3]]);
        let length = u16::from_be_bytes([frame[4], frame[5]]);
        if length as usize != frame.len() - 6 {
            return Err(format!("LEN {length} != {}", frame.len() - 6));
        }
        Ok(Frame {
            tid,
            crc,
            crc_order: crc_order(frame),
            length,
            unit: frame[6],
            func: frame[7],
            addr: None,
            count: None,
            values: Vec::new(),
            exception: None,
        })
    }

    fn read_u16_le(p: &[u8], off: usize) -> u16 {
        u16::from_le_bytes([p[off], p[off + 1]])
    }

    fn read_u32_le(p: &[u8], off: usize) -> u32 {
        u32::from_le_bytes([p[off], p[off + 1], p[off + 2], p[off + 3]])
    }

    pub fn decode_request(frame: &[u8]) -> Result<Frame, String> {
        let mut f = head(frame)?;
        let p = &frame[8..];
        match f.func {
            READ => {
                if f.length != 8 {
                    return Err(format!("read request LEN {} != 8", f.length));
                }
                f.addr = Some(read_u32_le(p, 0));
                f.count = Some(read_u16_le(p, 4));
            }
            WRITE => {
                let addr = read_u32_le(p, 0);
                let count = read_u16_le(p, 4);
                if f.length as usize != 8 + 4 * count as usize {
                    return Err("bad write request LEN".into());
                }
                f.addr = Some(addr);
                f.count = Some(count);
                f.values = (0..count as usize)
                    .map(|i| read_u32_le(p, 6 + 4 * i))
                    .collect();
            }
            BYTES | BYTES2 => {
                let count = read_u16_le(p, 0);
                if f.length as usize != 4 + count as usize {
                    return Err("bad byte request LEN".into());
                }
                f.count = Some(count);
                f.values = p[2..].iter().map(|&b| b as u32).collect();
            }
            BYTES_AT => {
                let addr = read_u32_le(p, 0);
                let count = read_u16_le(p, 4);
                if f.length as usize != 8 + count as usize {
                    return Err("bad bytes_at request LEN".into());
                }
                f.addr = Some(addr);
                f.count = Some(count);
                f.values = p[6..].iter().map(|&b| b as u32).collect();
            }
            other => return Err(format!("unsupported func {other:#x}")),
        }
        Ok(f)
    }

    pub fn decode_reply(frame: &[u8]) -> Result<Frame, String> {
        let mut f = head(frame)?;
        let p = &frame[8..];
        if (f.func & EXC) != 0 {
            if f.length != 3 {
                return Err("bad exception reply LEN".into());
            }
            f.func &= !EXC;
            f.exception = Some(p[0]);
        } else if f.func == READ {
            let addr = read_u32_le(p, 0);
            let count = read_u16_le(p, 4);
            if count as usize * 4 != frame.len() - 14 {
                return Err("read reply count mismatch".into());
            }
            f.addr = Some(addr);
            f.count = Some(count);
            f.values = (0..count as usize)
                .map(|i| read_u32_le(p, 6 + 4 * i))
                .collect();
        } else if f.func == WRITE || f.func == BYTES_AT {
            f.addr = Some(read_u32_le(p, 0));
            f.count = Some(read_u16_le(p, 4));
        } else if f.func == BYTES {
            let count = read_u16_le(p, 0);
            f.count = Some(count);
            f.values = p[2..].iter().map(|&b| b as u32).collect();
        } else {
            return Err(format!("unsupported reply func {:#x}", f.func));
        }
        Ok(f)
    }

    fn build_frame(tid: u16, body: &[u8], big_crc: bool) -> Vec<u8> {
        let mut tail = Vec::with_capacity(2 + body.len());
        tail.extend_from_slice(&(body.len() as u16).to_be_bytes());
        tail.extend_from_slice(body);
        let c = crc16(&tail);
        let mut out = Vec::with_capacity(4 + tail.len());
        out.extend_from_slice(&tid.to_be_bytes());
        if big_crc {
            out.extend_from_slice(&c.to_be_bytes());
        } else {
            out.extend_from_slice(&c.to_le_bytes());
        }
        out.extend_from_slice(&tail);
        out
    }

    pub fn encode_request(tid: u16, func: u8, addr: u32, values: &[u32], count: u16) -> Vec<u8> {
        let mut body = Vec::new();
        body.push(0);
        body.push(func);
        match func {
            READ => {
                body.extend_from_slice(&addr.to_le_bytes());
                body.extend_from_slice(&count.to_le_bytes());
            }
            WRITE => {
                body.extend_from_slice(&addr.to_le_bytes());
                body.extend_from_slice(&(values.len() as u16).to_le_bytes());
                for &v in values {
                    body.extend_from_slice(&v.to_le_bytes());
                }
            }
            _ => panic!("unsupported"),
        }
        build_frame(tid, &body, true)
    }

    pub fn encode_reply(
        tid: u16,
        func: u8,
        addr: u32,
        values: &[u32],
        count: u16,
        exception: Option<u8>,
    ) -> Vec<u8> {
        let mut body = Vec::new();
        body.push(0);
        if let Some(exc) = exception {
            body.push(func | EXC);
            body.push(exc);
        } else if func == READ {
            body.push(READ);
            body.extend_from_slice(&addr.to_le_bytes());
            body.extend_from_slice(&(values.len() as u16).to_le_bytes());
            for &v in values {
                body.extend_from_slice(&v.to_le_bytes());
            }
        } else if func == WRITE {
            body.push(WRITE);
            body.extend_from_slice(&addr.to_le_bytes());
            body.extend_from_slice(&count.to_le_bytes());
        } else {
            panic!("unsupported");
        }
        build_frame(tid, &body, false)
    }

    pub fn fifo_items(words: &[u32]) -> Result<Vec<(u16, Vec<u32>)>, String> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < words.len() {
            let hdr = words[i];
            let op = (hdr & 0xFFFF) as u16;
            let nbytes = (hdr >> 16) as usize;
            if nbytes % 4 != 0 || i + 1 + nbytes / 4 > words.len() {
                return Err(format!("bad header {hdr:#x}"));
            }
            let k = nbytes / 4;
            out.push((op, words[i + 1..i + 1 + k].to_vec()));
            i += 1 + k;
        }
        Ok(out)
    }

    pub fn step_fields(w1: u32, w2: u32) -> (i8, i8, u8, u16, u16) {
        let dx = (w1 & 0xFF) as u8 as i8;
        let dy = ((w1 >> 8) & 0xFF) as u8 as i8;
        let duty = ((w1 >> 16) & 0xFF) as u8;
        let freq = (((w2 & 0xFFFF) << 8) | (w1 >> 24)) as u16;
        let v8 = (w2 >> 16) as u16;
        (dx, dy, duty, freq, v8)
    }
}

const DOC_REPLY_HEX: &str = "02 be d0 45 00 03 00 b0 02";

#[test]
fn reference_and_production_agree_on_documented_exception_reply() {
    let doc_reply = parse_hex(DOC_REPLY_HEX).unwrap();
    assert_eq!(ref_wire::crc16(&doc_reply[4..]), 0x45D0);
    assert_eq!(crc16_modbus(&doc_reply[4..]), 0x45D0);

    let rf = ref_wire::decode_reply(&doc_reply).unwrap();
    assert_eq!(rf.tid, 0x02BE);
    assert_eq!(rf.length, 3);
    assert_eq!(rf.unit, 0);
    assert_eq!(rf.func, ref_wire::READ);
    assert_eq!(rf.exception, Some(2));
    assert_eq!(rf.crc_order, Some("little"));

    // Documented request bytes: 02 be | crc(BE) | 00 08 | 00 30 | 10 27 00 00 | 12 00
    let ref_req_bytes = ref_wire::encode_request(0x02BE, ref_wire::READ, 10000, &[], 18);
    assert_eq!(&ref_req_bytes[0..2], &[0x02, 0xBE]);
    assert_eq!(
        &ref_req_bytes[4..],
        &parse_hex("00 08 00 30 10 27 00 00 12 00").unwrap()
    );
    let req = decode_request(&ref_req_bytes).unwrap();
    assert_eq!(
        (req.tid, req.func, req.addr, req.count),
        (0x02BE, 0x30, 10000, 18)
    );
    assert_eq!(encode_request(&req, CrcOrder::Big).unwrap(), ref_req_bytes);

    let rep = decode_response(&doc_reply, Some(0x02BE)).unwrap();
    assert_eq!(rep.tid, 0x02BE);
    assert!(rep.is_exception());
    assert_eq!(rep.exception, Some(2));
    assert_eq!(rep.func, Func::Read as u8);
    assert_eq!(rep.as_data(), vec![0xB0, 2]);
    assert_eq!(check_reply(&req, &rep), 502);
    // Card->PC reply CRC is little-endian!
    assert_eq!(encode_response(&rep, CrcOrder::Little).unwrap(), doc_reply);
}

#[test]
fn logged_dataex_requests_match_reference_encoder() {
    let cases = [
        (
            "40 64 01 22b8",
            ref_wire::WRITE,
            100u32,
            vec![8888u32],
            1u16,
        ),
        ("30 3e8 02", ref_wire::READ, 1000, vec![], 2),
        ("30 c350 1a", ref_wire::READ, 50000, vec![], 26),
        (
            "40 65 04 270f 02 01 01",
            ref_wire::WRITE,
            101,
            vec![9999, 2, 1, 1],
            4,
        ),
        ("30 2710 12", ref_wire::READ, 10000, vec![], 18),
    ];
    for (dataex, func, addr, vals, count) in cases {
        let mut req = parse_dataex(dataex).unwrap();
        req.tid = 0x1234;
        let bytes = encode_request(&req, CrcOrder::Big).unwrap();
        assert!(bytes.len() <= ref_wire::MAX_DATAGRAM);
        let rf = ref_wire::decode_request(&bytes).unwrap();
        assert_eq!(rf.tid, 0x1234);
        assert_eq!(rf.unit, 0);
        assert_eq!(rf.func, func);
        assert_eq!(rf.addr, Some(addr));
        assert_eq!(rf.crc_order, Some("big"));
        if func == ref_wire::READ {
            assert_eq!(rf.count, Some(count));
            assert_eq!(rf.length, 8);
        } else {
            assert_eq!(rf.values, vals);
            assert_eq!(rf.length, 8 + 4 * vals.len() as u16);
        }
        assert_eq!(
            bytes,
            ref_wire::encode_request(0x1234, func, addr, &vals, count)
        );
    }
}

#[test]
fn fifo_step_end_wait_and_reg_items_match_reference() {
    let steps = [
        (10i8, 0i8, 5000u16, 0u8, 0xFFFFu16),
        (-127, 127, 5000, 100, 0xFFFF),
        (3, -4, 20000, 255, 0x1234),
        (0, 0, 0, 0, 0xFFFF),
        (-1, -1, 300, 7, 0xBEEF),
    ];
    let mut items: Vec<Vec<u32>> = steps
        .iter()
        .map(|&(dx, dy, freq, duty, power)| encode_step(dx, dy, freq, duty, power).unwrap())
        .collect();
    items.push(encode_wait(0, 250, 0, 0, 3000));
    items.push(encode_reg_write(101, &[1, 2, 3]));
    items.push(encode_reg_wait(1010, 10500, 0x8000_0002));
    items.push(encode_end());

    let frames = build_fifo_frames(&items, 1, 0x4B0);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0][0], 1);
    let parsed_ref = ref_wire::fifo_items(&frames[0][1..]).unwrap();
    let parsed_prod = parse_fifo_items(&frames[0][1..]).unwrap();
    assert_eq!(parsed_ref, parsed_prod);

    for (i, &(dx, dy, freq, duty, power)) in steps.iter().enumerate() {
        assert_eq!(parsed_ref[i].0, ref_wire::STEP_OP);
        assert_eq!(frames[0][1 + 3 * i], ref_wire::STEP_HEADER);
        let (rx, ry, rduty, rfreq, rv8) =
            ref_wire::step_fields(parsed_ref[i].1[0], parsed_ref[i].1[1]);
        assert_eq!(rx, dx);
        assert_eq!(ry, dy);
        assert_eq!(rduty, duty);
        assert_eq!(rfreq, if freq == 0 { 5000 } else { freq });
        assert_eq!(rv8, if duty != 0 { power } else { 0 });
    }
    assert_eq!(parsed_ref[steps.len()].0, Op::Wait as u16);
    assert_eq!(parsed_ref[steps.len() + 1].0, Op::Reg as u16);
    assert_eq!(parsed_ref[steps.len() + 2].0, Op::Reg as u16);
    assert_eq!(parsed_ref[steps.len() + 3], (ref_wire::MARK_OP, vec![]));

    // Out-of-range -128 must be rejected (matches frames.py: -127 <= d <= 127)
    assert!(encode_step(-128, 0, 5000, 0, 0xFFFF).is_err());
    assert!(encode_step(0, -128, 5000, 0, 0xFFFF).is_err());
}

#[test]
fn output_bit_26_port_split_base_and_ext() {
    for port in 1..=10u8 {
        assert_eq!(
            output_bit(port).unwrap(),
            (SysCmd::Outputs as u32, port - 1)
        );
    }
    for port in 11..=26u8 {
        assert_eq!(
            output_bit(port).unwrap(),
            (SysCmd::OutputsExt as u32, port - 11)
        );
    }
    assert!(output_bit(0).is_err());
    assert!(output_bit(27).is_err());

    let mask = (1u32 << 0) | (1u32 << 9) | (1u32 << 10) | (1u32 << 25);
    assert_eq!(
        sub_masks_of_ports(mask),
        vec![(2, (1 << 0) | (1 << 9)), (13, (1 << 0) | (1 << 15))]
    );
    assert_eq!(
        ports_of_sub_mask(2, 0x0201) | ports_of_sub_mask(13, 0x8001),
        mask
    );
    // Fail-closed: sub 2 bits 10..15 map to ports 11..16
    assert_eq!(ports_of_sub_mask(2, 1 << 10), 1 << 10);
}

#[test]
fn decode_response_checks_tid_and_ignores_crc() {
    let mut frame = ref_wire::encode_reply(0x0042, ref_wire::READ, 1000, &[11, 22], 2, None);
    // Corrupt CRC bytes; decoder must still succeed (matches NCModule FUN_10029a90)
    frame[2] ^= 0xFF;
    frame[3] ^= 0xAA;
    assert!(!F::crc_ok(&frame));
    let rep = decode_response(&frame, Some(0x0042)).unwrap();
    assert_eq!(rep.values, vec![11, 22]);
    let err = decode_response(&frame, Some(0x0043)).unwrap_err();
    assert_eq!(err.code, 4);
}

proptest! {
    #[test]
    fn prop_crc16_table_matches_bitwise_reference(data in prop::collection::vec(any::<u8>(), 0..256)) {
        prop_assert_eq!(crc16_modbus(&data), ref_wire::crc16(&data));
    }

    #[test]
    fn prop_write_request_round_trip_cross_checked(
        tid in any::<u16>(),
        addr in any::<u32>(),
        values in prop::collection::vec(any::<u32>(), 0..300),
    ) {
        let req = Request {
            func: Func::Write as u8,
            addr,
            count: values.len() as u16,
            values: values.clone(),
            tid,
        };
        let encoded = encode_request(&req, CrcOrder::Big).unwrap();
        let ref_dec = ref_wire::decode_request(&encoded).unwrap();
        prop_assert_eq!(ref_dec.tid, tid);
        prop_assert_eq!(ref_dec.addr, Some(addr));
        prop_assert_eq!(ref_dec.count, Some(values.len() as u16));
        prop_assert_eq!(ref_dec.values, values.clone());
        if ref_dec.crc != ((ref_dec.crc & 0xFF) << 8 | (ref_dec.crc >> 8)) {
            prop_assert_eq!(ref_dec.crc_order, Some("big"));
        }
        let prod_dec = decode_request(&encoded).unwrap();
        prop_assert_eq!(prod_dec, req);
    }

    #[test]
    fn prop_read_response_round_trip_little_endian_crc(
        tid in any::<u16>(),
        addr in any::<u32>(),
        values in prop::collection::vec(any::<u32>(), 0..300),
    ) {
        let resp = Response {
            func: Func::Read as u8,
            tid,
            addr,
            count: values.len() as u16,
            values: values.clone(),
            exception: None,
            data: None,
        };
        let encoded = encode_response(&resp, CrcOrder::Little).unwrap();
        let ref_dec = ref_wire::decode_reply(&encoded).unwrap();
        prop_assert_eq!(ref_dec.tid, tid);
        prop_assert_eq!(ref_dec.addr, Some(addr));
        prop_assert_eq!(ref_dec.values, values.clone());
        let c = ref_wire::crc16(&encoded[4..]);
        if (c >> 8) != (c & 0xFF) {
            prop_assert_eq!(ref_dec.crc_order, Some("little"));
        }
        let prod_dec = decode_response(&encoded, Some(tid)).unwrap();
        prop_assert_eq!(prod_dec.values, values);
        prop_assert_eq!(prod_dec.addr, addr);
    }

    #[test]
    fn prop_step_encode_decode_round_trip(
        dx in -127i8..=127i8,
        dy in -127i8..=127i8,
        freq in any::<u16>(),
        duty in any::<u8>(),
        power in any::<u16>(),
    ) {
        let words = encode_step(dx, dy, freq, duty, power).unwrap();
        let items = parse_fifo_items(&words).unwrap();
        prop_assert_eq!(items.len(), 1);
        prop_assert_eq!(items[0].0, 3000);
        let ref_fields = ref_wire::step_fields(items[0].1[0], items[0].1[1]);
        let (dx2, dy2, freq2, duty2, power2) = F::decode_step(&items[0].1).unwrap();
        let exp_freq = if freq == 0 { 5000 } else { freq };
        let exp_power = if duty != 0 { power } else { 0 };
        prop_assert_eq!((dx2, dy2, freq2, duty2, power2), (dx, dy, exp_freq, duty, exp_power));
        prop_assert_eq!(ref_fields, (dx, dy, duty, exp_freq, exp_power));
    }
}
