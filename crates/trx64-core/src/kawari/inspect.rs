//! kawari/inspect — Spec 927 §5.10: what the VIC tools see of Kawari. A frozen view of
//! the Kawari state a picture was drawn with — a checkpoint's `"kawari"` node, or the
//! live machine — and the resolve of one pixel of a hires mode to the VRAM bytes that
//! drew it, with the palette index it took.
//!
//! SPDX-License-Identifier: GPL-3.0-only — derived from vicii-kawari, see `mod.rs`. The
//! addresses are the ones `video.rs`'s fetch forms (H/hires_addressgen.v), the pixel
//! phases and colours the ones its `draw_hires` gives (H/hires_pixel_sequencer.v).
//!
//! # The frame the client sees
//!
//! With Kawari on the picture is 768 wide (`video::rgb_buffer_to_canvas`): every lores
//! pixel is two canvas pixels, a hires pixel one. The display window starts at canvas x
//! `2 × 32` and is 640 hires pixels wide; the rows are the model's, as without Kawari.
//!
//! # What is exact and what is frozen
//!
//! The registers are the ones the checkpoint (or the machine) holds, as the stock inspect
//! reads the VIC's: a register changed during the frame is answered with its last value.
//! The counters are taken as a frame without tricks runs them: `hires_fvc` starts at 0
//! at the first hires badline (line `48 + YSCROLL`) and steps 160 a line, `hires_vc` 80
//! per text row (H/hires_matrix.v; `video.rs` `line_logic`/`fetch`). The RGB a pixel shows
//! is read from the frame itself, the colour as the draw resolved it.

use std::borrow::Cow;

use serde_json::{json, Value};

use super::video::{rgb888, KW_FB_BYTES, KW_FB_W};
use super::Kawari;

/// Canvas pixels per lores pixel with Kawari on.
pub const CANVAS_SCALE: i64 = 2;
/// The hires display window: 640 × 200.
pub const HIRES_W: i64 = 640;
pub const HIRES_H: i64 = 200;

/// The name of hires mode `mode` (`$D037` bits 7:5) as the inspect tools give it.
pub fn hires_mode_name(mode: u8) -> &'static str {
    match mode {
        0 => "kawari_text_80",
        1 => "kawari_640x200",
        2 => "kawari_320x200x16",
        3 => "kawari_640x200x4",
        4 => "kawari_160x200x16",
        _ => "kawari_invalid",
    }
}

/// The Kawari registers a picture depends on, without the video RAM.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KawariRegs {
    pub activated: bool,
    pub hires_enabled: bool,
    pub hires_mode: u8,
    pub hires_allow_bad: bool,
    pub char_pixel_base: u8,
    pub matrix_base: u8,
    pub color_base: u8,
    pub cursor_lo: u8,
    pub cursor_hi: u8,
    pub rgb: [[u8; 4]; 16],
    pub extended_palettes: [u8; 16],
    pub sprite_enh_en: u8,
    pub sprite_enh_base_hi: u8,
    pub sprite_enh_base_lo: [u8; 8],
    /// `blink_ctr` as the displayed frame's draw saw it. The counter steps where the frame
    /// starts (`KawariVideo::start_of_frame`, beside the PAL swap; on a wrapped NTSC window
    /// before the swap at the vsync line, after the display rows were drawn), so the
    /// displayed frame's display rows were drawn one step back.
    pub blink_displayed: u8,
}

fn node_u8(n: &Value, k: &str) -> u8 {
    n.get(k).and_then(|v| v.as_u64()).unwrap_or(0) as u8
}

fn node_bool(n: &Value, k: &str) -> bool {
    n.get(k).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn node_bytes<const N: usize>(n: &Value, k: &str) -> [u8; N] {
    let mut out = [0u8; N];
    if let Some(a) = n.get(k).and_then(|v| v.as_array()) {
        for (o, v) in out.iter_mut().zip(a) {
            *o = v.as_u64().unwrap_or(0) as u8;
        }
    }
    out
}

impl KawariRegs {
    /// From a checkpoint's `"kawari"` node (the `Kawari` struct as serde writes it, its
    /// `video` beside).
    pub fn from_node(node: &Value) -> KawariRegs {
        let mut rgb = super::DEFAULT_RGB;
        if let Some(a) = node.get("rgb").and_then(|v| v.as_array()) {
            for (o, e) in rgb.iter_mut().zip(a) {
                if let Some(e) = e.as_array() {
                    for (b, v) in o.iter_mut().zip(e) {
                        *b = v.as_u64().unwrap_or(0) as u8;
                    }
                }
            }
        }
        let blink = node.get("video").map_or(0, |v| node_u8(v, "blink_ctr"));
        KawariRegs {
            activated: node_bool(node, "activated"),
            hires_enabled: node_bool(node, "hires_enabled"),
            hires_mode: node_u8(node, "hires_mode"),
            hires_allow_bad: node_bool(node, "hires_allow_bad"),
            char_pixel_base: node_u8(node, "hires_char_pixel_base"),
            matrix_base: node_u8(node, "hires_matrix_base"),
            color_base: node_u8(node, "hires_color_base"),
            cursor_lo: node_u8(node, "hires_cursor_lo"),
            cursor_hi: node_u8(node, "hires_cursor_hi"),
            rgb,
            extended_palettes: node_bytes(node, "extended_palettes"),
            sprite_enh_en: node_u8(node, "sprite_enh_en"),
            sprite_enh_base_hi: node_u8(node, "sprite_enh_base_hi"),
            sprite_enh_base_lo: node_bytes(node, "sprite_enh_base_lo"),
            blink_displayed: blink.wrapping_sub(1) & 0x3f,
        }
    }

    /// From the live chip and its picture state (`VicII::kw`).
    pub fn from_kawari(k: &Kawari, blink_ctr: u8) -> KawariRegs {
        KawariRegs {
            activated: k.activated,
            hires_enabled: k.hires_enabled,
            hires_mode: k.hires_mode,
            hires_allow_bad: k.hires_allow_bad,
            char_pixel_base: k.hires_char_pixel_base,
            matrix_base: k.hires_matrix_base,
            color_base: k.hires_color_base,
            cursor_lo: k.hires_cursor_lo,
            cursor_hi: k.hires_cursor_hi,
            rgb: k.rgb,
            extended_palettes: k.extended_palettes,
            sprite_enh_en: k.sprite_enh_en,
            sprite_enh_base_hi: k.sprite_enh_base_hi,
            sprite_enh_base_lo: k.sprite_enh_base_lo,
            blink_displayed: blink_ctr.wrapping_sub(1) & 0x3f,
        }
    }

    /// `$D037` as read.
    pub fn video_mode1(&self) -> u8 {
        self.hires_mode << 5
            | (self.hires_enabled as u8) << 4
            | (self.hires_allow_bad as u8) << 3
            | (self.char_pixel_base & 7)
    }

    /// `$D038` as read.
    pub fn video_mode2(&self) -> u8 {
        self.color_base << 4 | (self.matrix_base & 0x0f)
    }

    /// A hires mode draws the picture: unlocked, hires on, one of modes 0-4.
    pub fn hires_active(&self) -> bool {
        self.activated && self.hires_enabled && self.hires_mode <= 4
    }

    /// The enhanced multicolour char mode (`Kawari::enhanced_mc_char`).
    pub fn enhanced_mc_char(&self) -> bool {
        self.activated && !self.hires_enabled && self.hires_mode == 0b111
    }

    /// The enhanced-sprite enables as the picture sees them (`Kawari::sprite_enh`).
    pub fn sprite_enh(&self) -> u8 {
        if self.activated {
            self.sprite_enh_en
        } else {
            0
        }
    }

    /// Entry `entry` of extended palette `palette` (`Kawari::extended_palette`).
    pub fn extended_palette(&self, palette: u8, entry: u8) -> u8 {
        let byte = self.extended_palettes[((palette & 7) * 2 + ((entry >> 1) & 1)) as usize];
        (byte >> ((entry & 1) * 4)) & 0x0f
    }

    /// A palette entry in 8 bits, as the registers hold it now.
    pub fn palette_rgb(&self, idx: u8) -> [u8; 3] {
        rgb888(self.rgb[(idx & 0x0f) as usize])
    }

    /// The cursor's 15-bit position.
    fn cursor_addr(&self) -> u16 {
        ((self.cursor_hi as u16 & 0x7f) << 8) | self.cursor_lo as u16
    }

    /// The name of the picture Kawari draws: a hires mode, the enhanced multicolour
    /// chars, or `None` where the stock modes draw it.
    pub fn mode_name(&self) -> Option<&'static str> {
        if self.hires_enabled && self.activated {
            return Some(hires_mode_name(self.hires_mode));
        }
        self.enhanced_mc_char().then_some("kawari_enhanced_mc_text")
    }

    /// Where the picture's bytes are in VRAM: `(matrix, colour, charset, bitmap)`, each
    /// `None` where the mode reads none. Modes 1 and 4 read a 16 KiB bitmap at
    /// `matrix_base[1:0] × $4000`, modes 2 and 3 a 32 KiB one at `matrix_base[0] × $8000`.
    pub fn bases(&self) -> (Option<u16>, Option<u16>, Option<u16>, Option<u16>) {
        let mb = self.matrix_base as u16;
        let cb = (self.color_base as u16) << 11;
        match self.hires_mode {
            0 => (Some(mb << 11), Some(cb), Some((self.char_pixel_base as u16) << 12), None),
            1 => (None, Some(cb), None, Some((mb & 3) << 14)),
            2 | 3 => (None, None, None, Some((mb & 1) << 15)),
            4 => (None, None, None, Some((mb & 3) << 14)),
            _ => (None, None, None, None),
        }
    }

    /// The `kawari` block of a frame snapshot.
    pub fn snapshot_json(&self) -> Value {
        let (matrix, colour, charset, bitmap) = self.bases();
        let hires = self.hires_active();
        json!({
            "unlocked": self.activated,
            "hires": hires,
            "mode": self.mode_name(),
            "videoMode1": self.video_mode1(),
            "videoMode2": self.video_mode2(),
            "matrixBase": if hires { matrix } else { None },
            "colourBase": if hires { colour } else { None },
            "charsetBase": if hires { charset } else { None },
            "bitmapBase": if hires { bitmap } else { None },
            "canvasScale": CANVAS_SCALE,
        })
    }

    /// The VRAM blocks of an enhanced sprite's planes 1 and 2: `None` unless its enable is
    /// set (masked by the unlock) and its multicolour bit is clear (multicolour wins). The
    /// block is `((base + pointer) & 511) × 128`, plane 2 at +64 (`video.rs`
    /// `sprite_plane_fetch`).
    pub fn sprite_planes(&self, i: usize, pointer: u8, mc_bit: bool) -> Option<(u16, u16)> {
        if self.sprite_enh() & (1 << i) == 0 || mc_bit {
            return None;
        }
        let base = ((self.sprite_enh_base_hi as u16 >> i) & 1) << 8 | self.sprite_enh_base_lo[i] as u16;
        let blk = (base + pointer as u16) & 0x1ff;
        Some((blk << 7, (blk << 7) | 0x40))
    }
}

/// A Kawari picture frozen for the inspect tools: the registers, the VRAM and the RGB
/// frame on screen (`KawariVideo::displayed`; `None` when the checkpoint left frames out).
pub struct KawariFrozen<'a> {
    pub regs: KawariRegs,
    pub vram: Cow<'a, [u8]>,
    pub frame: Option<Cow<'a, [u8]>>,
}

impl KawariFrozen<'static> {
    /// From a checkpoint, `None` when it was taken with Kawari off (no `"kawari"` node).
    pub fn from_checkpoint(cp: &Value) -> Option<KawariFrozen<'static>> {
        let node = cp.get("kawari").filter(|n| !n.is_null())?;
        let vram = node
            .get("vram")
            .and_then(crate::native_snapshot::ta_u8_decode)
            .filter(|v| v.len() == super::VRAM_BYTES)
            .unwrap_or_else(|| vec![0u8; super::VRAM_BYTES]);
        let frame = node
            .get("fbStable")
            .and_then(crate::native_snapshot::ta_u8_decode)
            .filter(|f| f.len() == KW_FB_BYTES)
            .map(Cow::Owned);
        Some(KawariFrozen { regs: KawariRegs::from_node(node), vram: Cow::Owned(vram), frame })
    }
}

impl<'a> KawariFrozen<'a> {
    /// From the live machine, `None` with Kawari off. Borrows the VRAM and the frame.
    pub fn from_machine(m: &'a crate::Machine) -> Option<KawariFrozen<'a>> {
        let k = m.kawari.as_deref()?;
        let kw = m.vic.kw.as_deref();
        Some(KawariFrozen {
            regs: KawariRegs::from_kawari(k, kw.map_or(0, |v| v.blink_ctr)),
            vram: Cow::Borrowed(&k.vram[..]),
            frame: kw.map(|v| Cow::Borrowed(&v.displayed[..])),
        })
    }

    fn vram_at(&self, a: u16) -> u8 {
        self.vram.get(a as usize).copied().unwrap_or(0)
    }

    fn vram_run(&self, a: u16, n: u16) -> Vec<u8> {
        (0..n).map(|i| self.vram_at(a.wrapping_add(i))).collect()
    }

    /// The RGB of canvas pixel `(cx, cy)` (768-wide canvas) as the frame holds it, `None`
    /// without a frame or outside it. The canvas is the frame cropped at `2 × window.x0()`
    /// and `window.first_line` (`video::rgb_buffer_to_canvas`).
    pub fn frame_rgb(&self, cx: i64, cy: i64, window: &crate::model::DisplayWindow) -> Option<[u8; 3]> {
        let f = self.frame.as_deref()?;
        let fx = cx + CANVAS_SCALE * window.x0() as i64;
        let fy = cy + window.first_line as i64;
        if cx < 0 || cy < 0 || fx >= KW_FB_W as i64 || cx >= CANVAS_SCALE * window.width() as i64 {
            return None;
        }
        let o = (fy as usize * KW_FB_W + fx as usize) * 3;
        f.get(o..o + 3).map(|p| [p[0], p[1], p[2]])
    }

    /// The bytes of a VRAM range (the origin join hashes them).
    pub fn vram_range(&self, addr: u16, len: usize) -> &[u8] {
        let s = addr as usize;
        let e = (s + len).min(self.vram.len());
        if s < e {
            &self.vram[s..e]
        } else {
            &[]
        }
    }

    /// Resolve one pixel of a hires mode. `hx` is the hires x from the left edge of the
    /// display window (0..640), `line` the display line counted from the first hires
    /// badline (raster `48 + YSCROLL` = line 0). `None` outside 640 × 200 or when no hires
    /// mode draws the picture.
    ///
    /// Where each mode's pixel `p` starts (`video.rs` `draw_hires`): the shifter loads at
    /// hires pixel `XSCROLL` of each 8-pixel half; modes 0, 1 and 3 shift a pixel out on
    /// every hires pixel from there, mode 2 takes a new value on the odd ones
    /// (`hires_ff & 1`, so its pixels start at `XSCROLL | 1`), mode 4 every fourth
    /// (`hires_ff == 0`, from `XSCROLL` rounded up to a multiple of 4). Left of a mode's
    /// first pixel the line shows what the shifter held before its first fetch; that is
    /// answered with the first pixel.
    pub fn resolve_hires(&self, hx: i64, line: i64, xscroll: u8, d018: u8, d021: u8) -> Option<HiresHit> {
        let r = &self.regs;
        if !r.hires_active() || !(0..HIRES_W).contains(&hx) || !(0..HIRES_H).contains(&line) {
            return None;
        }
        let xs = xscroll as i64 & 7;
        let mb = r.matrix_base as u16;
        let cb = r.color_base as u16;
        let mode = r.hires_mode;
        let mut refs: Vec<HiresRef> = Vec::new();
        let hit = match mode {
            0 => {
                let p = (hx - xs).max(0);
                let col = (p / 8).min(79);
                let bit = 7 - (p % 8) as u8;
                let rc = (line & 7) as u16;
                let vc = ((line >> 3) * 80 + col) as u16 & 0x7ff;
                let char_ptr = (mb << 11) | vc;
                let attr_addr = (cb << 11) | vc;
                let code = self.vram_at(char_ptr);
                let attr = self.vram_at(attr_addr);
                let half = ((d018 >> 1) & 1) | (attr >> 7);
                let glyph = ((r.char_pixel_base as u16) << 12) | ((half as u16) << 11) | ((code as u16) << 3);
                let byte = self.vram_at(glyph | rc);
                // The colour exactly as `draw_hires` decides it for mode 0.
                let colour = attr & 0x0f;
                let blink = attr & 0x10 != 0;
                let under = attr & 0x20 != 0 && rc == 7;
                let reverse = attr & 0x40 != 0;
                let shown = !blink || r.blink_displayed & 0x20 != 0;
                let cursor = char_ptr == r.cursor_addr();
                let set = ((byte >> bit) & 1 != 0) ^ (reverse | cursor);
                let idx = if shown && (under || set) { colour } else { d021 & 0x0f };
                let mut flags = vec![format!("colour {colour}")];
                for (on, name) in [(blink, "blink"), (attr & 0x20 != 0, "underline"), (reverse, "reverse"), (attr & 0x80 != 0, "alternate charset")] {
                    if on {
                        flags.push(name.to_string());
                    }
                }
                refs.push(HiresRef::one("vram_matrix", char_ptr, code, None));
                refs.push(HiresRef::one("vram_attr", attr_addr, attr, Some(flags.join(", "))));
                refs.push(HiresRef {
                    kind: "vram_charset",
                    addr: glyph,
                    length: 8,
                    value: None,
                    bytes: Some(self.vram_run(glyph, 8)),
                    note: Some(format!("row {rc}")),
                });
                HiresHit {
                    mode,
                    node_type: "kawari_text_cell",
                    cell: (col, line >> 3, vc as i64),
                    value: code,
                    color_index: idx,
                    refs: Vec::new(),
                    data: ("charset", glyph & !0x7ff, 0x800),
                    note: cursor.then(|| "the cursor is on this cell".to_string()),
                }
            }
            1 => {
                let p = (hx - xs).max(0);
                let col = (p / 8).min(79);
                let bit = 7 - (p % 8) as u8;
                let pix = ((mb & 3) << 14) | (line * 80 + col) as u16;
                let cell_vc = ((line >> 3) * 80 + col) as u16 & 0x7ff;
                let cell = (cb << 11) | cell_vc;
                let byte = self.vram_at(pix);
                let cv = self.vram_at(cell);
                let idx = if (byte >> bit) & 1 != 0 { cv & 0x0f } else { d021 & 0x0f };
                refs.push(HiresRef::one("vram_bitmap", pix, byte, None));
                refs.push(HiresRef::one("vram_colour", cell, cv, Some("low nibble = colour of a set pixel; a clear one is $D021".into())));
                HiresHit {
                    mode,
                    node_type: "kawari_bitmap_cell",
                    cell: (col, line, (pix & 0x3fff) as i64),
                    value: byte,
                    color_index: idx,
                    refs: Vec::new(),
                    data: ("bitmap", (mb & 3) << 14, 16000),
                    note: None,
                }
            }
            2 => {
                let px = ((hx - (xs | 1)).max(0) / 2).min(319);
                let off = (line * 160 + px / 2) as u16;
                let a = ((mb & 1) << 15) | off;
                let byte = self.vram_at(a);
                let idx = if px & 1 == 0 { byte >> 4 } else { byte & 0x0f };
                refs.push(HiresRef::one("vram_bitmap", a, byte, Some(format!("{} nibble", if px & 1 == 0 { "high" } else { "low" }))));
                HiresHit {
                    mode,
                    node_type: "kawari_bitmap_cell",
                    cell: (px / 2, line, off as i64),
                    value: byte,
                    color_index: idx,
                    refs: Vec::new(),
                    data: ("bitmap", (mb & 1) << 15, 32000),
                    note: None,
                }
            }
            3 => {
                let px = (hx - xs).max(0).min(639);
                let off = (line * 160 + px / 4) as u16;
                let a = ((mb & 1) << 15) | off;
                let byte = self.vram_at(a);
                let bits = (byte >> (6 - 2 * (px % 4) as u8)) & 3;
                let idx = ((cb as u8 & 3) << 2) | bits;
                refs.push(HiresRef::one("vram_bitmap", a, byte, Some(format!("bits {}-{}, colour bank {}", 7 - 2 * (px % 4), 6 - 2 * (px % 4), cb & 3))));
                HiresHit {
                    mode,
                    node_type: "kawari_bitmap_cell",
                    cell: (px / 4, line, off as i64),
                    value: byte,
                    color_index: idx,
                    refs: Vec::new(),
                    data: ("bitmap", (mb & 1) << 15, 32000),
                    note: None,
                }
            }
            _ => {
                let px = ((hx - ((xs + 3) & !3)).max(0) / 4).min(159);
                let off = (line * 80 + px / 2) as u16;
                let a = ((mb & 3) << 14) | off;
                let byte = self.vram_at(a);
                let idx = if px & 1 == 0 { byte >> 4 } else { byte & 0x0f };
                refs.push(HiresRef::one("vram_bitmap", a, byte, Some(format!("{} nibble", if px & 1 == 0 { "high" } else { "low" }))));
                HiresHit {
                    mode,
                    node_type: "kawari_bitmap_cell",
                    cell: (px / 2, line, off as i64),
                    value: byte,
                    color_index: idx,
                    refs: Vec::new(),
                    data: ("bitmap", (mb & 3) << 14, 16000),
                    note: None,
                }
            }
        };
        Some(HiresHit { refs, ..hit })
    }
}

/// One VRAM reference of a resolved hires pixel.
#[derive(Clone, Debug)]
pub struct HiresRef {
    pub kind: &'static str,
    pub addr: u16,
    pub length: u16,
    pub value: Option<u8>,
    pub bytes: Option<Vec<u8>>,
    pub note: Option<String>,
}

impl HiresRef {
    fn one(kind: &'static str, addr: u16, value: u8, note: Option<String>) -> HiresRef {
        HiresRef { kind, addr, length: 1, value: Some(value), bytes: None, note }
    }
}

/// A hires pixel resolved to its VRAM origin.
#[derive(Clone, Debug)]
pub struct HiresHit {
    /// The hires mode (0-4).
    pub mode: u8,
    /// `kawari_text_cell` (mode 0) or `kawari_bitmap_cell` (modes 1-4).
    pub node_type: &'static str,
    /// `(col, row, index)`: the text cell and its `vc` in mode 0; the byte column, the
    /// display line and the byte's offset in the bitmap in modes 1-4.
    pub cell: (i64, i64, i64),
    /// The char code (mode 0) or the pixel byte.
    pub value: u8,
    /// The palette index the pixel took.
    pub color_index: u8,
    pub refs: Vec<HiresRef>,
    /// What the origin join hashes: `(kind, VRAM address, length)` — the 2 KiB charset half
    /// the glyph is in, or the whole bitmap.
    pub data: (&'static str, u16, u16),
    pub note: Option<String>,
}
