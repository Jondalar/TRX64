//! kawari/coproc — the co-processor's wrapper, `videoram_cpu.v` around A1's core
//! (spec 927 §5.5, inventory §4).
//!
//! SPDX-License-Identifier: GPL-3.0-only — derived from vicii-kawari, see `mod.rs`.
//!
//! The core is [`KawariCpu`] (A1, a translation of Arlet Ottens' `cpu6502.v`). This file is
//! the RTL's `videoram_cpu.v` that ties it to VRAM port A, clock by clock at dot4x, 32
//! clocks per 6510 cycle (H/registers_common.vi:556 `.clk(clk_dot4x)`):
//!
//! - **Arbitration.** Port A belongs to the legacy master whenever `legacy_lock =
//!   l_busy | l_we | l_read` (an engine runs, the 6510's port write lands, the 6510's port
//!   read is in flight); the core wants it otherwise, if neither RESET nor HOLD is set
//!   (`cpu_want`). Overlay and register accesses are not port A accesses and do not stall
//!   it. The fork stalls only on engines [927 §6.1.10, §4.2 item 2].
//! - **Access counter.** A bus cycle is `acc_target + 1 = 1 + 2^speed` clocks: `acc_cnt`
//!   counts 0..=`1 << speed`, RDY is high on the last; a clock the core does not own resets
//!   it (`acc_cnt <= 0` on `!cpu_want`), so after a stall the access starts afresh.
//! - **Late write.** `cpu_addr_r`/`cpu_we_r`/`cpu_do_r` latch the core's AB/WE/DO on the
//!   RDY clock and drive port A during the next access: a write lands one bus cycle after
//!   the core presents it, and the byte read on an RDY clock is the one for the address
//!   latched on the RDY clock before (the block RAM's registered output, read-first:
//!   H/videoram.v `dout_a <= ram[addr_a]`).
//! - **Reset vector.** Any read whose registered address is `$FFFC/$FFFD` returns
//!   CPU_START_LO/HI (`cpu_di` shadow); writes there reach VRAM.
//! - **RDY-low clocks are clocked too:** the core's flags and `NMI_edge` are not RDY gated
//!   (A1), so every dot4x clock is one [`KawariCpu::clock`], held or not.
//!
//! The control registers reach the core one clock after the overlay write that sets them
//! (`cp.live`), as the RTL's `cpu_reset`/`cpu_hold`/... registers feed `videoram_cpu` on
//! the edge after the write. A C64 reset does not touch any of it (inventory §4.1).

use super::*;
use crate::kawari_cpu::KawariCpu;

/// The dot4x clock of a 6510 cycle (0 = the first of phi1) from which the 6510's port read
/// holds port A: `read_ram` runs from phi2 phase 6 (the address latch after RAS falls at
/// phase 4, H/addressgen.v `PAL/NTSC_D4X_RAS_FALL_P 4`), `video_ram_r` is visible from
/// phase 7 = clock 16 + 7. The B3 clocks of a cycle from here on run after the 6510's
/// access of that cycle (see `Kawari::cycle`).
pub(super) const TAIL_START: usize = 23;
/// Clocks of a cycle that run after the 6510's access.
pub(super) const TAIL_CLOCKS: usize = 32 - TAIL_START;

/// `videoram_cpu.v`'s own registers plus what the wrapper needs to clock it lazily.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoprocWrapper {
    /// `cpu_addr_r`, `cpu_we_r`, `cpu_do_r`.
    pub addr_r: u16,
    pub we_r: bool,
    pub do_r: u8,
    /// `acc_cnt`.
    pub acc_cnt: u8,
    /// Port A's registered read output as the core's last owned clock left it.
    pub dout: u8,
    /// `cpu_start`/`cpu_reset`/`cpu_hold`/`cpu_irq`/`cpu_nmi`/`cpu_speed` as the core sees
    /// them on this clock: the overlay registers one clock late.
    pub live: CoprocRegs,
    /// Whether the core owned port A on the last clock (`cpu_owns`), and the address it
    /// drove: what port A's output register holds for a legacy reader on the next clock.
    pub owned: bool,
    pub owned_addr: u16,
    /// The core is held (no port A) and a clock changed nothing: further held clocks with
    /// the same control inputs are the same fixed point and are skipped. Recomputed.
    #[serde(skip)]
    pub settled: bool,
}

/// What a monitor shows about the co-processor (part C's co-processor device).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CoprocStatus {
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub s: u8,
    pub p: u8,
    pub pc: u16,
    /// The core's microcode state (A1's `ABS0`..`ZPX1`).
    pub state: u8,
    /// In the reset sequence (`res`).
    pub in_reset_sequence: bool,
    /// CPU_CTRL bits.
    pub reset: bool,
    pub irq: bool,
    pub nmi: bool,
    pub hold: bool,
    pub speed: u8,
    pub start: u16,
    /// CPU_STATUS bit 2: legacy holds port A.
    pub stalled: bool,
    /// The address the next access drives, and whether it is a write.
    pub addr_r: u16,
    pub we_r: bool,
    /// Spec 927 §5.10 — the monitor's view. Between two instructions (`DECODE`, the
    /// previous one's register writes still to land on its RDY edge); the instruction there,
    /// or the one in flight; the registers as the next instruction sees them, a pending set
    /// over them; stopped at a boundary by the monitor; a register set not yet landed.
    pub at_boundary: bool,
    pub insn_pc: u16,
    pub next: [u8; 5],
    pub frozen: bool,
    pub set_pending: bool,
}

impl Kawari {
    /// `cpu_stalled = legacy_lock`, as a 6510 read of CPU_STATUS sees it: an engine, the
    /// 6510's port read in flight (`video_ram_r | video_ram_r2`), or the flash engine's
    /// port write of the last clock.
    pub(super) fn coproc_stalled(&self) -> bool {
        self.legacy_busy() || self.ram_r || self.ram_r2 || self.spi.flash_we
    }

    /// Overlay `$23-$29`: A, X, Y, SP, P, PC lo, PC hi, live (H/registers_ram.vi:229-243).
    pub(super) fn coproc_reg(&self, idx: u8) -> u8 {
        match idx {
            0x23 => self.cpu.a(),
            0x24 => self.cpu.x(),
            0x25 => self.cpu.y(),
            0x26 => self.cpu.s(),
            0x27 => self.cpu.p(),
            0x28 => self.cpu.pc() as u8,
            _ => (self.cpu.pc() >> 8) as u8,
        }
    }

    /// Overlay `$2A`: `{5'b0, cpu_stalled, cpu_hold, ~cpu_reset}`.
    pub(super) fn coproc_status_reg(&self) -> u8 {
        (self.coproc_stalled() as u8) << 2 | (self.coproc.ctrl >> 2) & 0x02 | (!self.coproc.ctrl & 1)
    }

    /// The co-processor can be skipped for a whole cycle: held (RESET or HOLD), at its
    /// fixed point, and no control write is on its way to it.
    #[inline]
    pub(super) fn coproc_idle(&self) -> bool {
        self.cp.settled && self.cp.live.ctrl & 0x09 != 0 && self.cp.live == self.coproc
    }

    /// One dot4x clock of `videoram_cpu.v`. `lock` = `legacy_lock` on this clock.
    #[inline]
    pub(super) fn coproc_clock(&mut self, lock: bool) {
        if self.coproc_debug_active() {
            return self.coproc_clock_dbg(lock);
        }
        let live = self.cp.live.clone();
        self.coproc_clock_core(lock, &live);
    }

    /// The clock itself, with the control inputs `c` (the live ones, or an owed clock's on
    /// a replay: `debug.rs`).
    #[inline]
    pub(super) fn coproc_clock_core(&mut self, lock: bool, c: &CoprocRegs) -> super::debug::Tick {
        let reset = c.ctrl & 0x01 != 0;
        let irq = c.ctrl & 0x02 != 0;
        let nmi = c.ctrl & 0x04 != 0;
        let hold = c.ctrl & 0x08 != 0;
        let want = !lock && !reset && !hold;
        if !want && self.cp.settled {
            self.cp.owned = false;
            return super::debug::Tick::default();
        }
        // acc_target = 1 + ((1 << speed) - 1)
        let target = 1u8 << (c.speed & 3);
        let ready = self.cp.acc_cnt == target;
        let rdy = want && ready;
        let a = self.cp.addr_r;
        let di = if a >> 1 == 0x7ffe {
            if a & 1 != 0 {
                c.start_hi
            } else {
                c.start_lo
            }
        } else {
            self.cp.dout
        };
        let pre_state = self.cpu.state();
        let (pre_res, pre_nmi_edge) = (self.cpu.in_reset_sequence(), self.cpu.nmi_edge());
        let (we0, do0) = (self.cp.we_r, self.cp.do_r);
        // The history: a DECODE RDY edge starts an instruction (`debug.rs`).
        let begin = if rdy && pre_state == crate::kawari_cpu::DECODE {
            Some(self.cp_edge_begin(di, irq))
        } else {
            None
        };
        let before = if want { None } else { Some((self.cpu.clone(), self.cp.we_r, self.cp.do_r)) };
        let out = self.cpu.clock(di, irq, nmi, rdy, reset);
        // Port A: the registered address drives it while the core owns it; the RAM's
        // output register takes the old byte, then the write lands (read-first).
        if want {
            let d = self.vram[a as usize];
            if self.cp.we_r && d != self.cp.do_r {
                let v = self.cp.do_r;
                self.vram_store(a, v, super::debug::VramSource::Coproc as u8);
                self.cp_store_landed(a, d, v);
            }
            self.cp.dout = d;
        }
        self.cp.owned = want;
        self.cp.owned_addr = a;
        if reset {
            self.cp.we_r = false;
            self.cp.do_r = 0;
            self.cp_cur = None;
        } else if rdy {
            self.cp.addr_r = out.ab;
            self.cp.we_r = out.we;
            self.cp.do_r = out.dout;
        }
        self.cp.acc_cnt = if reset || !want || ready { 0 } else { self.cp.acc_cnt + 1 };
        self.cp.settled = match before {
            Some((cpu, we, d)) => cpu == self.cpu && we == self.cp.we_r && d == self.cp.do_r,
            None => false,
        };
        if let Some(b) = begin {
            self.cp_edge_end(b);
        }
        super::debug::Tick {
            ran: true,
            rdy,
            reset,
            pre_state,
            pre_res,
            pre_nmi_edge,
            addr: a,
            we: we0,
            data: if we0 { do0 } else { di },
            edge: begin.is_some(),
        }
    }

    /// What a monitor shows about the co-processor.
    pub fn coproc_status(&self) -> CoprocStatus {
        CoprocStatus {
            a: self.cpu.a(),
            x: self.cpu.x(),
            y: self.cpu.y(),
            s: self.cpu.s(),
            p: self.cpu.p(),
            pc: self.cpu.pc(),
            state: self.cpu.state(),
            in_reset_sequence: self.cpu.in_reset_sequence(),
            reset: self.coproc.ctrl & 0x01 != 0,
            irq: self.coproc.ctrl & 0x02 != 0,
            nmi: self.coproc.ctrl & 0x04 != 0,
            hold: self.coproc.ctrl & 0x08 != 0,
            speed: self.coproc.speed & 3,
            start: u16::from_le_bytes([self.coproc.start_lo, self.coproc.start_hi]),
            stalled: self.coproc_stalled(),
            addr_r: self.cp.addr_r,
            we_r: self.cp.we_r,
            at_boundary: self.cpu.state() == crate::kawari_cpu::DECODE,
            insn_pc: self.coproc_insn_pc(),
            next: {
                let (a, x, y, s, p) = self.coproc_next_regs();
                [a, x, y, s, p]
            },
            frozen: self.coproc_frozen(),
            set_pending: self.coproc_pending_set().is_some(),
        }
    }
}

/// A fresh core as the bitstream brings it up: held in reset from configuration on.
pub(super) fn fresh_core() -> KawariCpu {
    let mut c = KawariCpu::new();
    // `cpu_reset = 1` from configuration: one reset clock zeroes A/X/Y/S and sets `res`
    // (A1: run at least one clock with reset high before use).
    c.clock(0, false, false, false, true);
    c
}
