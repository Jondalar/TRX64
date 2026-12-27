//! Spec 927 B2 — unit tests for Kawari's picture: modes 0-4, the badline gate, the
//! palette per pixel, the enhanced chars and sprites, the hires collisions, the
//! locked/off frame, the checkpoint and the canvas.
//!
//! SPDX-License-Identifier: GPL-3.0-only — derived from vicii-kawari, see `mod.rs`.

use super::video::{palette888, KawariVideo, KW_FB_W};
use super::*;
use crate::render::FB_W;
use crate::vic::VicMemView;

type Ram = Box<[u8; 0x10000]>;

const ZERO_CHARGEN: [u8; 0x1000] = [0u8; 0x1000];
const ZERO_COLOUR: [u8; 0x400] = [0u8; 0x400];

struct Rig {
    v: VicII,
    k: Kawari,
    ram: Ram,
    /// Hand the VIC the Kawari (false = a stock machine: no view, no `kw`).
    on: bool,
}

impl Rig {
    /// A PAL VIC with an attached, unlocked Kawari; border 14, background 6, DEN, 25
    /// rows, 40 columns, YSCROLL 3, XSCROLL 0, screen $0400.
    fn new() -> Rig {
        let mut r = Rig { v: VicII::new(), k: Kawari::power_on(1), ram: Box::new([0u8; 0x10000]), on: true };
        r.k.attach(&mut r.v);
        for &b in b"VIC2" {
            r.w(0xd03f, b);
        }
        r.w(0xd011, 0x1b);
        r.w(0xd016, 0x08);
        r.w(0xd018, 0x14);
        r.w(0xd020, 14);
        r.w(0xd021, 6);
        r
    }

    /// The same scene on a stock VIC.
    fn stock() -> Rig {
        let mut r = Rig { v: VicII::new(), k: Kawari::power_on(1), ram: Box::new([0u8; 0x10000]), on: false };
        r.w(0xd011, 0x1b);
        r.w(0xd016, 0x08);
        r.w(0xd018, 0x14);
        r.w(0xd020, 14);
        r.w(0xd021, 6);
        r
    }

    /// A store, then one cycle: the VIC's draw takes one colour-register store per
    /// cycle (`last_color_reg`), as on the bus where the CPU stores at most once a cycle.
    fn w(&mut self, addr: u16, val: u8) {
        let k = if self.on { Some(&mut self.k) } else { None };
        io_write(&mut self.v, k, addr, val, false);
        self.tick();
    }

    fn hires(&mut self, mode: u8, allow_bad: bool) {
        self.k.hires_enabled = true;
        self.k.hires_mode = mode;
        self.k.hires_allow_bad = allow_bad;
    }

    /// One cycle; returns BA low.
    fn tick(&mut self) -> bool {
        let view = VicMemView {
            ram: &self.ram,
            char_rom: Some(&ZERO_CHARGEN),
            color_ram: &ZERO_COLOUR,
            vbank: 0,
            romh: None,
            kawari: if self.on { Some(&self.k) } else { None },
        };
        self.v.tick(&view)
    }

    /// Run until the VIC stands at `line`, cycle `cycle`.
    fn run_to(&mut self, line: u16, cycle: u16) {
        let mut guard = 0u32;
        while !(self.v.raster_line == line && self.v.raster_cycle == cycle) {
            self.tick();
            guard += 1;
            assert!(guard < 50_000, "never reached line {line} cycle {cycle}");
        }
    }

    /// Run through one frame wrap, then to `line` of the new frame, cycle 0.
    fn fresh_frame_to(&mut self, line: u16) {
        self.run_to(200, 0);
        self.run_to(0, 1);
        self.run_to(line, 0);
    }

    fn kw(&self) -> &KawariVideo {
        self.v.kw.as_deref().expect("kawari video state")
    }

    /// The RGB pixel at (x, line) of the frame being drawn.
    fn rgb(&self, line: usize, x: usize) -> [u8; 3] {
        let o = (line * KW_FB_W + x) * 3;
        let d = &self.kw().dbuf;
        [d[o], d[o + 1], d[o + 2]]
    }

    fn pal(&self, c: u8) -> [u8; 3] {
        palette888(&self.k)[c as usize]
    }

    /// The first lores pixel of `line` that is not the border colour (the left edge of
    /// the display window in the VIC's index frame).
    fn left_edge(&self, line: usize) -> usize {
        let row = &self.v.dbuf[line * FB_W..(line + 1) * FB_W];
        row.iter().position(|&c| c != 14).expect("an open window on this line")
    }

    /// `n` RGB pixels of `line` from hires x `x0`.
    fn row(&self, line: usize, x0: usize, n: usize) -> Vec<[u8; 3]> {
        (x0..x0 + n).map(|x| self.rgb(line, x)).collect()
    }

    fn cols(&self, c: &[u8]) -> Vec<[u8; 3]> {
        c.iter().map(|&c| self.pal(c)).collect()
    }
}

/// The first display line with YSCROLL 3: a badline for both the VIC and Kawari.
const L0: u16 = 51;

// ── Palette scale ───────────────────────────────────────────────────────────────────

#[test]
fn rgb666_is_zero_padded_to_8_bits() {
    assert_eq!(video::rgb888([0x3f, 0x20, 0x01, 0xff]), [0xfc, 0x80, 0x04]);
}

// ── Modes ───────────────────────────────────────────────────────────────────────────

/// Mode 0 rig: char pixels at $0000 (cpb 0), matrix at $1000 (mb 2), attributes at
/// $1800 (cb 3).
fn text_rig() -> Rig {
    let mut r = Rig::new();
    r.hires(0, false);
    r.k.hires_char_pixel_base = 0;
    r.k.hires_matrix_base = 2;
    r.k.hires_color_base = 3;
    r.k.hires_cursor_hi = 0x7f; // cursor away
    r
}

#[test]
fn mode0_text_glyph_attribute_and_background() {
    let mut r = text_rig();
    r.k.vram[0x1000] = 1; // char 1 in cell 0
    r.k.vram[0x1800] = 2; // red
    r.k.vram[8] = 0b1010_0001; // char 1, row 0
    r.k.vram[0x1001] = 1;
    r.k.vram[0x1801] = 0x47; // reverse, yellow
    r.fresh_frame_to(L0 + 1);
    let x0 = 2 * r.left_edge(L0 as usize);
    assert_eq!(r.row(L0 as usize, x0, 8), r.cols(&[2, 6, 2, 6, 6, 6, 6, 2]));
    assert_eq!(r.row(L0 as usize, x0 + 8, 8), r.cols(&[6, 7, 6, 7, 7, 7, 7, 6]), "reverse");
}

#[test]
fn mode0_cursor_underline_blink_and_alt_charset() {
    let mut r = text_rig();
    // Cell 2: blank char 0, the cursor on it ({mb, vc} = $1002).
    r.k.vram[0x1802] = 5;
    r.k.hires_cursor_hi = 0x10;
    r.k.hires_cursor_lo = 0x02;
    // Cell 3: underline (shows on rc 7 only).
    r.k.vram[0x1803] = 0x20 | 3;
    // Cell 4: blink, full glyph.
    r.k.vram[0x1004] = 2;
    r.k.vram[0x1804] = 0x10 | 4;
    r.k.vram[16] = 0xff;
    // Cell 5: attribute bit 7 = the other half of the charset; char 2 there is $f0.
    r.k.vram[0x1005] = 2;
    r.k.vram[0x1805] = 0x80 | 8;
    r.k.vram[0x0800 + 16] = 0xf0;
    r.fresh_frame_to(1);
    r.v.kw.as_deref_mut().unwrap().blink_ctr = 0x20; // blink phase: shown
    r.run_to(L0 + 8, 0);
    let x0 = 2 * r.left_edge(L0 as usize);
    let (l, l7) = (L0 as usize, L0 as usize + 7);
    assert_eq!(r.row(l, x0 + 16, 8), r.cols(&[5; 8]), "cursor XOR on a blank char");
    assert_eq!(r.row(l, x0 + 24, 8), r.cols(&[6; 8]), "no underline on rc 0");
    assert_eq!(r.row(l7, x0 + 24, 8), r.cols(&[3; 8]), "underline on rc 7");
    assert_eq!(r.row(l, x0 + 32, 8), r.cols(&[4; 8]), "blink, shown");
    assert_eq!(r.row(l, x0 + 40, 8), r.cols(&[8, 8, 8, 8, 6, 6, 6, 6]), "alt charset");

    // Blink phase hidden: the cell shows the background.
    let mut r2 = text_rig();
    r2.k.vram[0x1004] = 2;
    r2.k.vram[0x1804] = 0x10 | 4;
    r2.k.vram[16] = 0xff;
    r2.fresh_frame_to(1);
    r2.v.kw.as_deref_mut().unwrap().blink_ctr = 0x00;
    r2.run_to(L0 + 1, 0);
    let x0 = 2 * r2.left_edge(L0 as usize);
    assert_eq!(r2.row(L0 as usize, x0 + 32, 8), r2.cols(&[6; 8]), "blink, hidden");
}

#[test]
fn mode0_blink_counter_steps_once_a_frame() {
    let mut r = text_rig();
    r.fresh_frame_to(10);
    let b = r.kw().blink_ctr;
    r.fresh_frame_to(10);
    assert_eq!(r.kw().blink_ctr, (b + 1) & 0x3f);
}

#[test]
fn mode1_cells_with_d021_zeros() {
    let mut r = Rig::new();
    r.hires(1, false);
    r.k.hires_matrix_base = 1; // pixels at $4000
    r.k.hires_color_base = 3; // cells at $1800
    r.k.vram[0x4000] = 0b1100_0000;
    r.k.vram[0x4001] = 0b0000_0001;
    r.k.vram[0x1800] = 5;
    r.k.vram[0x1801] = 9;
    r.fresh_frame_to(L0 + 1);
    let x0 = 2 * r.left_edge(L0 as usize);
    assert_eq!(r.row(L0 as usize, x0, 16), r.cols(&[5, 5, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 9]));
}

#[test]
fn mode2_320x16_starts_one_hires_pixel_right() {
    let mut r = Rig::new();
    r.hires(2, false);
    r.k.hires_matrix_base = 0;
    r.k.vram[0] = 0x12;
    r.k.vram[1] = 0x34;
    r.k.vram[2] = 0x5a;
    r.k.vram[3] = 0xbc;
    r.fresh_frame_to(L0 + 1);
    let x0 = 2 * r.left_edge(L0 as usize);
    assert_eq!(
        r.row(L0 as usize, x0 + 1, 16),
        r.cols(&[1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 10, 10, 11, 11, 12, 12])
    );
}

#[test]
fn mode3_640x4_from_the_colour_base_bank() {
    let mut r = Rig::new();
    r.hires(3, false);
    r.k.hires_matrix_base = 0;
    r.k.hires_color_base = 2; // colours 8-11
    r.k.vram[0] = 0b00_01_10_11;
    r.k.vram[1] = 0b11_10_01_00;
    r.fresh_frame_to(L0 + 1);
    let x0 = 2 * r.left_edge(L0 as usize);
    assert_eq!(r.row(L0 as usize, x0, 8), r.cols(&[8, 9, 10, 11, 11, 10, 9, 8]));
}

#[test]
fn mode4_160x16_four_hires_pixels_each() {
    let mut r = Rig::new();
    r.hires(4, false);
    r.k.hires_matrix_base = 0;
    r.k.vram[0] = 0x5a;
    r.k.vram[1] = 0x3c;
    r.fresh_frame_to(L0 + 1);
    let x0 = 2 * r.left_edge(L0 as usize);
    assert_eq!(
        r.row(L0 as usize, x0, 16),
        r.cols(&[5, 5, 5, 5, 10, 10, 10, 10, 3, 3, 3, 3, 12, 12, 12, 12])
    );
}

#[test]
fn hires_fetch_covers_80_bytes_a_line_and_fvc_runs_on() {
    let mut r = Rig::new();
    r.hires(4, false);
    r.fresh_frame_to(L0);
    let f0 = r.kw().hires_fvc;
    r.run_to(L0 + 1, 0);
    assert_eq!(r.kw().hires_fvc.wrapping_sub(f0), 160, "80 fetches, +2 each");
    assert_eq!(r.kw().hires_vc, 80);
}

// ── Badlines ────────────────────────────────────────────────────────────────────────

fn stolen_on(r: &mut Rig, line: u16) -> u32 {
    r.fresh_frame_to(line);
    let mut n = 0;
    while r.v.raster_line == line {
        n += r.tick() as u32;
    }
    n
}

#[test]
fn badline_steals_with_hires_only_when_allowed() {
    let mut off = Rig::new();
    let legacy = stolen_on(&mut off, L0);
    assert!(legacy >= 40, "a legacy badline steals ~43 cycles, got {legacy}");

    let mut no = Rig::new();
    no.hires(4, false);
    assert_eq!(stolen_on(&mut no, L0), 0, "hires on, badlines not allowed: nothing stolen");

    let mut yes = Rig::new();
    yes.hires(4, true);
    assert_eq!(stolen_on(&mut yes, L0), legacy, "hires on with the allow bit");
}

#[test]
fn hires_picture_needs_no_den_badline() {
    // DEN 0 at line $30 (no legacy badlines this frame), DEN 1 before line 51 (the
    // border opens): the hires picture shows, nothing is stolen.
    let mut r = Rig::new();
    r.hires(4, true);
    r.k.vram[0] = 0x5a;
    r.w(0xd011, 0x0b);
    r.fresh_frame_to(0x31);
    r.w(0xd011, 0x1b);
    r.run_to(L0, 0);
    let mut n = 0;
    while r.v.raster_line == L0 {
        n += r.tick() as u32;
    }
    assert_eq!(n, 0, "no legacy badline without DEN at $30");
    let x0 = 2 * r.left_edge(L0 as usize);
    assert_eq!(r.row(L0 as usize, x0, 8), r.cols(&[5, 5, 5, 5, 10, 10, 10, 10]));
}

// ── Palette per pixel ───────────────────────────────────────────────────────────────

#[test]
fn a_mid_line_palette_write_changes_the_line_from_there() {
    let mut r = Rig::new();
    r.w(0xd011, 0x0b); // border everywhere
    r.fresh_frame_to(100);
    r.run_to(100, 30);
    let old = r.pal(14);
    r.k.rgb[14] = [0x3f, 0, 0, 0];
    let new = r.pal(14);
    r.run_to(101, 2);
    let line: Vec<[u8; 3]> = (0..KW_FB_W).map(|x| r.rgb(100, x)).collect();
    let first_new = line.iter().position(|&c| c == new).expect("the new colour on the line");
    assert!(first_new > 16 * 20 && first_new < 16 * 40, "mid line, at {first_new}");
    assert!(line[16..first_new].iter().all(|&c| c == old), "old colour before");
    assert!(line[first_new..16 * 63].iter().all(|&c| c == new), "new colour after");
    assert!((16..16 * 63).all(|x| r.rgb(99, x) == old), "the line before is untouched");
}

// ── Locked / off ────────────────────────────────────────────────────────────────────

fn scene(r: &mut Rig) {
    for i in 0..1000 {
        r.ram[0x0400 + i] = (i % 7) as u8;
    }
    r.w(0xd015, 0x01);
    r.w(0xd000, 60);
    r.w(0xd001, 80);
    r.w(0xd027, 2);
    r.ram[0x07f8] = 0x80;
    for i in 0..63 {
        r.ram[0x2000 + i] = 0xa5;
    }
}

#[test]
fn locked_kawari_frame_is_the_stock_frame_doubled() {
    let mut stock = Rig::stock();
    scene(&mut stock);
    let mut locked = Rig::new();
    locked.w(0xd03f, 0x80); // lock again
    assert!(!locked.k.activated);
    scene(&mut locked);
    for r in [&mut stock, &mut locked] {
        r.fresh_frame_to(1);
        r.fresh_frame_to(1);
        r.run_to(2, 0);
    }
    assert_eq!(&stock.v.displayed[..], &locked.v.displayed[..], "index frame bit-identical");
    let pal = palette888(&locked.k);
    let kw = locked.kw();
    for (p, &idx) in locked.v.displayed.iter().enumerate() {
        let (y, x) = (p / FB_W, p % FB_W);
        for h in 0..2 {
            let o = (y * KW_FB_W + 2 * x + h) * 3;
            assert_eq!(&kw.displayed[o..o + 3], &pal[idx as usize], "pixel ({x},{y})");
        }
    }
    assert!(stock.v.kw.is_none());
}

// ── Enhanced multicolour chars ──────────────────────────────────────────────────────

#[test]
fn enhanced_mc_chars_use_the_extended_palettes() {
    let mut r = Rig::new();
    r.k.hires_mode = 0b111;
    r.w(0xd016, 0x18); // MCM
    // Char 1 from RAM: bank 0 chars at $1000 is the char ROM, so put chars at $2000.
    r.w(0xd018, 0x18);
    r.ram[0x0400] = 1;
    r.ram[0x2008] = 0b00_01_10_11;
    r.ram[0x0401] = 1;
    let colour = [0x0b_u8, 0x03]; // MC palette 3 / hires-style palette 3
    // Colour RAM is the view's; the rig uses zero colour RAM, so palette 0 and MC off:
    // feed colour through a dedicated view instead.
    let mut cram = [0u8; 0x400];
    cram[0] = colour[0];
    cram[1] = colour[1];
    r.k.extended_palettes[6] = 0x21; // palette 3: e0 = 1, e1 = 2
    r.k.extended_palettes[7] = 0x43; // e2 = 3, e3 = 4
    r.run_to(200, 0);
    r.run_to(0, 1);
    while r.v.raster_line != L0 + 1 {
        let view = VicMemView {
            ram: &r.ram,
            char_rom: Some(&ZERO_CHARGEN),
            color_ram: &cram,
            vbank: 0,
            romh: None,
            kawari: Some(&r.k),
        };
        r.v.tick(&view);
    }
    let xl = r.left_edge(L0 as usize);
    let row = &r.v.dbuf[L0 as usize * FB_W + xl..L0 as usize * FB_W + xl + 16];
    assert_eq!(&row[..8], &[1, 1, 2, 2, 3, 3, 4, 4], "MC: all four entries");
    assert_eq!(&row[8..], &[1, 1, 1, 2, 2, 1, 2, 2], "hires cell: entry 0 / 1");
    assert_eq!(r.rgb(L0 as usize, 2 * xl), r.pal(1));
}

// ── Enhanced sprites ────────────────────────────────────────────────────────────────

fn sprite_rig(mc: bool, locked: bool) -> Rig {
    let mut r = Rig::new();
    r.w(0xd020, 0);
    r.w(0xd021, 0);
    r.w(0xd015, 0x01);
    r.w(0xd000, 100);
    r.w(0xd001, 80);
    r.w(0xd027, 5);
    r.w(0xd025, 7);
    r.w(0xd026, 8);
    if mc {
        r.w(0xd01c, 0x01);
    }
    r.ram[0x07f8] = 0x80;
    r.k.sprite_enh_en = 0x01;
    r.k.sprite_enh_base_hi = 0;
    r.k.sprite_enh_base_lo[0] = 0;
    for row in 0..21 {
        r.ram[0x2000 + row * 3] = 0b1001_0000; // plane 0
        r.k.vram[0x4000 + row * 3] = 0b0101_0000; // plane 1 (block $80 → $4000)
        r.k.vram[0x4040 + row * 3] = 0b0010_0000; // plane 2
    }
    // Palette 5: e1 = 11, e2 = 12, e3 = 13; palette 6: e0 = 14.
    r.k.extended_palettes[10] = 0xb0;
    r.k.extended_palettes[11] = 0xdc;
    r.k.extended_palettes[12] = 0x0e;
    if locked {
        r.w(0xd03f, 0x80);
    }
    r
}

fn find(row: &[u8], pat: &[u8]) -> Option<usize> {
    row.windows(pat.len()).position(|w| w == pat)
}

#[test]
fn enhanced_sprite_colours_from_three_planes() {
    let mut r = sprite_rig(false, false);
    r.fresh_frame_to(90);
    let line = 85usize;
    let row = &r.v.dbuf[line * FB_W..(line + 1) * FB_W];
    let x = find(row, &[11, 12, 14, 13]).expect("values 1, 2, 4, 3 → 11, 12, 14, 13");
    assert_eq!(r.rgb(line, 2 * x), r.pal(11));
    assert_eq!(r.rgb(line, 2 * x + 5), r.pal(14));
}

#[test]
fn multicolour_wins_and_the_lock_masks_the_enables() {
    let mut mc = sprite_rig(true, false);
    mc.fresh_frame_to(90);
    let row = &mc.v.dbuf[85 * FB_W..86 * FB_W];
    // MC pairs from plane 0 alone: 10 01 00 00 → $D027(5)x2, $D025(7)x2.
    assert!(find(row, &[5, 5, 7, 7]).is_some(), "a multicolour sprite stays legacy");
    assert!(!row.iter().any(|&c| (11..=14).contains(&c)));

    let mut lk = sprite_rig(false, true);
    lk.fresh_frame_to(90);
    let row = &lk.v.dbuf[85 * FB_W..86 * FB_W];
    assert!(find(row, &[5, 0, 0, 5]).is_some(), "locked: plane 0 alone, colour $D027");
    assert!(!row.iter().any(|&c| (11..=14).contains(&c)));
}

// ── Hires collisions ────────────────────────────────────────────────────────────────

/// A sprite (all 24×21 set) over the first chars of the display rows 51..72.
fn collision_rig(mode: u8) -> Rig {
    let mut r = Rig::new();
    r.hires(mode, false);
    r.k.hires_matrix_base = 2;
    r.k.hires_color_base = 3;
    r.k.hires_cursor_hi = 0x7f;
    r.w(0xd021, 0);
    r.w(0xd015, 0x01);
    r.w(0xd000, 24);
    r.w(0xd001, 50);
    r.ram[0x07f8] = 0x80;
    for i in 0..63 {
        r.ram[0x2000 + i] = 0xff;
    }
    r
}

fn collided(r: &mut Rig) -> bool {
    r.fresh_frame_to(1);
    r.v.sprite_background_collisions = 0;
    r.run_to(90, 0);
    r.v.sprite_background_collisions & 1 != 0
}

#[test]
fn collision_packed_modes_count_pixels_not_d021() {
    let mut bg = collision_rig(2);
    assert!(!collided(&mut bg), "all pixels = $D021 (0)");
    let mut fg = collision_rig(2);
    fg.k.vram[0] = 0x10;
    assert!(collided(&mut fg), "one pixel != $D021");
    let mut m4 = collision_rig(4);
    m4.w(0xd021, 3);
    m4.k.vram.iter_mut().for_each(|b| *b = 0x33);
    assert!(!collided(&mut m4), "mode 4, every pixel $D021");
    m4.k.vram[0x8000] = 0x31; // mode 4 pixels at (mb & 3) << 14
    assert!(collided(&mut m4));
}

#[test]
fn collision_text_mode_rules() {
    // Reverse on a blank glyph: foreground.
    let mut rev = collision_rig(0);
    rev.k.vram[0x1800] = 0x40 | 1;
    assert!(collided(&mut rev), "reverse inverts");
    // A full glyph that blinks hidden still collides.
    let mut blink = collision_rig(0);
    blink.k.vram[0x1000] = 1;
    blink.k.vram[0x1800] = 0x10 | 1;
    for b in &mut blink.k.vram[8..16] {
        *b = 0xff;
    }
    blink.fresh_frame_to(1);
    blink.v.kw.as_deref_mut().unwrap().blink_ctr = 0;
    blink.v.sprite_background_collisions = 0;
    blink.run_to(90, 0);
    assert!(blink.v.sprite_background_collisions & 1 != 0, "blink ignored");
    // The cursor on a blank glyph does not.
    let mut cur = collision_rig(0);
    cur.k.vram[0x1800] = 1;
    cur.k.hires_cursor_hi = 0x10;
    cur.k.hires_cursor_lo = 0x00;
    assert!(!collided(&mut cur), "cursor ignored");
    // Underline at rc 7 does.
    let mut ul = collision_rig(0);
    ul.k.vram[0x1800] = 0x20 | 1;
    assert!(collided(&mut ul), "underline on row 7");
}

#[test]
fn collision_outside_the_window_never_counts() {
    let mut r = collision_rig(2);
    r.k.vram.iter_mut().for_each(|b| *b = 0xff);
    r.w(0xd000, 0); // in the left border
    assert!(!collided(&mut r), "the border is never foreground");
}

// ── Checkpoint ──────────────────────────────────────────────────────────────────────

#[test]
fn the_picture_state_rides_the_kawari_node() {
    let mut r = Rig::new();
    r.hires(2, false);
    r.k.vram[0] = 0x12;
    r.fresh_frame_to(L0 + 3);
    let mut node = capture_node(&r.k);
    capture_video(&mut node, &r.v, false);
    let mut v2 = VicII::new();
    restore_video(&node, &mut v2).unwrap();
    let (a, b) = (r.kw(), v2.kw.as_deref().unwrap());
    assert_eq!(
        (a.hires_vc, a.hires_vcbase, a.hires_fvc, a.hires_rc, a.hires_idle, a.badline_hist, a.blink_ctr),
        (b.hires_vc, b.hires_vcbase, b.hires_fvc, b.hires_rc, b.hires_idle, b.badline_hist, b.blink_ctr)
    );
    assert_eq!((a.pixel_pipe0, a.color_pipe1, a.render16, a.pal_draw), (b.pixel_pipe0, b.color_pipe1, b.render16, b.pal_draw));
    assert_eq!(a.dbuf, b.dbuf);
    assert_eq!(a.displayed, b.displayed);

    let mut thin = capture_node(&r.k);
    capture_video(&mut thin, &r.v, true);
    assert!(thin.get("fb").is_none() && thin.get("video").is_some(), "per-frame anchors carry no frames");
}

// ── Machine: frame format and canvas ────────────────────────────────────────────────

#[test]
fn machine_frame_format_and_canvas_follow_kawari() {
    let mut m = crate::Machine::new();
    assert_eq!(m.frame_format(), video::FrameFormat::Indexed520);
    let c = m.render_canvas();
    assert!(matches!(c, video::Canvas::Indexed { .. }));
    let (w, h) = (c.width(), c.height());
    m.set_kawari(true).unwrap();
    assert!(m.vic.kw.is_some());
    assert_eq!(m.frame_format(), video::FrameFormat::Rgb1040);
    let c2 = m.render_canvas();
    assert!(matches!(c2, video::Canvas::Rgb { .. }));
    assert_eq!((c2.width(), c2.height()), (2 * w, h));
    assert_eq!(m.render_canvas_rgba().0, 2 * w);
    m.set_kawari(false).unwrap();
    assert!(m.vic.kw.is_none());
    assert_eq!(m.frame_format(), video::FrameFormat::Indexed520);
}

