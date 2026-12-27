//! kawari/regs — the register file `$D02F-$D03F`, the unlock, math, the two VRAM ports
//! with their auto inc/dec, and the overlay map (spec 927 §2.1-§2.4, §2.6).
//!
//! SPDX-License-Identifier: GPL-3.0-only — derived from vicii-kawari, see `mod.rs`.

use super::*;

/// Overlay addresses (H/common.vh `EXT_REG_*`).
mod ov {
    pub const CHIP_MODEL: u8 = 0x1f;
    pub const DISPLAY_FLAGS: u8 = 0x04;
    pub const EEPROM_BANK: u8 = 0x05;
    pub const DISPLAY_FLAGS2: u8 = 0x06;
    pub const CFG_VERSION: u8 = 0x07;
    pub const CPU_START_LO: u8 = 0x20;
    pub const CPU_START_HI: u8 = 0x21;
    pub const CPU_CTRL: u8 = 0x22;
    pub const CPU_STATUS: u8 = 0x2a;
    pub const CPU_SPEED: u8 = 0x2b;
    pub const BLANKING: u8 = 0x80;
    pub const BURSTAMP: u8 = 0x81;
    pub const VERSION_MAJOR: u8 = 0x83;
    pub const VERSION_MINOR: u8 = 0x84;
    pub const CURSOR_LO: u8 = 0x85;
    pub const CURSOR_HI: u8 = 0x86;
    pub const CAP_LO: u8 = 0x87;
    pub const CAP_HI: u8 = 0x88;
    pub const SPRITE_ENH: u8 = 0xe0;
    pub const SPRITE_ENH_BASE_MSB: u8 = 0xe1;
    /// `PER_CHIP_REG_START`: a persisted register above it goes to the bank's page.
    pub const PER_CHIP_REG_START: u8 = 0x20;
}

impl Kawari {
    // ── Unlock ──────────────────────────────────────────────────────────────────────

    /// A store to `$3F` (any mirror) while locked: the "VIC2" sequence detector
    /// (H/registers_common.vi:1399-1431). "V" (re)starts the sequence from any state; a
    /// byte out of order resets it; "2" unlocks only with the extensions jumper closed
    /// and leaves the counter at 0, so a lone "2" after a lock does not unlock again.
    pub(super) fn locked_store_3f(&mut self, v: u8) {
        self.activation_ctr = match v {
            86 => 1,
            73 if self.activation_ctr == 1 => 2,
            67 if self.activation_ctr == 2 => 3,
            50 if self.activation_ctr == 3 && !self.extensions_lock => {
                self.activated = true;
                0
            }
            _ => 0,
        };
    }

    // ── Register file, unlocked ─────────────────────────────────────────────────────

    /// `$D03F` as read: `{0, persist, overlay, eeprom_busy, port2 func, port1 func}`.
    pub(super) fn flags_read(&self) -> u8 {
        // eeprom_busy (bit 4) is B3's EEPROM; never busy here.
        (self.flag_persist as u8) << 6
            | (self.flag_regs_overlay as u8) << 5
            | self.port_func[1] << 2
            | self.port_func[0]
    }

    /// `$D037`: `{hires_mode[2:0], hires_enabled, allow_bad, char_pixel_base[2:0]}`.
    pub(super) fn video_mode1(&self) -> u8 {
        self.hires_mode << 5
            | (self.hires_enabled as u8) << 4
            | (self.hires_allow_bad as u8) << 3
            | self.hires_char_pixel_base
    }

    /// `$D038`: `{color_base[3:0], matrix_base[3:0]}`.
    pub(super) fn video_mode2(&self) -> u8 {
        self.hires_color_base << 4 | self.hires_matrix_base
    }

    /// `$D034` as read: `{2'b0, persistence_lock, extensions_lock, spi_lock,
    /// flash_verify_error, flash_busy, spi_q}` (H/registers_common.vi:1342-1362). The
    /// three low bits are the SPI devices' (B3): idle here.
    fn spi_read(&self) -> u8 {
        (self.persistence_lock as u8) << 5
            | (self.extensions_lock as u8) << 4
            | (self.spi_lock as u8) << 3
            | self.b3_spi_status()
    }

    /// B3 — `flash_verify_error`, `flash_busy`, `spi_q` from the flash/EEPROM devices.
    fn b3_spi_status(&self) -> u8 {
        0
    }

    /// The VRAM address a port names: `{hi, lo} + idx` (H/registers_ram.vi:258, 540).
    #[inline]
    pub(super) fn port_addr(&self, p: usize) -> u16 {
        u16::from_be_bytes([self.port_hi[p], self.port_lo[p]]).wrapping_add(self.port_idx[p] as u16)
    }

    /// A register value without side effects (`io_peek`, the doors).
    pub(super) fn peek_reg(&self, reg: u8) -> u8 {
        match reg {
            0x3b | 0x3e => {
                let p = (reg == 0x3e) as usize;
                if self.flag_regs_overlay {
                    self.overlay_peek(self.port_lo[p])
                } else {
                    self.vram[self.port_addr(p) as usize]
                }
            }
            _ => self.plain_reg(reg),
        }
    }

    /// The registers whose read has no side effect.
    fn plain_reg(&self, reg: u8) -> u8 {
        match reg {
            0x2f => (self.result32 >> 24) as u8,
            0x30 => (self.result32 >> 16) as u8,
            0x31 => (self.result32 >> 8) as u8,
            0x32 => self.result32 as u8,
            0x33 => self.divzero as u8,
            0x34 => self.spi_read(),
            0x35 => self.port_idx[0],
            0x36 => self.port_idx[1],
            0x37 => self.video_mode1(),
            0x38 => self.video_mode2(),
            0x39 => self.port_lo[0],
            0x3a => self.port_hi[0],
            0x3c => self.port_lo[1],
            0x3d => self.port_hi[1],
            0x3f => self.flags_read(),
            _ => 0xff,
        }
    }

    /// A CPU read of `$2F-$3F` while unlocked (H/registers_common.vi:1310-1394).
    pub(super) fn read_reg(&mut self, reg: u8) -> u8 {
        match reg {
            0x3b | 0x3e => {
                let p = (reg == 0x3e) as usize;
                self.port_selector = p as u8;
                self.read_ram(p)
            }
            _ => self.plain_reg(reg),
        }
    }

    /// `read_ram` (H/registers_ram.vi:55-266): the overlay or VRAM through port `p`,
    /// raising the auto inc/dec flag of the store it reads.
    fn read_ram(&mut self, p: usize) -> u8 {
        if !self.flag_regs_overlay {
            self.ram_r = true;
            return self.vram[self.port_addr(p) as usize];
        }
        let idx = self.port_lo[p];
        match idx {
            0x40..=0x7f => self.col_r = true,
            0xa0..=0xcf => self.luma_r = true,
            _ => {}
        }
        // An address with no register keeps `dbo` (the `default: ;` arm).
        self.overlay_value(idx).unwrap_or(self.dbo)
    }

    /// A store to `$2F-$3F` while unlocked (H/registers_common.vi:1432-1660). `cpu`:
    /// a 6510 bus cycle (sets the port's auto inc/dec flag); `false` for a door.
    pub(super) fn write_reg(&mut self, vic: &mut VicII, reg: u8, v: u8, cpu: bool) {
        match reg {
            0x2f => {
                self.op1 = (self.op1 & 0x00ff) | (v as u16) << 8;
                self.math_update();
            }
            0x30 => {
                self.op1 = (self.op1 & 0xff00) | v as u16;
                self.math_update();
            }
            0x31 => {
                self.op2 = (self.op2 & 0x00ff) | (v as u16) << 8;
                self.math_update();
            }
            0x32 => {
                self.op2 = (self.op2 & 0xff00) | v as u16;
                self.math_update();
            }
            0x33 => {
                self.operator = v;
                self.math_update();
            }
            0x34 => self.spi_write(v),
            0x35 => self.port_idx[0] = v,
            0x36 => self.port_idx[1] = v,
            0x37 => {
                self.hires_mode = v >> 5;
                self.hires_enabled = v & 0x10 != 0;
                self.hires_allow_bad = v & 0x08 != 0;
                self.hires_char_pixel_base = v & 0x07;
            }
            0x38 => {
                self.hires_matrix_base = v & 0x0f;
                self.hires_color_base = v >> 4;
            }
            0x39 => self.port_lo[0] = v,
            0x3a => self.port_hi[0] = v,
            0x3c => self.port_lo[1] = v,
            0x3d => self.port_hi[1] = v,
            0x3b | 0x3e => {
                let p2 = reg == 0x3e;
                if self.port_func[0] == 3 && self.port_func[1] == 3 && !p2 {
                    self.engine_start(vic, v);
                } else {
                    let p = p2 as usize;
                    self.port_selector = p as u8;
                    self.write_ram(p, v, cpu);
                }
            }
            0x3f => {
                self.port_func[0] = v & 3;
                self.port_func[1] = (v >> 2) & 3;
                self.flag_regs_overlay = v & 0x20 != 0;
                self.flag_persist = v & 0x40 != 0;
                if v & 0x80 != 0 {
                    self.lock();
                }
            }
            _ => {}
        }
    }

    /// `$D03F` bit 7: back to the locked state. Every value survives; the enhanced
    /// sprites switch off (H/vicii.v:375-378, `sprite_enh_en` clears while locked, the
    /// bases stay).
    fn lock(&mut self) {
        self.activated = false;
        self.sprite_enh_en = 0;
    }

    /// A port value write (`write_ram`, H/registers_ram.vi:280-545) through port `p`.
    fn write_ram(&mut self, p: usize, v: u8, cpu: bool) {
        if self.flag_regs_overlay {
            let idx = self.port_lo[p];
            let persist = self.flag_persist;
            self.overlay_write(idx, v, cpu, persist);
        } else {
            let a = self.port_addr(p);
            self.vram_store(a, v);
            // `video_ram_aw <= 1` has no from_cpu term in the RTL; a door's store is not
            // a bus cycle and moves no pointer.
            if cpu {
                self.ram_aw = true;
            }
        }
    }

    /// `$D034` store (H/registers_common.vi:1452-1525): the "SPI" guard sequence, then
    /// a bulk flash command (bit 7) or the bit-bang lines. Both drive B3's devices. Taken
    /// only while unlocked; "S" counts only from 0 [927 §6.1.8].
    fn spi_write(&mut self, v: u8) {
        if !self.spi_activated {
            match v {
                83 => {
                    if self.spi_activation_ctr == 0 {
                        self.spi_activation_ctr = 1;
                    }
                }
                80 => self.spi_activation_ctr = if self.spi_activation_ctr == 1 { 2 } else { 0 },
                73 => {
                    if self.spi_activation_ctr == 2 {
                        self.spi_activated = true;
                    } else {
                        self.spi_activation_ctr = 0;
                    }
                }
                _ => self.spi_activation_ctr = 0,
            }
            return;
        }
        // spi_lock must be open (1) for either.
        if !self.spi_lock {
            return;
        }
        if v & 0x80 != 0 {
            self.b3_flash_bulk(v & 3);
        } else {
            self.b3_spi_lines(v & 0x0f);
        }
    }

    /// B3 — a bulk flash operation (`FLASH_WRITE` 01 / `FLASH_READ` 10): VRAM at
    /// `{hi2, lo2}`, flash at `{idx1, hi1, lo1}`.
    fn b3_flash_bulk(&mut self, _op: u8) {}

    /// B3 — the bit-bang lines `{eeprom_s, spi_d, spi_c, flash_s}`.
    fn b3_spi_lines(&mut self, _lines: u8) {}

    // ── Math ────────────────────────────────────────────────────────────────────────

    /// `result32` / `divzero` from the operands and operator as they are now
    /// (H/registers_common.vi:801-835). The RTL evaluates this on every dot4x clock;
    /// the operands change only by a register store, so evaluating it after each
    /// store is the same function of the same inputs.
    ///
    /// Latency: the multiply is combinational, the divider (H/divide.v) is a free-running
    /// 17-clock iteration, so a quotient is ready at most 34 dot4x clocks (about one
    /// 6510 cycle) after the operand store. At 1 MHz the earliest read of `$D02F-$D033`
    /// after a store is three cycles later (an absolute store is an instruction's last
    /// cycle; the next one's own fetches come first), so no instruction sequence can see
    /// the divider working and the result is taken at once.
    ///
    /// The fork keeps the result in the operand registers, computes it on a store of
    /// `$D033` only, keeps the operands on a divide by zero and gives the signed
    /// remainder C's sign [927 §6.1.1]. Here, as in the RTL: a separate `result32`,
    /// divide by zero keeps the old result and sets the flag, and the signed remainder
    /// takes the quotient's sign (`divide.v`).
    pub(super) fn math_update(&mut self) {
        match self.operator {
            0 => {
                self.result32 = self.op1 as u32 * self.op2 as u32;
                self.divzero = false;
            }
            1 => {
                if self.op2 == 0 {
                    self.divzero = true;
                } else {
                    let (q, r) = (self.op1 / self.op2, self.op1 % self.op2);
                    self.result32 = (r as u32) << 16 | q as u32;
                    self.divzero = false;
                }
            }
            2 => {
                self.result32 = (self.op1 as i16 as i32).wrapping_mul(self.op2 as i16 as i32) as u32;
                self.divzero = false;
            }
            3 => {
                if self.op2 == 0 {
                    self.divzero = true;
                } else {
                    let (q, r) = signed_divide(self.op1, self.op2);
                    self.result32 = (r as u32) << 16 | q as u32;
                    self.divzero = false;
                }
            }
            _ => {}
        }
    }

    // ── Auto inc/dec ────────────────────────────────────────────────────────────────

    /// The auto inc/dec check, once per 6510 cycle at phi1 (H/registers_common.vi:
    /// 1895-1972): the pointer of the last-used port steps if a write raised its flag
    /// in the cycle before, or a read two cycles before; the flags then move on
    /// (`r2 <= r; r <= 0; aw <= 0`). So a write at cycle N moves the pointer for N+1, a
    /// read at N for N+2, and a read-modify-write `INC $D03B` (read N, dummy write N+1,
    /// write N+2) steps at N+2 and again at N+3: its final write lands at A+1 and the
    /// pointer ends at A+2. The fork's lazily applied due stamps (F/vicii-mem.c:1265-1370)
    /// give the same steps; this is their eager form.
    pub(super) fn autoinc_check(&mut self) {
        let step = self.ram_r2 || self.ram_aw || self.col_r2 || self.col_aw || self.luma_r2 || self.luma_aw;
        self.ram_r2 = self.ram_r;
        self.ram_r = false;
        self.ram_aw = false;
        self.col_r2 = self.col_r;
        self.col_r = false;
        self.col_aw = false;
        self.luma_r2 = self.luma_r;
        self.luma_r = false;
        self.luma_aw = false;
        if !step {
            return;
        }
        let p = self.port_selector as usize & 1;
        match self.port_func[p] {
            1 => {
                if self.port_lo[p] < 0xff {
                    self.port_lo[p] += 1;
                } else {
                    self.port_lo[p] = 0;
                    self.port_hi[p] = self.port_hi[p].wrapping_add(1);
                }
            }
            2 => {
                if self.port_lo[p] > 0 {
                    self.port_lo[p] -= 1;
                } else {
                    self.port_lo[p] = 0xff;
                    self.port_hi[p] = self.port_hi[p].wrapping_sub(1);
                }
            }
            _ => {}
        }
    }

    // ── Overlay ─────────────────────────────────────────────────────────────────────

    /// An overlay register's value, or `None` where the map has no register (the read
    /// then shows the stale `dbo`, H/registers_ram.vi:251). The fork reads back what was
    /// written there [927 §6.1.6].
    pub(super) fn overlay_value(&self, idx: u8) -> Option<u8> {
        Some(match idx {
            0x40..=0x7f => self.rgb[((idx >> 2) & 0x0f) as usize][(idx & 3) as usize] & 0x3f,
            0xa0..=0xaf => self.luma[(idx & 0x0f) as usize] & 0x3f,
            0xb0..=0xbf => self.phase[(idx & 0x0f) as usize],
            0xc0..=0xcf => self.amplitude[(idx & 0x0f) as usize] & 0x0f,
            0xd0..=0xdf => self.extended_palettes[(idx & 0x0f) as usize],
            ov::CFG_VERSION => self.cfg_version,
            0x00..=0x03 => self.magic[idx as usize],
            ov::CHIP_MODEL => self.chip & 3,
            ov::EEPROM_BANK => self.eeprom_bank & 3,
            // HOST_FLAGS (trx64uk 10): {host_flags[6], ~standard_sw, host_flags[5:0]}.
            ov::DISPLAY_FLAGS => (self.display_flags & 0xbf) | (!self.standard_sw as u8) << 6,
            ov::DISPLAY_FLAGS2 => self.display_flags2 & 0x05,
            ov::CURSOR_LO => self.hires_cursor_lo,
            ov::CURSOR_HI => self.hires_cursor_hi,
            ov::VERSION_MAJOR => VERSION_MAJOR,
            ov::VERSION_MINOR => VERSION_MINOR,
            0x90..=0x9b => VARIANT_NAME[(idx - 0x90) as usize],
            ov::BLANKING => self.blanking_level & 0x3f,
            ov::BURSTAMP => self.burst_amplitude & 0x0f,
            ov::CAP_LO => CAP_LO,
            ov::CAP_HI => CAP_HI,
            ov::SPRITE_ENH => self.sprite_enh_en,
            ov::SPRITE_ENH_BASE_MSB => self.sprite_enh_base_hi,
            0xe8..=0xef => self.sprite_enh_base_lo[(idx & 7) as usize],
            ov::CPU_START_LO => self.coproc.start_lo,
            ov::CPU_START_HI => self.coproc.start_hi,
            ov::CPU_CTRL => self.coproc.ctrl & 0x0f,
            // A, X, Y, SP, P, PC lo/hi: the co-processor core's registers (B3).
            0x23..=0x29 => self.b3_coproc_reg(idx),
            // {5'b0, stalled, hold, ~reset}; stalled is the core's (B3).
            ov::CPU_STATUS => (self.coproc.ctrl >> 2) & 0x02 | (!self.coproc.ctrl & 1),
            ov::CPU_SPEED => self.coproc.speed & 3,
            _ => return None,
        })
    }

    /// B3 — the co-processor core's A/X/Y/SP/P/PC at overlay `$23-$29`.
    fn b3_coproc_reg(&self, _idx: u8) -> u8 {
        0
    }

    /// `write_ram` with the overlay on (H/registers_ram.vi:289-533). `from_cpu`: the
    /// 6510's port store or an engine's copy (the RTL passes 1 for both); `false` for a
    /// door, which moves no pointer, selects no EEPROM bank and writes no enhanced
    /// sprite register. Palette, luma, phase, amplitude, blanking and burst writes go
    /// live only while the EEPROM bank is the live chip; they still persist into the
    /// selected bank. CHIP_MODEL is persisted only — the live chip changes at Kawari
    /// power-on (B3). The fork makes the read-only registers writable, masks nothing
    /// and ignores the bank [927 §6.1.6, §6.1.7]; the masks here are the RTL's: 6 bits
    /// RGB and luma, 8 phase, 4 amplitude.
    pub(super) fn overlay_write(&mut self, idx: u8, v: u8, from_cpu: bool, persist: bool) {
        let live = self.eeprom_bank == self.chip;
        match idx {
            0x40..=0x7f => {
                if from_cpu {
                    self.col_aw = true;
                }
                if live {
                    self.rgb[((idx >> 2) & 0x0f) as usize][(idx & 3) as usize] = v & 0x3f;
                }
                self.persist_eeprom(persist, idx, v & 0x3f);
            }
            0xa0..=0xcf => {
                if from_cpu {
                    self.luma_aw = true;
                }
                let c = (idx & 0x0f) as usize;
                let val = match idx {
                    0xa0..=0xaf => v & 0x3f,
                    0xb0..=0xbf => v,
                    _ => v & 0x0f,
                };
                if live {
                    match idx {
                        0xa0..=0xaf => self.luma[c] = val,
                        0xb0..=0xbf => self.phase[c] = val,
                        _ => self.amplitude[c] = val,
                    }
                }
                self.persist_eeprom(persist, idx, val);
            }
            0xd0..=0xdf => self.extended_palettes[(idx & 0x0f) as usize] = v,
            ov::CFG_VERSION => {
                self.cfg_version = v;
                self.persist_eeprom(persist, idx, v);
            }
            0x00..=0x03 => {
                self.magic[idx as usize] = v;
                self.persist_eeprom(persist, idx, v);
            }
            ov::CHIP_MODEL => self.persist_eeprom(persist, idx, v & 3),
            ov::EEPROM_BANK => {
                if from_cpu {
                    self.eeprom_bank = v & 3;
                }
            }
            ov::DISPLAY_FLAGS => {
                // host_flags[6:0] <= {data[7], data[5:0]}; persisted with bit 6 as 0.
                self.display_flags = v & 0xbf;
                self.persist_eeprom(persist, idx, v & 0xbf);
            }
            ov::DISPLAY_FLAGS2 => {
                self.display_flags2 = v & 0x05;
                self.persist_eeprom(persist, idx, v & 0x05);
            }
            ov::CURSOR_LO => self.hires_cursor_lo = v,
            ov::CURSOR_HI => self.hires_cursor_hi = v,
            // Enhanced sprites: a strobe to vicii.v, which takes it only while unlocked
            // (H/vicii.v:372-385). Never persisted.
            ov::SPRITE_ENH | ov::SPRITE_ENH_BASE_MSB | 0xe8..=0xef => {
                if from_cpu && self.activated {
                    match idx {
                        ov::SPRITE_ENH => self.sprite_enh_en = v,
                        ov::SPRITE_ENH_BASE_MSB => self.sprite_enh_base_hi = v,
                        _ => self.sprite_enh_base_lo[(idx & 7) as usize] = v,
                    }
                }
            }
            ov::BLANKING => {
                if live {
                    self.blanking_level = v & 0x3f;
                }
                self.persist_eeprom(persist, idx, v & 0x3f);
            }
            ov::BURSTAMP => {
                if live {
                    self.burst_amplitude = v & 0x0f;
                }
                self.persist_eeprom(persist, idx, v & 0x0f);
            }
            ov::CPU_START_LO => self.coproc.start_lo = v,
            ov::CPU_START_HI => self.coproc.start_hi = v,
            ov::CPU_CTRL => self.coproc.ctrl = v & 0x0f,
            ov::CPU_SPEED => self.coproc.speed = v & 3,
            // Read-only (version, CAP, variant) and unmapped addresses take nothing.
            _ => {}
        }
    }

    /// `persist_eeprom` (H/registers_ram.vi:18-36): with the persist flag set, a
    /// register write is saved — above `PER_CHIP_REG_START` into the selected bank's
    /// page, else into page 0. The persistence jumper blocks all but CHIP_MODEL.
    fn persist_eeprom(&mut self, persist: bool, reg: u8, val: u8) {
        if !persist || (self.persistence_lock && reg != ov::CHIP_MODEL) {
            return;
        }
        let addr = if reg > ov::PER_CHIP_REG_START {
            (self.eeprom_bank as u16) << 8 | reg as u16
        } else {
            reg as u16
        };
        self.b3_eeprom_write(addr, val);
    }

    /// B3 — one byte into the EEPROM image.
    fn b3_eeprom_write(&mut self, _addr: u16, _val: u8) {}
}

/// `divide.v` with `sign = 1`: divide the magnitudes, then negate quotient AND
/// remainder when the operand signs differ. So 7 / -2 = -3 r -1, and -7 / -2 = 3 r 1
/// (the remainder follows the quotient's sign, not the dividend's).
pub(super) fn signed_divide(a: u16, b: u16) -> (u16, u16) {
    let (sa, sb) = (a & 0x8000 != 0, b & 0x8000 != 0);
    let ma = if sa { (a as i16 as i32).unsigned_abs() } else { a as u32 };
    let mb = if sb { (b as i16 as i32).unsigned_abs() } else { b as u32 };
    let (q, r) = (ma / mb, ma % mb);
    if sa != sb {
        ((q as u16).wrapping_neg(), (r as u16).wrapping_neg())
    } else {
        (q as u16, r as u16)
    }
}
