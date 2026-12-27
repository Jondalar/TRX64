//! kawari/debug — the co-processor as a debug target, and VRAM watchpoints from every
//! source (spec 927 §5.10).
//!
//! SPDX-License-Identifier: GPL-3.0-only — derived from vicii-kawari, see `mod.rs`.
//!
//! **Boundaries.** An instruction boundary of A1's core is a clock after which the core is
//! in `DECODE`: the next opcode is on its way in and nothing of it has run. The previous
//! instruction's register and flag writes land on DECODE's RDY edge (`write_register` at
//! DECODE), so a monitor reads them through [`KawariCpu::committed`]. Every instruction is
//! one boundary to the next — an interrupt entry too (`BRK0..BRK3`, decided at the DECODE
//! edge), and an opcode the core decodes to nothing (it stays in DECODE one cycle).
//!
//! **Freeze.** The C64 core runs whole instructions, the co-processor up to dozens in one
//! of them. A stop of the co-processor (a step, a breakpoint, a watch hit) freezes it at
//! the boundary; the clocks of the rest of the C64 instruction are kept as *owed* — the
//! `legacy_lock` and the control registers each clock had — and the machine stops at the
//! C64 instruction's end. The next clock after that replays the owed clocks first, with
//! their own inputs, so the co-processor loses no clock and sees every stall where it was.
//! What the replay cannot give back: a port A byte another master changed inside the
//! frozen window is read at its new value, and the flash engine reads its own address
//! there instead of the one the core drove (`b3_clock`'s shared port read). A replay that
//! reaches the next stop freezes again with the rest still owed, so steps inside one C64
//! instruction do not move the C64.
//!
//! **Cost.** With nothing installed, frozen or pending, `coproc_clock` tests three
//! `Option`s and runs as before; the history ring (`chis`) and the store ring
//! (`whowrote vram`) take one compare per RDY clock and a slot write per instruction or
//! store. The VRAM watch is one `Option` test at each VRAM access of the other sources.

use super::*;
use crate::cpu_history::{CpuHistEntry, CpuHistoryRing};
use crate::kawari_cpu;

/// Watch bits in the load/store tables.
pub const WATCH_LOAD: u8 = 1;
pub const WATCH_STORE: u8 = 2;

/// Who touched VRAM. The code rides in the delta ring's space mark (`SPACE_VRAM | code << 4`)
/// so `whowrote vram` names the writer. 0 names none: a ring recorded before the writer was
/// kept. A host door (`kawari_write_vram`, the monitor) is no bus cycle and is not logged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum VramSource {
    /// The 6510 through `$D03B`/`$D03E`.
    Port = 1,
    Copy = 2,
    Fill = 3,
    /// DRAM↔VRAM DMA.
    Dma = 4,
    Blitter = 5,
    Coproc = 6,
    /// The bulk flash engine (`$D034`).
    Flash = 7,
    /// The VIC's hires and enhanced-sprite fetch (loads only).
    Vic = 8,
}

impl VramSource {
    pub fn name(self) -> &'static str {
        match self {
            VramSource::Port => "c64 port",
            VramSource::Copy => "copy",
            VramSource::Fill => "fill",
            VramSource::Dma => "dma",
            VramSource::Blitter => "blitter",
            VramSource::Coproc => "coproc",
            VramSource::Flash => "flash",
            VramSource::Vic => "vic fetch",
        }
    }

    pub fn from_code(c: u8) -> Option<VramSource> {
        Some(match c {
            1 => VramSource::Port,
            2 => VramSource::Copy,
            3 => VramSource::Fill,
            4 => VramSource::Dma,
            5 => VramSource::Blitter,
            6 => VramSource::Coproc,
            7 => VramSource::Flash,
            8 => VramSource::Vic,
            _ => return None,
        })
    }
}

/// A watch hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchHit {
    /// `true`: the VRAM table; `false`: the co-processor's bus table (its 64 KiB space,
    /// the `$FFFC/$FFFD` shadow included).
    pub vram: bool,
    pub store: bool,
    pub addr: u16,
    pub value: u8,
    pub source: VramSource,
    /// The C64 cycle it happened in.
    pub clk: u64,
    /// The co-processor instruction that made it (source `Coproc`), else 0.
    pub insn_pc: u16,
    /// Source `Coproc`: its A, X, Y, S, P at the access, the registers its instruction
    /// sees (the previous one's write-back landed on the DECODE edge). Else zero.
    pub regs: [u8; 5],
}

/// What one completed co-processor instruction was, for the monitor's flow tracker and
/// the trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    /// An opcode (`BRK` and `RTI` included: the opcode says which).
    Op,
    /// An interrupt entry through `$FFFE` / `$FFFA`.
    Irq,
    Nmi,
    /// The reset sequence after CPU_CTRL's RESET bit dropped (through `$FFFC`).
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoprocStep {
    pub kind: StepKind,
    /// The instruction's address (the interrupted one's for an entry).
    pub pc: u16,
    pub opcode: u8,
    pub b1: u8,
    pub b2: u8,
    /// Where the next instruction starts.
    pub pc_after: u16,
    /// Registers as the next instruction sees them.
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub s: u8,
    pub p: u8,
    pub clk: u64,
}

/// Run until …
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoprocGoal {
    /// … `n` more boundaries (`z`, `sd`). Breakpoints do not stop it (a step is a step).
    Steps(u32),
    /// … the next boundary at the address (`until`), or a breakpoint.
    Until(u16),
    /// … the instruction at PC is stepped over: a JSR runs to its RTS, an interrupt taken
    /// on the way through its RTI (`n`). A breakpoint inside stops it.
    Over,
    /// … the current frame returns (`ret`).
    Return,
}

/// Why the co-processor stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoprocStop {
    Goal,
    /// An exec breakpoint / exec observer at this PC.
    Exec(u16),
    /// A load/store watch of its own access (the hits say which).
    Watch,
}

/// What the daemon installs for one advance; never serialized, carried across a restore.
#[derive(Clone, Debug, Default)]
pub struct CoprocDebug {
    pub goal: Option<CoprocGoal>,
    /// Exec breakpoints and exec observers on the co-processor's PC.
    pub exec: Option<Box<[bool]>>,
    /// Load/store watch on the co-processor's bus (`WATCH_*` bits).
    pub bus: Option<Box<[u8]>>,
    /// Load/store watch on VRAM, every source.
    pub vram: Option<Box<[u8]>>,
    /// Keep each completed instruction in `steps`.
    pub record_steps: bool,
    // ── what happened ──
    pub stop: Option<CoprocStop>,
    pub hits: Vec<WatchHit>,
    pub steps: Vec<CoprocStep>,
    // ── walk state ──
    /// A watch hit of the co-processor's own access: stop at the next boundary.
    freeze_req: bool,
    level: i32,
    own_done: bool,
    vector: Option<StepKind>,
}

impl CoprocDebug {
    pub fn with_goal(goal: Option<CoprocGoal>) -> Self {
        CoprocDebug { goal, ..Default::default() }
    }

    /// A 64 KiB exec table with these addresses set.
    pub fn exec_table(pcs: impl IntoIterator<Item = u16>) -> Box<[bool]> {
        let mut t = vec![false; 0x10000].into_boxed_slice();
        for pc in pcs {
            t[pc as usize] = true;
        }
        t
    }

    /// A 64 KiB load/store table from `(lo, hi, bits)` ranges.
    pub fn watch_table(ranges: impl IntoIterator<Item = (u16, u16, u8)>) -> Box<[u8]> {
        let mut t = vec![0u8; 0x10000].into_boxed_slice();
        for (lo, hi, bits) in ranges {
            let mut a = lo;
            loop {
                t[a as usize] |= bits;
                if a == hi {
                    break;
                }
                a = a.wrapping_add(1);
            }
        }
        t
    }
}

/// One clock the frozen core did not take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwedClock {
    pub lock: bool,
    pub start_lo: u8,
    pub start_hi: u8,
    pub ctrl: u8,
    pub speed: u8,
}

impl OwedClock {
    fn live(&self) -> CoprocRegs {
        CoprocRegs { start_lo: self.start_lo, start_hi: self.start_hi, ctrl: self.ctrl, speed: self.speed }
    }
}

/// The co-processor stopped at a boundary (see the module doc). Machine state: it rides
/// in the checkpoint node.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoprocFreeze {
    pub owed: Vec<OwedClock>,
    /// The C64 instruction it stopped in is still running: its clocks are owed. Cleared at
    /// the next C64 instruction (or the monitor's catch-up); the next clock replays.
    pub holding: bool,
}

/// A monitor register set, landing at the next boundary (PC, and P so the DECODE edge's
/// interrupt test and BCD latch see it) and right after its DECODE edge (A, X, Y, S, P,
/// over the previous instruction's write-back). Machine state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoprocSet {
    pub a: Option<u8>,
    pub x: Option<u8>,
    pub y: Option<u8>,
    pub s: Option<u8>,
    pub p: Option<u8>,
    pub pc: Option<u16>,
    /// PC and P have landed at a boundary; the rest waits for its edge.
    pub at_boundary: bool,
}

/// The instruction in flight, as its DECODE edge started it. Rides in the checkpoint node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CurInsn {
    pub pc: u16,
    pub opcode: u8,
    pub b1: u8,
    pub b2: u8,
    pub intr: bool,
    pub clk: u64,
    /// Already in the history ring (a stop pushed it early).
    pub pushed: bool,
}

/// The co-processor's instruction history (`chis`): the C64 ring's entry type, its clock
/// stamp the C64 cycle the instruction completed in. Not serialized; a clone starts empty.
#[derive(Clone)]
pub struct CoprocHistory(pub CpuHistoryRing);

/// Entries in the co-processor's history ring (24 bytes each).
pub const COPROC_HISTORY: usize = 64 * 1024;

impl Default for CoprocHistory {
    fn default() -> Self {
        CoprocHistory(CpuHistoryRing::with_capacity(COPROC_HISTORY))
    }
}

impl std::fmt::Debug for CoprocHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CoprocHistory({} entries)", self.0.len())
    }
}

/// One store of the co-processor that reached VRAM.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoprocStore {
    pub clk: u64,
    pub pc: u16,
    pub addr: u16,
    pub old: u8,
    pub new: u8,
}

/// The co-processor's stores, newest last (`whowrote vram` names the instruction behind a
/// co-processor write the delta ring holds). Not serialized; a clone starts empty.
pub struct CoprocStores {
    slab: Box<[CoprocStore]>,
    head: u64,
}

pub const COPROC_STORES: usize = 16 * 1024;

impl Default for CoprocStores {
    fn default() -> Self {
        CoprocStores { slab: vec![CoprocStore::default(); COPROC_STORES].into_boxed_slice(), head: 0 }
    }
}

impl Clone for CoprocStores {
    fn clone(&self) -> Self {
        CoprocStores::default()
    }
}

impl std::fmt::Debug for CoprocStores {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CoprocStores({})", self.head)
    }
}

impl CoprocStores {
    #[inline]
    fn push(&mut self, s: CoprocStore) {
        let cap = self.slab.len() as u64;
        self.slab[(self.head % cap) as usize] = s;
        self.head += 1;
    }

    /// The newest store of `new` over `old` at `addr` in the C64 cycles `lo..=hi`.
    pub fn find(&self, addr: u16, old: u8, new: u8, lo: u64, hi: u64) -> Option<CoprocStore> {
        let cap = self.slab.len() as u64;
        let n = self.head.min(cap);
        (0..n)
            .map(|k| self.slab[((self.head - 1 - k) % cap) as usize])
            .take_while(|s| s.clk >= lo)
            .find(|s| s.addr == addr && s.old == old && s.new == new && s.clk <= hi)
    }
}

/// What one clock of the core did (for the slow path).
#[derive(Clone, Copy, Default)]
pub(super) struct Tick {
    pub ran: bool,
    pub rdy: bool,
    pub reset: bool,
    pub pre_state: u8,
    pub pre_res: bool,
    pub pre_nmi_edge: bool,
    /// The access this RDY clock completed: address, write, the byte written or read.
    pub addr: u16,
    pub we: bool,
    pub data: u8,
    /// A DECODE edge ran (the instruction it started is `cp_cur`).
    pub edge: bool,
}

impl Kawari {
    /// A byte of the co-processor's space as it reads it (the `$FFFC/$FFFD` shadow).
    pub fn coproc_peek(&self, addr: u16) -> u8 {
        match addr {
            0xfffc => self.coproc.start_lo,
            0xfffd => self.coproc.start_hi,
            _ => self.vram[addr as usize],
        }
    }

    /// The fast path's DECODE edge: what the instruction about to start is.
    #[inline]
    pub(super) fn cp_edge_begin(&self, di: u8, irq: bool) -> CurInsn {
        let (ir, intr) = self.cpu.decode_ir(di, irq);
        let pc = self.cpu.pc().wrapping_sub(1);
        CurInsn {
            pc,
            opcode: ir,
            b1: self.coproc_peek(pc.wrapping_add(1)),
            b2: self.coproc_peek(pc.wrapping_add(2)),
            intr,
            clk: self.clk,
            pushed: false,
        }
    }

    /// After a DECODE edge: the previous instruction's registers have landed — it goes into
    /// the history ring (an interrupt entry does not: the ring holds executed opcodes, as
    /// the C64's) — and the new one is in flight.
    #[inline]
    pub(super) fn cp_edge_end(&mut self, next: CurInsn) {
        if let Some(c) = self.cp_cur {
            if !c.pushed && !c.intr {
                let len = kawari_cpu::op_info(c.opcode).len;
                let cpu = &self.cpu;
                self.cp_hist.0.push(
                    c.pc,
                    c.opcode,
                    if len > 1 { c.b1 } else { 0 },
                    if len > 2 { c.b2 } else { 0 },
                    cpu.a(),
                    cpu.x(),
                    cpu.y(),
                    cpu.s(),
                    cpu.p(),
                    self.clk,
                );
            }
        }
        self.cp_cur = Some(next);
    }

    #[inline]
    pub(super) fn cp_store_landed(&mut self, addr: u16, old: u8, new: u8) {
        let pc = self.cp_cur.map_or(0, |c| c.pc);
        self.cp_stores.push(CoprocStore { clk: self.clk, pc, addr, old, new });
    }

    /// Whether the slow path has work.
    #[inline]
    pub(super) fn coproc_debug_active(&self) -> bool {
        self.cp_frozen.is_some() || self.cp_dbg.is_some() || self.cp_set.is_some()
    }

    /// `coproc_clock` with something installed, frozen or pending.
    pub(super) fn coproc_clock_dbg(&mut self, lock: bool) {
        if let Some(f) = self.cp_frozen.as_mut() {
            if f.holding {
                let c = &self.cp.live;
                f.owed.push(OwedClock {
                    lock,
                    start_lo: c.start_lo,
                    start_hi: c.start_hi,
                    ctrl: c.ctrl,
                    speed: c.speed,
                });
                self.cp.owned = false;
                return;
            }
            self.coproc_thaw();
            if let Some(f) = self.cp_frozen.as_mut() {
                // The replay reached the next stop: this clock is owed too.
                let c = &self.cp.live;
                f.owed.push(OwedClock {
                    lock,
                    start_lo: c.start_lo,
                    start_hi: c.start_hi,
                    ctrl: c.ctrl,
                    speed: c.speed,
                });
                self.cp.owned = false;
                return;
            }
        }
        let live = self.cp.live.clone();
        self.coproc_tick(lock, &live);
    }

    /// The C64 instruction the freeze happened in has ended: the owed clocks are replayed
    /// at the next clock.
    #[inline]
    pub(crate) fn coproc_release(&mut self) {
        if let Some(f) = self.cp_frozen.as_mut() {
            f.holding = false;
        }
    }

    /// Replay the owed clocks now (the monitor, before it runs the machine). `true` when the
    /// replay reached the next stop — the co-processor is frozen again and the C64 need not
    /// move.
    pub fn coproc_catch_up(&mut self) -> bool {
        self.coproc_release();
        self.coproc_thaw();
        if let Some(f) = self.cp_frozen.as_mut() {
            // Frozen again: the rest stays owed, and it holds until the machine runs.
            f.holding = true;
            return true;
        }
        false
    }

    fn coproc_thaw(&mut self) {
        let Some(f) = self.cp_frozen.take() else { return };
        let owed = f.owed;
        for (i, o) in owed.iter().enumerate() {
            if let Some(again) = self.cp_frozen.as_mut() {
                again.owed.extend_from_slice(&owed[i..]);
                break;
            }
            self.coproc_tick(o.lock, &o.live());
        }
        // A replayed clock's control inputs were not the live ones.
        self.cp.settled = false;
    }

    /// One clock with the debug checks.
    fn coproc_tick(&mut self, lock: bool, c: &CoprocRegs) {
        let t = self.coproc_clock_core(lock, c);
        if !t.ran || !t.rdy {
            return;
        }
        // The vector an entry takes is chosen at BRK2 (A1: `res` → $FFFC, `NMI_edge` →
        // $FFFA, else $FFFE).
        if t.pre_state == kawari_cpu::BRK2 {
            let kind = if t.pre_res {
                StepKind::Reset
            } else if t.pre_nmi_edge {
                StepKind::Nmi
            } else {
                StepKind::Irq
            };
            if let Some(d) = self.cp_dbg.as_deref_mut() {
                d.vector = Some(kind);
            }
        }
        if t.reset {
            return;
        }
        // The access this clock completed.
        if let Some(d) = self.cp_dbg.as_deref_mut() {
            let bit = if t.we { WATCH_STORE } else { WATCH_LOAD };
            let shadow = !t.we && t.addr >> 1 == 0x7ffe;
            let on_bus = d.bus.as_ref().is_some_and(|w| w[t.addr as usize] & bit != 0);
            let on_vram = !shadow && d.vram.as_ref().is_some_and(|w| w[t.addr as usize] & bit != 0);
            if on_bus || on_vram {
                let insn_pc = self.cp_cur.map_or(0, |c| c.pc);
                let c = &self.cpu;
                let regs = [c.a(), c.x(), c.y(), c.s(), c.p()];
                for vram in [false, true] {
                    if (vram && on_vram) || (!vram && on_bus) {
                        d.hits.push(WatchHit {
                            vram,
                            store: t.we,
                            addr: t.addr,
                            value: t.data,
                            source: VramSource::Coproc,
                            clk: self.clk,
                            insn_pc,
                            regs,
                        });
                    }
                }
                d.freeze_req = true;
            }
        }
        // P lands before the edge (`intr`, `adc_bcd` read I and D on it) and with the rest
        // after it, over the previous instruction's flags.
        if t.edge {
            if let Some(s) = self.cp_set.take() {
                if s.at_boundary {
                    let cpu = &mut self.cpu;
                    for (sel, v) in [('a', s.a), ('x', s.x), ('y', s.y), ('s', s.s)] {
                        if let Some(v) = v {
                            cpu.set_reg(sel, v);
                        }
                    }
                    if let Some(p) = s.p {
                        cpu.set_p(p);
                    }
                } else {
                    self.cp_set = Some(s);
                }
            }
        }
        if self.cpu.state() == kawari_cpu::DECODE {
            self.coproc_boundary();
        }
    }

    /// A boundary: the instruction in flight completed.
    fn coproc_boundary(&mut self) {
        let pc_now = self.cpu.pc().wrapping_sub(1);
        let cur = self.cp_cur;
        let mut stop: Option<CoprocStop> = None;
        if let Some(d) = self.cp_dbg.as_deref_mut() {
            let vector = d.vector.take();
            // The completed instruction: an opcode its DECODE edge started, an interrupt
            // entry, or the reset sequence (no edge started it).
            let (kind, op) = match cur {
                Some(c) if c.intr => (vector.unwrap_or(StepKind::Irq), 0x00),
                Some(c) => (StepKind::Op, c.opcode),
                None => (StepKind::Reset, 0x00),
            };
            let entry = kind != StepKind::Op;
            if d.record_steps {
                let (a, x, y, s, p) = self.cpu.committed();
                let c = cur.unwrap_or_default();
                d.steps.push(CoprocStep {
                    kind,
                    pc: c.pc,
                    opcode: op,
                    b1: c.b1,
                    b2: c.b2,
                    pc_after: pc_now,
                    a,
                    x,
                    y,
                    s,
                    p,
                    clk: self.clk,
                });
            }
            // The call depth (VICE `monitor_check_icount`, the C64 monitor's `run_through`):
            // a JSR or an interrupt entry opens a level, an RTS or RTI closes one (never
            // below 0). The first opcode run at level 0 is the one stepped over / whose frame
            // returns.
            let mut level_stop = false;
            if matches!(d.goal, Some(CoprocGoal::Over) | Some(CoprocGoal::Return)) {
                if entry {
                    d.level += 1;
                } else if !d.own_done && d.level == 0 {
                    d.own_done = true;
                    d.level = match (d.goal, op) {
                        (Some(CoprocGoal::Over), 0x20) => 1,
                        (Some(CoprocGoal::Over), _) => 0,
                        (_, 0x60) | (_, 0x40) => 0,
                        (_, 0x20) => 2,
                        _ => 1,
                    };
                } else {
                    match op {
                        0x20 => d.level += 1,
                        0x60 | 0x40 => d.level = (d.level - 1).max(0),
                        _ => {}
                    }
                }
                level_stop = d.own_done && d.level == 0;
            }
            let exec_hit = d.exec.as_ref().is_some_and(|t| t[pc_now as usize]);
            stop = match d.goal {
                Some(CoprocGoal::Steps(n)) => {
                    let n = n.saturating_sub(1);
                    d.goal = Some(CoprocGoal::Steps(n));
                    (n == 0).then_some(CoprocStop::Goal)
                }
                Some(CoprocGoal::Until(a)) if pc_now == a => Some(CoprocStop::Goal),
                _ if level_stop => Some(CoprocStop::Goal),
                // Inside a step-over / return only a level above 0 meets breakpoints.
                Some(CoprocGoal::Over) | Some(CoprocGoal::Return) if d.level == 0 => None,
                _ if exec_hit => Some(CoprocStop::Exec(pc_now)),
                _ => None,
            };
            if stop.is_none() && d.freeze_req {
                stop = Some(CoprocStop::Watch);
            }
            d.freeze_req = false;
        }
        // A pending set lands here (PC, and P before the edge).
        if let Some(s) = self.cp_set.as_mut() {
            if !s.at_boundary {
                s.at_boundary = true;
                if let Some(p) = s.p {
                    self.cpu.set_p(p);
                }
                if let Some(pc) = s.pc {
                    self.coproc_redirect(pc);
                }
            }
        }
        if let Some(why) = stop {
            self.coproc_freeze(why);
        }
    }

    /// Point the core at `pc` at a boundary: the opcode there is decoded next. A write the
    /// last access latched lands first (it would have landed during the opcode fetch).
    fn coproc_redirect(&mut self, pc: u16) {
        if self.cp.we_r {
            let (a, v) = (self.cp.addr_r, self.cp.do_r);
            if self.vram[a as usize] != v {
                let old = self.vram[a as usize];
                self.vram_store(a, v, VramSource::Coproc as u8);
                self.cp_store_landed(a, old, v);
            }
        }
        self.cpu.redirect(pc);
        self.cp.addr_r = pc;
        self.cp.we_r = false;
        self.cp.do_r = 0;
        self.cp.acc_cnt = 0;
        if let Some(c) = self.cp_cur.as_mut() {
            c.pushed = true; // what was in flight was cut off, not completed
        }
    }

    fn coproc_freeze(&mut self, why: CoprocStop) {
        if let Some(d) = self.cp_dbg.as_deref_mut() {
            d.stop = Some(why);
        }
        // The completed instruction goes into the history now, with its registers as the
        // next instruction will see them, so `chis` at the stop ends with it.
        if let Some(c) = self.cp_cur.as_mut() {
            if !c.pushed && !c.intr {
                c.pushed = true;
                let c = *c;
                let (a, x, y, s, p) = self.cpu.committed();
                let len = kawari_cpu::op_info(c.opcode).len;
                self.cp_hist.0.push(
                    c.pc,
                    c.opcode,
                    if len > 1 { c.b1 } else { 0 },
                    if len > 2 { c.b2 } else { 0 },
                    a,
                    x,
                    y,
                    s,
                    p,
                    self.clk,
                );
            }
        }
        self.cp_frozen = Some(CoprocFreeze { owed: Vec::new(), holding: true });
        self.cp.settled = false;
        self.cp.owned = false;
        self.dbg_attention = true;
    }

    /// A VRAM load or store of another source met the watch: the machine stops at the end
    /// of the C64 instruction (the co-processor runs on to it).
    #[inline]
    pub(super) fn vram_watch(&mut self, store: bool, addr: u16, value: u8, src: u8) {
        let Some(d) = self.cp_dbg.as_deref_mut() else { return };
        let Some(w) = d.vram.as_ref() else { return };
        let bit = if store { WATCH_STORE } else { WATCH_LOAD };
        if w[addr as usize] & bit == 0 {
            return;
        }
        let Some(source) = VramSource::from_code(src) else { return };
        if source == VramSource::Coproc {
            return; // the RDY clock records the co-processor's own accesses
        }
        d.hits.push(WatchHit { vram: true, store, addr, value, source, clk: self.clk, insn_pc: 0, regs: [0; 5] });
        self.dbg_attention = true;
    }

    /// The VRAM load table for the VIC's fetch, when one is installed.
    #[inline]
    pub(crate) fn vram_load_watch(&self) -> Option<&[u8]> {
        self.cp_dbg.as_deref()?.vram.as_deref()
    }

    /// Drain the VIC fetch's watch hits (recorded by `KawariVideo`, which sees `Kawari`
    /// only shared).
    pub(super) fn take_vic_hits(&mut self, vic: &mut VicII) {
        let Some(kw) = vic.kw.as_deref_mut() else { return };
        if kw.watch_hits.is_empty() {
            return;
        }
        if let Some(d) = self.cp_dbg.as_deref_mut() {
            for (addr, value) in kw.watch_hits.drain(..) {
                d.hits.push(WatchHit {
                    vram: true,
                    store: false,
                    addr,
                    value,
                    source: VramSource::Vic,
                    clk: self.clk,
                    insn_pc: 0,
                    regs: [0; 5],
                });
            }
            self.dbg_attention = true;
        } else {
            kw.watch_hits.clear();
        }
    }

    // ── The monitor's door ──────────────────────────────────────────────────────────

    /// Install (or with `None` remove) the debug state for an advance. A removed one is
    /// returned with what it collected.
    pub fn coproc_debug_swap(&mut self, d: Option<CoprocDebug>) -> Option<CoprocDebug> {
        std::mem::replace(&mut self.cp_dbg, d.map(Box::new)).map(|b| *b)
    }

    pub fn coproc_debug(&self) -> Option<&CoprocDebug> {
        self.cp_dbg.as_deref()
    }

    /// Set registers: at a frozen boundary PC lands now, else at the next boundary; A, X,
    /// Y, S and P at the DECODE edge after it (see [`CoprocSet`]). Refused while RESET or
    /// HOLD keeps the core from running.
    pub fn coproc_set(&mut self, set: CoprocSet) -> Result<(), String> {
        if self.coproc.ctrl & 0x01 != 0 {
            return Err("the co-processor is held in reset (CPU_CTRL bit 0)".into());
        }
        if self.coproc.ctrl & 0x08 != 0 {
            return Err("the co-processor is held (CPU_CTRL bit 3)".into());
        }
        let mut s = match self.cp_set.take() {
            Some(old) => CoprocSet {
                a: set.a.or(old.a),
                x: set.x.or(old.x),
                y: set.y.or(old.y),
                s: set.s.or(old.s),
                p: set.p.or(old.p),
                pc: set.pc.or(old.pc),
                at_boundary: old.at_boundary && set.pc.is_none() && set.p.is_none(),
            },
            None => set,
        };
        if self.cpu.state() == kawari_cpu::DECODE && !s.at_boundary {
            // Between instructions now (frozen, or a fresh stop): PC and P land at once.
            s.at_boundary = true;
            if let Some(p) = s.p {
                self.cpu.set_p(p);
            }
            if let Some(pc) = s.pc {
                self.coproc_redirect(pc);
            }
        }
        self.cp_set = Some(s);
        Ok(())
    }

    /// The pending set, if one has not landed completely.
    pub fn coproc_pending_set(&self) -> Option<&CoprocSet> {
        self.cp_set.as_ref()
    }

    /// The registers as the next instruction sees them: `(A, X, Y, S, P)` with a pending
    /// set over them.
    pub fn coproc_next_regs(&self) -> (u8, u8, u8, u8, u8) {
        let (mut a, mut x, mut y, mut s, mut p) = self.cpu.committed();
        if let Some(st) = &self.cp_set {
            a = st.a.unwrap_or(a);
            x = st.x.unwrap_or(x);
            y = st.y.unwrap_or(y);
            s = st.s.unwrap_or(s);
            p = st.p.map_or(p, |v| v | 0x30);
        }
        (a, x, y, s, p)
    }

    /// The instruction at a boundary, else the one in flight.
    pub fn coproc_insn_pc(&self) -> u16 {
        if self.cpu.state() == kawari_cpu::DECODE {
            self.cpu.pc().wrapping_sub(1)
        } else {
            self.cp_cur.map_or(self.cpu.pc(), |c| c.pc)
        }
    }

    /// The co-processor's last `n` instructions, oldest first.
    pub fn coproc_history(&self, n: usize, out: &mut Vec<CpuHistEntry>) {
        self.cp_hist.0.last_n(n, out);
    }

    /// The co-processor's instructions in the C64 cycles `lo..=hi`.
    pub fn coproc_history_window(&self, lo: u64, hi: u64, out: &mut Vec<CpuHistEntry>) -> usize {
        self.cp_hist.0.window_by_cycle(lo, hi, out)
    }

    pub fn coproc_history_span(&self) -> Option<(u64, u64)> {
        self.cp_hist.0.cycle_span()
    }

    /// The co-processor store behind a VRAM write the delta ring holds.
    pub fn coproc_store_for(&self, addr: u16, old: u8, new: u8, lo: u64, hi: u64) -> Option<CoprocStore> {
        self.cp_stores.find(addr, old, new, lo, hi)
    }

    /// The frozen state (`true` = stopped at a boundary with clocks owed or holding).
    pub fn coproc_frozen(&self) -> bool {
        self.cp_frozen.is_some()
    }

    /// The machine-level stop request: the run loop ends at the C64 instruction's end.
    #[inline]
    pub fn debug_attention(&self) -> bool {
        self.dbg_attention
    }

    pub fn clear_debug_attention(&mut self) {
        self.dbg_attention = false;
    }
}
