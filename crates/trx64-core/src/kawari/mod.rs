//! kawari — Spec 927: the Kawari VIC-II, part B1 (state, switch, dispatcher, register
//! file, math, VRAM ports, overlay, engines and DMA, reset semantics, checkpoints).
//!
//! SPDX-License-Identifier: GPL-3.0-only
//!
//! Derived from vicii-kawari (Randy Rossi, GPL-3.0-only): the behaviour is translated
//! from the RTL (`hdl/registers_common.vi`, `registers_ram.vi`, `divide.v`,
//! `addressgen.v`, `vicii.v`, `cycles.v`) at upstream `914f725`; the structure and the
//! names follow the Kawari VICE fork (`vicii-kawari-vice` `3a77c9f`, `src/viciisc/
//! vicii-mem.c`, GPL-2.0-or-later, taken here under GPL-3.0). Where the two differ the
//! RTL decides (spec 927 §5.1); each such place cites its item of the inventory's §6.1
//! as `[927 §6.1.n]`. Path prefixes: `H/` = the RTL's `hdl/`, `F/` = the fork's
//! `src/viciisc/`.
//!
//! # Where it lives
//!
//! Beside `VicII`, owned by `Machine` (`Machine::kawari`), never inside the VIC: a
//! C64 reset rebuilds the VIC (`Machine::warm_reset_by`), and Kawari's VRAM, its unlock
//! and its co-processor registers survive a C64 reset (the RTL has no assignment to
//! them in its C64-reset path, H/registers_common.vi:1057-1080). What the VIC itself
//! carries for Kawari is small and is re-attached after a rebuild (`Kawari::attach`):
//! the DRAM↔VRAM slot hook (`vic::KawariDmaPort`) and IDMA/EDMA as bit 4 of its own
//! IRQ latch and mask (`VicII::kawari_idma_set`).
//!
//! # Off is today's machine
//!
//! `Machine::kawari` is `None` on a stock machine. Every hook is one `Option` test:
//! the I/O dispatch ([`io_read`], [`io_write`], [`io_peek`]) and the per-cycle step the
//! bus runs after each VIC tick ([`Kawari::cycle`]).
//!
//! # The picture (B2)
//!
//! The hires fetch and counters, the badline gate, modes 0-4, the enhanced MC chars and
//! sprites, the hires collisions and the RGB palette resolved per pixel are in
//! [`video`]; the VIC runs them from its tick and draw on the state `attach` gives it.
//!
//! # Not in B1
//!
//! The co-processor core, the EEPROM and its persistence, `$D034`'s
//! SPI devices and bulk flash, the chip model at Kawari power-on (B3). Their registers
//! are decoded, stored and read back here, and the places that drive them are hooks
//! named `b3_*`.

mod checkpoint;
mod engines;
mod regs;
#[cfg(test)]
mod tests;
pub mod video;
#[cfg(test)]
mod video_tests;

pub use checkpoint::{capture_node, capture_video, restore_node, restore_video};

use serde::{Deserialize, Serialize};

use crate::vic::VicII;

/// `$83`/`$84` — VERSION_MAJOR / VERSION_MINOR of upstream main 1.20 (spec 927 §5.2).
pub const VERSION_MAJOR: u8 = 1;
pub const VERSION_MINOR: u8 = 20;
/// `$87` — CAP_LO of the Large board's full build: RGB, DVI, COMP, CONFIG_RGB,
/// CONFIG_LUMA, PERSIST, HIRES (bit order of main after `014f9d2`, spec 927 §5.2).
pub const CAP_LO: u8 = 0xdf;
/// `$88` — CAP_HI: co-processor (bit 0) and enhanced sprites (bit 1).
pub const CAP_HI: u8 = 0x03;
/// `$90-$9B` — the variant name, a PETSCII string, NUL-padded: "TRX64" (owner,
/// 2026-12-27; upstream forbids "main" for forks). `$9C-$9F` are undefined.
pub const VARIANT_NAME: [u8; 12] = [b'T', b'R', b'X', b'6', b'4', 0, 0, 0, 0, 0, 0, 0];

/// The power-on RGB palette, `{R, G, B, x}` × 16, 6 bits each: `H/colors.bin`, which
/// `COLOR_REGS` loads at configuration (`colorreg.v` `$readmemb`).
pub const DEFAULT_RGB: [[u8; 4]; 16] = [
    [0x00, 0x00, 0x00, 0x00],
    [0x3f, 0x3f, 0x3f, 0x00],
    [0x2b, 0x0a, 0x0a, 0x00],
    [0x18, 0x36, 0x33, 0x00],
    [0x2c, 0x0f, 0x2d, 0x00],
    [0x12, 0x31, 0x12, 0x00],
    [0x0d, 0x0e, 0x31, 0x00],
    [0x39, 0x3b, 0x13, 0x00],
    [0x2d, 0x16, 0x07, 0x00],
    [0x1a, 0x0e, 0x02, 0x00],
    [0x3a, 0x1d, 0x1b, 0x00],
    [0x13, 0x13, 0x13, 0x00],
    [0x21, 0x21, 0x21, 0x00],
    [0x29, 0x3e, 0x27, 0x00],
    [0x1c, 0x1f, 0x39, 0x00],
    [0x2d, 0x2d, 0x2d, 0x00],
];
/// The power-on luma (6 bits), phase (8) and amplitude (4) per colour: `H/luma_rev4.bin`
/// (`lumareg.v` `$readmemb`, 18 bits `llllllppppppppaaaa`).
pub const DEFAULT_LUMA: [u8; 16] =
    [0x08, 0x3f, 0x2a, 0x37, 0x2d, 0x33, 0x25, 0x3b, 0x2d, 0x25, 0x33, 0x2a, 0x32, 0x3b, 0x32, 0x37];
pub const DEFAULT_PHASE: [u8; 16] =
    [0x00, 0x00, 0x50, 0xd0, 0x20, 0xa0, 0xf1, 0x80, 0x60, 0x70, 0x50, 0x00, 0x00, 0xa0, 0xf1, 0x00];
pub const DEFAULT_AMPLITUDE: [u8; 16] =
    [0x00, 0x00, 0x0d, 0x0a, 0x0c, 0x0b, 0x0b, 0x0f, 0x0f, 0x0b, 0x0c, 0x00, 0x00, 0x0d, 0x0d, 0x00];

/// Size of the video RAM (WITH_64K).
pub const VRAM_BYTES: usize = 0x10000;

/// The blitter's working state (H/registers_common.vi:404-440). Field names are the
/// RTL's without the `blit_` prefix.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Blitter {
    pub width: u16,
    pub height: u16,
    pub src_ptr: u16,
    pub src_x: u8,
    pub src_stride: u8,
    pub dst_ptr: u16,
    pub dst_x: u8,
    pub dst_stride: u8,
    pub flags: u8,
    pub done: bool,
    pub src_cur: u16,
    pub dst_cur: u16,
    pub d: u8,
    pub s: u8,
    pub o: u8,
    pub dst_pos: u16,
    pub src_pos: u16,
    pub line: u16,
    pub dst_align: u8,
    pub src_align: u8,
    pub src_avail: u8,
    pub dst_avail: u8,
    pub out_avail: u8,
    pub pixels_written: u16,
    pub state: u8,
    pub init: bool,
}

/// The co-processor's control registers, overlay `$20-$2B` (H/registers_common.vi:
/// 455-459, H/registers_ram.vi:520-530). Stored and read back in B1; the core that
/// obeys them is B3. Never reset by a C64 reset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoprocRegs {
    pub start_lo: u8,
    pub start_hi: u8,
    /// b0 RESET (power-on 1 = held), b1 IRQ, b2 NMI, b3 HOLD.
    pub ctrl: u8,
    pub speed: u8,
}

impl Default for CoprocRegs {
    fn default() -> Self {
        CoprocRegs { start_lo: 0, start_hi: 0, ctrl: 0x01, speed: 0 }
    }
}

/// What a door shows about Kawari without touching it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct KawariStatus {
    pub unlocked: bool,
    pub activation_ctr: u8,
    pub port1: [u8; 3],
    pub port2: [u8; 3],
    pub flags: u8,
    pub video_mode1: u8,
    pub video_mode2: u8,
    pub copy_busy: bool,
    pub fill_busy: bool,
    pub dma_busy: bool,
    pub blit_busy: bool,
    pub chip: u8,
}

/// The whole Kawari state that is not the VIC's. One instance per machine with Kawari
/// on; built by [`Kawari::power_on`].
///
/// Serialized as the checkpoint's `"kawari"` node (see `checkpoint.rs`); the VRAM
/// rides there as a `{ $ta }` blob, not through serde.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Kawari {
    /// The 64 KiB video RAM (the fork's `extraMem`). Zero at configuration: the block
    /// RAM has no init file outside the simulator boards (H/videoram.v).
    #[serde(skip)]
    pub vram: Vec<u8>,

    // ── Unlock (H/registers_common.vi:1404-1432) ────────────────────────────────────
    /// `extra_regs_activated`.
    pub activated: bool,
    /// `extra_regs_activation_ctr` (0..=3).
    pub activation_ctr: u8,
    /// `spi_reg_activated` / `spi_reg_activation_ctr` — the "SPI" guard of `$D034`.
    pub spi_activated: bool,
    pub spi_activation_ctr: u8,

    // ── Math (H/registers_common.vi:801-835) ────────────────────────────────────────
    pub op1: u16,
    pub op2: u16,
    pub operator: u8,
    pub result32: u32,
    pub divzero: bool,

    // ── Ports and flags ($D035-$D03F) ───────────────────────────────────────────────
    pub port_lo: [u8; 2],
    pub port_hi: [u8; 2],
    pub port_idx: [u8; 2],
    /// `flag_port_1_func` / `flag_port_2_func` (0 none, 1 inc, 2 dec, 3 engines).
    pub port_func: [u8; 2],
    pub flag_regs_overlay: bool,
    pub flag_persist: bool,
    /// The port the last value access used (0 = `$D03B`, 1 = `$D03E`).
    pub port_selector: u8,
    /// The pending auto inc/dec flags (`video_ram_r/r2/aw`, `color_regs_*`,
    /// `luma_regs_*`). See `regs.rs` `autoinc_check`.
    pub ram_r: bool,
    pub ram_r2: bool,
    pub ram_aw: bool,
    pub col_r: bool,
    pub col_r2: bool,
    pub col_aw: bool,
    pub luma_r: bool,
    pub luma_r2: bool,
    pub luma_aw: bool,

    // ── Hires registers ($D037/$D038, cursor) — drawn in B2 ─────────────────────────
    pub hires_mode: u8,
    pub hires_enabled: bool,
    pub hires_allow_bad: bool,
    pub hires_char_pixel_base: u8,
    pub hires_matrix_base: u8,
    pub hires_color_base: u8,
    pub hires_cursor_lo: u8,
    pub hires_cursor_hi: u8,

    // ── Overlay registers ───────────────────────────────────────────────────────────
    /// `$40-$7F`: RGB666 + a fourth 6-bit byte per colour.
    pub rgb: [[u8; 4]; 16],
    /// `$A0-$AF`, `$B0-$BF`, `$C0-$CF`.
    pub luma: [u8; 16],
    pub phase: [u8; 16],
    pub amplitude: [u8; 16],
    /// `$80` (6 bits, reset 12) / `$81` (4 bits, reset 12).
    pub blanking_level: u8,
    pub burst_amplitude: u8,
    /// `$D0-$DF`, 128 bits.
    pub extended_palettes: [u8; 16],
    /// `$E0`, `$E1`, `$E8-$EF` (held in H/vicii.v:355-385).
    pub sprite_enh_en: u8,
    pub sprite_enh_base_hi: u8,
    pub sprite_enh_base_lo: [u8; 8],
    /// `$00-$03`, `$07`.
    pub magic: [u8; 4],
    pub cfg_version: u8,
    /// `$04` as written (bits 5:0 the display switches, bit 7 the white line); bit 6
    /// reads `~standard_sw` and is not stored.
    pub display_flags: u8,
    /// `$06`: b0 NTSC-50, b2 LumaCode.
    pub display_flags2: u8,
    /// `$05`, 2 bits.
    pub eeprom_bank: u8,
    /// The live chip model (`chip`, 0 6567R8, 1 6569R3, 2 6567R56A, 3 6569R1). A
    /// CHIP_MODEL write only persists; the live chip changes at Kawari power-on (B3).
    pub chip: u8,
    /// The board's standard switch (`standard_sw`), 1 as trx64uk ties it.
    pub standard_sw: bool,
    /// The board's three jumpers, as trx64uk ties them (`vicii_kawari.v:281-283`).
    pub spi_lock: bool,
    pub extensions_lock: bool,
    pub persistence_lock: bool,
    pub coproc: CoprocRegs,

    /// `dbo`: the last byte the chip drove onto the data bus. An undefined overlay
    /// address reads it back (H/registers_ram.vi:251, the `default: ;` arm).
    pub dbo: u8,

    // ── Engines (H/registers_common.vi:1568-1615, 1982-2310) ────────────────────────
    /// `video_ram_copy_src` / `_dst`: shared by VRAM copy and DRAM↔VRAM DMA, as in the RTL.
    pub copy_src: u16,
    pub copy_dst: u16,
    pub copy_num: u16,
    /// `video_ram_copy_dir`: copy down, or for DMA VRAM→DRAM.
    pub copy_dir: bool,
    pub copy_state: u8,
    pub copy_done: bool,
    pub fill_dst: u16,
    pub fill_num: u16,
    pub fill_val: u8,
    pub fill_done: bool,
    /// `video_dma_copy_num` / `dma_done` / `dma_addr`.
    pub dma_num: u16,
    pub dma_done: bool,
    pub dma_addr: u16,
    pub blit: Blitter,

    /// Reverse-debug: the writes Kawari made during the instruction in flight, as
    /// `(space, addr, old, new)` — space 0 C64 RAM (a VRAM→DRAM slot), 1 VRAM. Filled
    /// only while `log_writes` (the delta ring is on); drained into the ring at the
    /// instruction's commit (`full_sc::execute_one`).
    #[serde(skip)]
    pub write_log: Vec<(u8, u16, u8, u8)>,
    #[serde(skip)]
    pub log_writes: bool,
}

impl Default for Kawari {
    fn default() -> Self {
        Kawari::power_on(1)
    }
}

/// The live chip model for a TRX64 row (`C64Model::vicii`, VICE's names). Kawari knows
/// four chips; the 6572 (PAL-N) is not one of them and maps to the 6569R3, whose
/// standard it shares.
pub fn chip_of_vicii(vicii: &str) -> u8 {
    match vicii {
        "6567R8" | "8562" => 0,
        "6567R56A" => 2,
        "6569R1" => 3,
        _ => 1,
    }
}

impl Kawari {
    /// Kawari at configuration, as the bitstream comes up (spec 927 §6.1): locked, VRAM
    /// zero, the `rst` block's values (H/registers_common.vi:863-1000) and the register
    /// initialisers. `chip` is the live chip model; `eeprom_bank` follows it as the
    /// boot's `handle_persist` sets it (registers_eeprom.vi:319-345), so palette writes
    /// go live. Reading the EEPROM's saved settings over this is B3.
    pub fn power_on(chip: u8) -> Self {
        Kawari {
            vram: vec![0u8; VRAM_BYTES],
            activated: false,
            activation_ctr: 0,
            spi_activated: false,
            spi_activation_ctr: 0,
            op1: 0,
            op2: 0,
            operator: 0,
            result32: 0,
            divzero: false,
            port_lo: [0; 2],
            port_hi: [0; 2],
            port_idx: [0; 2],
            port_func: [0; 2],
            flag_regs_overlay: false,
            flag_persist: false,
            port_selector: 0,
            ram_r: false,
            ram_r2: false,
            ram_aw: false,
            col_r: false,
            col_r2: false,
            col_aw: false,
            luma_r: false,
            luma_r2: false,
            luma_aw: false,
            hires_mode: 0,
            hires_enabled: false,
            hires_allow_bad: false,
            hires_char_pixel_base: 0,
            hires_matrix_base: 0,
            hires_color_base: 0,
            hires_cursor_lo: 0,
            hires_cursor_hi: 0,
            rgb: DEFAULT_RGB,
            luma: DEFAULT_LUMA,
            phase: DEFAULT_PHASE,
            amplitude: DEFAULT_AMPLITUDE,
            blanking_level: 12,
            burst_amplitude: 12,
            extended_palettes: [0; 16],
            sprite_enh_en: 0,
            sprite_enh_base_hi: 0,
            sprite_enh_base_lo: [0; 8],
            magic: [0; 4],
            cfg_version: 0xff,
            // trx64uk 10: `host_flags = 9'h040` — the white line (bit 7 as read) on.
            display_flags: 0x80,
            display_flags2: 0,
            eeprom_bank: chip & 3,
            chip: chip & 3,
            standard_sw: true,
            spi_lock: false,
            extensions_lock: false,
            persistence_lock: false,
            coproc: CoprocRegs::default(),
            dbo: 0,
            copy_src: 0,
            copy_dst: 0,
            copy_num: 0,
            copy_dir: false,
            copy_state: 0,
            copy_done: true,
            fill_dst: 0,
            fill_num: 0,
            fill_val: 0,
            fill_done: true,
            dma_num: 0,
            dma_done: true,
            dma_addr: 0,
            blit: Blitter { done: true, ..Blitter::default() },
            write_log: Vec::new(),
            log_writes: false,
        }
    }

    /// Whether Kawari answers `$D02F-$D03F` (every mirror): only while unlocked
    /// (spec 927 §5.7). `addr` is any address in `$D000-$D3FF`.
    #[inline]
    pub fn owns(&self, addr: u16) -> bool {
        self.activated && (addr as u8 & 0x3f) >= 0x2f
    }

    /// `legacy_busy` (H/registers_common.vi:466-471): any engine running. The
    /// co-processor (B3) is held off VRAM port A for its whole length.
    pub fn legacy_busy(&self) -> bool {
        !(self.copy_done && self.fill_done && self.dma_done && self.blit.done)
    }

    /// A C64 reset (HIRES_RESET, H/registers_common.vi:1057-1080). Only while unlocked:
    /// the hires mode, the bases, the cursor and the enhanced-sprite registers clear,
    /// the SPI guard closes. The unlock, the VRAM, the ports, the math and the
    /// co-processor registers survive (none of them is assigned there). The fork clears
    /// none of this and resets the co-processor instead [927 §6.1.11].
    pub fn cpu_reset(&mut self) {
        // HAVE_EEPROM adds `&& !eeprom_busy`; the EEPROM is B3, never busy here.
        if !self.activated {
            return;
        }
        self.hires_mode = 0;
        self.hires_enabled = false;
        self.hires_allow_bad = false;
        self.hires_char_pixel_base = 0;
        self.hires_matrix_base = 0;
        self.hires_color_base = 0;
        self.hires_cursor_hi = 0;
        self.hires_cursor_lo = 0;
        // sprite_enh_rst (H/vicii.v:368-371).
        self.sprite_enh_en = 0;
        self.sprite_enh_base_lo = [0; 8];
        self.sprite_enh_base_hi = 0;
        self.spi_activated = false;
        // `state_ctr_reset_for_read <= 1`: the EEPROM's settings are read back over the
        // live registers (the palette among them).
        self.b3_reload_from_eeprom();
    }

    /// B3 — the EEPROM read pass a HIRES_RESET starts (`state_ctr_reset_for_read`).
    /// Without the EEPROM there is nothing to read; the live registers stay.
    fn b3_reload_from_eeprom(&mut self) {}

    /// Put the VIC's half back after the VIC was rebuilt or restored: the DMA slot hook
    /// from the transfer in progress, and the picture state (B2, `video::KawariVideo`)
    /// if the VIC has none yet. IDMA/EDMA are the VIC's register bits and go with it (a
    /// C64 reset rebuilds the VIC, as VICE's `vicii_reset` does).
    pub fn attach(&self, vic: &mut VicII) {
        self.sync_dma_port(vic);
        if vic.kw.is_none() {
            vic.kw = Some(Box::new(video::KawariVideo::new()));
        }
    }

    /// Spec 927 — the per-cycle step, run by the bus right after each VIC tick (the
    /// tick being the cycle's phi1 and the VIC's phi2 work, before the CPU's access in
    /// phi2). In order, as the RTL's clock process has them for one 6510 cycle:
    ///
    /// 1. the auto inc/dec check at phi1 (`~clk_phi && phi_phase_start[DATA_DAV_PLUS_2]`);
    /// 2. the DRAM↔VRAM slot the VIC's phi1 fetch carried, if any;
    /// 3. the VRAM engines for the cycle's 32 dot4x clocks.
    ///
    /// Engine progress is therefore counted in whole cycles: a register read in phi2
    /// sees the cycle's full 32 clocks where the RTL has ~20 by DAV. No instruction can
    /// tell: an engine's progress is only observable as VRAM bytes and the
    /// idx/`$D03D` completion marks, polled across whole cycles.
    #[inline]
    pub fn cycle(&mut self, vic: &mut VicII, ram: &mut [u8; 0x10000]) {
        if self.ram_r || self.ram_r2 || self.ram_aw || self.col_r || self.col_r2 || self.col_aw
            || self.luma_r || self.luma_r2 || self.luma_aw
        {
            self.autoinc_check();
        }
        if !self.dma_done {
            self.dma_cycle(vic, ram);
        }
        if !(self.copy_done && self.fill_done && self.blit.done) {
            for _ in 0..32 {
                self.clock(vic);
            }
        }
    }

    // ── API for the monitor / daemon doors (part C) ─────────────────────────────────

    /// A VRAM byte, no side effect.
    pub fn vram_read(&self, addr: u16) -> u8 {
        self.vram[addr as usize]
    }

    /// Write a VRAM byte from a host door (no auto inc, no log).
    pub fn vram_write(&mut self, addr: u16, value: u8) {
        self.vram[addr as usize] = value;
    }

    /// An overlay register as a port read would return it, without the read's side
    /// effects (no auto inc flag, no `dbo` change). An undefined address shows `dbo`.
    pub fn overlay_peek(&self, idx: u8) -> u8 {
        self.overlay_value(idx).unwrap_or(self.dbo)
    }

    /// Write an overlay register from a host door: the RTL's non-CPU write
    /// (`from_cpu = 0`): no auto inc, no EEPROM bank select, no sprite-enh write,
    /// never persisted.
    pub fn overlay_poke(&mut self, idx: u8, value: u8) {
        self.overlay_write(idx, value, false, false);
    }

    /// The state a door shows.
    pub fn status(&self) -> KawariStatus {
        KawariStatus {
            unlocked: self.activated,
            activation_ctr: self.activation_ctr,
            port1: [self.port_lo[0], self.port_hi[0], self.port_idx[0]],
            port2: [self.port_lo[1], self.port_hi[1], self.port_idx[1]],
            flags: self.flags_read(),
            video_mode1: self.video_mode1(),
            video_mode2: self.video_mode2(),
            copy_busy: !self.copy_done,
            fill_busy: !self.fill_done,
            dma_busy: !self.dma_done,
            blit_busy: !self.blit.done,
            chip: self.chip,
        }
    }

    /// Record a write for the reverse ring (see `write_log`).
    #[inline]
    fn log(&mut self, space: u8, addr: u16, old: u8, new: u8) {
        if self.log_writes {
            self.write_log.push((space, addr, old, new));
        }
    }

    /// A VRAM write by the chip (port, engine, DMA), logged for reverse-step.
    #[inline]
    fn vram_store(&mut self, addr: u16, value: u8) {
        let old = self.vram[addr as usize];
        self.vram[addr as usize] = value;
        self.log(1, addr, old, value);
    }
}

// =================================================================================
// The dispatcher (spec 927 §5.7): the one decode of $D02F-$D03F, every mirror in
// $D000-$D3FF, and $D07A/$D07B (mirrors of $3A/$3B). Kawari unlocked: Kawari answers
// them all. Otherwise the VIC and the active speed profile answer, each register only
// with its own switch (`VicII::u64_extra_read/write`, the C128/U64 arms of
// `read_reg`/`write_reg`) — and a store to `$3F` still reaches Kawari's sequence
// detector, so "VIC2" unlocks under every profile (trx64uk PORT.md patch 29,
// `c64_turbo.v` `kw_ext`).
// =================================================================================

/// The VIC's own read of `addr` with the speed profile in front: what a machine
/// without Kawari (or a locked one) returns. `$D01E/$D01F` are the read-to-clear
/// variant; the bus has recomputed the collisions before.
#[inline]
fn legacy_read(vic: &mut VicII, addr: u16) -> u8 {
    if let Some(v) = vic.u64_extra_read(addr) {
        return v;
    }
    match addr as u8 & 0x3f {
        0x1e | 0x1f => vic.read_reg_mut(addr as u8),
        _ => vic.read_reg(addr as u8),
    }
}

#[inline]
fn legacy_write(vic: &mut VicII, addr: u16, value: u8, host: bool) {
    if !vic.u64_extra_write(addr) {
        if host {
            vic.poke_reg(addr as u8, value)
        } else {
            vic.write_reg(addr as u8, value)
        }
    }
}

/// `$D019`/`$D01A` bit 4 as read (H/registers_common.vi:1225-1240): IDMA / EDMA while
/// unlocked, else 1 (which the VIC's open bits already are).
#[inline]
fn patch_irq_read(k: &Kawari, vic: &VicII, reg: u8, v: u8) -> u8 {
    if !k.activated {
        return v;
    }
    let (idma, edma) = vic.kawari_irq_bits();
    match reg {
        0x19 => (v & !0x10) | if idma { 0x10 } else { 0 },
        0x1a => (v & !0x10) | if edma { 0x10 } else { 0 },
        _ => v,
    }
}

/// A CPU read of `$D000-$D3FF`.
#[inline]
pub fn io_read(vic: &mut VicII, kawari: Option<&mut Kawari>, addr: u16) -> u8 {
    let Some(k) = kawari else {
        return legacy_read(vic, addr);
    };
    let reg = addr as u8 & 0x3f;
    let v = if k.owns(addr) {
        k.read_reg(reg)
    } else {
        let v = legacy_read(vic, addr);
        patch_irq_read(k, vic, reg, v)
    };
    k.dbo = v;
    v
}

/// A store to `$D000-$D3FF`. `host`: a monitor/door store, not a CPU cycle — the VIC
/// takes it as `vicii_poke`, Kawari as a non-CPU write (no auto inc).
#[inline]
pub fn io_write(vic: &mut VicII, kawari: Option<&mut Kawari>, addr: u16, value: u8, host: bool) {
    let Some(k) = kawari else {
        legacy_write(vic, addr, value, host);
        return;
    };
    let reg = addr as u8 & 0x3f;
    if k.owns(addr) {
        k.write_reg(vic, reg, value, !host);
        return;
    }
    legacy_write(vic, addr, value, host);
    match reg {
        0x3f => k.locked_store_3f(value),
        0x19 | 0x1a => vic.kawari_irq_store(reg, value),
        _ => {}
    }
}

/// A read with no side effect (monitor, `io` lens, peeks): what [`io_read`] would
/// return, without auto inc, collision clear or `dbo` change.
#[inline]
pub fn io_peek(vic: &VicII, kawari: Option<&Kawari>, addr: u16) -> u8 {
    let reg = addr as u8 & 0x3f;
    match kawari {
        Some(k) if k.owns(addr) => k.peek_reg(reg),
        Some(k) => {
            let v = vic.u64_extra_read(addr).unwrap_or_else(|| vic.read_reg(addr as u8));
            patch_irq_read(k, vic, reg, v)
        }
        None => vic.u64_extra_read(addr).unwrap_or_else(|| vic.read_reg(addr as u8)),
    }
}

// =================================================================================
// The machine's side: the switch and the doors (spec 927 B1.1, B1.14).
// =================================================================================

impl crate::Machine {
    /// Spec 927 — put a Kawari VIC-II in, or take it out. The machine stands at the
    /// frame boundary (raster line 0), as a model switch does (spec 863); nothing is
    /// power-cycled — the C64 keeps running. On: Kawari as it comes up — locked, VRAM
    /// zero, the power-on registers, the live chip from the model's VIC. Off: today's
    /// VIC-II, with IDMA/EDMA and the slot hook cleared. Switching to the state it is
    /// already in changes nothing.
    pub fn set_kawari(&mut self, on: bool) -> Result<(), String> {
        if on == self.kawari.is_some() {
            return Ok(());
        }
        if self.vic.raster_line != 0 {
            return Err(format!(
                "the VIC stands at line {} — Kawari is switched at the frame boundary (line 0)",
                self.vic.raster_line
            ));
        }
        if on {
            let chip = chip_of_vicii(&self.model().vicii);
            self.kawari = Some(Box::new(Kawari::power_on(chip)));
        } else {
            self.kawari = None;
            self.vic.irq_status &= !0x10;
            self.vic.regs[0x1a] &= 0x0f;
            self.vic.vicii_irq_set_line();
        }
        self.kawari_attach();
        Ok(())
    }

    /// Whether the machine has a Kawari.
    pub fn kawari_enabled(&self) -> bool {
        self.kawari.is_some()
    }

    /// Tie Kawari to the VIC it runs beside after either was replaced (a reset, a
    /// restore, the switch): the slot hook, and the delta ring's space records so a
    /// reverse step takes VRAM and DMA bytes back too.
    pub fn kawari_attach(&mut self) {
        match self.kawari.as_deref() {
            Some(k) => {
                self.vic.kawari_dma.hit = false;
                k.attach(&mut self.vic);
                self.delta_ring.enable_space_records();
            }
            None => {
                self.vic.kawari_dma = crate::vic::KawariDmaPort::default();
                self.vic.kw = None;
            }
        }
    }

    /// A VRAM byte (the monitor and daemon doors), `None` with Kawari off.
    pub fn kawari_read_vram(&self, addr: u16) -> Option<u8> {
        self.kawari.as_deref().map(|k| k.vram_read(addr))
    }

    /// Write VRAM bytes from a door. Refused with Kawari off.
    pub fn kawari_write_vram(&mut self, addr: u16, bytes: &[u8]) -> Result<(), String> {
        let k = self.kawari.as_deref_mut().ok_or("Kawari is off")?;
        for (i, &b) in bytes.iter().enumerate() {
            k.vram_write(addr.wrapping_add(i as u16), b);
        }
        Ok(())
    }

    /// An overlay register as the port would read it, without side effects.
    pub fn kawari_read_overlay(&self, idx: u8) -> Option<u8> {
        self.kawari.as_deref().map(|k| k.overlay_peek(idx))
    }

    /// Write an overlay register from a door (the RTL's non-CPU write). Refused with
    /// Kawari off.
    pub fn kawari_write_overlay(&mut self, idx: u8, value: u8) -> Result<(), String> {
        let k = self.kawari.as_deref_mut().ok_or("Kawari is off")?;
        k.overlay_poke(idx, value);
        Ok(())
    }

    /// What the doors show about Kawari, `None` with Kawari off.
    pub fn kawari_status(&self) -> Option<KawariStatus> {
        self.kawari.as_deref().map(|k| k.status())
    }
}
