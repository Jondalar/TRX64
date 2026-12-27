//! GMod4: what a `.c64re` checkpoint and the `.crt` write-back must keep.
//!
//! The checkpoint carries the cartridge as three things: the `.crt` it was attached from, the
//! live writable image, and the mapper's own state. Every test here writes through the
//! cartridge's registers, as a program does. Synthetic images only, no ROM needed.
//!
//! Run: cargo test -p trx64-core --test cart_gmod4_snapshot_gate

use serde_json::Value;
use trx64_core::c64re_snapshot::{capture_runtime_checkpoint, restore_runtime_checkpoint};
use trx64_core::cart::{BankInfo, CartMapper, MapperType};
use trx64_core::native_snapshot::{read_native_snapshot, write_native_snapshot, WriteNativeSnapshotArgs};
use trx64_core::Machine;

const CTRL: u16 = 0xde04;
const BANKING_ON: u8 = 0x40;
/// Bitbang on, the three ROM windows off, /CS high.
const DESELECT: u8 = 0x01 | 0x0e | 0x20;
const SELECT: u8 = 0x01 | 0x0e;

fn bi() -> BankInfo {
    BankInfo {
        cpu_port_direction: 0x07,
        cpu_port_value: 0x07,
        basic_visible: true,
        kernal_visible: true,
        io_visible: true,
        char_visible: false,
        cartridge_attached: true,
        cartridge_exrom: Some(1),
        cartridge_game: Some(0),
        phi1: 0xff,
        ram_under: 0,
    }
}

/// A GMod4 `.crt` with `chip_size` CHIPs at $8000, one per entry of `banks`. Every 8K half
/// is filled with its own number.
fn crt(rev: u8, chip_size: usize, banks: &[u16]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"C64 CARTRIDGE   ");
    v.extend_from_slice(&0x40u32.to_be_bytes());
    v.extend_from_slice(&0x0101u16.to_be_bytes());
    v.extend_from_slice(&91u16.to_be_bytes());
    v.extend_from_slice(&[1, 0, rev, 0, 0, 0, 0, 0]);
    v.extend_from_slice(&[0u8; 32]);
    for &bank in banks {
        v.extend_from_slice(b"CHIP");
        v.extend_from_slice(&(0x10 + chip_size as u32).to_be_bytes());
        v.extend_from_slice(&2u16.to_be_bytes());
        v.extend_from_slice(&bank.to_be_bytes());
        v.extend_from_slice(&0x8000u16.to_be_bytes());
        v.extend_from_slice(&(chip_size as u16).to_be_bytes());
        let halves = chip_size / 0x2000;
        for h in 0..halves {
            v.extend(std::iter::repeat((bank as usize * halves + h) as u8).take(0x2000));
        }
    }
    v
}

fn machine(crt: &[u8]) -> Machine {
    let mut m = Machine::new();
    m.attach_cart_from_bytes(crt, "gmod4.crt").expect("attach");
    m
}

fn cart(m: &mut Machine) -> &mut dyn CartMapper {
    m.cartridge.as_mut().expect("cartridge").as_mut()
}

/// The daemon's capture (the `.crt`, the live writable image, the checkpoint), written to a
/// `.c64re` file and read back.
fn checkpoint(m: &mut Machine) -> Value {
    let clk = m.c64_core.clk;
    let bytes = m.cartridge_image.as_ref().map(|i| i.raw_bytes.clone());
    let flash = cart(m).writable_image(clk);
    let cp = capture_runtime_checkpoint(m, "", "", None, None, bytes.as_deref(), flash.as_deref());
    let file = write_native_snapshot(WriteNativeSnapshotArgs {
        checkpoint: cp,
        schema_version: 1,
        media: vec![],
        runtime_version: "trx64/gmod4-test".into(),
        machine_model: "c64-pal".into(),
        provenance: None,
        pc: 0,
        cycle: 0,
    });
    read_native_snapshot(&file).expect("read the file back").checkpoint
}

fn restored(cp: &Value) -> Machine {
    let mut m = Machine::new();
    restore_runtime_checkpoint(&mut m, cp).expect("restore");
    m
}

fn poke(c: &mut dyn CartMapper, addr: u16, v: u8) {
    assert!(c.write(addr, v, &bi(), 0), "register ${addr:04X} answers");
}
fn peek(c: &dyn CartMapper, addr: u16) -> u8 {
    c.peek(addr, &bi()).expect("the window answers")
}

/// `bits` of `byte`, MSB first; returns what the flash shifted out.
fn spi_bits(c: &mut dyn CartMapper, byte: u8, bits: std::ops::Range<u8>) -> u8 {
    let mut out = 0;
    for i in bits {
        let d = ((byte >> (7 - i)) & 1) << 6;
        poke(c, CTRL, SELECT | d);
        out = (out << 1) | (peek(c, 0xde00) >> 7);
        poke(c, CTRL, SELECT | d | 0x80);
    }
    out
}
fn spi(c: &mut dyn CartMapper, bytes: &[u8]) {
    for &b in bytes {
        spi_bits(c, b, 0..8);
    }
}
fn command(c: &mut dyn CartMapper, bytes: &[u8]) {
    poke(c, CTRL, DESELECT);
    poke(c, CTRL, SELECT);
    spi(c, bytes);
    poke(c, CTRL, DESELECT);
}
/// Erase the 64K block at $010000 (16K banks 4-7) and program three bytes at $012000, the
/// `$A000` half of bank 4.
fn erase_and_program(c: &mut dyn CartMapper) {
    command(c, &[0x06]);
    command(c, &[0xd8, 0x01, 0x00, 0x00]);
    command(c, &[0x06]);
    command(c, &[0x02, 0x01, 0x20, 0x00, 0x12, 0x34, 0x56]);
}

#[test]
fn a_checkpoint_keeps_the_banks_of_both_contexts() {
    let mut m = machine(&crt(1, 0x4000, &[0, 1, 2, 3, 4, 5, 6, 7]));
    let c = cart(&mut m);
    poke(c, CTRL, BANKING_ON);
    poke(c, 0xde09, 5); // context B
    poke(c, 0xde0a, 6);
    poke(c, 0xde01, 2); // context A, live
    poke(c, 0xde02, 3);
    assert_eq!((peek(c, 0x8000), peek(c, 0xa000)), (4, 7));

    let mut back = restored(&checkpoint(&mut m));
    let c = cart(&mut back);
    assert_eq!((peek(c, 0x8000), peek(c, 0xa000)), (4, 7), "context A");
    poke(c, 0xde08, 0);
    assert_eq!((peek(c, 0x8000), peek(c, 0xa000)), (10, 13), "context B");
}

#[test]
fn a_checkpoint_keeps_the_live_context() {
    let mut m = machine(&crt(1, 0x4000, &[0, 1, 2, 3]));
    let c = cart(&mut m);
    poke(c, CTRL, BANKING_ON);
    poke(c, 0xde03, 1);
    poke(c, 0xde0b, 2);
    let mut back = restored(&checkpoint(&mut m));
    assert_eq!((peek(cart(&mut back), 0x8000), peek(cart(&mut back), 0xa000)), (4, 5));
}

#[test]
fn a_checkpoint_keeps_the_banks_of_the_first_generation() {
    let mut m = machine(&crt(0, 0x4000, &[0, 1, 2, 3]));
    poke(cart(&mut m), 0xde02, 2);
    poke(cart(&mut m), 0xde01, 3);
    let mut back = restored(&checkpoint(&mut m));
    let c = cart(&mut back);
    assert_eq!(c.mapper_type(), MapperType::Gmod4);
    assert_eq!((peek(c, 0x8000), peek(c, 0xa000)), (4, 7));
}

#[test]
fn a_checkpoint_keeps_what_was_written_to_the_flash() {
    for rev in [0, 1] {
        let mut m = machine(&crt(rev, 0x4000, &[0, 1, 2, 3, 4, 5, 6, 7]));
        erase_and_program(cart(&mut m));
        let mut back = restored(&checkpoint(&mut m));
        let c = cart(&mut back);
        poke(c, CTRL, if rev == 0 { 0 } else { BANKING_ON });
        poke(c, if rev == 0 { 0xde00 } else { 0xde03 }, 4);
        assert_eq!([peek(c, 0xa000), peek(c, 0xa001), peek(c, 0xa002)], [0x12, 0x34, 0x56], "rev {rev}: programmed");
        assert_eq!(peek(c, 0x8000), 0xff, "rev {rev}: erased");
        assert!(c.is_writable_dirty(), "rev {rev}: still differs from the .crt");
    }
}

/// Files written before the checkpoint had the GMod4 state name the $8000 bank only.
#[test]
fn an_older_checkpoint_still_loads_and_gets_the_bank_it_names() {
    let mut m = machine(&crt(1, 0x4000, &[0, 1, 2, 3]));
    poke(cart(&mut m), CTRL, BANKING_ON);
    poke(cart(&mut m), 0xde03, 2);
    let mut cp = checkpoint(&mut m);
    cp["cartState"].as_object_mut().unwrap().remove("gmod4State").expect("a GMod4 has it");
    cp["cartFlash"] = Value::Null;
    let mut back = restored(&cp);
    assert_eq!((peek(cart(&mut back), 0x8000), peek(cart(&mut back), 0xa000)), (4, 5));
}

/// A checkpoint in the middle of a serial command: eight bits of the address are out, the
/// clock is high. The rest of the command must finish the same read.
#[test]
fn a_checkpoint_in_the_middle_of_a_flash_command_goes_on_after_it() {
    let mut m = machine(&crt(1, 0x4000, &[0, 1, 2, 3]));
    let c = cart(&mut m);
    poke(c, CTRL, DESELECT);
    poke(c, CTRL, SELECT);
    spi(c, &[0x03, 0x00]);
    spi_bits(c, 0xc0, 0..3);

    let mut back = restored(&checkpoint(&mut m));
    for m in [&mut m, &mut back] {
        let c = cart(m);
        spi_bits(c, 0xc0, 3..8);
        spi(c, &[0x00]);
        assert_eq!(spi_bits(c, 0, 0..8), 6, "$00C000 is 8K half 6");
    }
}

/// The dirty-media guard refuses a checkpoint of a written cartridge that does not say this.
#[test]
fn a_written_gmod4_says_that_it_can_be_saved() {
    let mut m = machine(&crt(1, 0x4000, &[0]));
    let c = cart(&mut m);
    assert!(c.persists_writable_state());
    let before = c.writable_generation();
    erase_and_program(c);
    assert!(c.is_writable_dirty());
    assert!(c.writable_generation() > before, "the write-back waits for this counter to settle");
}

/// Both CHIP layouts, and flash that no CHIP covers: programmed data gets a CHIP of its own.
#[test]
fn the_crt_write_back_holds_the_whole_flash() {
    let sparse16: &[u16] = &[0, 1];
    let sparse8: &[u16] = &[0, 1, 2, 3];
    for rev in [0, 1] {
        for (size, banks) in [(0x4000, sparse16), (0x2000, sparse8)] {
            let original = crt(rev, size, banks);
            let mut m = machine(&original);
            let c = cart(&mut m);
            assert!(c.crt_image(0).as_deref() == Some(&original[..]), "rev {rev}, {size:#x}: nothing written, nothing changed");
            erase_and_program(c);
            command(c, &[0x02, 0x00, 0x20, 0x00, 0x00]); // inside a CHIP: half 1, $01 -> $00
            let live = c.writable_image(0).expect("image");
            let saved = c.crt_image(0).expect("crt");
            let mut again = machine(&saved);
            assert!(cart(&mut again).writable_image(0).expect("image") == live, "rev {rev}, {size:#x}: same flash");
            assert_eq!(live[0x2000], 0);
            assert_eq!(live[0x1_2000..0x1_2003], [0x12, 0x34, 0x56]);
        }
    }
}
