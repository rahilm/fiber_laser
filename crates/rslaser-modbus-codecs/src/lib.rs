//! Pure-Rust CRC-16/MODBUS and RTU framing helpers shared by protocols and auxiliary devices.

use thiserror::Error;

/// Maximum Modbus RTU ADU length in bytes (1-byte address + 253-byte PDU + 2-byte CRC).
pub const MODBUS_RTU_MAX_ADU: usize = 256;

/// Minimum Modbus RTU ADU length in bytes (1-byte address + 1-byte function + 2-byte CRC).
pub const MODBUS_RTU_MIN_ADU: usize = 4;

/// Errors produced while encoding or decoding Modbus RTU frames.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ModbusCodecError {
    #[error("modbus RTU frame too short: got {len} bytes, minimum is {min}")]
    FrameTooShort { len: usize, min: usize },
    #[error("modbus RTU frame too long: got {len} bytes, maximum is {max}")]
    FrameTooLong { len: usize, max: usize },
    #[error("modbus CRC-16 mismatch: expected 0x{expected:04X}, got 0x{actual:04X}")]
    CrcMismatch { expected: u16, actual: u16 },
}

/// Decoded Modbus RTU ADU frame (with verified CRC-16 stripped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModbusRtuFrame {
    pub unit_id: u8,
    pub function: u8,
    pub data: Vec<u8>,
}

impl ModbusRtuFrame {
    pub fn new(unit_id: u8, function: u8, data: Vec<u8>) -> Self {
        Self {
            unit_id,
            function,
            data,
        }
    }
}

const fn make_crc_table() -> [u16; 256] {
    let mut tab = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u16;
        let mut b = 0;
        while b < 8 {
            if (c & 1) != 0 {
                c = (c >> 1) ^ 0xA001;
            } else {
                c >>= 1;
            }
            b += 1;
        }
        tab[i] = c;
        i += 1;
    }
    tab
}

static CRC_TABLE: [u16; 256] = make_crc_table();

/// CRC-16/MODBUS (reflected polynomial `0xA001`, initial value `0xFFFF`).
///
/// Bit-exact match with `rslaser_protocol::frames::crc16_modbus`.
pub fn crc16_modbus(data: &[u8]) -> u16 {
    let mut c: u16 = 0xFFFF;
    for &b in data {
        let idx = ((c ^ b as u16) & 0xFF) as usize;
        c = (c >> 8) ^ CRC_TABLE[idx];
    }
    c
}

/// Append CRC-16/MODBUS in little-endian byte order (standard Modbus RTU wire order).
pub fn append_crc16_le(payload: &[u8]) -> Vec<u8> {
    let crc = crc16_modbus(payload);
    let mut out = Vec::with_capacity(payload.len() + 2);
    out.extend_from_slice(payload);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

/// Append CRC-16/MODBUS in big-endian byte order.
pub fn append_crc16_be(payload: &[u8]) -> Vec<u8> {
    let crc = crc16_modbus(payload);
    let mut out = Vec::with_capacity(payload.len() + 2);
    out.extend_from_slice(payload);
    out.extend_from_slice(&crc.to_be_bytes());
    out
}

/// Return `true` iff `frame` has at least 2 bytes and its trailing 2 bytes equal
/// `crc16_modbus(&frame[..frame.len() - 2]).to_le_bytes()`.
pub fn verify_crc16_le(frame: &[u8]) -> bool {
    if frame.len() < 2 {
        return false;
    }
    let split = frame.len() - 2;
    let expected = crc16_modbus(&frame[..split]).to_le_bytes();
    frame[split..] == expected
}

/// Return `true` iff `frame` has at least 2 bytes and its trailing 2 bytes equal
/// `crc16_modbus(&frame[..frame.len() - 2]).to_be_bytes()`.
pub fn verify_crc16_be(frame: &[u8]) -> bool {
    if frame.len() < 2 {
        return false;
    }
    let split = frame.len() - 2;
    let expected = crc16_modbus(&frame[..split]).to_be_bytes();
    frame[split..] == expected
}

/// Encode a Modbus RTU ADU frame (`[unit_id, function, data..., crc_lo, crc_hi]`).
pub fn encode_rtu_frame(
    unit_id: u8,
    function: u8,
    data: &[u8],
) -> Result<Vec<u8>, ModbusCodecError> {
    let total = 2usize.saturating_add(data.len()).saturating_add(2);
    if total > MODBUS_RTU_MAX_ADU {
        return Err(ModbusCodecError::FrameTooLong {
            len: total,
            max: MODBUS_RTU_MAX_ADU,
        });
    }
    let mut out = Vec::with_capacity(total);
    out.push(unit_id);
    out.push(function);
    out.extend_from_slice(data);
    let crc = crc16_modbus(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    Ok(out)
}

/// Validate length and little-endian CRC-16/MODBUS, returning the decoded RTU frame.
pub fn decode_rtu_frame(frame: &[u8]) -> Result<ModbusRtuFrame, ModbusCodecError> {
    if frame.len() < MODBUS_RTU_MIN_ADU {
        return Err(ModbusCodecError::FrameTooShort {
            len: frame.len(),
            min: MODBUS_RTU_MIN_ADU,
        });
    }
    if frame.len() > MODBUS_RTU_MAX_ADU {
        return Err(ModbusCodecError::FrameTooLong {
            len: frame.len(),
            max: MODBUS_RTU_MAX_ADU,
        });
    }
    let split = frame.len() - 2;
    let expected = crc16_modbus(&frame[..split]);
    let actual = u16::from_le_bytes([frame[split], frame[split + 1]]);
    if expected != actual {
        return Err(ModbusCodecError::CrcMismatch { expected, actual });
    }
    Ok(ModbusRtuFrame {
        unit_id: frame[0],
        function: frame[1],
        data: frame[2..split].to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn crc16_modbus_bitwise(data: &[u8]) -> u16 {
        let mut crc: u16 = 0xFFFF;
        for &byte in data {
            crc ^= byte as u16;
            for _ in 0..8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ 0xA001;
                } else {
                    crc >>= 1;
                }
            }
        }
        crc
    }

    #[test]
    fn standard_check_value() {
        assert_eq!(crc16_modbus(b"123456789"), 0x4B37);
        assert_eq!(crc16_modbus(b""), 0xFFFF);
    }

    #[test]
    fn append_and_verify_both_endiannesses() {
        let payload = b"\x01\x03\x00\x00\x00\x02";
        let le = append_crc16_le(payload);
        assert!(verify_crc16_le(&le));
        assert_eq!(&le[le.len() - 2..], &[0xC4, 0x0B]);

        let be = append_crc16_be(payload);
        assert!(verify_crc16_be(&be));
        assert_eq!(&be[be.len() - 2..], &[0x0B, 0xC4]);

        assert!(!verify_crc16_le(&[]));
        assert!(!verify_crc16_le(&[0x01]));
        assert!(!verify_crc16_be(&[]));
        assert!(!verify_crc16_be(&[0x01]));

        let mut bad_le = le.clone();
        bad_le[2] ^= 0x01;
        assert!(!verify_crc16_le(&bad_le));

        let mut bad_be = be.clone();
        let last = bad_be.len() - 1;
        bad_be[last] ^= 0x80;
        assert!(!verify_crc16_be(&bad_be));
    }

    #[test]
    fn rtu_frame_encode_decode_and_errors() {
        let frame = encode_rtu_frame(0x01, 0x03, &[0x00, 0x6B, 0x00, 0x03]).unwrap();
        assert_eq!(frame, vec![0x01, 0x03, 0x00, 0x6B, 0x00, 0x03, 0x74, 0x17]);

        let decoded = decode_rtu_frame(&frame).unwrap();
        assert_eq!(decoded.unit_id, 0x01);
        assert_eq!(decoded.function, 0x03);
        assert_eq!(decoded.data, vec![0x00, 0x6B, 0x00, 0x03]);

        assert!(matches!(
            decode_rtu_frame(&[0x01, 0x03, 0x00]),
            Err(ModbusCodecError::FrameTooShort { len: 3, min: 4 })
        ));

        let oversized_data = vec![0u8; MODBUS_RTU_MAX_ADU - 3];
        assert!(matches!(
            encode_rtu_frame(1, 3, &oversized_data),
            Err(ModbusCodecError::FrameTooLong { len: 257, max: 256 })
        ));

        let oversized_frame = vec![0u8; MODBUS_RTU_MAX_ADU + 1];
        assert!(matches!(
            decode_rtu_frame(&oversized_frame),
            Err(ModbusCodecError::FrameTooLong { len: 257, max: 256 })
        ));

        let mut tampered = frame.clone();
        tampered[0] ^= 0x02;
        assert!(matches!(
            decode_rtu_frame(&tampered),
            Err(ModbusCodecError::CrcMismatch { .. })
        ));
    }

    proptest! {
        #[test]
        fn table_crc_matches_bitwise_reference(data in proptest::collection::vec(any::<u8>(), 0..300)) {
            prop_assert_eq!(crc16_modbus(&data), crc16_modbus_bitwise(&data));
        }

        #[test]
        fn crc_append_verify_detects_single_bit_flip(
            payload in proptest::collection::vec(any::<u8>(), 0..250),
            flip_idx in 0usize..252,
            bit in 0u8..8,
        ) {
            let mut le = append_crc16_le(&payload);
            prop_assert!(verify_crc16_le(&le));
            let pos = flip_idx % le.len();
            le[pos] ^= 1u8 << bit;
            prop_assert!(!verify_crc16_le(&le));

            let mut be = append_crc16_be(&payload);
            prop_assert!(verify_crc16_be(&be));
            be[pos] ^= 1u8 << bit;
            prop_assert!(!verify_crc16_be(&be));
        }

        #[test]
        fn rtu_round_trip_and_tamper_detection(
            unit_id in any::<u8>(),
            function in any::<u8>(),
            data in proptest::collection::vec(any::<u8>(), 0..=MODBUS_RTU_MAX_ADU - 4),
            flip_idx in 0usize..MODBUS_RTU_MAX_ADU,
            bit in 0u8..8,
        ) {
            let mut encoded = encode_rtu_frame(unit_id, function, &data).unwrap();
            let decoded = decode_rtu_frame(&encoded).unwrap();
            prop_assert_eq!(decoded.unit_id, unit_id);
            prop_assert_eq!(decoded.function, function);
            prop_assert_eq!(decoded.data, data);

            let pos = flip_idx % encoded.len();
            encoded[pos] ^= 1u8 << bit;
            let crc_err = matches!(
                decode_rtu_frame(&encoded),
                Err(ModbusCodecError::CrcMismatch { .. })
            );
            prop_assert!(crc_err);
        }
    }
}
