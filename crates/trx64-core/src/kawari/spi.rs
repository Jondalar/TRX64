//! kawari/spi — Kawari's SPI master: the settings EEPROM's `handle_persist`
//! (H/registers_eeprom.vi), the bulk flash engine `handle_flash` (H/registers_flash.vi),
//! the `$D034` bit-bang lines, and the boot load (spec 927 §5.6, inventory §2.2, §2.7).
//!
//! SPDX-License-Identifier: GPL-3.0-only — derived from vicii-kawari, see `mod.rs`.
//!
//! Both engines are the RTL's state machines, translated clock by clock at dot4x. They
//! drive the board's lines — `spi_c`, `spi_d` (shared), `eeprom_s`, `flash_s` (selects,
//! active low) — and sample `spi_q`; the devices are A2's line-level models
//! ([`M95160`](crate::m95160::M95160), [`SpiFlash`](crate::spi_flash::SpiFlash) as
//! W25Q16JV), which see the lines after every clock that changed them and drive DO (0 while
//! not selected; the two DO lines are wired together, as the fork reads them). So every
//! time here — the EEPROM write's busy, the boot's three passes, a bulk flash block — is
//! the RTL's sequence over the device's own busy time, not a number of its own:
//!
//! - **`handle_persist`** divides dot4x by 4 (`clk_div`) into an 8 MHz `clk8`; `state_ctr`
//!   counts one tick per `clk8` period, 64 ticks per EEPROM address, 16384 ticks (all 256
//!   addresses, 131072 dot4x clocks = 4096 6510 cycles) per pass. A READ pass reads every
//!   address; a WRITE pass walks all 256 too and writes only at the target, then the WAIT
//!   state polls RDSR every 64 ticks until WIP falls. `eeprom_busy` (`$D03F` bit 4) is high
//!   from the register write until that poll: one whole pass plus whatever is left of the
//!   chip's write cycle. The fork writes its file at once and never reports busy
//!   [927 §6.1.7].
//! - **`handle_flash`** runs WREN / WRITE / WAIT / VERIFY per 256-byte page, or READ, for
//!   16 pages (`FLASH_PAGE_RANGE 3:0` under WITH_64K, H/common.vh: "Efinix always has 4k
//!   page size"): one bulk operation moves 4 KiB. The fork moves 4 KiB with its own tick
//!   count and never fails verify [927 §6.1.8].
//!
//! The lock jumpers read as on a board with nothing locked: SPI open (1, programming
//! allowed), extensions and persistence closed (0, allowed) — REGISTERS.md "Hardware
//! Locks". `cfg_reset` (the board's button that clears the magic) is not pressed.

use super::*;

/// `eeprom_state` (H/common.vh).
pub(super) const EEPROM_READ: u8 = 0;
pub(super) const EEPROM_WRITE: u8 = 1;
pub(super) const EEPROM_WAIT: u8 = 2;
pub(super) const EEPROM_IDLE: u8 = 3;

/// `flash_state` / `flash_begin` (H/common.vh).
pub(super) const FLASH_IDLE: u8 = 0;
pub(super) const FLASH_WRITE: u8 = 1;
pub(super) const FLASH_READ: u8 = 2;
/// `flash_command_ctr`.
const FLASH_CMD_WREN: u8 = 0;
const FLASH_CMD_WRITE: u8 = 1;
const FLASH_CMD_WAIT: u8 = 2;
const FLASH_CMD_VERIFY: u8 = 3;
const FLASH_CMD_READ: u8 = 3;
/// `FLASH_PAGE_RANGE 3:0`: pages per bulk operation = 16 (4 KiB).
const FLASH_PAGE_MASK: u8 = 0x0f;

/// `state_ctr[14]`: a pass is over.
const ST14: u16 = 0x4000;

/// The SPI master's registers. Every field is an RTL register of the same name (prefix
/// dropped where the file is the prefix).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpiMaster {
    // ── The board's lines (registers_common.vi outputs, power-on 1) ─────────────────
    pub spi_c: bool,
    pub spi_d: bool,
    pub flash_s: bool,
    pub eeprom_s: bool,
    /// The lines as last handed to the devices: bit 0 flash_s, 1 spi_c, 2 spi_d, 3 eeprom_s.
    pub driven: u8,

    // ── handle_persist (registers_eeprom.vh) ────────────────────────────────────────
    /// `clk_div` and `clk8` as one 8-state phase: `clk_div` = bit `phase & 3`, `clk8` =
    /// `phase < 4` (both start at `4'b0001` / 1 and step every dot4x clock).
    pub persist_phase: u8,
    /// The chip's reset, which only this sequence lifts (trx64uk 09: `rst_req` starts it).
    pub rst: bool,
    pub state_ctr: u16,
    pub reset_for_write: bool,
    pub reset_for_read: bool,
    pub eeprom_state: u8,
    pub warm_up: bool,
    pub instr: u8,
    pub addr: u16,
    pub data: u8,
    pub magic: u8,
    pub w_addr: u16,
    pub w_value: u8,
    pub eeprom_busy: bool,
    pub delayed_c: bool,

    // ── handle_flash (registers_flash.vh) ───────────────────────────────────────────
    /// `flash_clk_div` / `flash_clk8`, as `persist_phase`; steps only while not in reset.
    pub flash_phase: u8,
    pub flash_state: u8,
    pub flash_busy: bool,
    pub flash_verify_error: bool,
    pub flash_instr: u8,
    pub flash_command_ctr: u8,
    pub flash_next_command: u8,
    pub flash_bit_ctr: u8,
    pub flash_byte_ctr: u8,
    pub flash_page_ctr: u8,
    pub flash_begin: u8,
    pub delayed_flash_c: bool,
    pub flash_vmem_addr: u16,
    pub flash_addr: u32,
    pub flash_addr_s: u32,
    pub flash_byte: u8,
    pub mem_byte: u8,
    /// `video_ram_addr_a` as the flash engine last set it.
    pub l_addr: u16,
    /// `video_ram_wr_a` raised by the flash engine: port A is legacy's on the next clock.
    pub flash_we: bool,
}

impl Default for SpiMaster {
    /// The register initialisers at configuration (registers_eeprom.vh,
    /// registers_flash.vh, registers_common.vi:200-259).
    fn default() -> Self {
        SpiMaster {
            spi_c: true,
            spi_d: true,
            flash_s: true,
            eeprom_s: true,
            driven: 0x0f,
            persist_phase: 0,
            rst: true,
            state_ctr: 0,
            reset_for_write: false,
            reset_for_read: true,
            eeprom_state: EEPROM_IDLE,
            warm_up: true,
            instr: 0,
            addr: 0,
            data: 0,
            magic: 0,
            w_addr: 0,
            w_value: 0,
            eeprom_busy: false,
            delayed_c: true,
            flash_phase: 0,
            flash_state: FLASH_IDLE,
            flash_busy: false,
            flash_verify_error: false,
            flash_instr: 0,
            flash_command_ctr: 0,
            flash_next_command: 0,
            flash_bit_ctr: 0,
            flash_byte_ctr: 0,
            flash_page_ctr: 0,
            flash_begin: FLASH_IDLE,
            delayed_flash_c: true,
            flash_vmem_addr: 0,
            flash_addr: 0,
            flash_addr_s: 0,
            flash_byte: 0,
            mem_byte: 0,
            l_addr: 0,
            flash_we: false,
        }
    }
}

/// A blank W25Q16JV: 2 MiB of `$FF`, as the part ships.
pub fn blank_flash() -> SpiFlash {
    SpiFlash::new(Vec::new(), SpiFlashType::W25q16jv)
}

impl Kawari {
    // ── Lines ───────────────────────────────────────────────────────────────────────

    /// `spi_q`: the DO of whichever device drives it (0 while none is selected).
    #[inline]
    pub(super) fn spi_q(&self) -> bool {
        (self.flash.read_data() | self.eeprom.read_data()) & 1 != 0
    }

    /// Hand the lines to the devices if any changed since the last time.
    #[inline]
    pub(super) fn spi_propagate(&mut self) {
        let s = &self.spi;
        let now = s.flash_s as u8 | (s.spi_c as u8) << 1 | (s.spi_d as u8) << 2 | (s.eeprom_s as u8) << 3;
        if now == s.driven {
            return;
        }
        let (c, d) = (s.spi_c as u8, s.spi_d as u8);
        if (now ^ s.driven) & 0x07 != 0 {
            self.flash.set_lines(s.flash_s as u8, c, d);
        }
        if (now ^ s.driven) & 0x0e != 0 {
            self.eeprom.set_lines(self.spi.eeprom_s as u8, c, d);
        }
        self.spi.driven = now;
    }

    /// `$D034` bit-bang (H/registers_common.vi:1503-1515): `{eeprom_s, spi_d, spi_c,
    /// flash_s}` straight onto the lines. The caller has checked the guard and the SPI
    /// jumper.
    pub(super) fn spi_lines_write(&mut self, v: u8) {
        self.spi.flash_s = v & 0x01 != 0;
        self.spi.spi_c = v & 0x02 != 0;
        self.spi.spi_d = v & 0x04 != 0;
        self.spi.eeprom_s = v & 0x08 != 0;
        self.spi_propagate();
    }

    /// `$D034` bulk command (H/registers_common.vi:1476-1500): flash at `{idx1, hi1, lo1}`,
    /// VRAM at `{hi2, lo2}`; `op` 1 = write and verify VRAM→flash, 2 = read flash→VRAM.
    /// Taken only while no bulk operation runs. Any other `op` is taken too and, as in the
    /// RTL, never finishes: 0 never starts, 3 starts a state no arm handles; both leave
    /// `flash_busy` set.
    pub(super) fn flash_bulk_start(&mut self, op: u8) {
        let f = &mut self.spi;
        if f.flash_busy {
            return;
        }
        f.flash_begin = op & 3;
        f.flash_vmem_addr = u16::from_be_bytes([self.port_hi[1], self.port_lo[1]]);
        f.flash_addr = (self.port_idx[0] as u32) << 16 | (self.port_hi[0] as u32) << 8 | self.port_lo[0] as u32;
        f.flash_command_ctr = if op & 3 == FLASH_WRITE { FLASH_CMD_WREN } else { FLASH_CMD_READ };
        f.flash_bit_ctr = 0;
        f.flash_busy = true;
        f.flash_verify_error = false;
        f.flash_page_ctr = 0;
    }

    /// `persist_eeprom`'s request (H/registers_ram.vi:18-36): one EEPROM write, busy from now.
    pub(super) fn eeprom_write_request(&mut self, addr: u16, val: u8) {
        self.spi.eeprom_busy = true;
        self.spi.w_addr = addr & 0x3ff;
        self.spi.w_value = val;
        self.spi.reset_for_write = true;
    }

    #[inline]
    pub(super) fn persist_active(&self) -> bool {
        let s = &self.spi;
        s.eeprom_state != EEPROM_IDLE || s.reset_for_read || s.reset_for_write || s.state_ctr & ST14 == 0
    }

    #[inline]
    pub(super) fn flash_active(&self) -> bool {
        self.spi.flash_state != FLASH_IDLE || self.spi.flash_begin != FLASH_IDLE
    }

    // ── The boot (handle_persist under rst_req) ─────────────────────────────────────

    /// Kawari's power-on read of its settings (trx64uk 09 on `rst_req`): the chip held in
    /// reset, a warm-up pass that touches nothing, the chip pass (magic, chip model,
    /// display flags), then reset lifted and the registers pass, which writes every
    /// register above `$03` from the EEPROM through the overlay — if, and only if, the
    /// magic "VIC2" is at `$00-$03`. Without it the chip stays what it was (the standard
    /// switch is tied to 1) and only the magic registers take the EEPROM's bytes.
    ///
    /// On the board this takes about 12 ms with the chip in reset. A TRX64 machine runs
    /// on while Kawari powers on, so the whole sequence runs here at once, clock by clock,
    /// before Kawari is attached; nothing else observes it. `resolve` maps the chip the
    /// chip pass chose to the chip that is run (the machine's model decides, see
    /// `Machine::set_kawari_with`); it is applied when reset lifts, before the registers
    /// pass, so the palette bank read is the live chip's.
    pub(super) fn boot(&mut self, resolve: impl FnOnce(u8) -> u8) {
        let mut resolve = Some(resolve);
        let s = &mut self.spi;
        s.rst = true;
        s.reset_for_read = true;
        s.reset_for_write = false;
        s.eeprom_busy = false;
        loop {
            let was_rst = self.spi.rst;
            self.handle_persist();
            self.spi.persist_phase = (self.spi.persist_phase + 1) & 7;
            if !was_rst {
                self.spi.flash_phase = (self.spi.flash_phase + 1) & 7;
            }
            self.spi_propagate();
            if was_rst && !self.spi.rst {
                if let Some(f) = resolve.take() {
                    let saved = self.chip;
                    let c = f(saved) & 3;
                    self.chip = c;
                    self.chip_wanted = (c != saved).then_some(saved);
                    self.eeprom_bank = c;
                }
            }
            if !self.spi.rst && self.spi.eeprom_state == EEPROM_IDLE {
                break;
            }
        }
    }

    // ── handle_persist ──────────────────────────────────────────────────────────────

    /// One dot4x clock of `handle_persist` (H/registers_eeprom.vi). Reads the pre-clock
    /// state; the line changes reach the devices after the clock.
    pub(super) fn handle_persist(&mut self) {
        let phase = self.spi.persist_phase;
        let div = phase & 3;
        let clk8 = phase < 4;
        let q = self.spi_q();
        let s = &mut self.spi;
        let st14 = s.state_ctr & ST14 != 0;
        let state_val = (s.state_ctr & 0x3f) as u8;
        let addr_lo = (s.state_ctr >> 6) as u8;

        if div == 0 && !st14 && s.eeprom_state != EEPROM_IDLE {
            s.spi_c = s.delayed_c;
        }
        if div == 1 {
            if !st14 && !clk8 {
                match s.eeprom_state {
                    EEPROM_READ if (25..=32).contains(&state_val) => s.data = s.data << 1 | q as u8,
                    EEPROM_WAIT if (9..=16).contains(&state_val) => s.data = s.data << 1 | q as u8,
                    _ => {}
                }
            }
        } else if div == 2 {
            if clk8 && s.reset_for_write {
                s.state_ctr = 0;
                s.eeprom_state = EEPROM_WRITE;
                s.reset_for_write = false;
            } else if clk8 && s.reset_for_read {
                s.state_ctr = 0;
                s.eeprom_state = EEPROM_READ;
                s.reset_for_read = false;
                s.magic = 0;
                s.warm_up = true;
            } else if !clk8 && !st14 {
                s.state_ctr += 1;
            } else if st14 {
                match s.eeprom_state {
                    EEPROM_READ => {
                        if s.warm_up {
                            s.warm_up = false;
                            s.state_ctr = 0;
                        } else if s.rst {
                            // The chip pass is over: out of reset, the registers pass next.
                            s.rst = false;
                            s.state_ctr = 0;
                            s.magic = 0;
                        } else {
                            s.eeprom_state = EEPROM_IDLE;
                        }
                    }
                    EEPROM_WRITE => {
                        s.eeprom_state = EEPROM_WAIT;
                        s.state_ctr = 0;
                    }
                    EEPROM_WAIT => s.eeprom_state = EEPROM_IDLE,
                    _ => {}
                }
            }
        } else if div == 3 && !st14 {
            // clk8 toggles here (the phase does it); set C, D, S for the next edge.
            if !clk8 {
                self.persist_low(state_val, addr_lo);
            } else {
                self.persist_high(state_val, addr_lo);
            }
        }
    }

    /// `handle_persist`, clk8 LOW: C falls next; a READ takes its byte at state 34.
    fn persist_low(&mut self, state_val: u8, addr_lo: u8) {
        match self.spi.eeprom_state {
            EEPROM_READ if !self.spi.warm_up => {
                if (1..=32).contains(&state_val) {
                    self.spi.delayed_c = false;
                } else if state_val == 34 {
                    self.persist_take(addr_lo);
                }
            }
            EEPROM_WRITE if addr_lo == self.spi.w_addr as u8 => {
                if (1..=8).contains(&state_val) || (state_val > 10 && state_val <= 42) {
                    self.spi.delayed_c = false;
                }
            }
            EEPROM_WAIT if (1..=16).contains(&state_val) => self.spi.delayed_c = false,
            _ => {}
        }
    }

    /// The byte a READ pass got for `addr_lo` (state 34): magic, then — with the magic —
    /// the chip pass's chip model and display flags, or the registers pass's write.
    fn persist_take(&mut self, addr_lo: u8) {
        let data = self.spi.data;
        let magic = self.spi.magic; // the pre-clock count: `magic <= magic + 1` is late
        let rst = self.spi.rst;
        let want = [86u8, 73, 67, 50];
        match addr_lo {
            0..=3 => {
                if data == want[addr_lo as usize] {
                    self.spi.magic = (magic + 1) & 7;
                }
                self.magic[addr_lo as usize] = data;
            }
            0x04 if magic != 4 && rst => {
                // No magic: the chip follows the standard switch, tied to 1 — it stays.
                self.eeprom_bank = self.chip;
            }
            _ => {}
        }
        if magic != 4 {
            return;
        }
        if rst {
            match addr_lo {
                // The clock mux is built (NO_CLOCK_MUX off): any chip, standard_sw = 1.
                0x1f => {
                    self.chip = data & 3;
                    self.eeprom_bank = data & 3;
                }
                // HOST_FLAGS: host_flags[6:0] <= {data[7], data[5:0]}.
                0x04 => self.display_flags = data & 0xbf,
                // host_flags[8:7] <= {data[2], data[0]}.
                0x06 => self.display_flags2 = data & 0x05,
                _ => {}
            }
        } else {
            // write_ram(overlay, addr_lo, …, data, from_cpu = 0, do_persist = 0).
            self.overlay_write(addr_lo, data, false, false);
        }
    }

    /// `handle_persist`, clk8 HIGH: S, D and C for the coming rising edge; the WAIT state
    /// leaves here when RDSR showed WIP low.
    fn persist_high(&mut self, state_val: u8, addr_lo: u8) {
        let bank = self.eeprom_bank;
        let s = &mut self.spi;
        let eaddr = |a: u8| ((if a < 0x20 { 0 } else { bank as u16 }) << 8) | a as u16;
        match s.eeprom_state {
            EEPROM_READ if !s.warm_up => match state_val {
                0 => {
                    s.eeprom_s = false;
                    s.delayed_c = true;
                    s.instr = 0x03; // READ
                    s.addr = eaddr(addr_lo);
                }
                1..=8 => {
                    s.spi_d = s.instr & 0x80 != 0;
                    s.delayed_c = true;
                    s.instr <<= 1;
                }
                9..=24 => {
                    s.spi_d = s.addr & 0x8000 != 0;
                    s.addr <<= 1;
                    s.delayed_c = true;
                }
                25..=32 => {
                    s.delayed_c = true;
                    s.spi_d = false;
                }
                33 => {
                    s.eeprom_s = true;
                    s.delayed_c = true;
                }
                _ => {}
            },
            EEPROM_WRITE if addr_lo == s.w_addr as u8 => match state_val {
                0 => {
                    s.eeprom_s = false;
                    s.delayed_c = true;
                    s.instr = 0x06; // WREN
                }
                1..=8 | 11..=18 => {
                    s.spi_d = s.instr & 0x80 != 0;
                    s.delayed_c = true;
                    s.instr <<= 1;
                }
                9 => {
                    s.eeprom_s = true;
                    s.delayed_c = true;
                }
                10 => {
                    s.eeprom_s = false;
                    s.delayed_c = true;
                    s.instr = 0x02; // WRITE
                    s.addr = eaddr(addr_lo);
                    s.data = s.w_value;
                }
                19..=34 => {
                    s.spi_d = s.addr & 0x8000 != 0;
                    s.addr <<= 1;
                    s.delayed_c = true;
                }
                35..=42 => {
                    s.spi_d = s.data & 0x80 != 0;
                    s.delayed_c = true;
                    s.data <<= 1;
                }
                43 => {
                    s.delayed_c = true;
                    s.eeprom_s = true;
                }
                _ => {}
            },
            EEPROM_WAIT => match state_val {
                0 => {
                    s.eeprom_s = false;
                    s.delayed_c = true;
                    s.instr = 0x05; // RDSR
                }
                1..=8 => {
                    s.spi_d = s.instr & 0x80 != 0;
                    s.delayed_c = true;
                    s.instr <<= 1;
                }
                9..=16 => s.delayed_c = true,
                17 => {
                    s.delayed_c = true;
                    s.eeprom_s = true;
                    if s.data & 1 == 0 {
                        s.eeprom_state = EEPROM_IDLE;
                        s.eeprom_busy = false;
                        s.state_ctr = ST14;
                    } else {
                        s.state_ctr = 0x007f;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    // ── handle_flash ────────────────────────────────────────────────────────────────

    /// One dot4x clock of `handle_flash` (H/registers_flash.vi). `port` is what port A's
    /// registered output holds this clock for a legacy reader: the co-processor's byte if
    /// it owned the port on the last clock, else the byte at the flash's own address.
    pub(super) fn handle_flash(&mut self, port: u8) {
        let phase = self.spi.flash_phase;
        let div = phase & 3;
        let clk8 = phase < 4;
        let q = self.spi_q() as u8;
        let f = &mut self.spi;
        if div == 0 && f.flash_state != FLASH_IDLE {
            f.spi_c = f.delayed_flash_c;
        }
        if div == 1 && f.flash_state != FLASH_IDLE && clk8 {
            let b = f.flash_bit_ctr;
            if f.flash_command_ctr == FLASH_CMD_WAIT && (9..=16).contains(&b) {
                f.flash_byte = f.flash_byte << 1 | q;
            }
            if f.flash_command_ctr == FLASH_CMD_VERIFY && (33..=40).contains(&b) {
                f.flash_byte = f.flash_byte << 1 | q;
            }
        } else if div == 2 {
            if clk8 && f.flash_begin != FLASH_IDLE {
                f.flash_state = f.flash_begin;
                f.flash_begin = FLASH_IDLE;
            }
            if !clk8 && f.flash_state != FLASH_IDLE {
                f.flash_bit_ctr = (f.flash_bit_ctr + 1) & 0x3f;
            }
        } else if div == 3 {
            if !clk8 {
                self.flash_low(port);
            } else {
                self.flash_high(port);
            }
        }
    }

    /// `handle_flash`, flash clock LOW: C falls next; every state change happens here.
    fn flash_low(&mut self, port: u8) {
        // A port byte taken (page program, verify): for the VRAM watch once `f` is done.
        let mut took = false;
        let f = &mut self.spi;
        let b = f.flash_bit_ctr;
        match f.flash_state {
            FLASH_WRITE => match f.flash_command_ctr {
                FLASH_CMD_WREN => {
                    if (1..=8).contains(&b) {
                        f.delayed_flash_c = false;
                    } else if b == 10 {
                        f.flash_command_ctr = FLASH_CMD_WAIT;
                        f.flash_next_command = FLASH_CMD_WRITE;
                        f.flash_bit_ctr = 0;
                        f.flash_byte_ctr = 0;
                    }
                }
                FLASH_CMD_WRITE => {
                    if (1..=41).contains(&b) {
                        if b == 41 {
                            f.flash_byte_ctr = f.flash_byte_ctr.wrapping_add(1);
                            if f.flash_byte_ctr > 0 {
                                f.flash_byte = port;
                                took = true;
                                f.flash_bit_ctr = 33;
                                f.delayed_flash_c = false;
                            }
                        } else {
                            f.delayed_flash_c = false;
                        }
                    } else if b == 42 {
                        f.flash_command_ctr = FLASH_CMD_WAIT;
                        f.flash_next_command = FLASH_CMD_VERIFY;
                        f.flash_bit_ctr = 0;
                    }
                }
                FLASH_CMD_WAIT => {
                    if (1..=16).contains(&b) {
                        f.delayed_flash_c = false;
                    } else if b == 18 {
                        f.flash_bit_ctr = 0;
                        if f.flash_byte & 1 == 0 {
                            f.flash_command_ctr = f.flash_next_command;
                            if f.flash_next_command == FLASH_CMD_VERIFY {
                                f.flash_vmem_addr = f.flash_vmem_addr.wrapping_sub(256);
                            }
                            f.flash_byte_ctr = 0;
                        }
                    }
                }
                _ => {
                    // FLASH_CMD_VERIFY. The 256th byte of a page wraps the counter and is
                    // not compared (`if (flash_byte_ctr > 0)`), as in the RTL.
                    if (1..=41).contains(&b) {
                        if b == 41 {
                            f.flash_byte_ctr = f.flash_byte_ctr.wrapping_add(1);
                            if f.flash_byte_ctr > 0 {
                                if f.flash_byte != f.mem_byte {
                                    f.flash_verify_error = true;
                                }
                                f.mem_byte = port;
                                took = true;
                                f.flash_bit_ctr = 33;
                                f.delayed_flash_c = false;
                            }
                        } else {
                            f.delayed_flash_c = false;
                        }
                    } else if b == 42 {
                        f.flash_page_ctr = (f.flash_page_ctr + 1) & FLASH_PAGE_MASK;
                        if f.flash_page_ctr > 0 {
                            f.flash_command_ctr = FLASH_CMD_WREN;
                            f.flash_bit_ctr = 0;
                            f.flash_addr = (f.flash_addr + 256) & 0xff_ffff;
                        } else {
                            f.flash_state = FLASH_IDLE;
                            f.flash_busy = false;
                        }
                    }
                }
            },
            FLASH_READ if f.flash_command_ctr == FLASH_CMD_READ => {
                if (1..=42).contains(&b) {
                    if b == 41 {
                        // video_ram_wr_a <= 1 at video_ram_addr_a (set at bit 33).
                        let (a, v) = (f.l_addr, f.flash_byte);
                        f.flash_we = true;
                        self.vram_store(a, v, super::debug::VramSource::Flash as u8);
                    } else if b == 42 {
                        f.flash_byte_ctr = f.flash_byte_ctr.wrapping_add(1);
                        f.flash_vmem_addr = f.flash_vmem_addr.wrapping_add(1);
                        if f.flash_byte_ctr > 0 {
                            f.flash_bit_ctr = 33;
                            f.delayed_flash_c = false;
                        }
                    } else {
                        f.delayed_flash_c = false;
                    }
                } else if b == 43 {
                    f.flash_page_ctr = (f.flash_page_ctr + 1) & FLASH_PAGE_MASK;
                    if f.flash_page_ctr > 0 {
                        f.flash_bit_ctr = 0;
                        f.flash_addr = (f.flash_addr + 256) & 0xff_ffff;
                    } else {
                        f.flash_state = FLASH_IDLE;
                        f.flash_busy = false;
                    }
                }
            }
            _ => {}
        }
        if took && self.cp_dbg.is_some() {
            let a = self.spi.l_addr;
            self.vram_watch(false, a, port, super::debug::VramSource::Flash as u8);
        }
    }

    /// `handle_flash`, flash clock HIGH: S, D and C for the coming rising edge.
    fn flash_high(&mut self, port: u8) {
        let mut took = false;
        let f = &mut self.spi;
        let b = f.flash_bit_ctr;
        // The shared pieces of every command: select + opcode, shift the opcode, shift
        // the 24-bit address.
        let begin = |f: &mut SpiMaster, op: u8| {
            f.flash_s = false;
            f.delayed_flash_c = true;
            f.flash_instr = op;
        };
        let shift_instr = |f: &mut SpiMaster| {
            f.spi_d = f.flash_instr & 0x80 != 0;
            f.delayed_flash_c = true;
            f.flash_instr <<= 1;
        };
        let shift_addr = |f: &mut SpiMaster| {
            f.spi_d = f.flash_addr_s & 0x80_0000 != 0;
            f.flash_addr_s = (f.flash_addr_s << 1) & 0xff_ffff;
            f.delayed_flash_c = true;
        };
        match f.flash_state {
            FLASH_WRITE => match f.flash_command_ctr {
                FLASH_CMD_WREN => match b {
                    0 => begin(f, 0x06),
                    1..=8 => shift_instr(f),
                    9 => {
                        f.flash_s = true;
                        f.delayed_flash_c = true;
                    }
                    _ => {}
                },
                FLASH_CMD_WRITE => match b {
                    0 => begin(f, 0x02),
                    1..=8 => {
                        shift_instr(f);
                        f.flash_addr_s = f.flash_addr;
                    }
                    9..=32 => {
                        shift_addr(f);
                        if b == 31 {
                            f.l_addr = f.flash_vmem_addr;
                        } else if b == 32 {
                            f.flash_byte = port;
                            took = true;
                        }
                    }
                    33..=40 => {
                        f.spi_d = f.flash_byte & 0x80 != 0;
                        f.delayed_flash_c = true;
                        f.flash_byte <<= 1;
                        if b == 33 {
                            f.flash_vmem_addr = f.flash_vmem_addr.wrapping_add(1);
                        } else if b == 39 {
                            f.l_addr = f.flash_vmem_addr;
                        }
                    }
                    41 => {
                        f.flash_s = true;
                        f.delayed_flash_c = true;
                    }
                    _ => {}
                },
                FLASH_CMD_WAIT => match b {
                    0 => begin(f, 0x05),
                    1..=8 => shift_instr(f),
                    9..=16 => f.delayed_flash_c = true,
                    17 => {
                        f.delayed_flash_c = true;
                        f.flash_s = true;
                    }
                    _ => {}
                },
                _ => match b {
                    // FLASH_CMD_VERIFY: READ the page back.
                    0 => begin(f, 0x03),
                    1..=8 => {
                        shift_instr(f);
                        f.flash_addr_s = f.flash_addr;
                    }
                    9..=32 => {
                        shift_addr(f);
                        if b == 31 {
                            f.l_addr = f.flash_vmem_addr;
                        } else if b == 32 {
                            f.mem_byte = port;
                            took = true;
                        }
                    }
                    33..=40 => {
                        if b == 33 {
                            f.flash_vmem_addr = f.flash_vmem_addr.wrapping_add(1);
                        } else if b == 39 {
                            f.l_addr = f.flash_vmem_addr;
                        }
                        f.delayed_flash_c = true;
                    }
                    41 => {
                        f.flash_s = true;
                        f.delayed_flash_c = true;
                    }
                    _ => {}
                },
            },
            FLASH_READ if f.flash_command_ctr == FLASH_CMD_READ => match b {
                0 => begin(f, 0x03),
                1..=8 => {
                    shift_instr(f);
                    f.flash_addr_s = f.flash_addr;
                }
                9..=32 => shift_addr(f),
                33..=40 => {
                    f.delayed_flash_c = true;
                    if b == 33 {
                        f.l_addr = f.flash_vmem_addr;
                    }
                }
                42 => {
                    f.flash_s = true;
                    f.delayed_flash_c = true;
                }
                _ => {}
            },
            _ => {}
        }
        if took && self.cp_dbg.is_some() {
            let a = self.spi.l_addr;
            self.vram_watch(false, a, port, super::debug::VramSource::Flash as u8);
        }
    }

    // ── The B3 clock ────────────────────────────────────────────────────────────────

    /// Whether any B3 machinery has work on a clock: else a whole cycle is skipped.
    #[inline]
    pub(super) fn b3_idle(&self) -> bool {
        self.coproc_idle() && !self.persist_active() && !self.flash_active() && !self.spi.flash_we
    }

    /// One dot4x clock of the co-processor, the EEPROM engine and the flash engine, in the
    /// RTL's order within the clock process (`handle_persist` first, `handle_flash` after
    /// it, so the flash engine's line writes win a clash). `lock` = `l_busy | l_we |
    /// l_read` from the engines and the 6510; the flash engine's own port write of the last
    /// clock is added here.
    pub(super) fn b3_clock(&mut self, lock: bool) {
        let (port_owned, port_addr) = (self.cp.owned, self.cp.owned_addr);
        let flash_we = self.spi.flash_we;
        self.spi.flash_we = false;
        self.coproc_clock(lock || flash_we);
        if self.persist_active() {
            self.handle_persist();
        }
        self.spi.persist_phase = (self.spi.persist_phase + 1) & 7;
        if self.flash_active() {
            let port = if port_owned {
                self.vram[port_addr as usize]
            } else {
                self.vram[self.spi.l_addr as usize]
            };
            self.handle_flash(port);
        }
        self.spi.flash_phase = (self.spi.flash_phase + 1) & 7;
        self.spi_propagate();
        if self.cp.live != self.coproc {
            self.cp.live = self.coproc.clone();
            self.cp.settled = false;
        }
    }

    /// The B3 clocks of the current cycle from [`TAIL_START`] on, if they have not run:
    /// the 6510's access of this cycle has happened (it holds port A from clock 23 on if it
    /// was a port read). Run at a Kawari register access (before a write lands, after a
    /// port read raised `video_ram_r`) or at the start of the next cycle.
    pub(super) fn b3_tail(&mut self) {
        if self.tail_done {
            return;
        }
        self.tail_done = true;
        if self.b3_idle() {
            return;
        }
        let read = self.ram_r || self.ram_r2;
        for i in 0..super::coproc::TAIL_CLOCKS {
            let busy = self.tail_busy >> i & 1 != 0;
            self.b3_clock(busy || read);
        }
    }
}
