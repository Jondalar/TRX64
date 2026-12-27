//! Spec 927 B3 — unit tests for the co-processor's wrapper, the EEPROM with its
//! persistence and boot load, the chip model at power-on, `$D034`'s SPI and bulk flash,
//! the checkpoint, the turbo access kind and the NTSC DMA slots.
//!
//! SPDX-License-Identifier: GPL-3.0-only — derived from vicii-kawari, see `mod.rs`.

use super::*;
use crate::vic::VicMemView;

type Ram = Box<[u8; 0x10000]>;

fn rig() -> (VicII, Kawari, Ram) {
    (VicII::new(), Kawari::power_on(1), Box::new([0u8; 0x10000]))
}

fn w(v: &mut VicII, k: &mut Kawari, addr: u16, val: u8) {
    io_write(v, Some(k), addr, val, false);
}

fn r(v: &mut VicII, k: &mut Kawari, addr: u16) -> u8 {
    io_read(v, Some(k), addr)
}

fn unlock(v: &mut VicII, k: &mut Kawari) {
    for &b in b"VIC2" {
        w(v, k, 0xd03f, b);
    }
    assert!(k.activated);
}

fn cyc(v: &mut VicII, k: &mut Kawari, ram: &mut Ram, n: usize) {
    for _ in 0..n {
        k.cycle(v, ram);
    }
}

fn run_vic(v: &mut VicII, k: &mut Kawari, ram: &mut Ram, n: usize) {
    let chargen = [0u8; 0x1000];
    for _ in 0..n {
        let view = VicMemView {
            ram: &**ram,
            char_rom: Some(&chargen),
            color_ram: &[0u8; 0x400],
            vbank: 0,
            romh: None,
            kawari: Some(&*k),
        };
        v.tick(&view);
        k.cycle(v, ram);
    }
}

fn ov_w(v: &mut VicII, k: &mut Kawari, idx: u8, val: u8) {
    w(v, k, 0xd039, idx);
    w(v, k, 0xd03b, val);
}

/// Start the co-processor at `start` and `speed` through the overlay doors.
fn start(k: &mut Kawari, start: u16, speed: u8) {
    k.overlay_poke(0x20, start as u8);
    k.overlay_poke(0x21, (start >> 8) as u8);
    k.overlay_poke(0x2b, speed);
    k.overlay_poke(0x22, 0x00);
}

/// `INC $2000 / JMP $1000`: 9 bus cycles a loop.
fn counter_program(k: &mut Kawari) {
    k.vram[0x1000..0x1006].copy_from_slice(&[0xee, 0x00, 0x20, 0x4c, 0x00, 0x10]);
}

fn count_over(v: &mut VicII, k: &mut Kawari, ram: &mut Ram, n: usize) -> u8 {
    let m0 = k.vram[0x2000];
    cyc(v, k, ram, n);
    k.vram[0x2000].wrapping_sub(m0)
}

// ── The co-processor ────────────────────────────────────────────────────────────────

#[test]
fn a_program_loaded_by_dma_runs_writes_its_mailbox_and_the_reset_pushes_land() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    // LDA #$42 / STA $2000 / JMP $1005, in DRAM at $3000, DMA'd to VRAM $1000.
    ram[0x3000..0x3008].copy_from_slice(&[0xa9, 0x42, 0x8d, 0x00, 0x20, 0x4c, 0x05, 0x10]);
    w(&mut v, &mut k, 0xd03f, 0x00);
    w(&mut v, &mut k, 0xd03a, 0x10);
    w(&mut v, &mut k, 0xd039, 0x00);
    w(&mut v, &mut k, 0xd03d, 0x30);
    w(&mut v, &mut k, 0xd03c, 0x00);
    w(&mut v, &mut k, 0xd035, 8);
    w(&mut v, &mut k, 0xd036, 0);
    w(&mut v, &mut k, 0xd03f, 0x0f);
    w(&mut v, &mut k, 0xd03b, 0x08);
    run_vic(&mut v, &mut k, &mut ram, 63 * 4);
    assert_eq!(&k.vram[0x1000..0x1008], &ram[0x3000..0x3008], "the DMA moved the program");
    assert_eq!(k.vram[0x2000], 0);
    assert_eq!(k.overlay_peek(0x22), 0x01, "held in reset from power-on");

    start(&mut k, 0x1000, 0);
    cyc(&mut v, &mut k, &mut ram, 20);
    assert_eq!(k.vram[0x2000], 0x42, "the mailbox");
    assert_eq!(k.vram[0x01fe], 0x30, "the reset sequence's third push reaches VRAM");
    let pc = k.overlay_peek(0x28) as u16 | (k.overlay_peek(0x29) as u16) << 8;
    assert!((0x1005..=0x1008).contains(&pc), "PC readback in the JMP loop: {pc:04x}");
    assert_eq!(k.overlay_peek(0x23), 0x42, "A readback");
    assert_eq!(k.overlay_peek(0x2a), 0x01, "status: running, not held, not stalled");
}

#[test]
fn speed_0_to_3_take_1_plus_2_pow_speed_clocks_an_access() {
    for speed in 0..4u8 {
        let (mut v, mut k, mut ram) = rig();
        counter_program(&mut k);
        start(&mut k, 0x1000, speed);
        cyc(&mut v, &mut k, &mut ram, 40);
        let d = count_over(&mut v, &mut k, &mut ram, 63) as i32;
        // 63 cycles × 32 clocks / (9 accesses × (1 + 2^speed) clocks).
        let want = 2016 / (9 * (1 + (1 << speed)));
        assert!((d - want).abs() <= 1, "speed {speed}: {d} loops, want {want}");
    }
}

#[test]
fn the_6510_hammering_the_vram_port_stalls_it_and_overlay_reads_do_not() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    counter_program(&mut k);
    start(&mut k, 0x1000, 0);
    cyc(&mut v, &mut k, &mut ram, 40);
    // A port read holds port A from clock 23 of its cycle to clock 2 two cycles on: one a
    // cycle leaves the co-processor nothing.
    let m0 = k.vram[0x2000];
    for _ in 0..63 {
        let _ = r(&mut v, &mut k, 0xd03b);
        assert_eq!(k.overlay_peek(0x2a) & 0x04, 0x04, "status: stalled");
        k.cycle(&mut v, &mut ram);
    }
    assert!(k.vram[0x2000].wrapping_sub(m0) <= 1, "no progress while hammered");
    // Overlay reads are no port A accesses.
    w(&mut v, &mut k, 0xd03f, 0x20);
    w(&mut v, &mut k, 0xd039, 0x83);
    let m0 = k.vram[0x2000];
    for _ in 0..63 {
        let _ = r(&mut v, &mut k, 0xd03b);
        k.cycle(&mut v, &mut ram);
    }
    let d = k.vram[0x2000].wrapping_sub(m0) as i32;
    assert!((d - 112).abs() <= 1, "full speed under overlay reads: {d}");
    assert_eq!(k.overlay_peek(0x2a) & 0x04, 0, "not stalled");
}

#[test]
fn an_engine_stalls_it() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    counter_program(&mut k);
    start(&mut k, 0x1000, 0);
    cyc(&mut v, &mut k, &mut ram, 40);
    // A long fill: 8 bytes a cycle, 0x2000 bytes = 1024 cycles.
    w(&mut v, &mut k, 0xd03f, 0x00);
    w(&mut v, &mut k, 0xd03a, 0x80);
    w(&mut v, &mut k, 0xd039, 0x00);
    w(&mut v, &mut k, 0xd035, 0x00);
    w(&mut v, &mut k, 0xd036, 0x20);
    w(&mut v, &mut k, 0xd03a, 0x80);
    w(&mut v, &mut k, 0xd03f, 0x0f);
    w(&mut v, &mut k, 0xd03b, 0x04);
    assert!(k.legacy_busy());
    let m0 = k.vram[0x2000];
    cyc(&mut v, &mut k, &mut ram, 63);
    assert!(k.legacy_busy());
    assert!(k.vram[0x2000].wrapping_sub(m0) <= 1, "no progress under an engine");
    assert_eq!(k.overlay_peek(0x2a) & 0x04, 0x04);
}

#[test]
fn hold_stops_it_and_release_resumes_where_it_was() {
    let (mut v, mut k, mut ram) = rig();
    counter_program(&mut k);
    start(&mut k, 0x1000, 1);
    cyc(&mut v, &mut k, &mut ram, 40);
    k.overlay_poke(0x22, 0x08);
    cyc(&mut v, &mut k, &mut ram, 2);
    let pc = k.cpu.pc();
    assert!(count_over(&mut v, &mut k, &mut ram, 200) <= 1);
    assert_eq!(k.cpu.pc(), pc);
    assert_eq!(k.overlay_peek(0x2a), 0x03, "held: ~reset and hold");
    k.overlay_poke(0x22, 0x00);
    assert!(count_over(&mut v, &mut k, &mut ram, 63) > 60);
}

#[test]
fn irq_is_a_level_and_nmi_an_edge() {
    let (mut v, mut k, mut ram) = rig();
    // CLI / JMP *; IRQ: INC $2001 / RTI; NMI: INC $2002 / RTI.
    k.vram[0x1000..0x1004].copy_from_slice(&[0x58, 0x4c, 0x01, 0x10]);
    k.vram[0x1100..0x1104].copy_from_slice(&[0xee, 0x01, 0x20, 0x40]);
    k.vram[0x1200..0x1204].copy_from_slice(&[0xee, 0x02, 0x20, 0x40]);
    k.vram[0xfffa..0xfffc].copy_from_slice(&[0x00, 0x12]);
    k.vram[0xfffe..0x10000].copy_from_slice(&[0x00, 0x11]);
    start(&mut k, 0x1000, 0);
    cyc(&mut v, &mut k, &mut ram, 20);
    assert_eq!((k.vram[0x2001], k.vram[0x2002]), (0, 0));

    k.overlay_poke(0x22, 0x02);
    cyc(&mut v, &mut k, &mut ram, 63);
    let irqs = k.vram[0x2001];
    assert!(irqs >= 5, "a held IRQ line enters again after each RTI: {irqs}");
    k.overlay_poke(0x22, 0x00);
    cyc(&mut v, &mut k, &mut ram, 4);
    let irqs = k.vram[0x2001];
    cyc(&mut v, &mut k, &mut ram, 63);
    assert_eq!(k.vram[0x2001], irqs, "released: no more");

    k.overlay_poke(0x22, 0x04);
    cyc(&mut v, &mut k, &mut ram, 63);
    assert_eq!(k.vram[0x2002], 1, "one NMI per rising edge, however long it is held");
    k.overlay_poke(0x22, 0x00);
    cyc(&mut v, &mut k, &mut ram, 2);
    k.overlay_poke(0x22, 0x04);
    cyc(&mut v, &mut k, &mut ram, 63);
    assert_eq!(k.vram[0x2002], 2);
}

#[test]
fn a_c64_reset_leaves_it_running() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    counter_program(&mut k);
    start(&mut k, 0x1000, 0);
    cyc(&mut v, &mut k, &mut ram, 40);
    k.cpu_reset();
    assert_eq!(k.overlay_peek(0x22), 0x00, "the controls survive");
    let d = count_over(&mut v, &mut k, &mut ram, 63) as i32;
    assert!((d - 112).abs() <= 1, "running on at full speed: {d}");
}

#[test]
fn its_address_space_is_vram_only_and_the_reset_vector_is_shadowed() {
    let (mut v, mut k, mut ram) = rig();
    // STA $FFFC / STA $D020 / JMP *: the stores go to VRAM; $FFFC is not where it starts.
    k.vram[0x1000..0x100b].copy_from_slice(&[0xa9, 0x77, 0x8d, 0xfc, 0xff, 0x8d, 0x20, 0xd0, 0x4c, 0x08, 0x10]);
    start(&mut k, 0x1000, 0);
    cyc(&mut v, &mut k, &mut ram, 20);
    assert_eq!((k.vram[0xfffc], k.vram[0xd020]), (0x77, 0x77));
    assert_eq!(v.read_reg(0x20) & 0x0f, VicII::new().read_reg(0x20) & 0x0f, "the VIC is untouched");
    // A reset starts at CPU_START again, whatever VRAM holds at $FFFC.
    k.vram[0x2000] = 0;
    counter_program(&mut k);
    k.overlay_poke(0x22, 0x01);
    cyc(&mut v, &mut k, &mut ram, 2);
    k.overlay_poke(0x22, 0x00);
    cyc(&mut v, &mut k, &mut ram, 40);
    assert!(k.vram[0x2000] > 0);
}

// ── EEPROM and persistence ──────────────────────────────────────────────────────────

/// Persist one overlay write, then wait until `$D03F` bit 4 falls. Returns the cycles.
fn persist(v: &mut VicII, k: &mut Kawari, ram: &mut Ram, idx: u8, val: u8) -> usize {
    w(v, k, 0xd03f, 0x60);
    ov_w(v, k, idx, val);
    assert_eq!(r(v, k, 0xd03f) & 0x10, 0x10, "busy at once");
    for n in 1..20_000 {
        k.cycle(v, ram);
        if r(v, k, 0xd03f) & 0x10 == 0 {
            return n;
        }
    }
    panic!("the EEPROM write never finished");
}

#[test]
fn the_busy_bit_lasts_one_scan_pass_or_the_chips_write_cycle() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    // At $00 the WRITE is at the start of the pass: the chip's 4000 cycles end inside the
    // pass (4096 cycles), and the first poll after it sees WIP low.
    let n = persist(&mut v, &mut k, &mut ram, 0x00, b'V');
    assert!((4096..=4112).contains(&n), "$00: {n} cycles");
    // At $CF (the last persisted register) the WRITE is late in the pass: busy until the
    // chip is done, (207 × 64 + 44) / 4 + 4000 cycles, then the next RDSR poll.
    let n = persist(&mut v, &mut k, &mut ram, 0xcf, 0x0f);
    assert!((7323..=7345).contains(&n), "$CF: {n} cycles");
    assert_eq!(k.eeprom_image()[0], b'V');
    assert_eq!(k.eeprom_image()[0x1cf], 0x0f, "above $20: bank 1's page");
}

#[test]
fn persisted_registers_come_back_at_power_on_by_the_bank_rule_and_at_a_c64_reset() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    for (i, &b) in b"VIC2".iter().enumerate() {
        persist(&mut v, &mut k, &mut ram, i as u8, b);
    }
    persist(&mut v, &mut k, &mut ram, 0x1f, 0x01);
    persist(&mut v, &mut k, &mut ram, 0x44, 0x15);
    assert_eq!(k.rgb[1][0], 0x15);
    // Another chip's bank: its page, not live; a shared register goes to page 0.
    w(&mut v, &mut k, 0xd03f, 0x20);
    ov_w(&mut v, &mut k, 0x05, 0x02);
    persist(&mut v, &mut k, &mut ram, 0x44, 0x2a);
    persist(&mut v, &mut k, &mut ram, 0x04, 0x01);
    assert_eq!(k.rgb[1][0], 0x15);
    let img = k.eeprom_image().to_vec();
    assert_eq!(&img[0..4], b"VIC2");
    assert_eq!((img[0x1f], img[0x144], img[0x244], img[0x004], img[0x204]), (1, 0x15, 0x2a, 0x01, 0xff));
    assert_eq!(k.images_dirty(), (true, false));

    let k2 = Kawari::power_on_with(1, Some(&img), None, |c| c);
    assert_eq!((k2.chip, k2.eeprom_bank), (1, 1));
    assert_eq!(k2.magic, *b"VIC2");
    assert_eq!(k2.rgb[1][0], 0x15, "bank 1's palette");
    assert_eq!(k2.display_flags, 0x01);
    assert!(!k2.spi.eeprom_busy);
    let blank = Kawari::power_on(1);
    assert_eq!(blank.magic, [0xff; 4], "no magic: the magic registers take the blank bytes");
    assert_eq!(blank.rgb, Kawari::configuration(1).rgb, "and nothing else changes");

    // A C64 reset while unlocked reads the saved palette back over a live change.
    w(&mut v, &mut k, 0xd03f, 0x20);
    ov_w(&mut v, &mut k, 0x05, 0x01);
    ov_w(&mut v, &mut k, 0x44, 0x33);
    assert_eq!(k.rgb[1][0], 0x33);
    k.cpu_reset();
    let mut n = 0;
    while k.persist_active() {
        k.cycle(&mut v, &mut ram);
        n += 1;
        assert!(n < 10_000);
    }
    assert_eq!(k.rgb[1][0], 0x15, "reloaded after {n} cycles");
    assert!((8192..=8200).contains(&n), "a warm-up pass and the registers pass: {n}");
}

#[test]
fn a_c64_reset_during_an_eeprom_write_is_not_seen() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd03f, 0x60);
    ov_w(&mut v, &mut k, 0x44, 0x15);
    k.hires_enabled = true;
    k.cpu_reset();
    assert!(k.hires_enabled, "HIRES_RESET waits for !eeprom_busy");
    cyc(&mut v, &mut k, &mut ram, 1);
}

// ── Chip model at power-on ──────────────────────────────────────────────────────────

fn magic_eeprom(chip: u8) -> Vec<u8> {
    let mut img = vec![0xff; M95160_SIZE];
    img[0..4].copy_from_slice(b"VIC2");
    img[0x1f] = chip;
    img
}

#[test]
fn the_saved_chip_model_selects_the_machine_model_at_power_on() {
    for (chip, row) in [(0u8, "c64-ntsc"), (1, "c64-pal"), (2, "c64-old-ntsc"), (3, "c64-old-pal")] {
        let mut m = crate::Machine::new();
        let before = m.model().name.clone();
        let got = m.set_kawari_with(true, Some(&magic_eeprom(chip)), None);
        got.unwrap();
        let st = m.kawari_status().unwrap();
        match crate::model::find(row).unwrap().refusal() {
            // A row this build cannot run: Kawari is on, the model stays, the status
            // names the chip the EEPROM asked for (§5.2).
            Some(_) => {
                assert_eq!(m.model().name, before, "chip {chip}");
                assert_eq!(st.chip, chip_of_vicii(&m.model().vicii));
                assert_eq!(st.chip_wanted, Some(chip));
            }
            None => {
                assert_eq!(m.model().name, row, "chip {chip}");
                assert_eq!(st.chip, chip);
                assert_eq!(st.chip_wanted, None);
            }
        }
    }
    // A blank EEPROM keeps the model.
    let mut m = crate::Machine::new();
    let before = m.model().name.clone();
    m.set_kawari(true).unwrap();
    assert_eq!(m.model().name, before);
    assert_eq!(m.kawari_status().unwrap().chip_wanted, None);
}

// ── $D034: SPI ──────────────────────────────────────────────────────────────────────

fn spi_unlock(v: &mut VicII, k: &mut Kawari) {
    for &b in b"SPI" {
        w(v, k, 0xd034, b);
    }
    assert!(k.spi_activated);
}

/// One SPI transaction by bit-bang: select, `out`, then `n` bytes in.
fn bitbang(v: &mut VicII, k: &mut Kawari, flash: bool, out: &[u8], n: usize) -> Vec<u8> {
    let base = if flash { 0x08 } else { 0x01 }; // the other device stays deselected
    w(v, k, 0xd034, base);
    for &b in out {
        for bit in (0..8).rev() {
            let d = (b >> bit & 1) << 2;
            w(v, k, 0xd034, base | d);
            w(v, k, 0xd034, base | d | 2);
        }
    }
    let mut got = Vec::new();
    for _ in 0..n {
        let mut b = 0u8;
        for _ in 0..8 {
            w(v, k, 0xd034, base);
            b = b << 1 | (r(v, k, 0xd034) & 1);
            w(v, k, 0xd034, base | 2);
        }
        got.push(b);
    }
    w(v, k, 0xd034, 0x09);
    got
}

#[test]
fn d034_unlocks_with_spi_and_reads_the_jumpers_as_nothing_locked() {
    let (mut v, mut k, _) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd034, 0x00);
    assert!(k.spi.flash_s && k.spi.eeprom_s, "no lines before the guard");
    assert_eq!(r(&mut v, &mut k, 0xd034) & 0x3e, 0x08, "SPI open, extensions and persistence allowed");
    w(&mut v, &mut k, 0xd034, b'P');
    w(&mut v, &mut k, 0xd034, b'S');
    w(&mut v, &mut k, 0xd034, b'X');
    assert!(!k.spi_activated);
    spi_unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd034, 0x00);
    assert!(!k.spi.flash_s && !k.spi.eeprom_s);
}

#[test]
fn the_m95160_id_and_the_w25q16_jedec_id_by_bit_bang() {
    let (mut v, mut k, _) = rig();
    unlock(&mut v, &mut k);
    spi_unlock(&mut v, &mut k);
    assert_eq!(bitbang(&mut v, &mut k, false, &[0x83, 0x00, 0x00], 3), [0x20, 0x00, 0x0b]);
    assert_eq!(bitbang(&mut v, &mut k, true, &[0x9f], 3), [0xef, 0x40, 0x15]);
    // RDSR / READ of the EEPROM.
    assert_eq!(bitbang(&mut v, &mut k, false, &[0x05], 1), [0x00]);
    assert_eq!(bitbang(&mut v, &mut k, false, &[0x03, 0x00, 0x00], 2), [0xff, 0xff]);
}

fn bulk(v: &mut VicII, k: &mut Kawari, ram: &mut Ram, op: u8, flash: u32, vram: u16) -> usize {
    w(v, k, 0xd03f, 0x00);
    w(v, k, 0xd039, flash as u8);
    w(v, k, 0xd03a, (flash >> 8) as u8);
    w(v, k, 0xd035, (flash >> 16) as u8);
    w(v, k, 0xd03c, vram as u8);
    w(v, k, 0xd03d, (vram >> 8) as u8);
    w(v, k, 0xd034, 0x80 | op);
    assert_eq!(r(v, k, 0xd034) & 0x02, 0x02, "busy");
    for n in 1..200_000 {
        k.cycle(v, ram);
        if r(v, k, 0xd034) & 0x02 == 0 {
            return n;
        }
    }
    panic!("the bulk operation never finished");
}

#[test]
fn a_bulk_read_moves_one_4k_block_from_flash_to_vram() {
    let mut img = vec![0xffu8; 2 << 20];
    for i in 0..0x1100 {
        img[0x01_2000 + i] = (i * 7 + i / 256) as u8;
    }
    let (mut v, _, mut ram) = rig();
    let mut k = Kawari::power_on_with(1, None, Some(&img), |c| c);
    unlock(&mut v, &mut k);
    spi_unlock(&mut v, &mut k);
    let n = bulk(&mut v, &mut k, &mut ram, 2, 0x01_2000, 0x4000);
    assert_eq!(&k.vram[0x4000..0x5000], &img[0x01_2000..0x01_3000], "after {n} cycles");
    assert_eq!((k.vram[0x3fff], k.vram[0x5000]), (0, 0), "one block: 16 pages of 256");
    assert_eq!(r(&mut v, &mut k, 0xd034) & 0x04, 0, "a read sets no verify error");
}

#[test]
fn a_bulk_write_programs_and_verifies_and_a_failed_verify_is_reported() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    spi_unlock(&mut v, &mut k);
    for i in 0..0x1000 {
        k.vram[0x6000 + i] = (i as u8) ^ 0x5a;
    }
    bulk(&mut v, &mut k, &mut ram, 1, 0x00_1000, 0x6000);
    assert_eq!(&k.flash_image()[0x1000..0x2000], &k.vram[0x6000..0x7000]);
    assert_eq!(r(&mut v, &mut k, 0xd034) & 0x04, 0, "verify passed");
    assert_eq!(k.images_dirty(), (false, true));
    // Programming over unerased bytes cannot set bits: verify fails.
    for i in 0..0x1000 {
        k.vram[0x6000 + i] ^= 0xff;
    }
    bulk(&mut v, &mut k, &mut ram, 1, 0x00_1000, 0x6000);
    assert_eq!(r(&mut v, &mut k, 0xd034) & 0x04, 0x04, "verify error");
}

// ── Checkpoint ──────────────────────────────────────────────────────────────────────

#[test]
fn a_checkpoint_round_trip_with_the_coprocessor_mid_instruction() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    counter_program(&mut k);
    start(&mut k, 0x1000, 3);
    cyc(&mut v, &mut k, &mut ram, 41);
    w(&mut v, &mut k, 0xd03f, 0x60);
    ov_w(&mut v, &mut k, 0x44, 0x15); // an EEPROM write in flight
    cyc(&mut v, &mut k, &mut ram, 3);
    assert!(k.cp.acc_cnt != 0, "mid bus cycle, so mid instruction");
    assert!(k.spi.eeprom_busy);
    let node = capture_node(&k);
    let mut back = restore_node(&node).unwrap();
    carry_flash(&mut back, Some(&k));
    assert_eq!(back.cpu, k.cpu);
    assert_eq!(back.cp, k.cp);
    assert_eq!(back.spi, k.spi);
    assert_eq!(back.eeprom_image(), k.eeprom_image());
    let (mut v2, mut ram2) = (v.clone(), ram.clone());
    cyc(&mut v, &mut k, &mut ram, 6000);
    cyc(&mut v2, &mut back, &mut ram2, 6000);
    assert_eq!(back.cpu, k.cpu);
    assert_eq!(back.vram, k.vram);
    assert_eq!(back.eeprom_image(), k.eeprom_image());
    assert_eq!(back.eeprom_image()[0x144], 0x15);
}

#[test]
fn a_machine_checkpoint_carries_the_flash_image() {
    let mut m = crate::Machine::new();
    m.set_kawari_with(true, None, Some(&[0x11; 16])).unwrap();
    let cp = crate::c64re_snapshot::capture_runtime_checkpoint(&m, "", "", None, None, None, None);
    let mut m2 = crate::Machine::new();
    m2.set_kawari_with(true, None, Some(&[0x22; 16])).unwrap();
    crate::c64re_snapshot::restore_runtime_checkpoint(&mut m2, &cp).unwrap();
    assert_eq!(m2.kawari_flash_image().unwrap()[0], 0x11, "the checkpoint's flash");
    assert_eq!(m2.kawari_eeprom_image(), m.kawari_eeprom_image());
    assert_eq!(m2.kawari_images_dirty(), Some((true, true)), "both are written back: the flash changed");

    // The same image again writes nothing.
    m2.kawari_clear_dirty();
    crate::c64re_snapshot::restore_runtime_checkpoint(&mut m2, &cp).unwrap();
    assert_eq!(m2.kawari_images_dirty(), Some((true, false)), "an unchanged flash is not written");

    // A checkpoint from before the flash rode in it keeps the machine's own.
    let mut old = cp.clone();
    old.as_object_mut().unwrap().remove("kawariFlash");
    let mut m3 = crate::Machine::new();
    m3.set_kawari_with(true, None, Some(&[0x33; 16])).unwrap();
    crate::c64re_snapshot::restore_runtime_checkpoint(&mut m3, &old).unwrap();
    assert_eq!(m3.kawari_flash_image().unwrap()[0], 0x33);
}

// ── Machine images ──────────────────────────────────────────────────────────────────

#[test]
fn machine_image_apis() {
    let mut m = crate::Machine::new();
    assert!(m.kawari_eeprom_image().is_none());
    assert!(m.kawari_load_eeprom(&[0; 4]).is_err());
    m.set_kawari(true).unwrap();
    assert_eq!(m.kawari_eeprom_image().unwrap().len(), 2048);
    assert_eq!(m.kawari_flash_image().unwrap().len(), 2 << 20);
    assert!(m.kawari_load_eeprom(&[0; 2049]).is_err());
    m.kawari_load_eeprom(&magic_eeprom(1)).unwrap();
    assert_eq!(m.kawari_images_dirty(), Some((false, false)));
    let g = m.kawari_writable_generation().unwrap();
    let k = m.kawari.as_deref_mut().unwrap();
    k.eeprom_write_request(0x10, 0x99);
    let mut v = VicII::new();
    let mut ram: Ram = Box::new([0; 0x10000]);
    for _ in 0..5000 {
        k.cycle(&mut v, &mut ram);
    }
    assert_eq!(m.kawari_eeprom_image().unwrap()[0x10], 0x99);
    assert_eq!(m.kawari_images_dirty(), Some((true, false)));
    assert!(m.kawari_writable_generation().unwrap() > g);
    m.kawari_clear_dirty();
    assert_eq!(m.kawari_images_dirty(), Some((false, false)));
    let st = m.kawari_coproc_status().unwrap();
    assert!(st.reset && st.in_reset_sequence);
}

// ── Turbo ───────────────────────────────────────────────────────────────────────────

#[test]
fn turbo_takes_kawaris_registers_as_bus_cycles_while_unlocked() {
    let (mut v, mut k, _) = rig();
    assert!(k.turbo_bus_cycle(0xd03f, true), "the unlock sequence");
    assert!(!k.turbo_bus_cycle(0xd03f, false));
    assert!(!k.turbo_bus_cycle(0xd030, false), "locked: the VIC's own fast access");
    unlock(&mut v, &mut k);
    for reg in [0xd02f, 0xd030, 0xd034, 0xd03b, 0xd13b] {
        assert!(k.turbo_bus_cycle(reg, false), "{reg:04x}");
    }
    assert!(!k.turbo_bus_cycle(0xd020, true));
    assert!(!k.turbo_bus_cycle(0xd02e, false));
}

// ── NTSC DMA slots ──────────────────────────────────────────────────────────────────

#[test]
fn ntsc_6567r8_dma_takes_44_slots_on_an_idle_line_and_4_on_a_display_line() {
    let ntsc = crate::model::find("c64-ntsc").unwrap();
    for (den, line, want) in [(false, 20u16, 44u16), (true, 0x41, 4)] {
        let mut v = VicII::new_for(ntsc);
        let mut k = Kawari::power_on(0);
        let mut ram: Ram = Box::new([0; 0x10000]);
        unlock(&mut v, &mut k);
        if den {
            v.write_reg(0x11, 0x1b);
        }
        w(&mut v, &mut k, 0xd03f, 0x00);
        w(&mut v, &mut k, 0xd03a, 0x00);
        w(&mut v, &mut k, 0xd039, 0x00);
        w(&mut v, &mut k, 0xd03d, 0x08);
        w(&mut v, &mut k, 0xd03c, 0x00);
        w(&mut v, &mut k, 0xd035, 0x00);
        w(&mut v, &mut k, 0xd036, 0x80);
        w(&mut v, &mut k, 0xd03f, 0x0f);
        w(&mut v, &mut k, 0xd03b, 0x08);
        let mut guard = 0;
        while v.raster_line != line {
            run_vic(&mut v, &mut k, &mut ram, 1);
            guard += 1;
            assert!(guard < 400_000);
        }
        let before = k.dma_num;
        run_vic(&mut v, &mut k, &mut ram, 65);
        assert_eq!(before - k.dma_num, want, "den {den}");
    }
}
