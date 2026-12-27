//! m95160.rs — ST M95160 2 KiB SPI EEPROM, the settings chip of the Kawari VIC-II (Spec 927).
//!
//! Source of the model: the VICE Kawari fork, `src/viciisc/vicii-mem.c` ("EEPROM", M95160-D:
//! 2048 bytes, 32-byte pages, 16-bit address, lockable 32-byte identification page). The
//! RTL drives it from `registers_eeprom.vi` (READ `$03`, WREN `$06`, WRITE `$02`, RDSR `$05`)
//! and from `$D034` bit-banging; Randy Rossi's tools (`disks/util/common/flash.c`) add `$83`
//! (READ ID, lock status) and byte reads/writes. Same line discipline as the W25Q16JV in
//! `spi_flash.rs`: SPI mode 3, DI sampled on the rising edge, DO shifted on the falling edge.
//!
//! Interface for the host: `set_lines(cs, clk, di)` (or the three single-line writes),
//! `read_data()` for DO, `advance(cycles)` for the write cycle time.
//!
//! IMAGE / FACTORY CONTENT: a fresh chip holds 2048 × `$FF` (the fork's `memset(…, 0xff)`;
//! also what the real part ships with). Kawari treats it as "no settings": the RTL restores
//! settings only if EEPROM addresses `$00..$03` hold the magic `V I C 2` (86 73 67 50), and
//! without it it only picks the chip model from the external standard switch
//! (`registers_eeprom.vi`: `magic != 4 && rst`). Writing the defaults (magic, display flags,
//! cfg version `$07`, per-chip palettes at `{bank, reg}` for banks 0..3) is the config
//! tool's job on a real board, and Kawari's later part applies them; this device just holds
//! bytes. Only 1 KiB is ever addressed by Kawari (`{6'b0, bank[1:0], reg[7:0]}`). The
//! identification page (`$20 $00 $0B`, then `$FF`), its lock and the status register's
//! protect bits are NOT part of the persisted image, as in the fork; they are in the snapshot.

use crate::spi_flash::{SpiEvent, SpiLines};

pub const M95160_SIZE: usize = 2048;
pub const M95160_PAGE: usize = 32;
const ADDR_MASK: u32 = (M95160_SIZE - 1) as u32;
/// Address bit that selects the lock status in READ ID / WRITE ID (A10).
const ID_A10: u32 = 0x400;

const CMD_WRITE_STATUS: u8 = 0x01;
const CMD_WRITE: u8 = 0x02;
const CMD_READ: u8 = 0x03;
const CMD_WRITE_DISABLE: u8 = 0x04;
const CMD_READ_STATUS: u8 = 0x05;
const CMD_WRITE_ENABLE: u8 = 0x06;
const CMD_WRITE_ID: u8 = 0x82;
const CMD_READ_ID: u8 = 0x83;

const CMD_NONE: i16 = -1;
const CMD_IGNORED: i16 = -2;

/// Status register bits kept by WRSR: SRWD (7), BP1, BP0 (3:2). Bit 0 = WIP, bit 1 = WEL.
const STATUS_MASK: u8 = 0x8c;
const STATUS_BP: u8 = 0x0c;

/// Write cycle time in C64 CPU cycles: the fork's `SPI_EEPROM_WRITE_BUSY_TICKS 16000` at
/// 4 `do_flash()` ticks per CPU cycle (`vicii-cycle.c`) = 4000 cycles, "about 4 ms" in the
/// fork's own comment. The RTL has no number: it polls RDSR bit 0 until it falls
/// (`EEPROM_WAIT`). Used for WRITE, WRSR and WRITE ID.
pub const M95160_WRITE_BUSY_CYCLES: u32 = 4000;

/// The chip. `Clone` + `PartialEq` make a snapshot a plain clone; the image is part of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct M95160 {
    mem: Vec<u8>,
    id_page: [u8; M95160_PAGE],
    id_locked: bool,
    /// SRWD, BP1, BP0 only.
    status: u8,
    wel: bool,
    busy_cycles: u32,

    lines: SpiLines,
    di: u8,
    cmd: i16,
    arg_count: u32,
    addr: u32,
    page_buf: [u8; M95160_PAGE],
    page_mask: u32,
    page_count: u32,

    dirty: bool,
    generation: u64,
    /// Opcodes seen that are not implemented (ignored, as the fork).
    pub unknown_commands: u32,
}

impl Default for M95160 {
    fn default() -> Self {
        Self::new()
    }
}

impl M95160 {
    /// A factory-fresh chip: every byte `$FF`, ID page `20 00 0B FF…`, not locked.
    pub fn new() -> Self {
        let mut id_page = [0xff; M95160_PAGE];
        id_page[0] = 0x20; // ST
        id_page[1] = 0x00; // SPI family
        id_page[2] = 0x0b; // 16 Kbit
        M95160 {
            mem: vec![0xff; M95160_SIZE],
            id_page,
            id_locked: false,
            status: 0,
            wel: false,
            busy_cycles: 0,
            lines: SpiLines::new(),
            di: 0,
            cmd: CMD_NONE,
            arg_count: 0,
            addr: 0,
            page_buf: [0xff; M95160_PAGE],
            page_mask: 0,
            page_count: 0,
            dirty: false,
            generation: 0,
            unknown_commands: 0,
        }
    }

    // ── image ────────────────────────────────────────────────────────────────────────────
    /// The 2 KiB array, for the host to write back.
    pub fn image(&self) -> &[u8] {
        &self.mem
    }
    /// Load a persisted image (short input is padded with `$FF`, long is cut). Marks it clean.
    pub fn load_image(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(M95160_SIZE);
        self.mem[..n].copy_from_slice(&bytes[..n]);
        self.mem[n..].fill(0xff);
        self.dirty = false;
    }
    /// A write cycle changed the array since the last load / `clear_dirty`.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }
    /// Monotonic mutation counter for an auto-persist debounce (as `M93c86`).
    pub fn writable_generation(&self) -> u64 {
        self.generation
    }

    // ── lines ────────────────────────────────────────────────────────────────────────────
    /// CS, CLK, DI at once (Kawari's `$D034` bits 3, 1, 2).
    pub fn set_lines(&mut self, cs: u8, clk: u8, di: u8) {
        self.di = di & 1;
        self.drive(cs & 1, clk & 1, di & 1);
    }
    pub fn write_select(&mut self, value: u8) {
        let (clk, di) = (self.lines.clk(), self.di);
        self.drive(value & 1, clk, di);
    }
    pub fn write_clock(&mut self, value: u8) {
        let (sel, di) = (self.lines.sel(), self.di);
        self.drive(sel, value & 1, di);
    }
    pub fn write_data(&mut self, value: u8) {
        self.di = value & 1;
    }
    /// DO. 0 while the chip is not driving it.
    pub fn read_data(&self) -> u8 {
        self.lines.out()
    }

    /// Let `cycles` C64 CPU cycles pass: the write cycle counts down, and the write enable
    /// latch drops when it ends (the fork's `spi_flash_tick`).
    pub fn advance(&mut self, cycles: u64) {
        if self.busy_cycles > 0 {
            self.busy_cycles = (self.busy_cycles as u64).saturating_sub(cycles) as u32;
            if self.busy_cycles == 0 {
                self.wel = false;
            }
        }
    }
    /// Status register bit 0 (WIP).
    pub fn is_busy(&self) -> bool {
        self.busy_cycles > 0
    }
    pub fn busy_cycles_left(&self) -> u32 {
        self.busy_cycles
    }

    // ── snapshot ─────────────────────────────────────────────────────────────────────────
    /// The complete state: array, ID page and lock, status, latch, busy countdown, the
    /// serial FSM with its half-received command and page buffer.
    pub fn snapshot_state(&self) -> M95160 {
        self.clone()
    }
    /// A restore replaces the array, so the persisted file no longer matches: dirty.
    pub fn restore_state(&mut self, s: &M95160) {
        *self = s.clone();
        self.dirty = true;
        self.generation += 1;
    }

    /// The complete state as bytes (format version 1) for a checkpoint: the array, the ID
    /// page and every serial register. The dirty flag and the generation are the host's
    /// bookkeeping and are not part of it (a restore goes through [`restore_state`]).
    ///
    /// [`restore_state`]: Self::restore_state
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(1 + M95160_SIZE + M95160_PAGE * 2 + 40);
        b.push(1u8);
        b.extend_from_slice(&self.mem);
        b.extend_from_slice(&self.id_page);
        b.extend_from_slice(&[self.id_locked as u8, self.status, self.wel as u8, self.di]);
        b.extend_from_slice(&self.busy_cycles.to_le_bytes());
        b.extend_from_slice(&self.lines.to_bytes());
        b.extend_from_slice(&self.cmd.to_le_bytes());
        b.extend_from_slice(&self.arg_count.to_le_bytes());
        b.extend_from_slice(&self.addr.to_le_bytes());
        b.extend_from_slice(&self.page_buf);
        b.extend_from_slice(&self.page_mask.to_le_bytes());
        b.extend_from_slice(&self.page_count.to_le_bytes());
        b.extend_from_slice(&self.unknown_commands.to_le_bytes());
        b
    }

    /// Inverse of [`to_bytes`](Self::to_bytes); `None` for a wrong length or version.
    /// The result is clean with generation 0.
    pub fn from_bytes(b: &[u8]) -> Option<M95160> {
        const LEN: usize = 1 + M95160_SIZE + M95160_PAGE + 4 + 4 + 7 + 2 + 4 + 4 + M95160_PAGE + 4 + 4 + 4;
        if b.len() != LEN || b[0] != 1 {
            return None;
        }
        let mut s = M95160::new();
        let mut p = 1;
        fn rd<'a>(b: &'a [u8], p: &mut usize, n: usize) -> &'a [u8] {
            let r = &b[*p..*p + n];
            *p += n;
            r
        }
        let mut take = |n: usize| rd(b, &mut p, n);
        s.mem.copy_from_slice(take(M95160_SIZE));
        s.id_page.copy_from_slice(take(M95160_PAGE));
        let f = take(4);
        (s.id_locked, s.status, s.wel, s.di) = (f[0] != 0, f[1], f[2] != 0, f[3] & 1);
        let u32_of = |x: &[u8]| u32::from_le_bytes([x[0], x[1], x[2], x[3]]);
        s.busy_cycles = u32_of(take(4));
        s.lines = SpiLines::from_bytes(take(7))?;
        let c = take(2);
        s.cmd = i16::from_le_bytes([c[0], c[1]]);
        s.arg_count = u32_of(take(4));
        s.addr = u32_of(take(4));
        s.page_buf.copy_from_slice(take(M95160_PAGE));
        s.page_mask = u32_of(take(4));
        s.page_count = u32_of(take(4));
        s.unknown_commands = u32_of(take(4));
        Some(s)
    }

    // ── internals ────────────────────────────────────────────────────────────────────────
    fn drive(&mut self, sel: u8, clk: u8, di: u8) {
        match self.lines.drive(sel, clk, di) {
            SpiEvent::None => {}
            SpiEvent::Byte(b) => self.byte_in(b),
            SpiEvent::Deselect { aligned } => self.deselect(aligned),
        }
    }

    fn read_status(&self) -> u8 {
        self.status | (self.busy_cycles > 0) as u8 | ((self.wel as u8) << 1)
    }

    /// Is `addr` in a block the BP bits protect? (upper quarter / half / all)
    fn protected(&self, addr: u32) -> bool {
        match self.status & STATUS_BP {
            0x04 => addr as usize >= M95160_SIZE - M95160_SIZE / 4,
            0x08 => addr as usize >= M95160_SIZE / 2,
            0x0c => true,
            _ => false,
        }
    }

    /// `spi_eeprom_byte_in` of the fork.
    fn byte_in(&mut self, value: u8) {
        if self.cmd == CMD_NONE {
            self.cmd = value as i16;
            self.arg_count = 0;
            self.addr = 0;
            self.page_count = 0;
            self.page_mask = 0;
            // While a write is in progress the chip answers only RDSR.
            if self.busy_cycles > 0 && value != CMD_READ_STATUS {
                self.cmd = CMD_IGNORED;
                return;
            }
            match value {
                CMD_READ_STATUS => {
                    let st = self.read_status();
                    self.lines.set_out(st);
                }
                CMD_WRITE_STATUS | CMD_WRITE | CMD_READ | CMD_WRITE_DISABLE | CMD_WRITE_ENABLE
                | CMD_WRITE_ID | CMD_READ_ID => {}
                _ => {
                    self.unknown_commands = self.unknown_commands.wrapping_add(1);
                    self.cmd = CMD_IGNORED;
                }
            }
            return;
        }

        self.arg_count += 1;
        let n = self.arg_count;
        match self.cmd {
            c if c == CMD_READ_STATUS as i16 => {
                // Repeats, live, for as long as it is clocked.
                let st = self.read_status();
                self.lines.set_out(st);
            }
            c if c == CMD_WRITE_STATUS as i16 => {
                if n == 1 {
                    self.page_buf[0] = value;
                }
            }
            c if c == CMD_READ as i16 => {
                if n <= 2 {
                    self.addr = (self.addr << 8) | value as u32;
                }
                // Once the address is in, every 8 clocks give the next byte; reads run
                // across pages and wrap at the end of the array.
                if n >= 2 {
                    let b = self.mem[(self.addr & ADDR_MASK) as usize];
                    self.lines.set_out(b);
                    self.addr = (self.addr + 1) & ADDR_MASK;
                }
            }
            c if c == CMD_READ_ID as i16 => {
                if n <= 2 {
                    self.addr = (self.addr << 8) | value as u32;
                }
                if n >= 2 {
                    if self.addr & ID_A10 != 0 {
                        self.lines.set_out(self.id_locked as u8);
                    } else {
                        let off = (self.addr + n - 2) as usize & (M95160_PAGE - 1);
                        self.lines.set_out(self.id_page[off]);
                    }
                }
            }
            c if c == CMD_WRITE as i16 || c == CMD_WRITE_ID as i16 => {
                if n <= 2 {
                    self.addr = (self.addr << 8) | value as u32;
                } else {
                    // Data wraps within the 32-byte page.
                    let off = (self.addr + self.page_count) as usize & (M95160_PAGE - 1);
                    self.page_buf[off] = value;
                    self.page_mask |= 1u32 << off;
                    self.page_count += 1;
                }
            }
            _ => {}
        }
    }

    /// `spi_eeprom_deselect`: instructions that change the chip run now, only if CS rose on
    /// a byte boundary.
    fn deselect(&mut self, aligned: bool) {
        let cmd = if aligned { self.cmd } else { CMD_IGNORED };
        match cmd {
            c if c == CMD_WRITE_ENABLE as i16 => {
                if self.arg_count == 0 {
                    self.wel = true;
                }
            }
            c if c == CMD_WRITE_DISABLE as i16 => {
                if self.arg_count == 0 {
                    self.wel = false;
                }
            }
            c if c == CMD_WRITE_STATUS as i16 => {
                if self.arg_count == 1 && self.wel {
                    self.status = self.page_buf[0] & STATUS_MASK;
                    self.busy_cycles = M95160_WRITE_BUSY_CYCLES;
                }
            }
            c if c == CMD_WRITE as i16 => {
                if self.page_count > 0 {
                    let page_addr = self.addr & ADDR_MASK & !(M95160_PAGE as u32 - 1);
                    if !self.wel {
                        // ignored
                    } else if self.protected(page_addr) {
                        self.wel = false;
                    } else {
                        for i in 0..M95160_PAGE {
                            if self.page_mask & (1u32 << i) != 0 {
                                self.mem[page_addr as usize + i] = self.page_buf[i];
                            }
                        }
                        self.dirty = true;
                        self.generation += 1;
                        self.busy_cycles = M95160_WRITE_BUSY_CYCLES;
                    }
                }
            }
            c if c == CMD_WRITE_ID as i16 => {
                if self.page_count > 0 {
                    if !self.wel {
                        // ignored
                    } else if self.id_locked {
                        self.wel = false;
                    } else {
                        if self.addr & ID_A10 != 0 {
                            // Lock the ID page: one data byte with bit 1 set.
                            let i = self.addr as usize & (M95160_PAGE - 1);
                            if self.page_count == 1 && self.page_buf[i] & 2 != 0 {
                                self.id_locked = true;
                            }
                        } else {
                            for i in 0..M95160_PAGE {
                                if self.page_mask & (1u32 << i) != 0 {
                                    self.id_page[i] = self.page_buf[i];
                                }
                            }
                        }
                        self.busy_cycles = M95160_WRITE_BUSY_CYCLES;
                    }
                }
            }
            _ => {}
        }
        self.cmd = CMD_NONE;
    }
}
