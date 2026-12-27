//! Spec 927 B1 — unit tests for Kawari's state, dispatcher, math, ports, overlay,
//! engines, DMA, reset and checkpoints.
//!
//! SPDX-License-Identifier: GPL-3.0-only — derived from vicii-kawari, see `mod.rs`.

use super::*;
use crate::vic::{SpeedProfile, VicMemView};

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

/// Kawari's per-cycle step alone (no VIC tick): the auto inc/dec check and the engines.
fn cyc(v: &mut VicII, k: &mut Kawari, ram: &mut Ram, n: usize) {
    for _ in 0..n {
        k.cycle(v, ram);
    }
}

// ── Unlock and lock ─────────────────────────────────────────────────────────────────

#[test]
fn vic2_unlocks_in_any_mirror() {
    let (mut v, mut k, _) = rig();
    for &b in b"VIC2" {
        w(&mut v, &mut k, 0xd2ff, b); // $D2FF & $3F = $3F
    }
    assert!(k.activated);
}

#[test]
fn v_restarts_the_sequence_and_a_wrong_byte_resets_it() {
    let (mut v, mut k, _) = rig();
    for &b in b"VIVIC2" {
        w(&mut v, &mut k, 0xd03f, b);
    }
    assert!(k.activated, "a V in the middle restarts the sequence");

    let (mut v, mut k, _) = rig();
    for &b in b"VIXC2" {
        w(&mut v, &mut k, 0xd03f, b);
    }
    assert!(!k.activated, "a wrong byte resets it");

    let (mut v, mut k, _) = rig();
    for &b in b"VIC" {
        w(&mut v, &mut k, 0xd03f, b);
    }
    w(&mut v, &mut k, 0xd030, b'2'); // another register is not the sequence
    w(&mut v, &mut k, 0xd03f, b'2');
    assert!(k.activated, "only $3F stores count");
}

#[test]
fn bit7_locks_keeps_the_other_bits_and_a_lone_2_does_not_unlock_again() {
    let (mut v, mut k, _) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd035, 0x12);
    w(&mut v, &mut k, 0xd03f, 0x80 | 0x20 | 0x04 | 0x01);
    assert!(!k.activated);
    assert_eq!((k.port_func, k.flag_regs_overlay), ([1, 1], true));
    w(&mut v, &mut k, 0xd03f, b'2');
    assert!(!k.activated, "a lone 2 after a lock");
    // Locked: $2F-$3F read $FF (the VIC's open bits), stores other than $3F are ignored.
    assert_eq!(r(&mut v, &mut k, 0xd035), 0xff);
    w(&mut v, &mut k, 0xd035, 0x55);
    assert_eq!(k.port_idx[0], 0x12, "a locked store reached Kawari");
}

#[test]
fn the_extensions_jumper_blocks_the_unlock() {
    let (mut v, mut k, _) = rig();
    k.extensions_lock = true;
    for &b in b"VIC2" {
        w(&mut v, &mut k, 0xd03f, b);
    }
    assert!(!k.activated);
}

// ── The dispatcher ──────────────────────────────────────────────────────────────────

#[test]
fn u64_profile_answers_while_locked_and_kawari_while_unlocked() {
    let (mut v, mut k, mut ram) = rig();
    v.speed_profile = SpeedProfile::U64;
    v.u64_regs_en = 0x07;
    // Locked: SuperCPU detect at $D03C, the turbo register at $D031, $D07A.
    assert_eq!(r(&mut v, &mut k, 0xd03c), 0x01);
    w(&mut v, &mut k, 0xd031, 0x83);
    assert_eq!(r(&mut v, &mut k, 0xd031), 0x83);
    w(&mut v, &mut k, 0xd07a, 0x00);
    assert_eq!(v.regs[0x31], 0x00, "$D07A sets 1 MHz");
    // INC $D03C locked: read, dummy write, write — Kawari sees nothing.
    let x = r(&mut v, &mut k, 0xd03c);
    w(&mut v, &mut k, 0xd03c, x);
    w(&mut v, &mut k, 0xd03c, x.wrapping_add(1));
    assert_eq!(k.port_lo[1], 0);
    // "VIC2" reaches Kawari under the U64 profile.
    unlock(&mut v, &mut k);
    // Unlocked: $D03C is port 2's low byte; INC moves it by one.
    let x = r(&mut v, &mut k, 0xd03c);
    assert_eq!(x, 0);
    w(&mut v, &mut k, 0xd03c, x);
    cyc(&mut v, &mut k, &mut ram, 1);
    w(&mut v, &mut k, 0xd03c, x.wrapping_add(1));
    assert_eq!(k.port_lo[1], 1);
    // $D031 is op2 hi now; the turbo register keeps its value.
    w(&mut v, &mut k, 0xd031, 0x05);
    assert_eq!((k.op2 >> 8, v.regs[0x31]), (0x05, 0x00));
    // $D07A / $D07B are mirrors of $3A / $3B (port 1 high byte, port 1 value).
    w(&mut v, &mut k, 0xd07a, 0x12);
    assert_eq!(k.port_hi[0], 0x12);
    assert_eq!(v.regs[0x31], 0x00, "the SuperCPU switch did not fire");
    w(&mut v, &mut k, 0xd07b, 0x99);
    assert_eq!(k.vram[0x1200], 0x99);
    // Locked again, the profile answers again.
    w(&mut v, &mut k, 0xd03f, 0x80);
    assert_eq!(r(&mut v, &mut k, 0xd03c), 0x01);
}

#[test]
fn u64_registers_answer_only_with_their_own_switch() {
    let (mut v, mut k, _) = rig();
    v.speed_profile = SpeedProfile::U64;
    v.u64_regs_en = 0x01; // $D031 and $D07A/B, no SuperCPU detect, no $D030
    assert_eq!(r(&mut v, &mut k, 0xd03c), 0xff);
    assert_eq!(r(&mut v, &mut k, 0xd030), 0xff);
}

#[test]
fn c128_profile_answers_while_locked_and_kawari_while_unlocked() {
    let (mut v, mut k, _) = rig();
    v.speed_profile = SpeedProfile::C128;
    w(&mut v, &mut k, 0xd030, 0x01);
    assert_eq!(r(&mut v, &mut k, 0xd030), 0xfd);
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd02f, 0x00);
    w(&mut v, &mut k, 0xd030, 0x07);
    w(&mut v, &mut k, 0xd031, 0x00);
    w(&mut v, &mut k, 0xd032, 0x06);
    assert_eq!(r(&mut v, &mut k, 0xd032), 42, "math answers, not the VIC-IIe");
    assert_eq!(v.regs[0x30], 0xfd, "the VIC-IIe register kept its value");
}

#[test]
fn stock_machine_dispatch_is_the_vic() {
    let mut v = VicII::new();
    io_write(&mut v, None, 0xd020, 0x05, false);
    assert_eq!(io_read(&mut v, None, 0xd020), 0xf5);
    assert_eq!(io_read(&mut v, None, 0xd03f), 0xff);
}

// ── Math ────────────────────────────────────────────────────────────────────────────

fn math(v: &mut VicII, k: &mut Kawari, a: u16, b: u16, op: u8) -> (u32, u8) {
    w(v, k, 0xd02f, (a >> 8) as u8);
    w(v, k, 0xd030, a as u8);
    w(v, k, 0xd031, (b >> 8) as u8);
    w(v, k, 0xd032, b as u8);
    w(v, k, 0xd033, op);
    let res = (0xd02f..=0xd032).fold(0u32, |acc, a| acc << 8 | r(v, k, a) as u32);
    (res, r(v, k, 0xd033))
}

#[test]
fn math_unsigned_and_signed() {
    let (mut v, mut k, _) = rig();
    unlock(&mut v, &mut k);
    assert_eq!(math(&mut v, &mut k, 300, 500, 0), (150_000, 0));
    assert_eq!(math(&mut v, &mut k, 1000, 7, 1), ((6 << 16) | 142, 0));
    assert_eq!(math(&mut v, &mut k, (-3i16) as u16, 7, 2), ((-21i32) as u32, 0));
    // divide.v: the remainder takes the quotient's sign.
    let sdiv = |q: i16, r: i16| ((r as u16 as u32) << 16) | q as u16 as u32;
    assert_eq!(math(&mut v, &mut k, 7, (-2i16) as u16, 3), (sdiv(-3, -1), 0));
    assert_eq!(math(&mut v, &mut k, (-7i16) as u16, 2, 3), (sdiv(-3, -1), 0));
    assert_eq!(math(&mut v, &mut k, (-7i16) as u16, (-2i16) as u16, 3), (sdiv(3, 1), 0));
}

#[test]
fn divide_by_zero_keeps_the_result_and_the_result_is_not_the_operands() {
    let (mut v, mut k, _) = rig();
    unlock(&mut v, &mut k);
    let (before, _) = math(&mut v, &mut k, 100, 10, 1);
    assert_eq!(before, 10);
    // The result follows every operand store (the RTL evaluates it each clock), so
    // the divisor goes to 0 first: from then on the old result stays.
    w(&mut v, &mut k, 0xd032, 0x00);
    assert_eq!(r(&mut v, &mut k, 0xd033), 1, "divzero");
    assert_eq!(r(&mut v, &mut k, 0xd032), 10, "div by zero keeps the old result");
    // Operands keep changing; the result stays, and a store to $D02F does not read back.
    w(&mut v, &mut k, 0xd02f, 0x77);
    w(&mut v, &mut k, 0xd030, 0x01);
    assert_eq!(r(&mut v, &mut k, 0xd02f), 0x00);
    assert_eq!(r(&mut v, &mut k, 0xd032), 10);
    // An undefined operator leaves the result too, whatever the operands do.
    w(&mut v, &mut k, 0xd033, 4);
    w(&mut v, &mut k, 0xd02f, 0x00);
    w(&mut v, &mut k, 0xd030, 0x03);
    w(&mut v, &mut k, 0xd032, 0x03);
    assert_eq!(r(&mut v, &mut k, 0xd032), 10);
    // Back to a multiply: the result follows the operands as they are.
    w(&mut v, &mut k, 0xd033, 0);
    assert_eq!(r(&mut v, &mut k, 0xd032), 9);
}

// ── Ports and auto inc/dec ──────────────────────────────────────────────────────────

#[test]
fn a_write_steps_the_pointer_for_the_next_cycle_a_read_for_the_one_after() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd03f, 0x01); // port 1 inc
    w(&mut v, &mut k, 0xd03a, 0x10);
    w(&mut v, &mut k, 0xd039, 0x00);
    w(&mut v, &mut k, 0xd035, 0x05); // idx
    w(&mut v, &mut k, 0xd03b, 0xaa);
    assert_eq!(k.vram[0x1005], 0xaa, "{{hi,lo}}+idx");
    assert_eq!(k.port_lo[0], 0x00, "no step at the access");
    cyc(&mut v, &mut k, &mut ram, 1);
    assert_eq!(k.port_lo[0], 0x01);
    let _ = r(&mut v, &mut k, 0xd03b);
    cyc(&mut v, &mut k, &mut ram, 1);
    assert_eq!(k.port_lo[0], 0x01, "a read steps two cycles later");
    cyc(&mut v, &mut k, &mut ram, 1);
    assert_eq!(k.port_lo[0], 0x02);
}

#[test]
fn inc_d03b_writes_a_plus_1_and_ends_at_a_plus_2() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd03f, 0x01);
    w(&mut v, &mut k, 0xd03a, 0x20);
    w(&mut v, &mut k, 0xd039, 0x00);
    k.vram[0x2000] = 0x41;
    k.vram[0x2001] = 0x00;
    // INC $D03B: read (N), dummy write of the old value (N+1), the new value (N+2).
    let x = r(&mut v, &mut k, 0xd03b);
    cyc(&mut v, &mut k, &mut ram, 1);
    w(&mut v, &mut k, 0xd03b, x);
    cyc(&mut v, &mut k, &mut ram, 1);
    w(&mut v, &mut k, 0xd03b, x.wrapping_add(1));
    cyc(&mut v, &mut k, &mut ram, 1);
    assert_eq!((k.vram[0x2000], k.vram[0x2001]), (0x41, 0x42));
    assert_eq!(k.port_lo[0], 0x02);
}

#[test]
fn decrement_wraps_into_the_high_byte_and_port2_steps_its_own_pointer() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd03f, 0x02 << 2 | 0x01); // port 1 inc, port 2 dec
    w(&mut v, &mut k, 0xd03d, 0x31);
    w(&mut v, &mut k, 0xd03c, 0x00);
    w(&mut v, &mut k, 0xd03e, 0x5a);
    cyc(&mut v, &mut k, &mut ram, 1);
    assert_eq!(k.vram[0x3100], 0x5a);
    assert_eq!((k.port_hi[1], k.port_lo[1]), (0x30, 0xff));
    assert_eq!(k.port_lo[0], 0, "port 1 did not move");
}

#[test]
fn a_door_store_moves_no_pointer() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd03f, 0x01);
    io_write(&mut v, Some(&mut k), 0xd03b, 0x11, true);
    cyc(&mut v, &mut k, &mut ram, 2);
    assert_eq!((k.vram[0], k.port_lo[0]), (0x11, 0));
}

// ── Overlay ─────────────────────────────────────────────────────────────────────────

fn ov_w(v: &mut VicII, k: &mut Kawari, idx: u8, val: u8) {
    w(v, k, 0xd039, idx);
    w(v, k, 0xd03b, val);
}

fn ov_r(v: &mut VicII, k: &mut Kawari, idx: u8) -> u8 {
    w(v, k, 0xd039, idx);
    r(v, k, 0xd03b)
}

#[test]
fn overlay_read_only_registers_and_masks() {
    let (mut v, mut k, _) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd03f, 0x20);
    for (idx, want) in [(0x83, VERSION_MAJOR), (0x84, VERSION_MINOR), (0x87, 0xdf), (0x88, 0x03)] {
        ov_w(&mut v, &mut k, idx, 0x00);
        assert_eq!(ov_r(&mut v, &mut k, idx), want, "${idx:02x} is read-only");
    }
    let name: Vec<u8> = (0x90..=0x9b).map(|i| ov_r(&mut v, &mut k, i)).collect();
    assert_eq!(&name[..6], b"TRX64\0");
    ov_w(&mut v, &mut k, 0x40, 0xff);
    assert_eq!(ov_r(&mut v, &mut k, 0x40), 0x3f, "RGB 6 bits");
    ov_w(&mut v, &mut k, 0xa0, 0xff);
    assert_eq!(ov_r(&mut v, &mut k, 0xa0), 0x3f, "luma 6 bits");
    ov_w(&mut v, &mut k, 0xb0, 0xff);
    assert_eq!(ov_r(&mut v, &mut k, 0xb0), 0xff, "phase 8 bits");
    ov_w(&mut v, &mut k, 0xc0, 0xff);
    assert_eq!(ov_r(&mut v, &mut k, 0xc0), 0x0f, "amplitude 4 bits");
    assert_eq!((ov_r(&mut v, &mut k, 0x80), ov_r(&mut v, &mut k, 0x81)), (12, 12));
    assert_eq!(ov_r(&mut v, &mut k, 0x22), 0x01, "co-processor held in reset");
    assert_eq!(ov_r(&mut v, &mut k, 0x2a), 0x00, "status: ~reset");
}

#[test]
fn an_undefined_overlay_address_reads_the_stale_data_bus() {
    let (mut v, mut k, _) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd03f, 0x20);
    ov_w(&mut v, &mut k, 0xf0, 0x12); // nothing there
    w(&mut v, &mut k, 0xd039, 0xf0);
    // The last byte the chip put on the bus: the read of $D039 (port 1 low).
    let _ = r(&mut v, &mut k, 0xd039);
    assert_eq!(r(&mut v, &mut k, 0xd03b), 0xf0, "reads dbo, not the 12 written");
}

#[test]
fn palette_writes_go_live_only_when_the_eeprom_bank_is_the_chip() {
    let (mut v, mut k, _) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd03f, 0x20);
    assert_eq!(k.eeprom_bank, k.chip);
    ov_w(&mut v, &mut k, 0x44, 0x01);
    assert_eq!(k.rgb[1][0], 0x01);
    ov_w(&mut v, &mut k, 0x05, 0x02); // select another chip's bank
    ov_w(&mut v, &mut k, 0x44, 0x22);
    assert_eq!(k.rgb[1][0], 0x01, "not live for another bank");
    ov_w(&mut v, &mut k, 0x1f, 0x00); // CHIP_MODEL: persisted only
    assert_eq!(k.chip, 1);
    k.overlay_poke(0x05, 0x01); // a door does not select the bank
    assert_eq!(k.eeprom_bank, 2);
}

#[test]
fn rgb_and_luma_reads_through_the_port_raise_the_step_flag() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd03f, 0x21);
    w(&mut v, &mut k, 0xd039, 0x40);
    for i in 0..4 {
        assert_eq!(r(&mut v, &mut k, 0xd03b), DEFAULT_RGB[0][i] & 0x3f);
        cyc(&mut v, &mut k, &mut ram, 2);
    }
    assert_eq!(k.port_lo[0], 0x44);
    w(&mut v, &mut k, 0xd039, 0x83); // version: no flag
    let _ = r(&mut v, &mut k, 0xd03b);
    cyc(&mut v, &mut k, &mut ram, 2);
    assert_eq!(k.port_lo[0], 0x83);
}

// ── IRQ bit 4 ───────────────────────────────────────────────────────────────────────

#[test]
fn idma_raises_the_irq_with_edma_and_reads_1_while_locked() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    w(&mut v, &mut k, 0xd01a, 0x10);
    w(&mut v, &mut k, 0xd03f, 0x0f); // both ports func 3
    w(&mut v, &mut k, 0xd03b, 0x04); // fill, n = 0
    cyc(&mut v, &mut k, &mut ram, 1);
    assert_eq!(r(&mut v, &mut k, 0xd019) & 0x90, 0x90);
    assert!(v.irq_line);
    w(&mut v, &mut k, 0xd019, 0x10);
    assert_eq!(r(&mut v, &mut k, 0xd019) & 0x90, 0x00);
    assert!(!v.irq_line);
    w(&mut v, &mut k, 0xd03f, 0x80);
    assert_eq!(r(&mut v, &mut k, 0xd01a) & 0x10, 0x10, "locked reads 1");
    w(&mut v, &mut k, 0xd01a, 0x00); // taken while locked
    assert_eq!(v.regs[0x1a] & 0x10, 0);
}

// ── Engines ─────────────────────────────────────────────────────────────────────────

fn engine(v: &mut VicII, k: &mut Kawari, p1: u16, p2: u16, n: u16, op: u8) {
    w(v, k, 0xd03f, 0x00);
    w(v, k, 0xd03a, (p1 >> 8) as u8);
    w(v, k, 0xd039, p1 as u8);
    w(v, k, 0xd03d, (p2 >> 8) as u8);
    w(v, k, 0xd03c, p2 as u8);
    w(v, k, 0xd035, n as u8);
    w(v, k, 0xd036, (n >> 8) as u8);
    w(v, k, 0xd03f, 0x0f);
    w(v, k, 0xd03b, op);
}

#[test]
fn copy_up_moves_8_bytes_a_cycle_and_marks_done() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    for i in 0..16 {
        k.vram[0x1000 + i] = i as u8 + 1;
    }
    engine(&mut v, &mut k, 0x2000, 0x1000, 16, 0x01);
    cyc(&mut v, &mut k, &mut ram, 1);
    assert_eq!(k.copy_num, 8, "8 bytes per cycle");
    cyc(&mut v, &mut k, &mut ram, 2);
    assert_eq!(&k.vram[0x2000..0x2010], &k.vram[0x1000..0x1010]);
    assert_eq!(k.port_idx, [0, 0]);
    assert_eq!(v.irq_status & 0x10, 0x10);
}

#[test]
fn copy_down_handles_an_overlap_and_bit_priority_picks_copy_up() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    for i in 0..8 {
        k.vram[0x100 + i] = i as u8;
    }
    engine(&mut v, &mut k, 0x102, 0x100, 8, 0x02);
    cyc(&mut v, &mut k, &mut ram, 2);
    assert_eq!(&k.vram[0x102..0x10a], &[0, 1, 2, 3, 4, 5, 6, 7]);
    // $03: both bits; the lowest wins (copy up).
    engine(&mut v, &mut k, 0x300, 0x100, 1, 0x03);
    assert!(!k.copy_dir);
}

#[test]
fn fill_moves_32_bytes_a_cycle_and_n0_does_nothing_but_complete() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    engine(&mut v, &mut k, 0x4000, 0x0077, 100, 0x04);
    cyc(&mut v, &mut k, &mut ram, 1);
    assert_eq!(k.fill_num, 68, "32 bytes per cycle");
    cyc(&mut v, &mut k, &mut ram, 3);
    assert!(k.vram[0x4000..0x4064].iter().all(|&b| b == 0x77));
    assert_eq!(k.vram[0x4064], 0);
    assert!(k.fill_done);

    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    engine(&mut v, &mut k, 0x4000, 0x0077, 0, 0x04);
    cyc(&mut v, &mut k, &mut ram, 1);
    assert!(k.vram.iter().all(|&b| b == 0), "n = 0 writes nothing");
    assert!(k.fill_done);
    assert_eq!(v.irq_status & 0x10, 0x10, "and completes");
    engine(&mut v, &mut k, 0x4000, 0x0000, 0, 0x01);
    cyc(&mut v, &mut k, &mut ram, 1);
    assert!(k.copy_done && k.vram.iter().all(|&b| b == 0));
}

#[test]
fn a_copy_into_the_overlay_does_not_persist_and_lands_masked() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    k.vram[0x10] = 0xff;
    engine(&mut v, &mut k, 0x0040, 0x0010, 1, 0x01);
    w(&mut v, &mut k, 0xd03f, 0x0f | 0x20 | 0x40); // overlay + persist on while it runs
    cyc(&mut v, &mut k, &mut ram, 1);
    assert_eq!(k.rgb[0][0], 0x3f);
}

#[test]
fn the_blitter_copies_a_rectangle_and_clears_d03d() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    let src = [0x12, 0x34, 0x56, 0x78];
    k.vram[0x1000..0x1004].copy_from_slice(&src);
    // SRC: width 4 px, height 2, base $1000, x 0, y 0, stride 2 (2 px per byte).
    w(&mut v, &mut k, 0xd02f, 0x00);
    w(&mut v, &mut k, 0xd030, 0x04);
    w(&mut v, &mut k, 0xd031, 0x00);
    w(&mut v, &mut k, 0xd032, 0x02);
    w(&mut v, &mut k, 0xd03f, 0x00);
    w(&mut v, &mut k, 0xd035, 0x10);
    w(&mut v, &mut k, 0xd036, 0x00);
    w(&mut v, &mut k, 0xd03a, 0x00);
    w(&mut v, &mut k, 0xd039, 0x00);
    w(&mut v, &mut k, 0xd03c, 0x00);
    w(&mut v, &mut k, 0xd03d, 0x02);
    w(&mut v, &mut k, 0xd03f, 0x0f);
    w(&mut v, &mut k, 0xd03b, 0x20);
    // DST: base $2000, flags 0 (copy), same geometry.
    w(&mut v, &mut k, 0xd03f, 0x00);
    w(&mut v, &mut k, 0xd035, 0x20);
    w(&mut v, &mut k, 0xd03f, 0x0f);
    w(&mut v, &mut k, 0xd03b, 0x40);
    cyc(&mut v, &mut k, &mut ram, 10);
    assert!(k.blit.done);
    assert_eq!(&k.vram[0x2000..0x2004], &src);
    assert_eq!(k.port_hi[1], 0, "$D03D = 0 marks done");
    assert_eq!(v.irq_status & 0x10, 0x10);
}

// ── DRAM ↔ VRAM DMA in the VIC's phi1 slots ─────────────────────────────────────────

/// Tick the VIC and Kawari together for `n` cycles over `ram` / `chargen`.
fn run_vic(v: &mut VicII, k: &mut Kawari, ram: &mut Ram, chargen: &[u8; 0x1000], vbank: u16, n: usize) {
    for _ in 0..n {
        let view = VicMemView {
            ram: &**ram,
            char_rom: Some(chargen),
            color_ram: &[0u8; 0x400],
            vbank,
            romh: None,
            vram: Some(&k.vram),
        };
        v.tick(&view);
        k.cycle(v, ram);
    }
}

/// Run until the raster line becomes `line`, then count the bytes one line moves.
fn bytes_on_line(v: &mut VicII, k: &mut Kawari, ram: &mut Ram, line: u16) -> u16 {
    let chargen = [0u8; 0x1000];
    let mut guard = 0;
    while v.raster_line != line {
        run_vic(v, k, ram, &chargen, 0, 1);
        guard += 1;
        assert!(guard < 400_000, "raster never reached {line}");
    }
    let before = k.dma_num;
    run_vic(v, k, ram, &chargen, 0, 63);
    before - k.dma_num
}

#[test]
fn dma_takes_the_idle_slots_42_on_an_idle_line_2_on_a_display_line() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    engine(&mut v, &mut k, 0x0000, 0x0800, 0x8000, 0x08);
    assert_eq!(bytes_on_line(&mut v, &mut k, &mut ram, 20), 42, "40 idle g-slots + 2 idle slots");

    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    v.write_reg(0x11, 0x1b); // DEN on: badlines from $30, display state
    engine(&mut v, &mut k, 0x0000, 0x0800, 0x8000, 0x08);
    assert_eq!(bytes_on_line(&mut v, &mut k, &mut ram, 0x41), 2, "the 2 idle slots only");
}

#[test]
fn dma_reads_through_the_vic_view_and_writes_ram_only_where_the_pla_has_ram() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    let mut chargen = [0u8; 0x1000];
    chargen[0] = 0xc5;
    ram[0x1000] = 0x52;
    ram[0x5000] = 0x77;
    // DRAM → VRAM from $1000, bank 0: the character ROM.
    engine(&mut v, &mut k, 0x0100, 0x1000, 1, 0x08);
    run_vic(&mut v, &mut k, &mut ram, &chargen, 0, 200);
    assert_eq!(k.vram[0x0100], 0xc5);
    assert_eq!(v.irq_status & 0x10, 0x10);
    // Bank 1 ($4000): RAM at $5000.
    engine(&mut v, &mut k, 0x0101, 0x1000, 1, 0x08);
    run_vic(&mut v, &mut k, &mut ram, &chargen, 0x4000, 200);
    assert_eq!(k.vram[0x0101], 0x77);
    // VRAM → DRAM to $1000 of bank 0: the ROM is selected, RAM keeps its byte.
    k.vram[0x0200] = 0xee;
    engine(&mut v, &mut k, 0x1000, 0x0200, 1, 0x10);
    run_vic(&mut v, &mut k, &mut ram, &chargen, 0, 200);
    assert_eq!(ram[0x1000], 0x52);
    assert!(k.dma_done);
    // To $2000: RAM takes it.
    engine(&mut v, &mut k, 0x2000, 0x0200, 1, 0x10);
    run_vic(&mut v, &mut k, &mut ram, &chargen, 0, 200);
    assert_eq!(ram[0x2000], 0xee);
}

// ── Reset, machine, checkpoint, reverse ─────────────────────────────────────────────

fn machine_with_kawari() -> crate::Machine {
    let mut m = crate::Machine::new();
    assert_eq!(m.vic.raster_line, 0);
    m.set_kawari(true).unwrap();
    m
}

#[test]
fn kawari_off_is_none_and_on_powers_up_locked() {
    let mut m = crate::Machine::new();
    assert!(!m.kawari_enabled());
    m.set_kawari(true).unwrap();
    let s = m.kawari_status().unwrap();
    assert!(!s.unlocked);
    assert_eq!(m.kawari_read_overlay(0x87), Some(CAP_LO));
    assert_eq!(m.read_full(0xd03f), 0xff, "locked");
    m.set_kawari(false).unwrap();
    assert!(m.kawari.is_none());
}

#[test]
fn a_c64_reset_keeps_vram_unlock_and_coprocessor_and_clears_hires() {
    let mut m = machine_with_kawari();
    for &b in b"VIC2" {
        m.write_full(0xd03f, b);
    }
    m.write_full(0xd037, 0x70);
    m.kawari_write_vram(0x1234, &[0xab]).unwrap();
    m.kawari_write_overlay(0x20, 0x42).unwrap();
    m.warm_reset();
    let k = m.kawari.as_deref().unwrap();
    assert!(k.activated, "the unlock survives");
    assert_eq!(k.vram[0x1234], 0xab);
    assert_eq!(k.coproc.start_lo, 0x42);
    assert_eq!((k.hires_mode, k.hires_enabled), (0, false), "HIRES_RESET");
}

#[test]
fn a_checkpoint_carries_kawari_with_its_vram() {
    let mut m = machine_with_kawari();
    for &b in b"VIC2" {
        m.write_full(0xd03f, b);
    }
    m.write_full(0xd035, 0x33);
    m.kawari_write_vram(0xfffe, &[1, 2]).unwrap();
    let cp = crate::c64re_snapshot::capture_runtime_checkpoint(&m, "", "", None, None, None, None);
    let mut m2 = crate::Machine::new();
    crate::c64re_snapshot::restore_runtime_checkpoint(&mut m2, &cp).unwrap();
    let k = m2.kawari.as_deref().unwrap();
    assert!(k.activated);
    assert_eq!(k.port_idx[0], 0x33);
    assert_eq!(&k.vram[0xfffe..], &[1, 2]);

    // A checkpoint of a stock machine has no node and restores Kawari off.
    let stock = crate::c64re_snapshot::capture_runtime_checkpoint(
        &crate::Machine::new(),
        "",
        "",
        None,
        None,
        None,
        None,
    );
    assert!(stock.get("kawari").is_none());
    crate::c64re_snapshot::restore_runtime_checkpoint(&mut m2, &stock).unwrap();
    assert!(m2.kawari.is_none());
}

#[test]
fn the_checkpoint_ring_holds_a_second_slot_for_vram_and_grows_its_budget() {
    use crate::checkpoint_ring::*;
    let m = machine_with_kawari();
    let cp = crate::c64re_snapshot::capture_runtime_checkpoint(&m, "", "", None, None, None, None);
    let mut ring = RuntimeCheckpointRing::with_budget_and_max_entries(checkpoint_ring_budget_for(4), 4);
    let before = ring.budget_bytes();
    ring.capture(cp.clone(), 1, 1).unwrap();
    assert_eq!(ring.budget_bytes(), checkpoint_ring_budget_for_anchor(4, ANCHOR_BYTES_ESTIMATE_KAWARI));
    assert!(ring.budget_bytes() > before);
    let s = ring.stats();
    assert_eq!(s.slot_count - s.free_slots, 2);
    let id = ring.list()[0].id.clone();
    let back = ring.restore_snapshot(&id).unwrap();
    let k = restore_node(back.get("kawari").unwrap()).unwrap();
    assert_eq!(k.vram.len(), VRAM_BYTES);
}

#[test]
fn reverse_step_takes_port_writes_back_out_of_vram() {
    let mut m = machine_with_kawari();
    m.delta_ring.set_enabled(true);
    // SEI; "VIC2" → $D03F; $01 → $D03F (port 1 inc); $AA → $D03B twice; JMP *.
    let mut prog = vec![0x78];
    for b in b"VIC2" {
        prog.extend_from_slice(&[0xa9, *b, 0x8d, 0x3f, 0xd0]);
    }
    prog.extend_from_slice(&[0xa9, 0x01, 0x8d, 0x3f, 0xd0]);
    prog.extend_from_slice(&[0xa9, 0xaa, 0x8d, 0x3b, 0xd0, 0x8d, 0x3b, 0xd0]);
    let jmp = 0x1000 + prog.len() as u16;
    prog.extend_from_slice(&[0x4c, jmp as u8, (jmp >> 8) as u8]);
    m.poke(0x1000, &prog);
    m.c64_core.reg_pc = 0x1000;
    // 1 + 5×2 + 3 instructions up to the second store.
    m.run_for_full_capped(100_000, 14, &mut crate::NullSink, |_, _, _, _, _, _, _| {});
    {
        let k = m.kawari.as_deref().unwrap();
        assert_eq!((k.vram[0], k.vram[1]), (0xaa, 0xaa));
    }
    m.reverse_step(1).unwrap();
    assert_eq!(m.kawari.as_deref().unwrap().vram[1], 0x00);
    m.reverse_step(1).unwrap();
    assert_eq!(m.kawari.as_deref().unwrap().vram[0], 0x00);
}
