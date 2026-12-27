//! kawari/video — Spec 927 part B2: the picture (hires fetch and counters, the badline
//! gate's inputs, modes 0-4, enhanced multicolour chars and sprites, hires collisions,
//! the RGB palette resolved per pixel, the 1040-wide RGB frame).
//!
//! SPDX-License-Identifier: GPL-3.0-only
//!
//! Derived from vicii-kawari (Randy Rossi, GPL-3.0-only): the behaviour is translated
//! from the RTL (`hdl/hires_matrix.v`, `hires_addressgen.v`, `hires_pixel_sequencer.v`,
//! `pixel_sequencer.v`, `sprites.v`, `vicii.v`) at upstream `914f725`; the structure and
//! the names follow the Kawari VICE fork (`vicii-kawari-vice` `3a77c9f`, `src/viciisc/
//! vicii-draw-cycle.c`, `vicii-fetch.c`, `vicii-cycle.c`, GPL-2.0-or-later, taken here
//! under GPL-3.0). Where the two differ the RTL decides (spec 927 §5.1); such places
//! cite `[927 §6.1.n]` or the RTL line that decides. `H/` = the RTL's `hdl/`, `F/` = the
//! fork's `src/viciisc/`.
//!
//! # Where it lives
//!
//! The registers this reads are [`Kawari`]'s (the VIC sees them through
//! `VicMemView::kawari`). What changes per cycle — the counters, the fetch latches, the
//! pixel pipe, the sprite planes, the palette latch and the RGB frame — is
//! [`KawariVideo`], owned by the VIC (`VicII::kw`) because the VIC's tick and draw
//! step it. `Kawari::attach` puts it there; a machine without Kawari has `None` and the
//! VIC runs today's code. The checkpoint carries it inside the `"kawari"` node
//! (`kawari/checkpoint.rs`).
//!
//! # The two frames
//!
//! Kawari off: the VIC's 520-wide colour-index frame (`VicII::dbuf`/`displayed`),
//! unchanged. Kawari on: 16 pixels per 6510 cycle into a 1040-wide RGB frame
//! (`KawariVideo::dbuf`/`displayed`, 3 bytes per pixel), each pixel resolved to RGB at
//! draw time through the palette as it stands then (§5.4). The VIC keeps drawing its
//! 520-wide index frame beside it — the lores layer as a stock VIC would show it; the
//! line trace's replay checks both frames. [`FrameFormat`] says which frame is THE
//! picture. The inspect tools read the RGB frame and resolve hires pixels to VRAM
//! (`kawari/inspect.rs`).

use serde::{Deserialize, Serialize};

use super::Kawari;
use crate::render::FB_H;
use crate::vic::VicII;

/// The RGB frame's width: 65 cycles × 16 pixels (spec 927 §5.3).
pub const KW_FB_W: usize = 65 * 16;
/// Bytes of one RGB frame (`KW_FB_W × FB_H × 3`).
pub const KW_FB_BYTES: usize = KW_FB_W * FB_H * 3;

/// Which frame is the machine's picture. Part C (stream, FFI, CLI) switches on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum FrameFormat {
    /// Kawari off: `render::FB_W` (520) × `FB_H` colour indices 0-15, one byte each,
    /// paired with the fixed palette [`crate::render::COLODORE`].
    Indexed520,
    /// Kawari on: [`KW_FB_W`] (1040) × `FB_H` pixels, `R, G, B` bytes each, already
    /// resolved through Kawari's palette.
    Rgb1040,
}

/// A whole displayed frame, as [`crate::Machine::displayed_frame`] returns it.
#[derive(Clone, Copy, Debug)]
pub enum Frame<'a> {
    /// 520 × `FB_H` indices.
    Indexed520(&'a [u8]),
    /// 1040 × `FB_H` × RGB.
    Rgb1040(&'a [u8]),
}

impl Frame<'_> {
    pub fn format(&self) -> FrameFormat {
        match self {
            Frame::Indexed520(_) => FrameFormat::Indexed520,
            Frame::Rgb1040(_) => FrameFormat::Rgb1040,
        }
    }
}

/// The picture cropped to the model's canvas: PAL 384×272 / NTSC 384×247 indexed with
/// Kawari off, PAL 768×272 / NTSC 768×247 RGB with Kawari on (§5.3: the same window,
/// times two in x).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Canvas {
    /// One colour index (0-15) per pixel; the palette is [`crate::render::COLODORE`].
    Indexed { width: usize, height: usize, indices: Vec<u8> },
    /// `R, G, B` per pixel.
    Rgb { width: usize, height: usize, rgb: Vec<u8> },
}

impl Canvas {
    pub fn width(&self) -> usize {
        match self {
            Canvas::Indexed { width, .. } | Canvas::Rgb { width, .. } => *width,
        }
    }
    pub fn height(&self) -> usize {
        match self {
            Canvas::Indexed { height, .. } | Canvas::Rgb { height, .. } => *height,
        }
    }
    /// The canvas as RGBA (alpha 255).
    pub fn to_rgba(&self) -> Vec<u8> {
        match self {
            Canvas::Indexed { indices, .. } => {
                let mut out = Vec::with_capacity(indices.len() * 4);
                for &c in indices {
                    let [r, g, b] = crate::render::COLODORE[(c & 0x0f) as usize];
                    out.extend_from_slice(&[r, g, b, 0xff]);
                }
                out
            }
            Canvas::Rgb { rgb, .. } => {
                let mut out = Vec::with_capacity(rgb.len() / 3 * 4);
                for p in rgb.chunks_exact(3) {
                    out.extend_from_slice(&[p[0], p[1], p[2], 0xff]);
                }
                out
            }
        }
    }
}

/// Crop an RGB frame to the model's window, doubled in x: the canvas starts at
/// `2 × window.x0()` and is `2 × window.width()` wide, over the same rows as the index
/// crop (`render::index_buffer_to_canvas_indices`). Returns `(width, height, rgb)`.
pub fn rgb_buffer_to_canvas(fb: &[u8], window: &crate::model::DisplayWindow) -> (usize, usize, Vec<u8>) {
    let (w, h, x0, y0) = (window.width() * 2, window.height(), window.x0() * 2, window.first_line as usize);
    let mut out = vec![0u8; w * h * 3];
    for cy in 0..h {
        let sy = cy + y0;
        if sy >= FB_H {
            continue;
        }
        let n = w.min(KW_FB_W.saturating_sub(x0));
        let src = (sy * KW_FB_W + x0) * 3;
        let dst = cy * w * 3;
        if src + n * 3 <= fb.len() {
            out[dst..dst + n * 3].copy_from_slice(&fb[src..src + n * 3]);
        }
    }
    (w, h, out)
}

/// RGB666 to 8 bits, as the RTL's digital output drives it: the 6-bit value with two
/// zero bits below (`{red, 2'b00}` — trx64uk `vicii_kawari.v:188`, upstream
/// `rev_4G/top.v:345`), so `$3F` is `$FC`, not `$FF`. The fourth byte of a palette
/// entry is unused (H/colorreg.v: "The least significant bits (0-5) are unused").
#[inline]
pub fn rgb888(entry: [u8; 4]) -> [u8; 3] {
    [(entry[0] & 0x3f) << 2, (entry[1] & 0x3f) << 2, (entry[2] & 0x3f) << 2]
}

/// The whole palette in 8 bits.
#[inline]
pub fn palette888(k: &Kawari) -> [[u8; 3]; 16] {
    let mut p = [[0u8; 3]; 16];
    for (o, e) in p.iter_mut().zip(k.rgb.iter()) {
        *o = rgb888(*e);
    }
    p
}

impl Kawari {
    /// The enhanced-sprite enables as the picture sees them: masked by the unlock
    /// (`sprite_enh = sprite_enh_en & {8{extra_regs_activated}}`, H/vicii.v:363).
    #[inline]
    pub fn sprite_enh(&self) -> u8 {
        if self.activated {
            self.sprite_enh_en
        } else {
            0
        }
    }

    /// The enhanced multicolour char mode: unlocked, hires off, mode bits 111
    /// (H/pixel_sequencer.v:309, `~extra_regs_activated || hires_mode != 3'b111 ||
    /// hires_enabled` selects the legacy colours).
    #[inline]
    pub fn enhanced_mc_char(&self) -> bool {
        self.activated && !self.hires_enabled && self.hires_mode == 0b111
    }

    /// Entry `entry` (0-3) of extended palette `palette` (0-7): bits
    /// `[palette*16 + entry*4 +: 4]` of the 128-bit vector `$D0-$DF` fills byte by byte
    /// (H/registers_ram.vi:367; H/pixel_sequencer.v:327-335).
    #[inline]
    pub fn extended_palette(&self, palette: u8, entry: u8) -> u8 {
        let byte = self.extended_palettes[((palette & 7) * 2 + ((entry >> 1) & 1)) as usize];
        (byte >> ((entry & 1) * 4)) & 0x0f
    }

    /// The legacy badline is allowed: `!hires_enabled || hires_allow_bad`
    /// (H/vicii.v:562). The VIC asks only on a line whose YSCROLL matches.
    #[inline]
    pub fn legacy_badline_allowed(&self) -> bool {
        !self.hires_enabled || self.hires_allow_bad
    }

    /// The cursor's 15-bit position `{cursor_hi[6:0], cursor_lo}` (H/vicii.v:1412).
    #[inline]
    fn cursor_addr(&self) -> u16 {
        ((self.hires_cursor_hi as u16 & 0x7f) << 8) | self.hires_cursor_lo as u16
    }
}

/// The VRAM addresses of one hires fetch ([`KawariVideo::fetch_addrs`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HiresFetchAddrs {
    /// The colour byte (modes 0/1) or the first pixel byte (modes 2/3); `None` in mode 4
    /// and the invalid modes, which read none.
    pub color: Option<u16>,
    /// The char pointer `{matrix_base, vc}`: read in mode 0, compared with the cursor in
    /// every mode.
    pub char_ptr: u16,
    /// The pixel byte (the second byte in modes 2/3); `None` in the invalid modes.
    pub pixel: Option<u16>,
}

fn fb_alloc() -> Vec<u8> {
    vec![0u8; KW_FB_BYTES]
}

/// The per-cycle state of Kawari's picture (spec 927 inventory §7, the hires row):
/// the counters, the fetch latches, the pixel pipe, the enhanced-sprite planes, the
/// palette latch and the two RGB frames. Serialized into the checkpoint's `"kawari"`
/// node as `"video"`; the frames ride beside it as raw blobs.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct KawariVideo {
    // ── Counters (H/hires_matrix.v) ─────────────────────────────────────────────────
    /// `hires_vc` (11 bits): +1 per half cycle in the window while not idle.
    pub hires_vc: u16,
    /// `hires_vc_base` (11 bits).
    pub hires_vcbase: u16,
    /// `hires_fvc` (15 bits): +2 per half cycle in the window while `badline_hist != 0`.
    pub hires_fvc: u16,
    /// `hires_rc` (3 bits).
    pub hires_rc: u8,
    /// `idle`.
    pub hires_idle: bool,
    /// `hires_badline` this cycle: `raster[2:0] == yscroll && 48 <= raster < 248`, DEN
    /// not involved (H/vicii.v:570-572).
    pub hires_badline: bool,
    /// `badline_hist`: `hires_badline` at cycle 13 of the last eight lines.
    pub badline_hist: u8,
    /// `blink_ctr` (6 bits), +1 per frame (H/raster.v:145); bit 5 is the blink phase.
    pub blink_ctr: u8,

    // ── Fetch latches (H/hires_addressgen.v), index 0 = phi2, 1 = phi1 ─────────────
    /// `hires_pixel_data`: pixels (modes 0/1/4) or the second byte (modes 2/3).
    pub pixel_data: [u8; 2],
    /// `hires_color_data`: the attribute / colour cell (modes 0/1) or the first byte
    /// (modes 2/3).
    pub color_data: [u8; 2],
    /// The cursor compare at the char fetch (H/vicii.v:1412).
    pub cursor: [u8; 2],

    // ── Pixel pipe (F/vicii-draw-cycle.c statics; H/hires_pixel_sequencer.v) ───────
    pub pixel_pipe0: [u8; 2],
    pub pixel_pipe1: [u8; 2],
    pub color_pipe0: [u8; 2],
    pub color_pipe1: [u8; 2],
    pub cursor_pipe0: [u8; 2],
    pub cursor_pipe1: [u8; 2],
    /// `hires_shift_valid` through the pipe: the data came from inside the display
    /// window.
    pub valid_pipe0: u8,
    pub valid_pipe1: u8,
    pub valid_latched: u8,
    /// `hires_pixel_valid`.
    pub pixel_valid: u8,
    /// `hires_pixels_shifting` (modes 0/1).
    pub pixel_latched: u8,
    /// `hires2_pixels_shifting` (modes 2/3/4).
    pub pixel2_latched: u16,
    /// `hires_color_shifting`.
    pub color_latched: u8,
    /// `hires_pixel_value` (modes 0/1: one bit) / `hires2_pixel_value` (4 bits).
    pub pixel_value: u8,
    /// The 16 colour tokens of this cycle (F `kawari_render_buffer`).
    pub render16: [u8; 16],
    /// Foreground per hires pixel, for the sprite-background collision
    /// (F `kawari_fg_buffer`, H `hires_is_background_pixel`).
    pub fg16: [u8; 16],
    /// The resolve ring (F `kawari_pixel_buffer`).
    pub pixel16: [u8; 16],

    // ── Enhanced sprites (H/sprites.v; F/vicii-fetch.c sprite_plane_fetch) ─────────
    /// Planes 0-2 of each sprite's current line as fetched (24 bits each).
    pub sprite_plane: [[u32; 3]; 8],
    /// The planes shifting out beside `sbuf_reg`.
    pub sbuf_plane: [[u32; 3]; 8],
    /// The 3-bit value of the pixel in `sbuf_pixel_reg`.
    pub sbuf_idx: [u8; 8],

    // ── Palette latch ──────────────────────────────────────────────────────────────
    /// The palette the colour resolve of this cycle uses (8-bit RGB).
    pub pal_draw: [[u8; 3]; 16],
    /// The palette as it stood at the end of the last draw; it becomes `pal_draw` at
    /// the next draw — the latency a `$D020-$D02E` store has (`last_color_reg`), so a
    /// palette store lands at the same pixel a colour-register store of the same cycle
    /// does.
    pub pal_next: [[u8; 3]; 16],

    // ── Frames ─────────────────────────────────────────────────────────────────────
    /// The RGB frame being drawn (1040 × FB_H × 3).
    #[serde(skip, default = "fb_alloc")]
    pub dbuf: Vec<u8>,
    /// The last completed RGB frame, swapped from `dbuf` where the VIC swaps its own.
    #[serde(skip, default = "fb_alloc")]
    pub displayed: Vec<u8>,
    /// Spec 927 §5.10 — fetches that met the VRAM load watch, `(addr, byte)`: the fetch
    /// sees `Kawari` shared, so they wait here for `Kawari::cycle` to take them.
    #[serde(skip)]
    pub watch_hits: Vec<(u16, u8)>,
}

impl Default for KawariVideo {
    fn default() -> Self {
        let pal: [[u8; 3]; 16] = std::array::from_fn(|i| rgb888(super::DEFAULT_RGB[i]));
        KawariVideo {
            hires_vc: 0,
            hires_vcbase: 0,
            hires_fvc: 0,
            // The `rst` values (H/hires_matrix.v:50-51).
            hires_rc: 7,
            hires_idle: true,
            hires_badline: false,
            badline_hist: 0,
            blink_ctr: 0,
            pixel_data: [0; 2],
            color_data: [0; 2],
            cursor: [0; 2],
            pixel_pipe0: [0; 2],
            pixel_pipe1: [0; 2],
            color_pipe0: [0; 2],
            color_pipe1: [0; 2],
            cursor_pipe0: [0; 2],
            cursor_pipe1: [0; 2],
            valid_pipe0: 0,
            valid_pipe1: 0,
            valid_latched: 0,
            pixel_valid: 0,
            pixel_latched: 0,
            pixel2_latched: 0,
            color_latched: 0,
            pixel_value: 0,
            render16: [0; 16],
            fg16: [0; 16],
            pixel16: [0; 16],
            sprite_plane: [[0; 3]; 8],
            sbuf_plane: [[0; 3]; 8],
            sbuf_idx: [0; 8],
            pal_draw: pal,
            pal_next: pal,
            dbuf: fb_alloc(),
            displayed: fb_alloc(),
            watch_hits: Vec::new(),
        }
    }
}

impl KawariVideo {
    pub fn new() -> Self {
        Self::default()
    }

    /// The frame wrap: the counters restart (`cycle_num == 1 && raster_line == 0`,
    /// H/hires_matrix.v:59) and the blink counter steps (H/raster.v:145).
    #[inline]
    pub(crate) fn start_of_frame(&mut self) {
        self.hires_vcbase = 0;
        self.hires_vc = 0;
        self.hires_fvc = 0;
        self.blink_ctr = (self.blink_ctr + 1) & 0x3f;
    }

    /// Publish the frame just drawn, at the VIC's own swap point.
    #[inline]
    pub(crate) fn swap_frames(&mut self) {
        std::mem::swap(&mut self.dbuf, &mut self.displayed);
    }

    /// The counter logic of one cycle (H/hires_matrix.v), run in the VIC's graphics
    /// step. `raster_cycle` is the VIC's 0-based cycle, which is the RTL's `cycle_num`
    /// (`raster_x[9:3]`, F/vicii-cycle.c:151 maps them 1:1).
    ///
    /// `hires_badline` follows H/vicii.v:570-572: YSCROLL and the line range only, DEN
    /// is not part of it. The fork raises it only while `allow_bad_lines` (the DEN
    /// latch), so with DEN = 0 it shows idle data where the board shows the picture
    /// [927 §6.1.9].
    #[inline]
    pub(crate) fn line_logic(&mut self, raster_line: u16, ysmooth: u8, raster_cycle: u16) {
        self.hires_badline =
            (raster_line & 7) == ysmooth as u16 && (48..248).contains(&raster_line);
        match raster_cycle {
            13 => {
                self.hires_vc = self.hires_vcbase;
                if self.hires_badline {
                    self.hires_rc = 0;
                }
                self.badline_hist = (self.badline_hist << 1) | self.hires_badline as u8;
            }
            57 => {
                if self.hires_rc == 7 {
                    self.hires_vcbase = self.hires_vc;
                    self.hires_idle = true;
                }
                if !self.hires_idle || self.hires_badline {
                    self.hires_rc = (self.hires_rc + 1) & 7;
                    self.hires_idle = false;
                }
            }
            _ => {}
        }
        // `if (clk_phi && phi_phase_start_14) if (hires_badline) idle = FALSE` — every
        // cycle, after the cycle-13/57 work of the same phase.
        if self.hires_badline {
            self.hires_idle = false;
        }
    }

    /// One hires fetch (H/hires_addressgen.v), `phase` 0 = phi2, 1 = phi1, in the window
    /// cycle 14 phi2 … cycle 54 phi1, then the counter step that belongs to it.
    ///
    /// The RTL fetches in every window half cycle; only the counters stop. So a line
    /// whose counters stand (idle, or outside the display rows with the vertical border
    /// open) fetches the same bytes in every slot, which shows as vertical stripes
    /// (F/vicii-fetch.c `vicii_fetch_kawari_graphics_idle`). `hires_fvc` steps while
    /// `badline_hist != 0` whether or not the matrix is idle (H/hires_matrix.v:80-81);
    /// the fork steps it only with `hires_vc`.
    ///
    /// The RTL increments at `phi_phase_start[1]` of the cycles 15..54 and addresses at
    /// `[2]`; the fork addresses first and increments after, from cycle 14 phi2 to cycle
    /// 54 phi1. Every fetch sees the same counter values either way.
    #[inline]
    pub(crate) fn fetch(&mut self, k: &Kawari, phase: usize, d018: u8) {
        let a = self.fetch_addrs(k, d018);
        if let Some(c) = a.color {
            self.color_data[phase] = k.vram[c as usize];
        }
        self.cursor[phase] = (a.char_ptr == k.cursor_addr()) as u8;
        if let Some(p) = a.pixel {
            self.pixel_data[phase] = k.vram[p as usize];
        }
        if let Some(w) = k.vram_load_watch() {
            let col = match mode {
                0 | 1 => Some(((k.hires_color_base as usize) << 11) | vc as usize),
                2 | 3 => Some((((mb & 1) << 15) | fvc) as usize),
                _ => None,
            };
            let chr = (mode == 0).then_some(char_addr as usize);
            for a in [col, chr, pix_addr].into_iter().flatten() {
                if w[a] & super::debug::WATCH_LOAD != 0 {
                    self.watch_hits.push((a as u16, vram[a]));
                }
            }
        }
        if !self.hires_idle {
            self.hires_vc = (self.hires_vc + 1) & 0x7ff;
        }
        if self.badline_hist != 0 {
            self.hires_fvc = (self.hires_fvc + 2) & 0x7fff;
        }
    }

    /// The VRAM addresses the next [`fetch`](Self::fetch) reads, from the counters as they
    /// stand (H/hires_addressgen.v). The fetch and the line-trace recorder both take them
    /// from here, so what the trace names is what the fetch read.
    ///
    /// - [2] → [4]: the colour byte (modes 0/1) or the first pixel byte (modes 2/3). Mode 4
    ///   and the invalid modes leave the address as it was; their colour byte is unused.
    /// - [4] → [6]: the char pointer `{1'b0, matrix_base, vc}`, compared with the cursor
    ///   in every mode; only mode 0 reads it.
    /// - [6] → [8]: the pixel byte. Mode 0 forms it from the char code and the alternate
    ///   charset bit of the colour byte just read, both VRAM bytes nothing writes between
    ///   the three accesses.
    #[inline]
    pub fn fetch_addrs(&self, k: &Kawari, d018: u8) -> HiresFetchAddrs {
        let mb = k.hires_matrix_base as u16;
        let vc = self.hires_vc & 0x7ff;
        let fvc = self.hires_fvc & 0x7fff;
        let color = match k.hires_mode {
            0 | 1 => Some(((k.hires_color_base as u16) << 11) | vc),
            2 | 3 => Some(((mb & 1) << 15) | fvc),
            _ => None,
        };
        let char_ptr = (mb << 11) | vc;
        let pixel = match k.hires_mode {
            0 => {
                let char_case = (d018 >> 1) & 1;
                let altc = color.map_or(0, |c| k.vram[c as usize] >> 7);
                Some(
                    ((k.hires_char_pixel_base as u16) << 12)
                        | (((char_case | altc) as u16) << 11)
                        | ((k.vram[char_ptr as usize] as u16) << 3)
                        | self.hires_rc as u16,
                )
            }
            1 | 4 => Some(((mb & 3) << 14) | (fvc >> 1)),
            2 | 3 => Some(((mb & 1) << 15) | fvc | 1),
            _ => None,
        };
        HiresFetchAddrs { color, char_ptr, pixel }
    }

    /// The extra planes of an enhanced sprite at a sprite data access
    /// (H/hires_addressgen.v `sprite_plane_fetch`; H/sprites.v `sprite_s_enh`;
    /// F/vicii-fetch.c sprite_plane_fetch). `shift` is the byte's place in the 24-bit
    /// row (16, 8, 0), `mc` the sprite's `mc` before the access stepped it, `dma` a real
    /// access (an idle access fetches no planes). The sprite is fetched enhanced when its
    /// enable is set (masked by the unlock) and its multicolour bit is clear — multicolour
    /// wins. Returns the byte for the legacy shift register: plane 0 | plane 1 | plane 2,
    /// so a set bit is an opaque pixel and shifting, expansion, priority and collisions
    /// stay the legacy ones.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn sprite_plane_fetch(
        &mut self,
        k: &Kawari,
        i: usize,
        shift: u32,
        dma: bool,
        mc_bit: bool,
        pointer: u8,
        mc: u8,
        sprdata: u8,
    ) -> u8 {
        let (mut p1, mut p2) = (0u8, 0u8);
        if dma && k.sprite_enh() & (1 << i) != 0 && !mc_bit {
            let base = ((k.sprite_enh_base_hi as u16 >> i) & 1) << 8 | k.sprite_enh_base_lo[i] as u16;
            let blk = (base + pointer as u16) & 0x1ff;
            let a = ((blk as usize) << 7) | (mc as usize & 0x3f);
            p1 = k.vram[a];
            p2 = k.vram[a | 0x40];
            if let Some(w) = k.vram_load_watch() {
                for a in [a, a | 0x40] {
                    if w[a] & super::debug::WATCH_LOAD != 0 {
                        self.watch_hits.push((a as u16, k.vram[a]));
                    }
                }
            }
        }
        let keep = !(0xffu32 << shift);
        let pl = &mut self.sprite_plane[i];
        pl[0] = (pl[0] & keep) | ((sprdata as u32) << shift);
        pl[1] = (pl[1] & keep) | ((p1 as u32) << shift);
        pl[2] = (pl[2] & keep) | ((p2 as u32) << shift);
        sprdata | p1 | p2
    }
}

// =================================================================================
// The draw side: called from `vic_draw` inside the VIC's per-cycle draw, only on a
// machine with Kawari (its `<KW = true>` instantiation).
// =================================================================================

/// Colour tokens (`vic_draw.rs`; F/vicii-draw-cycle.c:64-67 for `COL_ENH_SPRITE`).
pub(crate) const COL_D021: u8 = 0x21;
pub(crate) const COL_D027: u8 = 0x27;
/// An enhanced sprite pixel: `COL_ENH_SPRITE | sprite << 3 | value (1-7)`, resolved
/// through the sprite's colour register and the extended palettes where the colour
/// registers are resolved (F/vicii-draw-cycle.c:64-67, `resolve_color`).
pub(crate) const COL_ENH_SPRITE: u8 = 0x40;

/// Resolve an enhanced-sprite token: the low 3 bits of the sprite's colour register
/// select the first of two adjacent palettes, the pixel value one of the 8 entries from
/// there, wrapping at 32: entry `{(col[2:0] + v[2]) & 7, v[1:0]}` (H/pixel_sequencer.v:
/// 145-149, 397-399).
#[inline]
pub(crate) fn resolve_enh(cregs: &[u8; 0x2f], k: &Kawari, token: usize) -> u8 {
    let v = (token & 7) as u8;
    let s = (token >> 3) & 7;
    let p = cregs[COL_D027 as usize + s] & 7;
    k.extended_palette((p + (v >> 2)) & 7, v & 3)
}

/// The enhanced-MC-char colour of a graphics pixel (H/pixel_sequencer.v:323-337): the
/// cell's colour bits 2:0 pick one of 8 palettes; bit 3 set → all four entries by the
/// 2-bit pixel, clear → entry 1 for a set pixel, entry 0 for a clear one. `$D021-$D023`
/// are not used.
#[inline]
pub(crate) fn enhanced_mc_colour(ext: &Kawari, cbuf: u8, px: u8) -> u8 {
    if cbuf & 0x08 != 0 {
        ext.extended_palette(cbuf & 7, px)
    } else {
        ext.extended_palette(cbuf & 7, (px >> 1) & 1)
    }
}

/// One hires pixel `i` (0-15) of the cycle: the shifter and the colour/foreground
/// decision (F/vicii-draw-cycle.c `draw_kawari_graphics`; H/hires_pixel_sequencer.v
/// stage 1 and stage 0).
///
/// `hires_ff` (modes 2 and 4 take a new value every second / fourth pixel): in the RTL
/// the load's `hires_ff <= 0` is overridden by the later non-blocking `hires_ff <=
/// hires_ff + 1` of the same block (H/hires_pixel_sequencer.v:146, 215), so it never
/// resets at the load and runs with the hires pixel clock. Its phase is taken so that
/// with XSCROLL 0 the 320 mode starts one hires pixel late — "half a sprite pixel to
/// the right" (Kawari REGISTERS.md, "Sprite Collisions in Hires Modes") — which is `i & 3`. The fork resets
/// it at each load, which agrees for even XSCROLL and is one pixel off for odd.
#[inline]
pub(crate) fn draw_hires(v: &mut VicII, k: &Kawari, i: usize) {
    let xscroll = v.xscroll_pipe as usize;
    let d021 = v.cregs[0x21] & 0x0f;
    let Some(kw) = v.kw.as_deref_mut() else { return };
    let half = i >> 3;
    let mode = k.hires_mode;

    if (i & 7) == xscroll {
        kw.valid_latched = kw.valid_pipe1;
        match mode {
            0 | 1 => {
                kw.color_latched = kw.color_pipe1[half];
                kw.pixel_latched = kw.pixel_pipe1[half];
            }
            4 => kw.pixel2_latched = (kw.pixel_pipe1[half] as u16) << 8,
            _ => kw.pixel2_latched = ((kw.color_pipe1[half] as u16) << 8) | kw.pixel_pipe1[half] as u16,
        }
    }

    let ff = (i & 3) as u8;
    match mode {
        0 | 1 => {
            kw.pixel_value = kw.pixel_latched >> 7;
            kw.pixel_valid = kw.valid_latched;
            kw.pixel_latched <<= 1;
        }
        2 => {
            if ff & 1 != 0 {
                kw.pixel_value = (kw.pixel2_latched >> 12) as u8;
                kw.pixel_valid = kw.valid_latched;
                kw.pixel2_latched <<= 4;
            }
        }
        3 => {
            kw.pixel_value = (kw.pixel2_latched >> 12) as u8;
            kw.pixel_valid = kw.valid_latched;
            kw.pixel2_latched <<= 2;
        }
        4 => {
            if ff == 0 {
                kw.pixel_value = (kw.pixel2_latched >> 12) as u8;
                kw.pixel_valid = kw.valid_latched;
                kw.pixel2_latched <<= 4;
            }
        }
        _ => {}
    }

    let value = kw.pixel_value;
    let (token, fg) = match mode {
        0 => {
            // Text: b3:0 colour, b4 blink, b5 underline, b6 reverse; the cursor XORs.
            let attr = kw.color_latched;
            let colour = attr & 0x0f;
            let blink = attr & 0x10 != 0;
            let under = attr & 0x20 != 0 && kw.hires_rc == 7;
            let reverse = attr & 0x40 != 0;
            let shown = !blink || kw.blink_ctr & 0x20 != 0;
            let cursor = kw.cursor_pipe1[half] != 0;
            let set = ((value & 1) != 0) ^ (reverse | cursor);
            let token = if shown && (under || set) { colour } else { COL_D021 };
            // Collision: reverse inverts, underline counts, blink and cursor do not.
            (token, under || (((value & 1) != 0) ^ reverse))
        }
        1 => (if value & 1 != 0 { kw.color_latched & 0x0f } else { COL_D021 }, value & 1 != 0),
        2 | 4 => (value & 0x0f, (value & 0x0f) != d021),
        3 => {
            let c = ((k.hires_color_base & 3) << 2) | ((value >> 2) & 3);
            (c, c != d021)
        }
        _ => (kw.render16[i], false),
    };
    kw.render16[i] = token;
    kw.fg16[i] = (kw.pixel_valid != 0 && fg) as u8;
}

/// The hires half of the pipe shift at the end of the graphics block
/// (F/vicii-draw-cycle.c `draw_graphics8`): the data fetched in the last phi2 and this phi1
/// enters `pipe0`, or zero outside the display window (`!vborder && visible`).
#[inline]
pub(crate) fn pipe_hires(v: &mut VicII, in_window: bool) {
    let Some(kw) = v.kw.as_deref_mut() else { return };
    kw.pixel_pipe1 = kw.pixel_pipe0;
    kw.color_pipe1 = kw.color_pipe0;
    kw.cursor_pipe1 = kw.cursor_pipe0;
    kw.valid_pipe1 = kw.valid_pipe0;
    if in_window {
        kw.pixel_pipe0 = kw.pixel_data;
        kw.color_pipe0 = kw.color_data;
        kw.cursor_pipe0 = kw.cursor;
        kw.valid_pipe0 = 1;
    } else {
        kw.pixel_pipe0 = [0; 2];
        kw.color_pipe0 = [0; 2];
        kw.valid_pipe0 = 0;
    }
}

/// The colour resolve of the cycle's 16 pixels into the RGB frame. Hires on: the
/// hires ring (F `draw_colors_*_kawari`), one hires pixel of latency on the 6569 path
/// as the legacy ring has one lores pixel. Hires off: the 8 legacy pixels the VIC just
/// resolved into its own frame (`legacy`), doubled. Each colour index becomes RGB
/// through the palette of this cycle.
#[inline]
pub(crate) fn draw_colors16(v: &mut VicII, k: &Kawari, line: usize, offs: usize, legacy: &[u8; 8]) {
    let latency = v.color_latency;
    let cregs = v.cregs;
    let Some(kw) = v.kw.as_deref_mut() else { return };
    let start = (line * KW_FB_W + offs * 2) * 3;
    if start + 48 > kw.dbuf.len() {
        return;
    }
    if k.hires_enabled {
        for i in 0..16 {
            let lookup = if latency { (i + 1) & 0x0f } else { i };
            let t = kw.pixel16[lookup] as usize;
            kw.pixel16[lookup] = if t & COL_ENH_SPRITE as usize != 0 {
                resolve_enh(&cregs, k, t)
            } else {
                cregs[t]
            };
            let c = kw.pal_draw[(kw.pixel16[i] & 0x0f) as usize];
            kw.dbuf[start + i * 3..start + i * 3 + 3].copy_from_slice(&c);
            kw.pixel16[i] = kw.render16[i];
        }
    } else {
        for (i, &idx) in legacy.iter().enumerate() {
            let c = kw.pal_draw[(idx & 0x0f) as usize];
            let o = start + i * 6;
            kw.dbuf[o..o + 3].copy_from_slice(&c);
            kw.dbuf[o + 3..o + 6].copy_from_slice(&c);
        }
    }
}

/// The palette latch, at the two points `cregs` takes a store: the start of the colour
/// resolve applies what the last draw saw, the end takes the palette as it stands.
#[inline]
pub(crate) fn palette_apply(v: &mut VicII) {
    if let Some(kw) = v.kw.as_deref_mut() {
        kw.pal_draw = kw.pal_next;
    }
}

#[inline]
pub(crate) fn palette_take(v: &mut VicII, k: &Kawari) {
    if let Some(kw) = v.kw.as_deref_mut() {
        kw.pal_next = palette888(k);
    }
}
