//! GMod4 cartridge gate (Spec 803).
//!
//! Covers the mapper's own contract: CRT type recognition, the register map (two banking
//! contexts, the inverted ROM-enable bits, A22), the three window offsets, the CPU-port
//! gating that makes "fake ultimax" work, and the bit-banged SPI path end to end — the
//! last one by running the vendor's own `flash_read_id` sequence THROUGH the registers,
//! which is the only way to prove the mapper and the SPI device agree.
//!
//! Reference: VICE patch #368 `c64/cart/gmod4.c` + the vendor register header
//! `include/gmod4.inc`. AGR is intentionally absent — see Spec 803 §6.

use trx64_core::cart::{parse_crt, resolve_cart_type, BankInfo, CartMapper, CartType, CrtError, MapperType};

const HW_GMOD4: u16 = 91;
/// The number TRX64 used before; VICE 3.11 gives it to Magic Desk Plus.
const HW_OLD_GMOD4: u16 = 87;

/// A minimal valid CRT header + N CHIP packets.
fn build_crt(hw: u16, exrom: u8, game: u8, name: &str, chips: &[(u16, u16, Vec<u8>)]) -> Vec<u8> {
    build_crt_rev(hw, 0, exrom, game, name, chips)
}

/// The same with a hardware revision, which makes it a CRT 1.1 header.
fn build_crt_rev(hw: u16, rev: u8, exrom: u8, game: u8, name: &str, chips: &[(u16, u16, Vec<u8>)]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"C64 CARTRIDGE   ");
    v.extend_from_slice(&0x40u32.to_be_bytes());
    v.extend_from_slice(&(if rev > 0 { 0x0101u16 } else { 0x0100 }).to_be_bytes());
    v.extend_from_slice(&hw.to_be_bytes());
    v.push(exrom);
    v.push(game);
    v.push(rev);
    v.extend_from_slice(&[0u8; 5]);
    let mut nm = [0u8; 32];
    let nb = name.as_bytes();
    nm[..nb.len().min(32)].copy_from_slice(&nb[..nb.len().min(32)]);
    v.extend_from_slice(&nm);
    for (bank, load, data) in chips {
        v.extend_from_slice(b"CHIP");
        v.extend_from_slice(&(0x10 + data.len() as u32).to_be_bytes());
        v.extend_from_slice(&0u16.to_be_bytes());
        v.extend_from_slice(&bank.to_be_bytes());
        v.extend_from_slice(&load.to_be_bytes());
        v.extend_from_slice(&(data.len() as u16).to_be_bytes());
        v.extend_from_slice(data);
    }
    v
}

/// Build a GMod4 mapper whose 8K half-bank `n` is filled with the byte `n as u8`, so a
/// read tells you which half-bank answered. This is the 2026 hardware (CRT revision 1).
fn mapper(half_banks: u16) -> Box<dyn CartMapper> {
    mapper_rev(1, half_banks)
}

/// The same cartridge as first-generation hardware (CRT revision 0).
fn first_gen(half_banks: u16) -> Box<dyn CartMapper> {
    mapper_rev(0, half_banks)
}

fn mapper_rev(rev: u8, half_banks: u16) -> Box<dyn CartMapper> {
    let chips: Vec<(u16, u16, Vec<u8>)> =
        (0..half_banks).map(|b| (b, 0x8000, vec![b as u8; 0x2000])).collect();
    let crt = build_crt_rev(HW_GMOD4, rev, 1, 0, "GMOD4 TEST", &chips);
    let img = parse_crt(&crt, "gmod4.crt", None).expect("parse gmod4 crt");
    assert_eq!(img.mapper_type, if rev == 0 { MapperType::Gmod4 } else { MapperType::Gmod4Rev1 });
    trx64_core::cart::mapper_from_image(&img).expect("build gmod4 mapper")
}

/// `mem_config == 7` (all three port lines high) — the everything-visible config the
/// registers and the $8000 window both answer in.
fn bi(port: u8) -> BankInfo {
    BankInfo {
        cpu_port_direction: 0x07,
        cpu_port_value: port,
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
const CFG7: u8 = 0x07;

const CTRL: u16 = 0xde04;
const BANKING_ON: u8 = 0x40;

#[test]
fn crt_type_91_is_recognised() {
    let crt = build_crt(HW_GMOD4, 1, 0, "GMOD4", &[(0, 0x8000, vec![0xaa; 0x2000])]);
    let img = parse_crt(&crt, "g.crt", None).expect("parse");
    assert_eq!(img.mapper_type, MapperType::Gmod4);
}

#[test]
fn cart_type_91_selects_gmod4_and_87_no_longer_does() {
    assert_eq!(resolve_cart_type("91").unwrap(), CartType::Forced(MapperType::Gmod4));
    assert!(matches!(resolve_cart_type("87"), Err(CrtError::UnknownCartType(_))));
}

/// A GMod4 image made while TRX64 used 87 has the GMod4 lines in its header.
#[test]
fn an_old_gmod4_image_with_type_87_still_loads() {
    let crt = build_crt(HW_OLD_GMOD4, 1, 0, "GMOD4", &[(0, 0x8000, vec![0xaa; 0x4000])]);
    assert_eq!(parse_crt(&crt, "old.crt", None).expect("parse").mapper_type, MapperType::Gmod4Rev1);
}

/// VICE 3.11 `cartconv -t mdp` writes 87 with EXROM 0 / GAME 1 and 8K chips.
#[test]
fn a_magic_desk_plus_image_is_not_taken_for_a_gmod4() {
    let crt = build_crt(87, 0, 1, "MDP", &[(0, 0x8000, vec![0xaa; 0x2000])]);
    assert!(matches!(parse_crt(&crt, "mdp.crt", None), Err(CrtError::UnknownHardware(87))));
}

/// VICE `cartconv -t gmod4` writes one 16K CHIP at $8000 per 16K bank. Both halves must
/// arrive, and the CHIP's bank number counts 16K banks, not 8K ones.
#[test]
fn an_image_with_16k_chips_keeps_both_halves_of_every_bank() {
    let chips: Vec<(u16, u16, Vec<u8>)> = (0..8u16)
        .map(|b| {
            let mut d = vec![(b * 2) as u8; 0x2000];
            d.extend(vec![(b * 2 + 1) as u8; 0x2000]);
            (b, 0x8000, d)
        })
        .collect();
    let crt = build_crt_rev(HW_GMOD4, 1, 1, 0, "GMOD4 16K", &chips);
    let img = parse_crt(&crt, "g16.crt", None).expect("parse");
    let mut m = trx64_core::cart::mapper_from_image(&img).expect("build gmod4 mapper");
    assert_eq!(m.read(0xe000, &bi(CFG7), 0), Some(1), "$E000 = odd half of bank 0, the reset vector");
    m.write(CTRL, BANKING_ON, &bi(CFG7), 0);
    for b in 0..8u8 {
        m.write(0xde03, b, &bi(CFG7), 0);
        assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(b * 2), "bank {b} $8000");
        assert_eq!(m.read(0xa000, &bi(CFG7), 0), Some(b * 2 + 1), "bank {b} $A000");
    }
}

/// The last 16K CHIP of an 8 MiB image lands at the end of the flash (A22 half).
#[test]
fn the_last_16k_chip_of_8_mib_is_reachable() {
    let mut last = vec![0x5a; 0x2000];
    last.extend(vec![0xa5; 0x2000]);
    let crt = build_crt_rev(HW_GMOD4, 1, 1, 0, "GMOD4 16K", &[(0, 0x8000, vec![0x11; 0x4000]), (511, 0x8000, last)]);
    let img = parse_crt(&crt, "g16.crt", None).expect("parse");
    let mut m = trx64_core::cart::mapper_from_image(&img).expect("build gmod4 mapper");
    m.write(CTRL, BANKING_ON | 0x10, &bi(CFG7), 0); // A22
    m.write(0xde03, 255, &bi(CFG7), 0);
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(0x5a));
    assert_eq!(m.read(0xa000, &bi(CFG7), 0), Some(0xa5));
}

#[test]
fn holds_ultimax_and_declares_fake_ultimax() {
    let m = mapper(4);
    let l = m.get_lines();
    assert_eq!((l.exrom, l.game), (1, 0), "GMod4 asserts ULTIMAX permanently");
    assert!(m.fake_ultimax(), "declined windows must fall back to the non-ultimax map");
}

#[test]
fn banking_off_shows_bank_zero_regardless_of_the_bank_registers() {
    let mut m = mapper(8);
    // Set a bank but leave banking DISABLED (control bit 6 clear).
    m.write(0xde01, 3, &bi(CFG7), 0);
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(0), "banking off ⇒ half-bank 0");
    // Enabling banking makes the same register take effect: bank 3 → half-bank 6.
    m.write(CTRL, BANKING_ON, &bi(CFG7), 0);
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(6), "bank 3 << 14 ⇒ half-bank 6");
}

#[test]
fn a000_window_is_the_odd_half_of_the_same_16k_bank() {
    let mut m = mapper(8);
    m.write(CTRL, BANKING_ON, &bi(CFG7), 0);
    m.write(0xde03, 2, &bi(CFG7), 0); // common bank 2 → both windows
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(4), "$8000 = even half");
    assert_eq!(m.read(0xa000, &bi(CFG7), 0), Some(5), "$A000 = odd half");
}

#[test]
fn the_two_banking_contexts_are_independent_and_writes_select_them() {
    let mut m = mapper(16);
    m.write(CTRL, BANKING_ON, &bi(CFG7), 0);
    m.write(0xde01, 1, &bi(CFG7), 0); // context A, bank 1
    m.write(0xde09, 5, &bi(CFG7), 0); // context B, bank 5 — and selects B
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(10), "context B is live after its write");
    m.write(0xde00, 0, &bi(CFG7), 0); // bare context-A select
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(2), "context A kept its own bank");
    // This is the point of the feature: an IRQ handler can bank without saving anything.
}

#[test]
fn rom_enable_bits_are_inverted() {
    let mut m = mapper(4);
    assert!(m.read(0x8000, &bi(CFG7), 0).is_some(), "enabled after power-up");
    m.write(CTRL, 0x02, &bi(CFG7), 0); // bit 1 SET = DISABLE $8000
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), None, "a SET bit disables the window");
    assert!(m.read(0xa000, &bi(CFG7), 0).is_some(), "$A000 unaffected");
    m.write(CTRL, 0x08, &bi(CFG7), 0); // bit 3 = disable $E000
    assert_eq!(m.read(0xe000, &bi(CFG7), 0), None);
}

#[test]
fn e000_never_banks_so_the_cart_keeps_its_vectors() {
    let mut m = mapper(16);
    m.write(CTRL, BANKING_ON, &bi(CFG7), 0);
    m.write(0xde03, 7, &bi(CFG7), 0); // bank the world away
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(14), "$8000 followed the bank");
    assert_eq!(m.read(0xe000, &bi(CFG7), 0), Some(1), "$E000 stays on bank 0's odd half");
}

#[test]
fn a22_selects_the_upper_four_megabytes() {
    // A22 adds 0x400000 to every offset — half-bank 512.
    let mut m = mapper(600);
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(0));
    m.write(CTRL, 0x10, &bi(CFG7), 0); // bit 4 = A22
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(512u16 as u8), "A22 ⇒ +4 MiB");
}

#[test]
fn windows_decline_outside_their_cpu_port_configs() {
    // $8000 answers in mem_config 7 and 3 only (unless intrusive mode is on). This is
    // what makes fake ultimax work: the cart declines, and the bus reads RAM instead.
    let mut m = mapper(4);
    assert!(m.read(0x8000, &bi(7), 0).is_some());
    assert!(m.read(0x8000, &bi(3), 0).is_some());
    assert_eq!(m.read(0x8000, &bi(1), 0), None, "config 1 ⇒ RAM underneath");
    m.write(CTRL, 0x20, &bi(CFG7), 0); // intrusive
    assert!(m.read(0x8000, &bi(1), 0).is_some(), "intrusive mode overrides the gate");
}

#[test]
fn registers_ignore_writes_in_the_wrong_cpu_port_config() {
    let mut m = mapper(8);
    m.write(CTRL, BANKING_ON, &bi(CFG7), 0);
    assert!(!m.write(0xde01, 3, &bi(1), 0), "declined ⇒ the write belongs to RAM");
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(0), "the bank register did not change");
}

#[test]
fn reset_clears_control_but_deliberately_not_the_banking_registers() {
    let mut m = mapper(8);
    m.write(CTRL, BANKING_ON, &bi(CFG7), 0);
    m.write(0xde01, 3, &bi(CFG7), 0);
    m.reset();
    // Banking is off again, so the window shows bank 0 …
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(0));
    // … but the register still holds 3: the hardware leaves banking registers undefined
    // across reset and the vendor documentation requires software to re-initialise them.
    // Zeroing them here would hide that class of bug.
    m.write(CTRL, BANKING_ON, &bi(CFG7), 0);
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(6), "bank register survived the reset");
}

// ── the whole machine: what the CPU sees around the three ROM windows ─────────────

/// The cartridge pulls GAME/EXROM only for the windows it drives. Everywhere else, and
/// in a window it declines, the CPU has the normal C64 map (VICE:
/// `mem_read_without_ultimax` / `mem_store_without_ultimax`).
#[test]
fn the_cpu_has_the_normal_map_outside_the_rom_windows() {
    use trx64_core::Machine;
    // The program sits in the upper half of bank 0, which is $E000 and also $A000.
    #[rustfmt::skip]
    let code: &[u8] = &[
        0x78,                               // sei
        0xa9, 0x2f, 0x85, 0x00,             // lda #$2f, sta $00
        0xa9, 0x37, 0x85, 0x01,             // lda #$37, sta $01
        0xad, 0x00, 0xa0, 0x8d, 0x00, 0x04, // lda $a000, sta $0400: the cartridge
        0xa9, 0x5a,                         // lda #$5a
        0x8d, 0x34, 0x12, 0xad, 0x34, 0x12, 0x8d, 0x01, 0x04, // $1234: RAM
        0xa9, 0x5b,
        0x8d, 0x00, 0xc1, 0xad, 0x00, 0xc1, 0x8d, 0x02, 0x04, // $C100: RAM
        0xa9, 0x5c,
        0x8d, 0x10, 0xa0,                   // sta $a010: the RAM under the ROM
        0xa9, 0x34, 0x85, 0x01,             // lda #$34, sta $01: no I/O, no BASIC
        0xad, 0x10, 0xa0, 0x8d, 0x03, 0x04, // lda $a010: RAM
        0xa9, 0x5d,
        0x8d, 0x00, 0xd1, 0xad, 0x00, 0xd1, 0x8d, 0x04, 0x04, // $D100: RAM
        0xa9, 0x37, 0x85, 0x01,
        0xa9, 0x04, 0x8d, 0x04, 0xde,       // sta $de04: $A000 ROM off
        0xad, 0x10, 0xa0, 0x8d, 0x05, 0x04, // lda $a010: BASIC
        0xa9, 0xff, 0x8d, 0x06, 0x04,       // done
    ];
    let mut rom = vec![0xff; 0x2000];
    rom[..code.len()].copy_from_slice(code);
    let end = 0xe000 + code.len() as u16;
    rom[code.len()..code.len() + 3].copy_from_slice(&[0x4c, end as u8, (end >> 8) as u8]);
    rom[0x1ffc..0x1ffe].copy_from_slice(&[0x00, 0xe0]);
    let crt = build_crt(HW_GMOD4, 1, 0, "GMOD4", &[(0, 0x8000, vec![0x80; 0x2000]), (1, 0x8000, rom)]);

    let mut m = Machine::new();
    m.basic_rom[0x10] = 0xba;
    m.attach_cart_from_bytes(&crt, "gmod4").expect("attach");
    m.cold_reset();
    m.run_for_full_capped(2000, 2000, &mut trx64_core::NullSink, |_, _, _, _, _, _, _| {});
    assert_eq!(m.ram[0x0406], 0xff, "the program ran to its end");
    assert_eq!(m.ram[0x0400], 0x78, "$A000 = the cartridge ROM");
    assert_eq!(m.ram[0x0401], 0x5a, "$1000-$7FFF = RAM");
    assert_eq!(m.ram[0x0402], 0x5b, "$C000-$CFFF = RAM");
    assert_eq!(m.ram[0x0403], 0x5c, "a store to $A000 reaches the RAM, and $01=$34 shows it");
    assert_eq!(m.ram[0x0404], 0x5d, "$D000 = RAM with $01=$34");
    assert_eq!(m.ram[0x0405], 0xba, "$A000 = BASIC when the cartridge declines it");

    // The monitor's side-effect-free read shows the same bytes as the CPU.
    assert_eq!((m.read_full(0xa010), m.read_full(0xe000)), (0xba, 0x78));
    m.kernal_rom[0x20] = 0xe5;
    m.write_full(0xde04, 0x08); // $A000 on, $E000 off
    assert_eq!((m.read_full(0xa000), m.read_full(0xe020)), (0x78, 0xe5));
}

// ── the bit-banged SPI path, end to end ──────────────────────────────────────────

/// One SPI byte through the CONTROL register, mirroring the vendor's `spi_write_byte` /
/// `spi_read_byte`: clock low → sample DO from a ROM window → set DI → clock high.
fn spi_xfer(m: &mut Box<dyn CartMapper>, byte: u8) -> u8 {
    const BITBANG: u8 = 0x01;
    const CS_ACTIVE: u8 = 0x00; // bit 5 low = selected
    let mut out = 0u8;
    for i in (0..8).rev() {
        let d = ((byte >> i) & 1) << 6;
        m.write(CTRL, BITBANG | CS_ACTIVE | d, &bi(CFG7), 0); // CLK low
        // Read DO from $DE00 bit 7 — exactly what the vendor's spi_read_byte does.
        out = (out << 1) | (m.read(0xde00, &bi(CFG7), 0).unwrap_or(0) >> 7);
        m.write(CTRL, BITBANG | CS_ACTIVE | d | 0x80, &bi(CFG7), 0); // CLK high
    }
    out
}

#[test]
fn spi_flash_identify_runs_through_the_registers() {
    // The vendor ships `flash-identify` as an example precisely because software must ask
    // the device what it is. This drives the same $9F JEDEC sequence through the
    // cartridge's CONTROL register, which is the only way to prove the register decode
    // and the SPI device actually agree.
    let mut m = mapper(4);
    const BITBANG: u8 = 0x01;
    // Deselect → select, so the device resets its shift registers.
    m.write(CTRL, BITBANG | 0x20 | 0x0e, &bi(CFG7), 0); // CS high (inactive)
    m.write(CTRL, BITBANG | 0x00 | 0x0e, &bi(CFG7), 0); // CS low (selected)
    spi_xfer(&mut m, 0x9f); // the ID follows the opcode directly, no address bytes
    let id = [spi_xfer(&mut m, 0), spi_xfer(&mut m, 0), spi_xfer(&mut m, 0)];
    // W25Q64CV (Winbond, 8 MiB) — manufacturer $EF, memory type $40, capacity $17.
    assert_eq!(id, [0xef, 0x40, 0x17], "JEDEC ID through the cartridge registers");
}

#[test]
fn a_rom_window_reads_the_spi_line_while_bitbanging() {
    let mut m = mapper(4);
    // Bitbang on, device DEselected: the data line floats high (pull-up on bit 7).
    m.write(CTRL, 0x01 | 0x20, &bi(CFG7), 0);
    let v = m.read(0x8000, &bi(CFG7), 0).expect("window still answers");
    assert_eq!(v & 0x80, 0x80, "deselected SPI reads as a pulled-up bit 7");
}

#[test]
fn state_round_trips_through_get_set_state() {
    let mut m = mapper(8);
    m.write(CTRL, BANKING_ON | 0x10, &bi(CFG7), 0); // banking + A22
    m.write(0xde01, 2, &bi(CFG7), 0);
    let st = m.get_state();
    let mut n = mapper(8);
    n.set_state(st);
    assert_eq!(
        n.get_state().control_register,
        m.get_state().control_register,
        "control register survives a snapshot round trip"
    );
}

#[test]
fn io1_is_the_trampoline_page_when_not_bitbanging() {
    // $DE00 shows 256 bytes from bank 0 at $1E00 (context A) / $1F00 (context B) — the
    // point being an NMI handler that stays reachable whatever the banking registers say.
    let mut m = mapper(8);
    assert_eq!(m.read(0xde00, &bi(CFG7), 0), Some(0), "ctx A ⇒ $1E00, still half-bank 0");
    m.write(0xde08, 0, &bi(CFG7), 0); // select context B
    assert_eq!(m.read(0xde00, &bi(CFG7), 0), Some(0), "ctx B ⇒ $1F00, same half-bank");
    // Banking must not move it.
    m.write(CTRL, BANKING_ON, &bi(CFG7), 0);
    m.write(0xde0b, 4, &bi(CFG7), 0);
    assert_eq!(m.read(0xde00, &bi(CFG7), 0), Some(0), "the trampoline never banks");
}

#[test]
fn io1_declines_outside_the_io_visible_configs() {
    let mut m = mapper(4);
    assert!(m.read(0xde00, &bi(7), 0).is_some());
    assert_eq!(m.read(0xde00, &bi(1), 0), None, "falls through to the memory underneath");
}

// ── first hardware generation (CRT revision 0) ───────────────────────────────────

#[test]
fn the_crt_revision_selects_the_hardware_generation() {
    let chip = [(0u16, 0x8000u16, vec![0xaa; 0x2000])];
    let ty = |crt: &[u8]| parse_crt(crt, "g.crt", None).map(|i| i.mapper_type);
    assert_eq!(ty(&build_crt_rev(HW_GMOD4, 0, 1, 0, "G", &chip)).unwrap(), MapperType::Gmod4);
    assert_eq!(ty(&build_crt_rev(HW_GMOD4, 1, 1, 0, "G", &chip)).unwrap(), MapperType::Gmod4Rev1);
    assert!(matches!(ty(&build_crt_rev(HW_GMOD4, 2, 1, 0, "G", &chip)), Err(CrtError::UnknownHardware(91))));
    // A CRT 1.0 header has no revision; the byte is reserved there.
    let mut v10 = build_crt(HW_GMOD4, 1, 0, "G", &chip);
    v10[0x1a] = 1;
    assert_eq!(ty(&v10).unwrap(), MapperType::Gmod4);
    assert_eq!(resolve_cart_type("gmod4").unwrap(), CartType::Forced(MapperType::Gmod4));
    assert_eq!(resolve_cart_type("gmod4-rev1").unwrap(), CartType::Forced(MapperType::Gmod4Rev1));
}

#[test]
fn first_gen_bank_registers_work_without_an_enable_bit() {
    let mut m = first_gen(32);
    m.write(0xde00, 3, &bi(CFG7), 0); // both
    assert_eq!((m.read(0x8000, &bi(CFG7), 0), m.read(0xa000, &bi(CFG7), 0)), (Some(6), Some(7)));
    m.write(0xde01, 5, &bi(CFG7), 0); // $A000 only
    assert_eq!((m.read(0x8000, &bi(CFG7), 0), m.read(0xa000, &bi(CFG7), 0)), (Some(6), Some(11)));
    m.write(0xde02, 9, &bi(CFG7), 0); // $8000 only
    assert_eq!((m.read(0x8000, &bi(CFG7), 0), m.read(0xa000, &bi(CFG7), 0)), (Some(18), Some(11)));
    assert_eq!((m.active_bank(0x8000), m.active_bank(0xa000)), (9, 5));
    assert_eq!(m.read(0xe000, &bi(CFG7), 0), Some(1), "$E000 stays on bank 0");
    // $DE03 is the read side of the serial line, and $DE08 is $DE00 again.
    m.write(0xde03, 1, &bi(CFG7), 0);
    assert_eq!(m.read(0x8000, &bi(CFG7), 0), Some(18));
    m.write(0xde08, 2, &bi(CFG7), 0);
    assert_eq!((m.read(0x8000, &bi(CFG7), 0), m.read(0xa000, &bi(CFG7), 0)), (Some(4), Some(5)));
}

#[test]
fn first_gen_has_no_intrusive_mode_and_no_second_context() {
    let mut m = first_gen(16);
    m.write(CTRL, 0x20, &bi(CFG7), 0); // A23 here, not intrusive mode
    assert_eq!(m.read(0x8000, &bi(1), 0), None);
    m.write(CTRL, 0x00, &bi(CFG7), 0);
    let before = m.read(0xde10, &bi(CFG7), 0);
    m.write(0xde08, 0, &bi(CFG7), 0);
    assert_eq!(m.read(0xde10, &bi(CFG7), 0), before, "the I/O page is always $1E00");
}

#[test]
fn first_gen_a22_and_a23_reach_16_mib_and_a_smaller_chip_ignores_them() {
    // 16 MiB: mark one byte in each 4 MiB quarter.
    let chips: Vec<(u16, u16, Vec<u8>)> = (0..4u16).map(|q| (q * 256, 0x8000, vec![q as u8 + 1; 0x4000])).collect();
    let quarter = |chips: &[(u16, u16, Vec<u8>)], ctrl: u8| {
        let img = parse_crt(&build_crt(HW_GMOD4, 1, 0, "G", chips), "g.crt", None).unwrap();
        let mut m = trx64_core::cart::mapper_from_image(&img).unwrap();
        m.write(CTRL, ctrl, &bi(CFG7), 0);
        m.read(0x8000, &bi(CFG7), 0).unwrap()
    };
    assert_eq!([0x00, 0x10, 0x20, 0x30].map(|c| quarter(&chips, c)), [1, 2, 3, 4]);
    assert_eq!([0x00, 0x10, 0x20, 0x30].map(|c| quarter(&chips[..2], c)), [1, 2, 1, 2], "8 MiB has no A23");
    assert_eq!([0x00, 0x10, 0x20, 0x30].map(|c| quarter(&chips[..1], c)), [1, 1, 1, 1], "4 MiB has neither");
}

#[test]
fn first_gen_flash_chip_follows_the_image_size() {
    for (chips, id) in [(1u16, [0xba, 0x15]), (2, [0x1c, 0x16]), (4, [0x1c, 0x17])] {
        let list: Vec<(u16, u16, Vec<u8>)> = (0..chips).map(|q| (q * 256, 0x8000, vec![0; 0x4000])).collect();
        let img = parse_crt(&build_crt(HW_GMOD4, 1, 0, "G", &list), "g.crt", None).unwrap();
        let mut m = trx64_core::cart::mapper_from_image(&img).unwrap();
        m.write(CTRL, 0x01 | 0x20, &bi(CFG7), 0); // deselect
        for b in [0x90, 0, 0, 0] {
            spi_xfer(&mut m, b);
        }
        assert_eq!([(); 2].map(|_| spi_xfer(&mut m, 0)), id, "{} MiB", chips * 4);
    }
}

#[test]
fn first_gen_reset_clears_the_banks() {
    let mut m = first_gen(16);
    m.write(0xde00, 3, &bi(CFG7), 0);
    m.write(CTRL, 0x10, &bi(CFG7), 0);
    m.reset();
    assert_eq!((m.read(0x8000, &bi(CFG7), 0), m.read(0xa000, &bi(CFG7), 0)), (Some(0), Some(1)));
}
