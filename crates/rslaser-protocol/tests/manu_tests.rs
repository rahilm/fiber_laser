use proptest::prelude::*;
use rslaser_protocol::enums::{ManuClass, PierceStage, SysSub};
use rslaser_protocol::manu::{MANU_ITEM_SIZE, ManuItem, sys_cmd};

#[test]
fn manu_item_28_byte_offsets_and_round_trip() {
    assert_eq!(MANU_ITEM_SIZE, 28);
    let item = ManuItem {
        cls: ManuClass::PierceStart as u8,
        a: -123456,
        b: 789012,
        power: 0xABCD,
        c: -42,
        w10: 0x1357,
        duty: 88,
        freq: 20000,
        value: (0x01 << 8) | ((PierceStage::Smooth as i32) << 4) | 0x05,
    };
    assert_eq!(item.layer(), 5);
    assert_eq!(item.stage(), 0xE);
    assert_eq!(item.first(), 1);

    let bytes = item.pack();
    assert_eq!(bytes.len(), 28);
    assert_eq!(
        i32::from_le_bytes(bytes[0x00..0x04].try_into().unwrap()),
        -123456
    );
    assert_eq!(
        i32::from_le_bytes(bytes[0x04..0x08].try_into().unwrap()),
        789012
    );
    assert_eq!(
        u16::from_le_bytes(bytes[0x08..0x0A].try_into().unwrap()),
        0xABCD
    );
    assert_eq!(
        i32::from_le_bytes(bytes[0x0C..0x10].try_into().unwrap()),
        -42
    );
    assert_eq!(
        u16::from_le_bytes(bytes[0x10..0x12].try_into().unwrap()),
        0x1357
    );
    assert_eq!(bytes[0x12], 88);
    assert_eq!(
        u16::from_le_bytes(bytes[0x14..0x16].try_into().unwrap()),
        20000
    );
    assert_eq!(bytes[0x16], ManuClass::PierceStart as u8);
    assert_eq!(
        i32::from_le_bytes(bytes[0x18..0x1C].try_into().unwrap()),
        item.value
    );

    assert_eq!(ManuItem::unpack(&bytes), item);
}

#[test]
fn sys_cmd_helper_sets_defaults() {
    let m = sys_cmd(SysSub::Laser, 0, 1, 75, 5000);
    assert_eq!(m.cls, ManuClass::Sys as u8);
    assert_eq!(m.a, SysSub::Laser as i32);
    assert_eq!(m.power, 0xFFFF);
    assert_eq!(m.duty, 75);
    assert_eq!(m.freq, 5000);
    assert_eq!(m.value, 1);
}

proptest! {
    #[test]
    fn prop_manu_item_pack_unpack_identity(
        cls in any::<u8>(),
        a in any::<i32>(),
        b in any::<i32>(),
        power in any::<u16>(),
        c in any::<i32>(),
        w10 in any::<u16>(),
        duty in any::<u8>(),
        freq in any::<u16>(),
        value in any::<i32>(),
    ) {
        let item = ManuItem { cls, a, b, power, c, w10, duty, freq, value };
        let packed = item.pack();
        prop_assert_eq!(ManuItem::unpack(&packed), item);
    }
}
