//! Every cartridge that says its written flash can be saved must be able to do it: the file
//! that `crt_image` gives, loaded again, is the same cartridge.
//!
//! Synthetic images only, no ROM needed.
//!
//! Run: cargo test -p trx64-core --test cart_save_back_gate

use trx64_core::cart::{CartType, MapperType};
use trx64_core::Machine;

/// Type, CRT hardware type, EXROM, GAME.
const WRITABLE: [(MapperType, u16, u8, u8); 6] = [
    (MapperType::EasyFlash, 32, 1, 0),
    (MapperType::EasyFlash3, 90, 1, 0),
    (MapperType::Gmod2, 60, 0, 1),
    (MapperType::MegaByter, 86, 0, 1),
    (MapperType::TwoMegabyter, 89, 0, 1),
    (MapperType::C64MegaCart, 88, 0, 1),
];

fn pattern(seed: usize) -> Vec<u8> {
    (0..0x2000usize).map(|i| (i.wrapping_mul(7) + (i >> 8) + seed) as u8).collect()
}

/// 8K CHIPs at $8000 for `banks`.
fn crt(hw: u16, exrom: u8, game: u8, banks: &[u16]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"C64 CARTRIDGE   ");
    v.extend_from_slice(&0x40u32.to_be_bytes());
    v.extend_from_slice(&0x0100u16.to_be_bytes());
    v.extend_from_slice(&hw.to_be_bytes());
    v.extend_from_slice(&[exrom, game, 0, 0, 0, 0, 0, 0]);
    v.extend_from_slice(&[0u8; 32]);
    for &bank in banks {
        v.extend_from_slice(b"CHIP");
        v.extend_from_slice(&0x2010u32.to_be_bytes());
        v.extend_from_slice(&2u16.to_be_bytes());
        v.extend_from_slice(&bank.to_be_bytes());
        v.extend_from_slice(&0x8000u16.to_be_bytes());
        v.extend_from_slice(&0x2000u16.to_be_bytes());
        v.extend(pattern(bank as usize));
    }
    v
}

fn attach(bytes: &[u8], ty: CartType) -> Machine {
    let mut m = Machine::new();
    m.attach_cart_typed(bytes, "test", ty).expect("attach");
    m
}
fn image(m: &mut Machine) -> Vec<u8> {
    m.cartridge.as_mut().unwrap().writable_image(0).expect("a writable image")
}
/// A byte in a bank the file has, one in a bank it does not have, and the last bytes of the
/// writable image (on a GMod2: its EEPROM).
fn write_some(m: &mut Machine) -> Vec<u8> {
    let mut w = image(m);
    w[0x0123] = 0x42;
    w[5 * 0x2000 + 0x10] = 0x43;
    let last = w.len() - 2;
    w[last..].copy_from_slice(&[0x44, 0x45]);
    m.cartridge.as_mut().unwrap().set_writable_image(&w);
    assert!(image(m) == w);
    w
}

#[test]
fn an_unwritten_crt_is_saved_as_it_was() {
    for (ty, hw, exrom, game) in WRITABLE {
        let file = crt(hw, exrom, game, &[0, 1]);
        let mut m = attach(&file, CartType::Auto);
        let c = m.cartridge.as_mut().unwrap();
        assert_eq!(c.mapper_type(), ty);
        assert!(c.persists_writable_state(), "{ty:?}");
        assert!(c.crt_image(0).unwrap_or_else(|| panic!("{ty:?} has no save-back")) == file, "{ty:?}");
    }
}

#[test]
fn a_written_crt_loads_again_with_everything_that_was_written() {
    let mut bad = vec![];
    for (ty, hw, exrom, game) in WRITABLE {
        let mut m = attach(&crt(hw, exrom, game, &[0, 1]), CartType::Auto);
        let want = write_some(&mut m);
        match m.cartridge.as_mut().unwrap().crt_image(0) {
            None => bad.push(format!("{ty:?}: no save-back")),
            Some(file) if image(&mut attach(&file, CartType::Auto)) != want => bad.push(format!("{ty:?}: not the same")),
            _ => {}
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// A raw `.bin` is saved as a raw `.bin` of the same length. Only the EasyFlash 3 makes a
/// `.crt` of it.
#[test]
fn a_written_bin_loads_again() {
    let mut bad = vec![];
    for (ty, ..) in WRITABLE {
        let bin: Vec<u8> = (0..8).flat_map(pattern).collect();
        let mut m = attach(&bin, CartType::Forced(ty));
        let mut w = image(&mut m);
        w[0x0123] = 0x42;
        m.cartridge.as_mut().unwrap().set_writable_image(&w);
        match m.cartridge.as_mut().unwrap().crt_image(0) {
            None => bad.push(format!("{ty:?}: no save-back")),
            Some(file) if ty != MapperType::EasyFlash3 && file.len() != bin.len() => bad.push(format!("{ty:?}: {} bytes became {}", bin.len(), file.len())),
            Some(file) if image(&mut attach(&file, CartType::Forced(ty))) != w => bad.push(format!("{ty:?}: not the same")),
            _ => {}
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Flash programmed behind the end of the file: the `.bin` grows by whole banks.
#[test]
fn a_bin_grows_when_something_was_written_behind_its_end() {
    for (ty, ..) in WRITABLE {
        let bin: Vec<u8> = (0..4).flat_map(pattern).collect();
        let mut m = attach(&bin, CartType::Forced(ty));
        let mut w = image(&mut m);
        w[7 * 0x2000 + 0x10] = 0x42;
        let c = m.cartridge.as_mut().unwrap();
        c.set_writable_image(&w);
        let file = c.crt_image(0).unwrap();
        assert!(image(&mut attach(&file, CartType::Forced(ty))) == w, "{ty:?}");
    }
}

/// VICE reads at most 64 packets of a GMod2 and refuses one that is not an 8K flash bank, and
/// its cartconv goes by the order of the packets: all 64 banks in order, then the EEPROM.
#[test]
fn a_gmod2_eeprom_packet_comes_after_all_64_flash_banks() {
    let mut m = attach(&crt(60, 0, 1, &[0, 1]), CartType::Auto);
    let want = write_some(&mut m);
    let file = m.cartridge.as_mut().unwrap().crt_image(0).unwrap();
    assert_eq!(file.len(), 0x40 + 64 * 0x2010 + 0x810);
    for bank in 0..64 {
        assert_eq!(file[0x40 + bank * 0x2010 + 11] as usize, bank, "the banks are in order");
    }
    let last = &file[0x40 + 64 * 0x2010..];
    assert_eq!((&last[..4], &last[12..16]), (&b"CHIP"[..], &[0xde, 0x00, 0x08, 0x00][..]));
    // Saved a second time, the packet is updated and not added again.
    let mut again = attach(&file, CartType::Auto);
    assert!(image(&mut again) == want);
    assert!(again.cartridge.as_mut().unwrap().crt_image(0).unwrap() == file);
}
