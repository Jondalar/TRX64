//! kawari — Spec 927: the Kawari VIC-II. B1: state, switch, dispatcher, register file,
//! math, VRAM ports, overlay, engines and DMA, reset semantics, checkpoints. B3: the
//! co-processor's wrapper (`coproc.rs`), the settings EEPROM with its persistence and boot
//! load, `$D034`'s SPI lines and bulk flash (`spi.rs`), the chip model at Kawari power-on.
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
//! What the VIC tools (`vic_inspect`, `vic_line_trace`) see of the picture — a pixel
//! resolved to the VRAM bytes that drew it — is [`inspect`].
//!
//! # Clocking of B3
//!
//! The engines (B1) run the 32 dot4x clocks of a 6510 cycle in [`Kawari::cycle`], before
//! the 6510's access of that cycle. The co-processor and the two SPI engines run on the
//! same 32 clocks per cycle, but from clock 23 of one cycle to clock 22 of the next: the
//! 6510's port read holds port A from clock 23 of its own cycle (`coproc.rs`
//! `TAIL_START`), so those clocks of a cycle run only once its access is known — at a
//! Kawari register access, or at the start of the next cycle (`spi.rs` `b3_tail`).

mod checkpoint;
mod coproc;
pub mod debug;
mod engines;
pub mod inspect;
mod regs;
mod spi;
#[cfg(test)]
mod tests;
pub mod video;
#[cfg(test)]
mod video_tests;
#[cfg(test)]
mod tests_b3;
#[cfg(test)]
mod tests_debug;

pub use checkpoint::{
    capture_node, capture_video, carry_debug, carry_flash, restore_flash, restore_node, restore_video,
};
pub use coproc::{CoprocStatus, CoprocWrapper};
pub use debug::{
    CoprocDebug, CoprocGoal, CoprocSet, CoprocStep, CoprocStop, CoprocStore, StepKind, VramSource, WatchHit,
    WATCH_LOAD, WATCH_STORE,
};
pub use spi::{blank_flash, SpiMaster};

use serde::{Deserialize, Serialize};

use crate::kawari_cpu::KawariCpu;
use crate::m95160::{M95160, M95160_SIZE};
use crate::spi_flash::{SpiFlash, SpiFlashType};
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
/// 455-459, H/registers_ram.vi:520-530). Never reset by a C64 reset; the core that obeys
/// them is `coproc.rs`.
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
    /// The chip the EEPROM's saved model asks for, when Kawari runs another one: the
    /// model row for it cannot run in this build (6567R56A, or 6569R1 without its ROM
    /// set), or the machine is on a row that is none of the four chips. `None` when the
    /// saved chip runs, or the EEPROM has no magic.
    pub chip_wanted: Option<u8>,
    /// `$D03F` bit 4: an EEPROM write (or its poll) is in progress.
    pub eeprom_busy: bool,
    /// `$D034` bits 2/1: a bulk flash operation runs; the last one failed verify.
    pub flash_busy: bool,
    pub flash_verify_error: bool,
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
    /// CHIP_MODEL write only persists; the live chip changes at Kawari power-on (`boot`).
    pub chip: u8,
    /// The chip the boot's saved model asked for when `resolve` ran another (see
    /// [`KawariStatus::chip_wanted`]); `None` otherwise.
    pub chip_wanted: Option<u8>,
    /// The board's standard switch (`standard_sw`), 1 as trx64uk ties it.
    pub standard_sw: bool,
    /// The board's three jumpers, as on a board with nothing locked: `spi_lock` 1 (open:
    /// `$D034` may drive the SPI lines and the bulk flash), `extensions_lock` and
    /// `persistence_lock` 0 (closed: the unlock and the persistence are allowed),
    /// REGISTERS.md "Hardware Locks". trx64uk ties all three to 0 (`vicii_kawari.v:
    /// 281-283`): it has no flash, and its `$D034` drives nothing.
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
    /// `(mark, addr, old, new)` — `SPACE_RAM` a C64 RAM byte (a VRAM→DRAM slot),
    /// `SPACE_VRAM | source << 4` a VRAM byte and its writer (`debug::VramSource`). Filled
    /// only while `log_writes` (the delta ring is on); drained into the ring at the
    /// instruction's commit (`full_sc::execute_one`).
    #[serde(skip)]
    pub write_log: Vec<(u8, u16, u8, u8)>,
    #[serde(skip)]
    pub log_writes: bool,

    // ── B3: the co-processor (coproc.rs) ────────────────────────────────────────────
    /// A1's core. Rides in the checkpoint node as `KawariCpu::to_bytes`.
    #[serde(skip)]
    pub cpu: KawariCpu,
    /// `videoram_cpu.v`'s registers around it.
    pub cp: CoprocWrapper,

    // ── B3: SPI master and devices (spi.rs) ─────────────────────────────────────────
    pub spi: SpiMaster,
    /// The settings EEPROM. Rides in the checkpoint node with its 2 KiB image.
    #[serde(skip)]
    pub eeprom: M95160,
    /// The 2 MiB bitstream flash. Its serial state rides in the checkpoint node, the image
    /// beside it as the checkpoint's `kawariFlash` blob (`checkpoint.rs`).
    #[serde(skip, default = "blank_flash")]
    pub flash: SpiFlash,
    /// The B3 clocks of the current cycle from `TAIL_START` on have run (at an access).
    pub tail_done: bool,
    /// `l_busy` on those clocks, bit `i` = clock `TAIL_START + i`, as the engines left it
    /// before the access.
    pub tail_busy: u16,

    // ── Spec 927 §5.10: the co-processor as a debug target (debug.rs) ────────────────
    /// The C64 cycle `cycle` runs (`Machine::kawari_attach` and each run set it to the
    /// core's clock; `cycle` counts it on).
    #[serde(skip)]
    pub clk: u64,
    /// The co-processor instruction in flight, as its DECODE edge started it.
    pub cp_cur: Option<debug::CurInsn>,
    /// Its instruction history (`chis`) and its stores (`whowrote vram`).
    #[serde(skip)]
    pub cp_hist: debug::CoprocHistory,
    #[serde(skip)]
    pub cp_stores: debug::CoprocStores,
    /// What the monitor installed for an advance.
    #[serde(skip)]
    pub cp_dbg: Option<Box<debug::CoprocDebug>>,
    /// Stopped at a boundary, with the clocks it owes (machine state).
    pub cp_frozen: Option<debug::CoprocFreeze>,
    /// A monitor register set not yet landed (machine state).
    pub cp_set: Option<debug::CoprocSet>,
    /// A stop or a watch hit: the run loop ends at the C64 instruction's end.
    #[serde(skip)]
    pub dbg_attention: bool,
}

/// Spec 927 §5.10 — one VRAM write `whowrote vram` reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VramWriter {
    /// The C64 instruction in flight when it landed, and its cycle stamp.
    pub c64_pc: u16,
    pub cycle: u64,
    pub addr: u16,
    pub old_value: u8,
    pub new_value: u8,
    /// `None`: the ring did not name the writer (code 0).
    pub source: Option<VramSource>,
    /// The co-processor's instruction, for its own stores (when its store ring still
    /// holds it).
    pub coproc_pc: Option<u16>,
}

impl Default for Kawari {
    /// The configuration state (no boot): what serde fills missing fields from.
    fn default() -> Self {
        Kawari::configuration(1)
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
    /// Kawari powered on with a blank EEPROM and a blank flash: [`configuration`] and the
    /// boot load (`Kawari::boot`), which finds no magic and keeps `chip`.
    ///
    /// [`configuration`]: Self::configuration
    pub fn power_on(chip: u8) -> Self {
        Kawari::power_on_with(chip, None, None, |c| c)
    }

    /// Kawari powered on with the given images (`None` = a blank part): the bitstream's
    /// configuration, then the boot load from the EEPROM. `chip` is the chip until the
    /// boot finds the magic and a saved chip model; `resolve` maps the chip the boot chose
    /// to the chip that runs (the machine's model decides, `Machine::set_kawari_with`).
    pub fn power_on_with(
        chip: u8,
        eeprom: Option<&[u8]>,
        flash: Option<&[u8]>,
        resolve: impl FnOnce(u8) -> u8,
    ) -> Self {
        let mut k = Kawari::configuration(chip);
        if let Some(img) = eeprom {
            k.eeprom.load_image(img);
        }
        if let Some(img) = flash {
            k.flash.load_image(img);
        }
        k.boot(resolve);
        k
    }

    /// Kawari at configuration, as the bitstream comes up (spec 927 §6.1), before the boot
    /// load: locked, VRAM zero, the `rst` block's values (H/registers_common.vi:863-1000)
    /// and the register initialisers, the co-processor held in reset, the SPI master in
    /// reset with its read pending, blank devices. `chip` is the live chip model;
    /// `eeprom_bank` follows it as the boot's chip pass sets it (registers_eeprom.vi).
    pub fn configuration(chip: u8) -> Self {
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
            chip_wanted: None,
            standard_sw: true,
            // The jumpers as on a board with nothing locked (spi.rs): SPI open, the
            // extensions and the persistence allowed.
            spi_lock: true,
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
            cpu: coproc::fresh_core(),
            cp: CoprocWrapper::default(),
            spi: SpiMaster::default(),
            eeprom: M95160::new(),
            flash: blank_flash(),
            tail_done: false,
            tail_busy: 0,
            clk: 0,
            cp_cur: None,
            cp_hist: debug::CoprocHistory::default(),
            cp_stores: debug::CoprocStores::default(),
            cp_dbg: None,
            cp_frozen: None,
            cp_set: None,
            dbg_attention: false,
        }
    }

    /// Whether Kawari answers `$D02F-$D03F` (every mirror): only while unlocked
    /// (spec 927 §5.7). `addr` is any address in `$D000-$D3FF`.
    #[inline]
    pub fn owns(&self, addr: u16) -> bool {
        self.activated && (addr as u8 & 0x3f) >= 0x2f
    }

    /// `legacy_busy` (H/registers_common.vi:466-471): any engine running. The
    /// co-processor is held off VRAM port A for its whole length.
    pub fn legacy_busy(&self) -> bool {
        !(self.copy_done && self.fill_done && self.dma_done && self.blit.done)
    }

    /// A C64 reset (HIRES_RESET, H/registers_common.vi:1057-1080). Only while unlocked
    /// and no EEPROM write is in progress: the hires mode, the bases, the cursor and the
    /// enhanced-sprite registers clear, the SPI guard closes, and a READ pass of the
    /// EEPROM starts, which writes the saved registers back over the live ones (the
    /// palette among them) — if the EEPROM has the magic. The unlock, the VRAM, the ports,
    /// the math and the co-processor survive (none of them is assigned there; but the
    /// READ pass writes every register above `$03` the EEPROM bank holds, `$20-$2B`
    /// included, exactly as at boot). The fork clears none of this and resets the
    /// co-processor instead [927 §6.1.11].
    ///
    /// The RTL tests `!cpu_reset_i` on every clock the 6510's reset line is low; TRX64's
    /// reset is one instant, so a write in progress at that instant suppresses it.
    pub fn cpu_reset(&mut self) {
        if !self.activated || self.spi.eeprom_busy {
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
        // `state_ctr_reset_for_read <= 1`: the warm-up pass, then the registers pass.
        self.spi.reset_for_read = true;
    }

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
    /// 0. the B3 clocks 23-31 of the previous cycle, if no access ran them (`b3_tail`);
    /// 1. the auto inc/dec check at phi1 (`~clk_phi && phi_phase_start[DATA_DAV_PLUS_2]`);
    /// 2. the DRAM↔VRAM slot the VIC's phi1 fetch carried, if any;
    /// 3. the cycle's 32 dot4x clocks: the VRAM engines on each, the B3 clocks (the
    ///    co-processor, the EEPROM and flash engines) on 0-22.
    ///
    /// Engine progress is therefore counted in whole cycles: a register read in phi2
    /// sees the cycle's full 32 clocks where the RTL has ~20 by DAV. No instruction can
    /// tell: an engine's progress is only observable as VRAM bytes and the
    /// idx/`$D03D` completion marks, polled across whole cycles.
    ///
    /// `legacy_lock` for the co-processor on clock `t`: an engine (`l_busy`, as the
    /// engine clocks before `t` left it); the 6510's port write of the last cycle, which
    /// lands at DAV (clock 0) and holds port A on clock 1 (`l_we`); its port read, from
    /// clock 23 of its cycle until the auto-increment block clears `video_ram_r2` on clock
    /// 2 two cycles later (`l_read = video_ram_r | video_ram_r2`).
    #[inline]
    pub fn cycle(&mut self, vic: &mut VicII, ram: &mut [u8; 0x10000]) {
        self.b3_tail();
        self.tail_done = false;
        self.clk = self.clk.wrapping_add(1);
        if self.cp_dbg.is_some() {
            self.take_vic_hits(vic);
        }
        let read_before = self.ram_r || self.ram_r2;
        let wrote = self.ram_aw;
        if self.ram_r || self.ram_r2 || self.ram_aw || self.col_r || self.col_r2 || self.col_aw
            || self.luma_r || self.luma_r2 || self.luma_aw
        {
            self.autoinc_check();
        }
        let read_after = self.ram_r || self.ram_r2;
        if !self.dma_done {
            self.dma_cycle(vic, ram);
        }
        let engines = !(self.copy_done && self.fill_done && self.blit.done);
        if self.b3_idle() {
            if engines {
                for _ in 0..32 {
                    self.clock(vic);
                }
            }
            self.tail_busy = if self.legacy_busy() { (1 << coproc::TAIL_CLOCKS) - 1 } else { 0 };
        } else {
            let mut tail_busy = 0u16;
            for t in 0..32 {
                let busy = self.legacy_busy();
                if t < coproc::TAIL_START {
                    let read = if t <= 2 { read_before } else { read_after };
                    self.b3_clock(busy || read || (wrote && t == 1));
                } else if busy {
                    tail_busy |= 1 << (t - coproc::TAIL_START);
                }
                if engines {
                    self.clock(vic);
                }
            }
            self.tail_busy = tail_busy;
        }
        // The devices' write/erase cycles are counted in 6510 cycles (A2).
        if self.eeprom.is_busy() {
            self.eeprom.advance(1);
        }
        if self.flash.is_busy() {
            self.flash.advance(1);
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

    /// Whether a turbo CPU's access to `addr` (in the VIC's `$D000-$D3FF`) must be a 6510
    /// bus cycle: Kawari's own registers while it decodes them (`$D02F`, `$D030-$D03F`
    /// unlocked) and every write to `$D03F`, the unlock sequence — trx64uk's
    /// `c64_turbo.v` `c_kx` (PORT.md patch 29). The rest of the VIC stays fast.
    pub fn turbo_bus_cycle(&self, addr: u16, write: bool) -> bool {
        let reg = addr as u8 & 0x3f;
        (self.activated && (reg & 0x30 == 0x30 || reg == 0x2f)) || (write && reg == 0x3f)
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
            chip_wanted: self.chip_wanted,
            eeprom_busy: self.spi.eeprom_busy,
            flash_busy: self.spi.flash_busy,
            flash_verify_error: self.spi.flash_verify_error,
        }
    }

    // ── Images (part C persists them; the devices do no file I/O) ──────────────────

    /// The settings EEPROM's 2 KiB.
    pub fn eeprom_image(&self) -> &[u8] {
        self.eeprom.image()
    }

    /// The bitstream flash's 2 MiB.
    pub fn flash_image(&self) -> &[u8] {
        self.flash.image()
    }

    /// Replace the EEPROM's bytes with a persisted image (padded with `$FF`, cut at 2 KiB)
    /// and mark it clean. A loaded image is read at the next Kawari power-on, or by the
    /// READ pass of the next C64 reset while unlocked; nothing re-reads it now.
    pub fn load_eeprom_image(&mut self, bytes: &[u8]) {
        self.eeprom.load_image(bytes);
    }

    /// Replace the flash's bytes with a persisted image (padded with `$FF`) and mark it clean.
    pub fn load_flash_image(&mut self, bytes: &[u8]) {
        self.flash.load_image(bytes);
    }

    /// Whether the EEPROM / the flash changed since its load or the last `clear_dirty`.
    pub fn images_dirty(&self) -> (bool, bool) {
        (self.eeprom.is_dirty(), self.flash.is_dirty())
    }

    /// A monotonic count of writes to either image, for an auto-persist debounce.
    pub fn writable_generation(&self) -> u64 {
        self.eeprom.writable_generation() + self.flash.writable_generation()
    }

    /// The host has written both images back.
    pub fn clear_dirty(&mut self) {
        self.eeprom.clear_dirty();
        self.flash.clear_dirty();
    }

    /// Record a write for the reverse ring (see `write_log`).
    #[inline]
    fn log(&mut self, space: u8, addr: u16, old: u8, new: u8) {
        if self.log_writes {
            self.write_log.push((space, addr, old, new));
        }
    }

    /// A VRAM write by the chip (port, engine, DMA, co-processor, flash), logged for
    /// reverse-step with its source (`debug::VramSource`) in the space
    /// mark, and offered to the VRAM watch.
    #[inline]
    fn vram_store(&mut self, addr: u16, value: u8, src: u8) {
        let old = self.vram[addr as usize];
        self.vram[addr as usize] = value;
        self.log(crate::delta_ring::SPACE_VRAM | src << 4, addr, old, value);
        if self.cp_dbg.is_some() {
            self.vram_watch(true, addr, value, src);
        }
    }

    /// A VRAM load by another master than the co-processor, offered to the VRAM watch.
    #[inline]
    fn vram_load(&mut self, addr: u16, src: u8) -> u8 {
        let v = self.vram[addr as usize];
        if self.cp_dbg.is_some() {
            self.vram_watch(false, addr, v, src);
        }
        v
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
        // B3's clocks 23-31 of this cycle: after a VRAM port read raised `video_ram_r`
        // (it holds port A from clock 23), before any other read samples their state.
        let port_read = matches!(reg, 0x3b | 0x3e) && !k.flag_regs_overlay;
        if !port_read {
            k.b3_tail();
        }
        let v = k.read_reg(reg);
        if port_read {
            k.b3_tail();
        }
        v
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
        // A store lands at DAV, clock 0 of the next cycle: B3's clocks 23-31 of this one
        // run before it. A door's store is no bus cycle and runs none.
        if !host {
            k.b3_tail();
        }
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
    /// Spec 927 — put a Kawari VIC-II in (with a blank EEPROM and flash), or take it out.
    /// See [`set_kawari_with`](Self::set_kawari_with).
    pub fn set_kawari(&mut self, on: bool) -> Result<(), String> {
        self.set_kawari_with(on, None, None)
    }

    /// Spec 927 — put a Kawari VIC-II in, or take it out. The machine stands at the frame
    /// boundary (raster line 0), as a model switch does (spec 863); nothing is
    /// power-cycled — the C64 keeps running. Switching to the state it is already in
    /// changes nothing (the images are not loaded then).
    ///
    /// On: Kawari powers on with the given EEPROM and flash images (`None` = a blank
    /// part): locked, VRAM zero, the power-on registers, then the boot load. Without the
    /// magic in the EEPROM the live chip is the model's VIC. With it, the saved chip
    /// model (`$1F`) selects the machine's model, as on the board: 0 6567R8 → `c64-ntsc`,
    /// 1 6569R3 → `c64-pal`, 2 6567R56A → `c64-old-ntsc`, 3 6569R1 → `c64-old-pal`, through
    /// the frame-boundary switch (`switch_model`), never a power cycle. When that row
    /// cannot run in this build (`C64Model::refusal`: TRX64 has no 6567R56A, and
    /// `c64-old-pal` needs its ROM set), Kawari switches on anyway: the machine keeps its
    /// model, Kawari runs the chip the model's VIC maps to, and the status names the chip
    /// the EEPROM asked for (`chip_wanted`) — spec 927 §5.2, an owner decision. The EEPROM
    /// keeps the saved model. A machine on a row that is none of the four chips (C64C
    /// 8565/8562, PAL-N 6572) keeps its model the same way.
    ///
    /// Off: today's VIC-II, with IDMA/EDMA and the slot hook cleared.
    pub fn set_kawari_with(&mut self, on: bool, eeprom: Option<&[u8]>, flash: Option<&[u8]>) -> Result<(), String> {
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
            let vicii = self.model().vicii.clone();
            let model_chip = chip_of_vicii(&vicii);
            let four = model_of_chip(model_chip).is_some_and(|row| {
                crate::model::find(row).is_some_and(|m| m.vicii == vicii)
            });
            // The saved chip runs only where its row runs here; otherwise the model stays.
            let runs = |chip: u8| {
                model_of_chip(chip).and_then(crate::model::find).is_some_and(|m| m.refusal().is_none())
            };
            let k = Kawari::power_on_with(model_chip, eeprom, flash, |saved| {
                if four && runs(saved) {
                    saved
                } else {
                    model_chip
                }
            });
            if k.chip != model_chip {
                let row = model_of_chip(k.chip).and_then(crate::model::find).ok_or("no model row for the chip")?;
                self.switch_model(row)?;
            }
            self.kawari = Some(Box::new(k));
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
        match self.kawari.as_deref_mut() {
            Some(k) => {
                self.vic.kawari_dma.hit = false;
                k.clk = self.c64_core.clk;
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

    /// The co-processor as a monitor device shows it, `None` with Kawari off.
    pub fn kawari_coproc_status(&self) -> Option<CoprocStatus> {
        self.kawari.as_deref().map(|k| k.coproc_status())
    }

    /// Spec 927 §5.10 — install (`Some`) or remove (`None`) the co-processor's debug state
    /// for an advance; a removed one comes back with what it collected. `Err` with Kawari
    /// off.
    pub fn kawari_coproc_debug(&mut self, d: Option<CoprocDebug>) -> Result<Option<CoprocDebug>, String> {
        let k = self.kawari.as_deref_mut().ok_or("Kawari is off")?;
        k.clear_debug_attention();
        Ok(k.coproc_debug_swap(d))
    }

    /// Replay the clocks a frozen co-processor owes; `true` when it reached the installed
    /// stop again inside them (the C64 does not move). `false` with Kawari off.
    pub fn kawari_coproc_catch_up(&mut self) -> bool {
        self.kawari.as_deref_mut().is_some_and(|k| {
            k.clk = self.c64_core.clk;
            k.coproc_catch_up()
        })
    }

    /// A monitor register set (see [`CoprocSet`]).
    pub fn kawari_coproc_set(&mut self, set: CoprocSet) -> Result<(), String> {
        self.kawari.as_deref_mut().ok_or("Kawari is off")?.coproc_set(set)
    }

    /// The co-processor's last `n` instructions, oldest first (empty with Kawari off).
    pub fn kawari_coproc_history(&self, n: usize) -> Vec<crate::CpuHistEntry> {
        let mut out = Vec::new();
        if let Some(k) = self.kawari.as_deref() {
            k.coproc_history(n, &mut out);
        }
        out
    }

    /// The co-processor's instructions completed in the C64 cycles `lo..=hi`, oldest first.
    pub fn kawari_coproc_history_window(&self, lo: u64, hi: u64) -> Vec<crate::CpuHistEntry> {
        let mut out = Vec::new();
        if let Some(k) = self.kawari.as_deref() {
            k.coproc_history_window(lo, hi, &mut out);
        }
        out
    }

    /// The C64 cycles the co-processor's history ring covers, `None` when it is empty.
    pub fn kawari_coproc_history_span(&self) -> Option<(u64, u64)> {
        self.kawari.as_deref().and_then(|k| k.coproc_history_span())
    }

    /// The writers of a VRAM byte the delta ring still holds, newest first: the C64
    /// instruction in flight, the bytes, the source, and for the co-processor the
    /// instruction that stored it.
    pub fn kawari_who_wrote_vram(&self, addr: u16, limit: usize) -> Vec<VramWriter> {
        let Some(k) = self.kawari.as_deref() else { return Vec::new() };
        self.delta_ring
            .who_wrote_vram(addr, limit)
            .into_iter()
            .map(|(e, w, code)| {
                let source = VramSource::from_code(code);
                // The store landed inside this C64 instruction: its cycles run from the
                // entry's stamp to at most a stolen line past it.
                let coproc_pc = (source == Some(VramSource::Coproc))
                    .then(|| k.coproc_store_for(w.addr, w.old_value, w.new_value, e.cycle, e.cycle + 128))
                    .flatten()
                    .map(|s| s.pc);
                VramWriter {
                    c64_pc: e.pc,
                    cycle: e.cycle,
                    addr: w.addr,
                    old_value: w.old_value,
                    new_value: w.new_value,
                    source,
                    coproc_pc,
                }
            })
            .collect()
    }

    /// The settings EEPROM's 2 KiB, `None` with Kawari off.
    pub fn kawari_eeprom_image(&self) -> Option<&[u8]> {
        self.kawari.as_deref().map(|k| k.eeprom_image())
    }

    /// The bitstream flash's 2 MiB, `None` with Kawari off.
    pub fn kawari_flash_image(&self) -> Option<&[u8]> {
        self.kawari.as_deref().map(|k| k.flash_image())
    }

    /// Load a persisted EEPROM image into the running Kawari (clean afterwards). It is
    /// read at the next Kawari power-on or C64 reset; to power on with it, pass it to
    /// [`set_kawari_with`](Self::set_kawari_with). Refused with Kawari off.
    pub fn kawari_load_eeprom(&mut self, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() > M95160_SIZE {
            return Err(format!("a Kawari EEPROM image is {M95160_SIZE} bytes, not {}", bytes.len()));
        }
        self.kawari.as_deref_mut().ok_or("Kawari is off")?.load_eeprom_image(bytes);
        Ok(())
    }

    /// Load a persisted flash image into the running Kawari (clean afterwards). Refused
    /// with Kawari off.
    pub fn kawari_load_flash(&mut self, bytes: &[u8]) -> Result<(), String> {
        let k = self.kawari.as_deref_mut().ok_or("Kawari is off")?;
        let size = SpiFlashType::W25q16jv.size() as usize;
        if bytes.len() > size {
            return Err(format!("a Kawari flash image is {size} bytes, not {}", bytes.len()));
        }
        k.load_flash_image(bytes);
        Ok(())
    }

    /// `(eeprom, flash)` changed since loaded or last cleared, `None` with Kawari off.
    pub fn kawari_images_dirty(&self) -> Option<(bool, bool)> {
        self.kawari.as_deref().map(|k| k.images_dirty())
    }

    /// A monotonic write count over both images, `None` with Kawari off.
    pub fn kawari_writable_generation(&self) -> Option<u64> {
        self.kawari.as_deref().map(|k| k.writable_generation())
    }

    /// The host has written both images back.
    pub fn kawari_clear_dirty(&mut self) {
        if let Some(k) = self.kawari.as_deref_mut() {
            k.clear_dirty();
        }
    }
}

/// The TRX64 row of a Kawari chip model (`$1F` / `chip`): the four discrete-board rows
/// whose VIC is that chip.
pub fn model_of_chip(chip: u8) -> Option<&'static str> {
    match chip {
        0 => Some("c64-ntsc"),
        1 => Some("c64-pal"),
        2 => Some("c64-old-ntsc"),
        3 => Some("c64-old-pal"),
        _ => None,
    }
}
