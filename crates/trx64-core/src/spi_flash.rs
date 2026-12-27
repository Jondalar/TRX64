//! spi_flash.rs — serial (SPI) flash device, as used by the GMod4 cartridge.
//!
//! Port of VICE's `src/core/spi-flash.c` (trunk) **plus** the extensions in the GMod4
//! patch: the `flash_types[]` identity table, the `$90` READ_ID command, and the ESMT
//! quirk of repeating the ID bytes. Reference: <http://wiki.icomp.de/wiki/GMod4>.
//!
//! WHY THIS EXISTS: our other cartridges use `Flash040`, which models a *parallel* flash
//! (`$AAA/$555` unlock sequences, DQ status polling, erase alarms). An SPI flash is a
//! different device class entirely — the host bit-bangs CS / CLK / DI and reads DO, one
//! bit per clock edge, and command + address + data all arrive through that one wire.
//! It is its own module, not part of the GMod4 mapper, because it is a device of its own.
//!
//! DIFFERENCE FROM THE C: VICE keeps this state in file-level statics, so one process has
//! exactly one SPI flash. Here it is a plain struct owned by the mapper — same behaviour,
//! but a machine can hold more than one and snapshots serialise it with the cart.
//!
//! The command set is deliberately the same small one VICE implements: enough for the
//! vendor's own example programs (identify / read / write / erase), not a complete SPI
//! flash. Unknown commands are ignored rather than guessed at — see `unknown_commands`.
//!
//! `SpiFlashType::W25q16jv` (Spec 927, the Kawari's 2 MiB bitstream flash) is the exception to
//! "small command set": it runs its own line-level engine at the end of this file, and the
//! GMod4 types never touch it.

/// Flash device identities (`flash_types[]` in the GMod4 patch). The order matters only
/// for readability here; unlike the C we key off the enum, not an index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpiFlashType {
    /// EN25QH16A (ESMT), 2 MiB.
    En25qh16a,
    /// EN25QH32A (ESMT), 4 MiB.
    En25qh32a,
    /// EN25QH64A (ESMT) — GMod4, 8 MiB.
    En25qh64a,
    /// EN25QH128A (ESMT) — GMod4, 16 MiB.
    En25qh128a,
    /// W25Q64CV (Winbond) — GMod4, 8 MiB.
    W25q64cv,
    /// ZD25Q32C (Zetta) — GMod4, 4 MiB.
    Zd25q32c,
    /// ZD25Q64B (Zetta) — GMod4, 8 MiB.
    Zd25q64b,
    /// ZD25Q128C (Zetta) — 16 MiB.
    Zd25q128c,
    /// W25Q16JV (Winbond), 2 MiB — the Kawari's bitstream flash (Spec 927). Unlike every
    /// type above it is NOT driven by the GMod4 command FSM: it has its own engine
    /// (`W25q16State`, below) with the real chip's write-enable gating, 4 KiB sector erase,
    /// status register and busy time. Identity: the VICE Kawari fork's
    /// `SPI_FLASH_MID/DID/JEDEC_TYPE/JEDEC_CAP` (`vicii-mem.c`).
    W25q16jv,
}

/// The four identity bytes a device answers with (`flash_types_t`).
#[derive(Clone, Copy)]
pub struct SpiFlashIdent {
    pub manufacturer_id: u8,
    pub device_id: u8,
    pub memory_type: u8,
    pub memory_capacity: u8,
}

impl SpiFlashType {
    /// `flash_types[]` verbatim from the patch.
    pub fn ident(self) -> SpiFlashIdent {
        let (m, d, t, c) = match self {
            SpiFlashType::En25qh16a => (0x1c, 0x14, 0x70, 0x15),
            SpiFlashType::En25qh32a => (0x1c, 0x15, 0x70, 0x16),
            SpiFlashType::En25qh64a => (0x1c, 0x16, 0x70, 0x17),
            SpiFlashType::En25qh128a => (0x1c, 0x17, 0x70, 0x18),
            SpiFlashType::W25q64cv => (0xef, 0x16, 0x40, 0x17),
            SpiFlashType::Zd25q32c => (0xba, 0x15, 0x60, 0x16),
            SpiFlashType::Zd25q64b => (0xba, 0x16, 0x32, 0x17),
            SpiFlashType::Zd25q128c => (0xba, 0x17, 0x40, 0x18),
            SpiFlashType::W25q16jv => (0xef, 0x14, 0x40, 0x15),
        };
        SpiFlashIdent { manufacturer_id: m, device_id: d, memory_type: t, memory_capacity: c }
    }

    /// Capacity in bytes, derived from the capacity ID exactly as `spi_flash_set_image`
    /// does (`0x15`→2 MiB … `0x18`→16 MiB).
    pub fn size(self) -> u32 {
        match self.ident().memory_capacity {
            0x15 => 2 * 1024 * 1024,
            0x16 => 4 * 1024 * 1024,
            0x17 => 8 * 1024 * 1024,
            _ => 16 * 1024 * 1024,
        }
    }

    /// ESMT parts keep re-sending the ID bytes while CS stays low; the others stop after
    /// one round. (`if (flash_types[..].manufacturer_id == 0x1c)` in the patch.)
    fn repeats_id(self) -> bool {
        self.ident().manufacturer_id == 0x1c
    }
}

// Command opcodes (`FLASH_CMD_*`). `$66`/`$99` (reset enable/reset) and `$ff` (disable
// QPI) appear in the vendor's headers but are not implemented upstream either.
const CMD_PAGE_PROGRAM: u32 = 0x02;
const CMD_READ_DATA: u32 = 0x03;
const CMD_READ_STATUS: u32 = 0x05;
const CMD_WRITE_ENABLE: u32 = 0x06;
const CMD_BLOCK_ERASE: u32 = 0xd8; // 64 KiB blocks
const CMD_READ_ID: u32 = 0x90;
const CMD_REMS: u32 = 0x9f; // JEDEC ID

/// `STATUSBUSY` in the C — used as a sentinel "no command pending", not as a real opcode.
const STATUS_BUSY: u32 = 0;

/// One SPI flash device, bit-banged over CS / CLK / DI / DO.
#[derive(Clone)]
pub struct SpiFlash {
    data: Vec<u8>,
    size: u32,
    flash_type: SpiFlashType,

    cs: u8,    // chip select, ACTIVE LOW (1 = deselected)
    clock: u8, // last clock level, for edge detection
    data_in: u8,
    data_out: u8,

    input_shiftreg: u32,
    input_count: u32,
    output_shiftreg: u32,
    output_count: u32,

    command: u32,
    addr: u32,

    write_enable_status: u8,
    ready_busy_status: u8,

    /// Set once the image has been programmed or erased, so a caller can decide whether
    /// the backing file needs writing back.
    dirty: bool,
    /// Counts the programs and erases, for the write-back debounce.
    generation: u64,
    /// Opcodes seen that we do not implement. VICE logs and drops them; we count them so a
    /// test can assert the vendor examples never hit this path.
    pub unknown_commands: u32,

    /// The W25Q16JV engine's state. Dormant (never read or written) for every other type,
    /// so the GMod4 types behave exactly as before.
    w25: W25q16State,
}

impl std::fmt::Debug for SpiFlash {
    /// The image is 2..16 MiB: only the type and the bookkeeping are printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpiFlash")
            .field("flash_type", &self.flash_type)
            .field("dirty", &self.dirty)
            .field("unknown_commands", &self.unknown_commands)
            .finish_non_exhaustive()
    }
}

impl SpiFlash {
    /// `spi_flash_set_image` — the image is padded/truncated to the device's capacity so
    /// the `addr & (size - 1)` masking below is always in bounds.
    pub fn new(mut data: Vec<u8>, flash_type: SpiFlashType) -> Self {
        let size = flash_type.size();
        data.resize(size as usize, 0xff);
        SpiFlash {
            data,
            size,
            flash_type,
            cs: 1,
            clock: 0,
            data_in: 0,
            data_out: 0,
            input_shiftreg: 0,
            input_count: 0,
            output_shiftreg: 0,
            output_count: 0,
            command: STATUS_BUSY,
            addr: 0,
            write_enable_status: 0,
            ready_busy_status: 1,
            dirty: false,
            generation: 0,
            unknown_commands: 0,
            w25: W25q16State::new(),
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
    /// Monotonic count of programs and erases (the debounce of the write-back).
    pub fn writable_generation(&self) -> u64 {
        self.generation
    }
    fn mark_written(&mut self) {
        self.dirty = true;
        self.generation += 1;
    }
    pub fn image(&self) -> &[u8] {
        &self.data
    }
    /// Load a saved image back into the array: the data only, not the command state.
    pub fn load_data(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(self.data.len());
        self.data[..n].copy_from_slice(&bytes[..n]);
    }
    /// Overlay one byte of the stored image: a what-if patch that is neither a program
    /// nor an erase, so it leaves the command FSM and the dirty flag alone.
    pub fn overlay_poke(&mut self, offset: usize, byte: u8) {
        self.data[offset] = byte;
    }
    pub fn flash_type(&self) -> SpiFlashType {
        self.flash_type
    }

    /// `spi_flash_read_data` — the DO line, valid only while selected.
    pub fn read_data(&self) -> u8 {
        if self.is_w25() {
            return self.w25.lines.out();
        }
        if self.cs == 0 {
            self.data_out
        } else {
            0
        }
    }

    /// `spi_flash_write_data` — the DI line. Ignored while deselected.
    pub fn write_data(&mut self, value: u8) {
        if self.is_w25() {
            self.w25.di = value & 1;
            return;
        }
        if self.cs == 0 {
            self.data_in = value;
        }
    }

    /// `spi_flash_write_select`. CS is active low: 1→0 begins an instruction (both shift
    /// registers reset), 0→1 ends it and is where the deferred commands actually execute.
    pub fn write_select(&mut self, value: u8) {
        if self.is_w25() {
            let (clk, di) = (self.w25.lines.clk(), self.w25.di);
            self.w25_drive(value & 1, clk, di);
            return;
        }
        if self.cs == 1 && value == 0 {
            self.reset_input();
            self.reset_output();
        } else if self.cs == 0 && value == 1 {
            match self.command {
                CMD_REMS | CMD_READ_ID | CMD_READ_STATUS => {}
                CMD_BLOCK_ERASE => {
                    // The 64 KiB block is selected by the top address byte only.
                    let addr = (self.input_shiftreg & 0x00ff_0000) & (self.size - 1);
                    let end = (addr as usize + 0x1_0000).min(self.data.len());
                    self.data[addr as usize..end].fill(0xff);
                    self.addr = addr;
                    self.mark_written();
                    self.command = STATUS_BUSY;
                }
                CMD_WRITE_ENABLE => {
                    self.write_enable_status = 1;
                }
                CMD_PAGE_PROGRAM | CMD_READ_DATA => {
                    self.command = STATUS_BUSY;
                }
                _ => {
                    self.unknown_commands = self.unknown_commands.wrapping_add(1);
                }
            }
        }
        self.cs = value;
    }

    /// `spi_flash_write_clock` — everything happens on the RISING edge while selected:
    /// one bit is shifted in, the byte/word boundaries drive the command FSM, and finally
    /// one bit is shifted out onto DO.
    pub fn write_clock(&mut self, value: u8) {
        if self.is_w25() {
            let (sel, di) = (self.w25.lines.sel(), self.w25.di);
            self.w25_drive(sel, value & 1, di);
            return;
        }
        if self.cs == 0 && value == 1 && self.clock == 0 {
            self.shift_input();
            match self.input_count {
                8 => self.on_byte_1(),
                32 => self.on_byte_4(),
                _ => {} // 16 / 24 are address bytes; the C only logs them
            }
            self.shift_output();
        }
        self.clock = value;
    }

    /// First byte: either a data byte for an in-flight PROGRAM/READ, or the opcode.
    fn on_byte_1(&mut self) {
        match self.command {
            CMD_PAGE_PROGRAM => {
                self.addr &= self.size - 1;
                // Flash programming can only clear bits — hence AND, not assignment.
                // Erasing (which sets them back to 1) is the only way to raise a bit.
                self.data[self.addr as usize] &= self.input_shiftreg as u8;
                self.addr = self.addr.wrapping_add(1);
                self.mark_written();
                self.reset_input();
            }
            CMD_READ_DATA => {
                self.addr &= self.size - 1;
                self.output_shiftreg = (self.data[self.addr as usize] as u32) << 24;
                self.output_count = 8;
                self.addr = self.addr.wrapping_add(1);
                self.reset_input();
            }
            _ => match self.input_shiftreg {
                // JEDEC ID has no address phase: the first ID bit follows the opcode.
                CMD_REMS => self.start_cmd_9f(),
                CMD_READ_ID => self.command = CMD_READ_ID,
                CMD_READ_STATUS => {
                    self.command = CMD_READ_STATUS;
                    // Status is answerable without a deselect first.
                    self.output_shiftreg = 0x0100_0000;
                    self.output_count = 8;
                }
                CMD_BLOCK_ERASE => self.command = CMD_BLOCK_ERASE,
                CMD_WRITE_ENABLE => self.command = CMD_WRITE_ENABLE,
                CMD_PAGE_PROGRAM => self.command = CMD_PAGE_PROGRAM,
                CMD_READ_DATA => self.command = CMD_READ_DATA,
                _ => {
                    self.unknown_commands = self.unknown_commands.wrapping_add(1);
                    self.reset_input();
                }
            },
        }
    }

    /// Fourth byte: opcode + 24-bit address is complete — or, for the JEDEC ID, the
    /// three ID bytes are out.
    fn on_byte_4(&mut self) {
        match self.command {
            CMD_REMS => {
                if self.flash_type.repeats_id() {
                    // ESMT: start over so the host can keep clocking ID bytes out.
                    self.start_cmd_9f();
                    self.input_shiftreg = CMD_REMS;
                    self.input_count = 8;
                } else {
                    self.reset_input();
                }
            }
            CMD_READ_ID => {
                self.start_cmd_90();
                self.reset_input();
            }
            CMD_BLOCK_ERASE => { /* address is consumed at deselect */ }
            CMD_PAGE_PROGRAM => {
                self.addr = self.input_shiftreg & (self.size - 1);
                self.reset_input();
            }
            CMD_READ_DATA => {
                self.addr = self.input_shiftreg & (self.size - 1);
                self.output_shiftreg = (self.data[self.addr as usize] as u32) << 24;
                self.output_count = 8;
                self.addr = self.addr.wrapping_add(1);
                self.reset_input();
            }
            _ => {
                self.unknown_commands = self.unknown_commands.wrapping_add(1);
                self.reset_input();
            }
        }
    }

    /// `start_cmd_9f` — JEDEC ID: manufacturer, memory type, capacity.
    fn start_cmd_9f(&mut self) {
        let id = self.flash_type.ident();
        self.command = CMD_REMS;
        self.output_shiftreg = ((id.manufacturer_id as u32) << 24)
            | ((id.memory_type as u32) << 16)
            | ((id.memory_capacity as u32) << 8);
        self.output_count = 3 * 8;
    }

    /// `start_cmd_90` — READ_ID: manufacturer + device.
    fn start_cmd_90(&mut self) {
        let id = self.flash_type.ident();
        self.command = CMD_READ_ID;
        self.output_shiftreg =
            ((id.manufacturer_id as u32) << 24) | ((id.device_id as u32) << 16);
        self.output_count = 2 * 8;
    }

    fn reset_input(&mut self) {
        self.input_shiftreg = 0;
        self.input_count = 0;
    }
    fn reset_output(&mut self) {
        self.output_shiftreg = 0;
        self.output_count = 0;
    }
    fn shift_input(&mut self) {
        self.input_shiftreg = (self.input_shiftreg << 1) | (self.data_in as u32 & 1);
        self.input_count += 1;
    }
    fn shift_output(&mut self) {
        if self.output_count > 0 {
            self.data_out = ((self.output_shiftreg >> 31) & 1) as u8;
            self.output_shiftreg <<= 1;
            self.output_count -= 1;
        } else {
            self.data_out = 0;
        }
    }

    /// Serialisable state (everything except the image, which the cart snapshot carries).
    pub fn snap_state(&self) -> SpiFlashSnapState {
        SpiFlashSnapState {
            cs: self.cs,
            clock: self.clock,
            data_in: self.data_in,
            data_out: self.data_out,
            input_shiftreg: self.input_shiftreg,
            input_count: self.input_count,
            output_shiftreg: self.output_shiftreg,
            output_count: self.output_count,
            command: self.command,
            addr: self.addr,
            write_enable_status: self.write_enable_status,
            ready_busy_status: self.ready_busy_status,
            dirty: self.dirty,
        }
    }

    pub fn restore_snap_state(&mut self, s: &SpiFlashSnapState) {
        self.cs = s.cs;
        self.clock = s.clock;
        self.data_in = s.data_in;
        self.data_out = s.data_out;
        self.input_shiftreg = s.input_shiftreg;
        self.input_count = s.input_count;
        self.output_shiftreg = s.output_shiftreg;
        self.output_count = s.output_count;
        self.command = s.command;
        self.addr = s.addr;
        self.write_enable_status = s.write_enable_status;
        self.ready_busy_status = s.ready_busy_status;
        self.dirty = s.dirty;
    }
}

/// The SPI FSM state a snapshot must carry (VICE's `EN25QH128A` snapshot module).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpiFlashSnapState {
    pub cs: u8,
    pub clock: u8,
    pub data_in: u8,
    pub data_out: u8,
    pub input_shiftreg: u32,
    pub input_count: u32,
    pub output_shiftreg: u32,
    pub output_count: u32,
    pub command: u32,
    pub addr: u32,
    pub write_enable_status: u8,
    pub ready_busy_status: u8,
    pub dirty: bool,
}

// ───────────────────────────── Spec 927: Kawari's SPI devices ─────────────────────────────
//
// Everything below serves the W25Q16JV (and `m95160.rs`). It is a line-level model of the
// real parts, ported from the VICE Kawari fork (`src/viciisc/vicii-mem.c`, "SPI FLASH
// EMULATION"), which drives the same chips the way Kawari's RTL and Randy Rossi's updater
// (`disks/util/common/flash.c`) do: SPI mode 3, DI sampled on the RISING edge, the next DO
// bit shifted out on the FALLING edge, MSB first. The GMod4 engine above samples differently
// (see its test helper) and is left alone.

/// One SPI device's line level state: select (active low), clock edge detection, the input
/// shifter, and the output shifter driving DO. Shared by the W25Q16JV and the M95160.
/// Port of `spi_dev_t` + `spi_dev_set_lines` in the fork.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpiLines {
    sel: u8, // 1 = deselected
    clk: u8,
    in_shift: u8,
    in_bits: u8,
    out_shift: u8,
    out_active: bool,
    out: u8, // DO
}

/// What one change of the lines completed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpiEvent {
    None,
    /// Eight bits were clocked in.
    Byte(u8),
    /// CS went high. `aligned` = it happened on a byte boundary (the real chips execute
    /// a program/erase/write only then).
    Deselect { aligned: bool },
}

impl SpiLines {
    /// Idle: deselected, clock high (mode 3), DO released (reads 0, `SPI_DO_IDLE`).
    pub const fn new() -> Self {
        SpiLines { sel: 1, clk: 1, in_shift: 0, in_bits: 0, out_shift: 0, out_active: false, out: 0 }
    }
    pub fn sel(&self) -> u8 {
        self.sel
    }
    pub fn clk(&self) -> u8 {
        self.clk
    }
    /// DO as the host sees it. 0 while not driven.
    pub fn out(&self) -> u8 {
        self.out
    }
    /// The line state as 7 bytes, for a checkpoint (spec 927 B3).
    pub fn to_bytes(&self) -> [u8; 7] {
        [self.sel, self.clk, self.in_shift, self.in_bits, self.out_shift, self.out_active as u8, self.out]
    }
    /// Inverse of [`to_bytes`](Self::to_bytes); `None` for a wrong length.
    pub fn from_bytes(b: &[u8]) -> Option<SpiLines> {
        if b.len() != 7 || b[3] > 7 {
            return None;
        }
        Some(SpiLines {
            sel: b[0] & 1,
            clk: b[1] & 1,
            in_shift: b[2],
            in_bits: b[3],
            out_shift: b[4],
            out_active: b[5] != 0,
            out: b[6] & 1,
        })
    }
    /// Queue the byte to clock out; its first bit appears on the next falling edge.
    pub fn set_out(&mut self, value: u8) {
        self.out_shift = value;
        self.out_active = true;
    }
    /// New levels of CS / CLK / DI. A select change is handled alone (a clock edge in the
    /// same write is not seen), exactly as the fork's if/else chain.
    pub fn drive(&mut self, sel: u8, clk: u8, di: u8) -> SpiEvent {
        let (sel, clk, di) = (sel & 1, clk & 1, di & 1);
        let mut ev = SpiEvent::None;
        if sel == 1 {
            if self.sel == 0 {
                ev = SpiEvent::Deselect { aligned: self.in_bits == 0 };
                self.in_bits = 0;
                self.out_active = false;
                self.out = 0;
            }
        } else if self.sel == 1 {
            self.in_bits = 0;
            self.out_active = false;
            self.out = 0;
        } else if clk == 1 && self.clk == 0 {
            self.in_shift = (self.in_shift << 1) | di;
            self.in_bits += 1;
            if self.in_bits == 8 {
                self.in_bits = 0;
                ev = SpiEvent::Byte(self.in_shift);
            }
        } else if clk == 0 && self.clk == 1 {
            if self.out_active {
                self.out = (self.out_shift >> 7) & 1;
                self.out_shift <<= 1;
            } else {
                self.out = 0;
            }
        }
        self.sel = sel;
        self.clk = clk;
        ev
    }
}

impl Default for SpiLines {
    fn default() -> Self {
        Self::new()
    }
}

// W25Q16JV opcodes — the set Kawari's RTL (`registers_flash.vi`: $06, $02, $05, $03), the
// fork and the updater (`flash.h`/`flash.c`: $03 $06 $05 $20 $02 $90, reset $66/$99) use.
// Anything else is ignored and counted in `unknown_commands`.
const W25_PAGE_PROGRAM: u8 = 0x02;
const W25_READ: u8 = 0x03;
const W25_WRITE_DISABLE: u8 = 0x04;
const W25_READ_STATUS: u8 = 0x05;
const W25_WRITE_ENABLE: u8 = 0x06;
const W25_SECTOR_ERASE_4K: u8 = 0x20;
const W25_ENABLE_RESET: u8 = 0x66;
const W25_DEVICE_ID: u8 = 0x90;
const W25_RESET: u8 = 0x99;
const W25_JEDEC_ID: u8 = 0x9f;

const W25_CMD_NONE: i16 = -1;
const W25_CMD_IGNORED: i16 = -2;

const W25_PAGE: usize = 256;
const W25_SECTOR: usize = 4096;

/// How long the chip reports BUSY (status bit 0) after a page program, in C64 CPU cycles.
/// Source: the fork's `SPI_PROGRAM_BUSY_TICKS 1600` at 4 `do_flash()` ticks per CPU cycle
/// (`vicii-cycle.c`: two `do_flash()` per half cycle) = 400 cycles; the fork's comment names
/// the datasheet typical, 0.4 ms. The RTL has no timing of its own: it polls RDSR.
pub const W25_PROGRAM_BUSY_CYCLES: u32 = 400;
/// Sector (4 KiB) erase BUSY time in CPU cycles. Source: the fork's
/// `SPI_ERASE_BUSY_TICKS 180000` / 4 = 45 000 cycles (datasheet typical 45 ms).
pub const W25_SECTOR_ERASE_BUSY_CYCLES: u32 = 45_000;

/// The W25Q16JV's whole serial state (everything except the image). This IS the snapshot:
/// a command caught mid-way (address half in, page bytes buffered, busy countdown) resumes
/// from it. The image travels with the host's persisted file, like the GMod4's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct W25q16State {
    pub lines: SpiLines,
    /// DI level last written through `write_data` (the fork samples it at the rising edge).
    pub di: u8,
    pub cmd: i16,
    pub arg_count: u32,
    pub addr: u32,
    pub page_buf: [u8; W25_PAGE],
    pub page_count: u32,
    /// Write enable latch (status bit 1).
    pub wel: bool,
    /// The previous instruction was $66.
    pub reset_enabled: bool,
    /// Remaining BUSY time in CPU cycles; 0 = ready.
    pub busy_cycles: u32,
    pub dirty: bool,
}

impl W25q16State {
    fn new() -> Self {
        W25q16State {
            lines: SpiLines::new(),
            di: 0,
            cmd: W25_CMD_NONE,
            arg_count: 0,
            addr: 0,
            page_buf: [0xff; W25_PAGE],
            page_count: 0,
            wel: false,
            reset_enabled: false,
            busy_cycles: 0,
            dirty: false,
        }
    }

    /// The serial state as bytes (format version 1), for a checkpoint (spec 927 B3). The
    /// image and the dirty flag are not in it, nor the chip's program/erase count
    /// (`writable_generation`): they belong to the host's persisted file.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = vec![1u8];
        b.extend_from_slice(&self.lines.to_bytes());
        b.push(self.di);
        b.extend_from_slice(&self.cmd.to_le_bytes());
        b.extend_from_slice(&self.arg_count.to_le_bytes());
        b.extend_from_slice(&self.addr.to_le_bytes());
        b.extend_from_slice(&self.page_buf);
        b.extend_from_slice(&self.page_count.to_le_bytes());
        b.extend_from_slice(&[self.wel as u8, self.reset_enabled as u8]);
        b.extend_from_slice(&self.busy_cycles.to_le_bytes());
        b
    }

    /// Inverse of [`to_bytes`](Self::to_bytes); `None` for a wrong length or version.
    pub fn from_bytes(b: &[u8]) -> Option<W25q16State> {
        const LEN: usize = 1 + 7 + 1 + 2 + 4 + 4 + W25_PAGE + 4 + 2 + 4;
        if b.len() != LEN || b[0] != 1 {
            return None;
        }
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let mut s = W25q16State::new();
        s.lines = SpiLines::from_bytes(&b[1..8])?;
        s.di = b[8] & 1;
        s.cmd = i16::from_le_bytes([b[9], b[10]]);
        s.arg_count = u32_at(11);
        s.addr = u32_at(15);
        s.page_buf.copy_from_slice(&b[19..19 + W25_PAGE]);
        let p = 19 + W25_PAGE;
        s.page_count = u32_at(p);
        s.wel = b[p + 4] != 0;
        s.reset_enabled = b[p + 5] != 0;
        s.busy_cycles = u32_at(p + 6);
        Some(s)
    }
}

impl SpiFlash {
    fn is_w25(&self) -> bool {
        self.flash_type == SpiFlashType::W25q16jv
    }

    /// All three lines at once, as Kawari's `$D034` writes deliver them (CS, CLK, DI).
    /// For the W25Q16JV this is the fork's `spi_dev_set_lines`; for the GMod4 types it is
    /// the three existing line writes in the order select, data, clock.
    pub fn set_lines(&mut self, cs: u8, clk: u8, di: u8) {
        if self.is_w25() {
            self.w25.di = di & 1;
            self.w25_drive(cs & 1, clk & 1, di & 1);
        } else {
            self.write_select(cs);
            self.write_data(di);
            self.write_clock(clk);
        }
    }

    /// Let `cycles` C64 CPU cycles pass: counts a program/erase BUSY time down, and drops
    /// the write enable latch when it ends (the fork's `spi_flash_tick`). No effect on the
    /// GMod4 types, which never report busy.
    pub fn advance(&mut self, cycles: u64) {
        if !self.is_w25() {
            return;
        }
        let w = &mut self.w25;
        if w.busy_cycles > 0 {
            w.busy_cycles = (w.busy_cycles as u64).saturating_sub(cycles) as u32;
            if w.busy_cycles == 0 {
                w.wel = false;
            }
        }
    }

    /// Status register bit 0 (WIP) of the W25Q16JV.
    pub fn is_busy(&self) -> bool {
        self.is_w25() && self.w25.busy_cycles > 0
    }

    /// Replace the stored image (padded/truncated to the capacity) and mark it clean:
    /// this is loading the persisted file, not a program.
    pub fn load_image(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(self.data.len());
        self.data[..n].copy_from_slice(&bytes[..n]);
        self.data[n..].fill(0xff);
        self.dirty = false;
        self.w25.dirty = false;
    }

    /// The host has written the image back.
    pub fn clear_dirty(&mut self) {
        self.dirty = false;
        self.w25.dirty = false;
    }

    /// The W25Q16JV's serial state (mid-command included), without the image.
    pub fn w25_snapshot(&self) -> W25q16State {
        let mut s = self.w25.clone();
        s.dirty = self.dirty;
        s
    }

    pub fn w25_restore(&mut self, s: &W25q16State) {
        self.w25 = s.clone();
        self.dirty = s.dirty;
    }

    fn w25_status(&self) -> u8 {
        (self.w25.busy_cycles > 0) as u8 | ((self.w25.wel as u8) << 1)
    }

    fn w25_drive(&mut self, sel: u8, clk: u8, di: u8) {
        match self.w25.lines.drive(sel, clk, di) {
            SpiEvent::None => {}
            SpiEvent::Byte(b) => self.w25_byte_in(b),
            SpiEvent::Deselect { aligned } => self.w25_deselect(aligned),
        }
    }

    /// `spi_flash_byte_in` of the fork.
    fn w25_byte_in(&mut self, value: u8) {
        let mask = self.size - 1;
        if self.w25.cmd == W25_CMD_NONE {
            let busy = self.w25.busy_cycles > 0;
            let status = self.w25_status();
            let id = self.flash_type.ident();
            let w = &mut self.w25;
            w.cmd = value as i16;
            w.arg_count = 0;
            w.addr = 0;
            w.page_count = 0;
            // While programming/erasing the chip answers only RDSR and the reset pair.
            if busy && !matches!(value, W25_READ_STATUS | W25_ENABLE_RESET | W25_RESET) {
                w.cmd = W25_CMD_IGNORED;
                return;
            }
            match value {
                W25_READ_STATUS => w.lines.set_out(status),
                W25_JEDEC_ID => w.lines.set_out(id.manufacturer_id),
                W25_PAGE_PROGRAM => w.page_buf.fill(0xff),
                W25_READ | W25_WRITE_DISABLE | W25_WRITE_ENABLE | W25_SECTOR_ERASE_4K
                | W25_ENABLE_RESET | W25_DEVICE_ID | W25_RESET => {}
                _ => {
                    self.unknown_commands = self.unknown_commands.wrapping_add(1);
                    self.w25.cmd = W25_CMD_IGNORED;
                }
            }
            return;
        }

        self.w25.arg_count += 1;
        let n = self.w25.arg_count;
        let id = self.flash_type.ident();
        match self.w25.cmd {
            c if c == W25_READ as i16 => {
                if n <= 3 {
                    self.w25.addr = ((self.w25.addr << 8) | value as u32) & mask;
                }
                if n >= 3 {
                    let a = self.w25.addr;
                    self.w25.lines.set_out(self.data[a as usize]);
                    self.w25.addr = (a + 1) & mask;
                }
            }
            c if c == W25_READ_STATUS as i16 => {
                let st = self.w25_status();
                self.w25.lines.set_out(st);
            }
            c if c == W25_PAGE_PROGRAM as i16 => {
                if n <= 3 {
                    self.w25.addr = ((self.w25.addr << 8) | value as u32) & mask;
                } else {
                    // Data wraps within the 256-byte page.
                    let i = (self.w25.addr + self.w25.page_count) as usize & (W25_PAGE - 1);
                    self.w25.page_buf[i] = value;
                    self.w25.page_count += 1;
                }
            }
            c if c == W25_SECTOR_ERASE_4K as i16 => {
                if n <= 3 {
                    self.w25.addr = ((self.w25.addr << 8) | value as u32) & mask;
                }
            }
            c if c == W25_DEVICE_ID as i16 => {
                if n <= 3 {
                    self.w25.addr = ((self.w25.addr << 8) | value as u32) & mask;
                }
                // Address 0 gives MID then DID, address 1 DID then MID.
                if n >= 3 {
                    let odd = (n - 3 + self.w25.addr) & 1 != 0;
                    self.w25.lines.set_out(if odd { id.device_id } else { id.manufacturer_id });
                }
            }
            c if c == W25_JEDEC_ID as i16 => {
                self.w25.lines.set_out(match n {
                    1 => id.memory_type,
                    2 => id.memory_capacity,
                    _ => 0,
                });
            }
            _ => {}
        }
    }

    /// `spi_flash_deselect`: instructions that change the chip run now, and only if CS rose
    /// on a byte boundary.
    fn w25_deselect(&mut self, aligned: bool) {
        let cmd = if aligned { self.w25.cmd } else { W25_CMD_IGNORED };
        let reset_was_enabled = self.w25.reset_enabled;
        self.w25.reset_enabled = false;
        let mask = self.size - 1;
        let n = self.w25.arg_count;
        match cmd {
            c if c == W25_WRITE_ENABLE as i16 => {
                if n == 0 {
                    self.w25.wel = true;
                }
            }
            c if c == W25_WRITE_DISABLE as i16 => {
                if n == 0 {
                    self.w25.wel = false;
                }
            }
            c if c == W25_PAGE_PROGRAM as i16 => {
                // A write without the latch is ignored (the fork warns).
                if n > 3 && self.w25.wel {
                    let base = (self.w25.addr & mask & !(W25_PAGE as u32 - 1)) as usize;
                    // Programming can only clear bits.
                    for i in 0..W25_PAGE {
                        self.data[base + i] &= self.w25.page_buf[i];
                    }
                    self.mark_written();
                    self.w25.busy_cycles = W25_PROGRAM_BUSY_CYCLES;
                }
            }
            c if c == W25_SECTOR_ERASE_4K as i16 => {
                if n == 3 && self.w25.wel {
                    let base = (self.w25.addr & mask & !(W25_SECTOR as u32 - 1)) as usize;
                    self.data[base..base + W25_SECTOR].fill(0xff);
                    self.mark_written();
                    self.w25.busy_cycles = W25_SECTOR_ERASE_BUSY_CYCLES;
                }
            }
            c if c == W25_ENABLE_RESET as i16 => {
                if n == 0 {
                    self.w25.reset_enabled = true;
                }
            }
            c if c == W25_RESET as i16 => {
                // Only valid right after $66.
                if n == 0 && reset_was_enabled {
                    self.w25.wel = false;
                    self.w25.busy_cycles = 0;
                }
            }
            _ => {}
        }
        self.w25.cmd = W25_CMD_NONE;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clock one byte in, MSB first, and collect the byte shifted out alongside it.
    ///
    /// The phase here is not arbitrary — it mirrors the vendor's own `spi_read_byte`
    /// (`lib/gmod4.asm`), which comments *"the flash shifts out a bit on the falling edge
    /// of CLK"* and does **clock 1→0, read the bit, clock 0→1**. The device only acts on
    /// the rising edge, so the bit the host samples is the one placed on DO by the
    /// PREVIOUS rising edge. A consequence worth knowing: the first data bit of a read
    /// appears during the last clock of the *address* phase, not the first clock of the
    /// data phase. Sampling after the rising edge instead reads everything shifted by one.
    fn xfer(f: &mut SpiFlash, byte: u8) -> u8 {
        let mut out = 0u8;
        for i in (0..8).rev() {
            f.write_clock(0);
            out = (out << 1) | f.read_data();
            f.write_data((byte >> i) & 1);
            f.write_clock(1);
        }
        out
    }

    fn dev(t: SpiFlashType) -> SpiFlash {
        SpiFlash::new(vec![0xff; t.size() as usize], t)
    }

    #[test]
    fn jedec_id_matches_the_datasheet_triplet() {
        // $9F returns manufacturer / memory type / capacity. Checked for one part of each
        // vendor, because the GMod4 board ships with several.
        for (t, want) in [
            (SpiFlashType::W25q64cv, [0xef, 0x40, 0x17]),
            (SpiFlashType::En25qh64a, [0x1c, 0x70, 0x17]),
            (SpiFlashType::Zd25q64b, [0xba, 0x32, 0x17]),
        ] {
            let mut f = dev(t);
            f.write_select(0);
            xfer(&mut f, 0x9f); // no address phase: the ID follows the opcode directly
            let got = [xfer(&mut f, 0), xfer(&mut f, 0), xfer(&mut f, 0)];
            assert_eq!(got, want, "JEDEC ID for {t:?}");
            f.write_select(1);
        }
    }

    #[test]
    fn read_id_returns_manufacturer_and_device() {
        let mut f = dev(SpiFlashType::W25q64cv);
        f.write_select(0);
        xfer(&mut f, 0x90);
        xfer(&mut f, 0);
        xfer(&mut f, 0);
        xfer(&mut f, 0);
        assert_eq!([xfer(&mut f, 0), xfer(&mut f, 0)], [0xef, 0x16]);
        f.write_select(1);
    }

    #[test]
    fn read_data_streams_consecutive_bytes() {
        let mut f = dev(SpiFlashType::W25q64cv);
        f.data[0x1234] = 0xa5;
        f.data[0x1235] = 0x5a;
        f.write_select(0);
        xfer(&mut f, 0x03);
        xfer(&mut f, 0x00);
        xfer(&mut f, 0x12);
        xfer(&mut f, 0x34);
        assert_eq!(xfer(&mut f, 0), 0xa5);
        assert_eq!(xfer(&mut f, 0), 0x5a, "address auto-increments");
        f.write_select(1);
    }

    #[test]
    fn page_program_only_clears_bits() {
        // Flash cannot raise a bit — programming ANDs. This is the single most
        // consequential detail in the whole device: a port that assigns instead of
        // ANDing looks right until software programs the same page twice.
        let mut f = dev(SpiFlashType::W25q64cv);
        f.data[0x40] = 0b1111_0000;
        f.write_select(0);
        xfer(&mut f, 0x02);
        xfer(&mut f, 0x00);
        xfer(&mut f, 0x00);
        xfer(&mut f, 0x40);
        xfer(&mut f, 0b1010_1010);
        f.write_select(1);
        assert_eq!(f.data[0x40], 0b1010_0000);
        assert!(f.is_dirty());
    }

    #[test]
    fn block_erase_clears_64k_back_to_ff() {
        let mut f = dev(SpiFlashType::W25q64cv);
        f.data[0x2_0000] = 0x00;
        f.data[0x2_ffff] = 0x00;
        f.data[0x3_0000] = 0x00; // the next block must survive
        f.write_select(0);
        xfer(&mut f, 0xd8);
        xfer(&mut f, 0x02);
        xfer(&mut f, 0x00);
        xfer(&mut f, 0x00);
        f.write_select(1);
        assert_eq!(f.data[0x2_0000], 0xff);
        assert_eq!(f.data[0x2_ffff], 0xff);
        assert_eq!(f.data[0x3_0000], 0x00, "erase must not run past its 64 KiB block");
    }

    #[test]
    fn esmt_parts_repeat_the_id_others_do_not() {
        // ESMT keeps streaming the triplet while CS stays low; Winbond stops.
        let mut esmt = dev(SpiFlashType::En25qh64a);
        esmt.write_select(0);
        xfer(&mut esmt, 0x9f);
        let first = [xfer(&mut esmt, 0), xfer(&mut esmt, 0), xfer(&mut esmt, 0)];
        let second = [xfer(&mut esmt, 0), xfer(&mut esmt, 0), xfer(&mut esmt, 0)];
        assert_eq!(first, [0x1c, 0x70, 0x17]);
        assert_eq!(first, second, "ESMT repeats");

        let mut wb = dev(SpiFlashType::W25q64cv);
        wb.write_select(0);
        xfer(&mut wb, 0x9f);
        let first = [xfer(&mut wb, 0), xfer(&mut wb, 0), xfer(&mut wb, 0)];
        let second = [xfer(&mut wb, 0), xfer(&mut wb, 0), xfer(&mut wb, 0)];
        assert_eq!(first, [0xef, 0x40, 0x17]);
        assert_ne!(first, second, "Winbond stops after one round");
    }

    #[test]
    fn deselected_device_drives_nothing() {
        let mut f = dev(SpiFlashType::W25q64cv);
        assert_eq!(f.read_data(), 0, "DO is released while CS is high");
        f.write_data(1);
        f.write_clock(1);
        assert_eq!(f.input_count, 0, "clocks are ignored while deselected");
    }

    #[test]
    fn sizes_follow_the_capacity_id() {
        assert_eq!(SpiFlashType::En25qh16a.size(), 2 * 1024 * 1024);
        assert_eq!(SpiFlashType::Zd25q32c.size(), 4 * 1024 * 1024);
        assert_eq!(SpiFlashType::W25q64cv.size(), 8 * 1024 * 1024);
        assert_eq!(SpiFlashType::Zd25q128c.size(), 16 * 1024 * 1024);
    }

    #[test]
    fn snapshot_state_round_trips() {
        let mut f = dev(SpiFlashType::W25q64cv);
        f.write_select(0);
        xfer(&mut f, 0x03);
        xfer(&mut f, 0x00);
        xfer(&mut f, 0x00);
        xfer(&mut f, 0x10);
        let s = f.snap_state();
        let mut g = dev(SpiFlashType::W25q64cv);
        g.restore_snap_state(&s);
        assert_eq!(g.snap_state(), s);
        assert_eq!(g.addr, f.addr, "an in-flight read must resume at the same address");
    }
}
