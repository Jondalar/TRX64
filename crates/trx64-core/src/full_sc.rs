//! full_sc.rs — wires the C64 to its dedicated VERBATIM x64sc 6510 SC core.
//!
//! This is the production C64 CPU path (replacing the shared microcode-pattern
//! `cpu.rs` / `Cpu6510` for the full machine). The verbatim core lives in
//! `c64_6510core.rs` (a 1:1 port of VICE's x64sc `6510dtvcore.c` via
//! `c64cpusc.c` / `mainc64cpu.c`); this module implements its host-hook surface
//! [`C64Core6510Bus`] over the existing assembled bus ([`crate::full::FullBus`])
//! and drives `c64_6510core_execute` once per instruction.
//!
//! WHY: the SC core threads `vic_cycle()` (the per-CLK Phi1/Phi2 VIC tick) +
//! `check_ba()` (the VIC BA cycle-steal) + the interrupt-delay counters into
//! EVERY bus access — the cycle-exact coupling the old pattern engine could not
//! reproduce. The interrupt model is the real OPINFO + delay-cycle-counter
//! `IntStatus` woven into DO_INTERRUPT, not the pattern engine's opcode-value
//! approximation.
//!
//! Trace parity: the verbatim core's bus trait is observer-agnostic
//! (pure `read_raw`/`write_raw`). We emit the [`Observer`] events from inside the
//! bus methods (on_bus per real access) and from the run loop (on_instruction per
//! retire), stamped with the live `reg_pc` + `clk` the core threads — reproducing
//! the exact `.c64retrace` record stream `cpu.rs` produced (the conformance
//! oracle, = VICE).

use crate::c64_6510core::{
    c64_6510core_execute, C64Core6510, C64Core6510Bus, IntStatus, OPERAND_BYTES,
};
use crate::cpu_history::CpuHistoryRing;
use crate::delta_ring::DeltaRing;
use crate::full::FullBus;
use crate::{BusKind, Observer};

/// The SC bus: the C64 verbatim core's host-hook surface. Wraps the assembled
/// [`FullBus`] (reusing its EXACT PLA-banked read/write dispatch, the $DD00 IEC
/// push-flush, the keyboard, the side-effect queues) and adds:
///   * the [`Observer`] emit (on_bus per real Read/Write access),
///   * the live `reg_pc`/`clk` threading (read from the core via raw pointers so
///     each bus record is stamped exactly as `cpu.rs` stamped it),
///   * the verbatim-core cycle hooks (`vic_cycle` / `check_ba` / `process_alarms`).
pub struct FullScBus<'a, 'o, 'w, 'h, O: Observer> {
    /// The assembled bus — all banking / IO / IEC / keyboard dispatch is reused
    /// verbatim from here.
    pub fb: FullBus<'a>,
    /// Trace observer. on_bus is emitted from `read_raw`/`write_raw`.
    pub obs: &'o mut O,
    /// Always-on CPU-history ring (reverse-debug Phase 1a). `execute_one` pushes the
    /// retired instruction here beside the `Observer::on_instruction` trace hook —
    /// SAME fields, no second decode. Borrowed `&mut` from `Machine::cpu_history`
    /// each instruction. `None` only on the rare paths that build a bus without a
    /// live machine ring (none today; kept optional so a future caller can opt out
    /// without the ring leaking into the bus type's contract).
    pub cpu_history: Option<&'h mut CpuHistoryRing>,
    /// Always-on FULL-DELTA undo ring (reverse-debug Phase 1b). `write_raw` /
    /// `write_raw_dummy` forward each write's `{addr, old, new}` here via
    /// `record_write`; `execute_one` brackets the instruction with `begin` (CPU
    /// pre-state) / `commit` so the entry is self-sufficient to UNDO. SAME `'h`
    /// borrow lifetime as `cpu_history` (distinct field, so the two `&mut` borrows of
    /// `Machine` are disjoint). `None` only where a bus is built without a live ring.
    pub delta_ring: Option<&'h mut DeltaRing>,
    /// Per-address access-watch table (Spec 754 §3.3e watchpoint gate). `None`
    /// when no watchpoint is armed = the single zero-cost branch the TS BUG-049
    /// zero-idle-cost discipline requires; the `on_access` hook is reached ONLY
    /// when `Some(w)` AND `w[addr] != 0`. A non-zero entry arms the address; the
    /// POLICY (conditions/actions) lives outside the core in the observer.
    pub access_watch: Option<&'w [u8; 0x10000]>,
    /// Halt-requested latch. Set when a watched READ/WRITE's `on_access` returns
    /// `true` DURING an instruction; the run loop honors it at the NEXT
    /// instruction boundary (= TS `obs.haltRequested`, integrated-session.ts:989).
    /// Never re-enters the CPU mid-instruction.
    pub halt_requested: bool,
    /// Exec breakpoint set, so the core can stop right after an interrupt entry when the
    /// handler's first instruction is armed (see `C64Core6510Bus::stop_at_entry`).
    pub entry_break: Option<&'w std::collections::HashSet<u16>>,
    /// Per-PC exec-watch table, same purpose as `entry_break`.
    pub entry_exec_watch: Option<&'w [u8; 0x10000]>,
    /// Live `reg_pc` of the executing core (= the `pc` field of every bus record;
    /// `cpu.rs` passed `self.reg_pc`). Read-only raw pointer; the core invokes the
    /// bus synchronously and never holds a live `&mut` to `reg_pc` at the instant a
    /// bus method reads it (the same disjoint-field pattern the drive's `clk_ptr`
    /// uses). Set per instruction by the run loop.
    pub core_pc: *const u16,
    /// Live `clk` of the executing core (= the `cycle` field of every bus record;
    /// `cpu.rs` passed `self.clk` BEFORE the cycle's tick — the verbatim core's
    /// `read_raw`/`write_raw` likewise run BEFORE the matching `clk_inc`, so this
    /// raw read yields the same pre-increment clk). See `core_pc` for the safety
    /// argument.
    pub core_clk: *const u64,
    /// BUG-042 — live registers of the executing core, for the `AccessCtx` handed to
    /// `on_access`. Same disjoint-field raw-pointer pattern (and same safety argument)
    /// as `core_pc`/`core_clk` above: the core invokes the bus synchronously and holds
    /// no live `&mut` to its register file at the instant a bus method reads it.
    ///
    /// Without this an observer condition (`if a==$06`) was evaluated against a snapshot
    /// taken once per RUN SEGMENT, so it tested the accumulator of some earlier
    /// instruction — firing on the wrong events and missing the right ones, with output
    /// that looked entirely normal.
    pub core_regs: *const crate::c64_6510core::C64Core6510,
    /// Fetch-capture from `debug_maincpu` (called by the core right after the
    /// opcode + operands are fetched, BEFORE the opcode body runs). The run loop
    /// reads it back to emit the `on_instruction` CPU_STEP record with the right
    /// opcode-PC + operand bytes. `(opcode_pc, opcode, p1, p2hi, fetch_clk)`.
    pub fetch: Option<(u16, u8, u8, u8, u64)>,
    /// The opcode-PC + opcode of the instruction currently executing (latched by
    /// `debug_maincpu` at fetch). Used to compute the bus-record `pc` field to the
    /// TS/cpu.rs convention (= reg_pc AFTER the operand fetch), since the verbatim
    /// core advances `reg_pc` only in the opcode body's `inc_pc` — which runs AFTER
    /// the data read for read-ops, leaving the live `reg_pc` stale at the access.
    /// `(opcode_pc, opcode)`.
    pub cur_op: (u16, u8),
    /// True once `debug_maincpu` has fired for THIS execute call's opcode (i.e. the
    /// opcode body is running). Bus accesses BEFORE this (the prologue's pending
    /// IRQ/NMI/RESET dispatch — the dummy reads, stack pushes of PCH/PCL/P, and the
    /// vector reads) use the LIVE reg_pc directly (= cpu.rs `service_interrupt`,
    /// which pushed `self.reg_pc` — the return address). After the fetch, the body
    /// accesses use the post-fetch synthetic pc (`opcode_pc + 1 + OPERAND_BYTES`).
    pub fetched: bool,
}

impl<'a, 'o, 'w, 'h, O: Observer> FullScBus<'a, 'o, 'w, 'h, O> {
    /// The bus-record `pc` field, to the TS/cpu.rs convention: the reg_pc value
    /// cpu.rs had at the access (= opcode_pc + bytes consumed from the instruction
    /// stream). cpu.rs advanced reg_pc DURING the operand fetch, so by the body's
    /// data accesses reg_pc = opcode_pc + 1 + OPERAND_BYTES. The verbatim core
    /// advances reg_pc only in the opcode body's `inc_pc`, which for read-ops runs
    /// AFTER the data read — so the live `reg_pc` is still the opcode address there.
    ///
    /// Rule: if the live `reg_pc` has NOT yet advanced past the opcode address
    /// (`live == opcode_pc`, i.e. `inc_pc` hasn't run), use the synthetic
    /// post-fetch value `opcode_pc + 1 + OPERAND_BYTES[op]`. Otherwise the live
    /// reg_pc is already the correct post-advance value (e.g. JSR's pushes happen
    /// after `inc_pc(2)` → reg_pc = opcode_pc+2 = only-lo-consumed, the exact TS
    /// value; STA's write happens after `inc_pc` → reg_pc already correct), so use
    /// it directly.
    #[inline]
    fn pc(&self) -> u16 {
        // SAFETY: `core_pc` points at `C64Core6510.reg_pc`, disjoint from every
        // field `fb`/`obs` own; read synchronously inside a bus call the core
        // itself invoked; single-threaded; never aliased by a live `&mut` to that
        // same u16 at the instant of the read.
        let live = unsafe { *self.core_pc };
        // Pre-fetch phase (the prologue's interrupt/reset dispatch): the live
        // reg_pc is the value cpu.rs pushed/read with (the return address), so use
        // it directly. The opcode-body synthetic only applies once the instruction's
        // opcode has been fetched.
        if !self.fetched {
            return live;
        }
        let (opcode_pc, opcode) = self.cur_op;
        if live == opcode_pc {
            opcode_pc.wrapping_add(1 + OPERAND_BYTES[opcode as usize] as u16)
        } else {
            live
        }
    }
    /// Live executing-core `clk` (the bus-record `cycle`).
    #[inline]
    fn clk(&self) -> u64 {
        // SAFETY: same disjoint-field reasoning as `pc`.
        unsafe { *self.core_clk }
    }

    /// Keep the wrapped FullBus's master clock equal to the core's live clk. The
    /// verbatim core owns the authoritative clock (`C64Core6510.clk`); the CIAs
    /// and the IEC push-flush read the FullBus `clk`, so it must track the core's
    /// at every access instant (= VICE `maincpu_clk` shared by the alarm/IEC code).
    #[inline]
    fn sync_clk(&mut self) {
        let c = self.clk();
        self.fb.clk = c;
        self.fb.cia1.clk = c;
        self.fb.cia2.clk = c;
    }
}

impl<'a, 'o, 'w, 'h, O: Observer> FullScBus<'a, 'o, 'w, 'h, O> {
    /// BUG-042 — the per-access truth for `on_access`: pc/clk as the bus records them,
    /// registers as the core holds them at this instant.
    #[inline]
    fn access_ctx(&self) -> crate::AccessCtx {
        let c = unsafe { &*self.core_regs };
        crate::AccessCtx {
            pc: self.pc(),
            clk: self.clk(),
            a: c.reg_a,
            x: c.reg_x,
            y: c.reg_y,
            sp: c.reg_sp,
            p: c.reg_p,
        }
    }
}

impl<'a, 'o, 'w, 'h, O: Observer> C64Core6510Bus for FullScBus<'a, 'o, 'w, 'h, O> {
    fn stop_at_entry(&self, pc: u16) -> bool {
        self.entry_break.is_some_and(|b| b.contains(&pc))
            || self.entry_exec_watch.is_some_and(|w| w[pc as usize] != 0)
    }

    /// LOAD path (mainc64cpu.c:359-363) real read. Reuses [`FullBus`]'s banked
    /// read dispatch EXACTLY, then emits the `on_bus(Read)` record (+ any chip
    /// side-effect reads, e.g. the $DD00 IEC `iecReadPins` indirection, emitted
    /// BEFORE this load's own record — matching the TS `emitC64Access`-then-read
    /// order `cpu.rs` reproduced).
    /// Spec 868 — hand the sub-PHI2 position to the VIC, which is the only chip on this
    /// bus that samples finer than a cycle. Two stores, and only while a turbo divider
    /// is running: at 1 MHz this is never called.
    #[inline]
    fn set_turbo_phase(&mut self, phase: u32, div: u32) {
        self.fb.vic.turbo_phase = phase;
        self.fb.vic.turbo_div = div;
    }

    #[inline]
    fn vic_turbo_slots(&self) -> u32 {
        self.fb.vic.turbo_bus_slots()
    }

    /// CIA 1, CIA 2, IO1 and IO2 are bus cycles to a turbo CPU; the VIC, SID and colour
    /// RAM are fast; everything else is memory. Only where I/O is mapped.
    ///
    /// Spec 927 — a Kawari's own registers are bus cycles while it decodes them: its
    /// ports, math, flags and `$D034` act once per 6510 bus cycle (the auto-increment, the
    /// VRAM read in flight, the unlock sequence), and a turbo CPU must not hit them several
    /// times in one. As trx64uk's `c64_turbo.v` `c_kx` (PORT.md patch 29): `$D030-$D03F`
    /// and `$D02F` while unlocked, and any write to `$D03F` (the unlock sequence itself).
    #[inline]
    fn turbo_access_kind(&self, addr: u16, write: bool) -> u8 {
        use crate::c64_6510core::{
            TURBO_ACCESS_BUS, TURBO_ACCESS_FAST, TURBO_ACCESS_IO12, TURBO_ACCESS_MEMORY, TURBO_ACCESS_SID,
        };
        if !(0xd000..=0xdfff).contains(&addr) || !self.fb.config.io {
            TURBO_ACCESS_MEMORY
        } else if addr >= 0xde00 {
            TURBO_ACCESS_IO12
        } else if addr >= 0xdc00 {
            TURBO_ACCESS_BUS
        } else if (0xd400..0xd800).contains(&addr) {
            TURBO_ACCESS_SID
        } else if self.fb.kawari.as_deref().is_some_and(|k| k.turbo_bus_cycle(addr, write)) {
            TURBO_ACCESS_BUS
        } else {
            TURBO_ACCESS_FAST
        }
    }

    #[inline]
    fn read_raw(&mut self, addr: u16) -> u8 {
        self.sync_clk();
        let v = crate::cpu::Bus::read(&mut self.fb, addr);
        if self.fb.stalled != 0 {
            self.fb.stalled = 0;
            self.fb.stalled_on_bus = 0;
        }
        let pc = self.pc();
        let clk = self.clk();
        let mut se: Vec<(u16, u8)> = Vec::new();
        crate::cpu::Bus::take_side_effect_reads(&mut self.fb, &mut se);
        for (a, val) in se {
            self.obs.on_bus(BusKind::Read, a, val, pc, clk, 0);
        }
        self.obs.on_bus(BusKind::Read, addr, v, pc, clk, 0);
        // Spec 754 §3.3e watchpoint gate (= cpu65xx-vice.ts:468 loadRead):
        // `if (accessWatch && accessWatch[addr]) onObservedAccess("READ", ...)`.
        // None when no watchpoint armed = a single zero-cost branch.
        if let Some(w) = self.access_watch {
            if w[addr as usize] != 0 {
                self.halt_requested |= { let cx = self.access_ctx(); self.obs.on_access(BusKind::Read, addr, v, cx) };
            }
        }
        v
    }

    /// STORE path (mainc64cpu.c:372-379) real write. Reuses [`FullBus`]'s banked
    /// write dispatch EXACTLY, then emits the `on_bus(Write)` record (+ any chip
    /// side-effect writes, e.g. the CIA2 PA → $DD00 IEC re-push, emitted BEFORE the
    /// originating store's own record). The pre-write `old` byte is the RAM byte the
    /// store replaced, taken from the RAM array by the write dispatch (`FullBus::wr_old`,
    /// no bus read); a store that lands elsewhere (chip, cart, open window) reports 0.
    /// The trace carries `hasOld` only for $0002..$D000 (Spec 753), whatever the
    /// observer is handed here.
    #[inline]
    fn write_raw(&mut self, addr: u16, value: u8) {
        self.sync_clk();
        // reverse-debug Phase 1b — pre-write value of the $00/$01 CPU port (the trace
        // window excludes it, but the undo log must restore it). Only read for the
        // 2-byte port window — a rare write, so the branch is near-free on the hot path.
        let port_pre_old = if addr < 0x0002 {
            crate::cpu::Bus::read(&mut self.fb, addr)
        } else {
            0
        };
        crate::cpu::Bus::write(&mut self.fb, addr, value);
        // The pre-write byte is what the store OVERWROTE: the RAM byte the dispatch
        // replaced (read from the array inside `write`, no bus read, no cart read
        // accounting, no chip side effect). A store a chip, the cart or an open window
        // took replaced no RAM byte: 0.
        let land = self.fb.wr_land;
        let old = if land == crate::full::LAND_RAM { self.fb.wr_old } else { 0 };
        let pc = self.pc();
        let clk = self.clk();
        let mut se: Vec<(u16, u8, u8)> = Vec::new();
        crate::cpu::Bus::take_side_effect_writes(&mut self.fb, &mut se);
        for (a, v, o) in se {
            self.obs.on_bus(BusKind::Write, a, v, pc, clk, o);
        }
        self.obs.on_bus(BusKind::Write, addr, value, pc, clk, old);
        if land == crate::full::LAND_IO {
            self.obs.on_io_store(addr, value, pc);
        }
        // reverse-debug Phase 1b — feed the full-delta undo ring, keyed by where the
        // store LANDED: RAM -> the RAM byte it replaced; the $00/$01 port -> its pre-write
        // value; an I/O chip -> 0 (best-effort into the register shadows, chip counters
        // are out of scope; an I/O store writes no RAM beneath). A store the cartridge
        // consumed (flash content undo is out of scope) or an open window dropped changed
        // no RAM byte and is NOT recorded, so undo can never write a ROM/zero byte into
        // RAM. The side-effect writes (CIA->$DD00 IEC re-push etc.) are chip plumbing,
        // NOT undone.
        if let Some(dr) = self.delta_ring.as_deref_mut() {
            match land {
                crate::full::LAND_RAM => dr.record_write(addr, old, value),
                crate::full::LAND_PORT => dr.record_write(addr, port_pre_old, value),
                crate::full::LAND_IO => dr.record_write(addr, 0, value),
                _ => {}
            }
        }
        // Spec 754 §3.3e watchpoint gate (= cpu65xx-vice.ts:495 store):
        // `if (accessWatch && accessWatch[addr]) onObservedAccess("WRITE", ...)`.
        // A hit sets halt_requested; the run loop stops at the next boundary.
        if let Some(w) = self.access_watch {
            if w[addr as usize] != 0 {
                self.halt_requested |= { let cx = self.access_ctx(); self.obs.on_access(BusKind::Write, addr, value, cx) };
            }
        }
    }

    /// FETCH read (FETCH_OPCODE) — the opcode/operand byte fetch. Reuses the banked
    /// read dispatch, then emits a `BusKind::Fetch` record (FILTERED OUT of the
    /// trace by the observer, exactly as `cpu.rs::load_fetch` was). We do NOT drain
    /// side-effect reads here (a fetch is never a $DD00 PA sample).
    #[inline]
    fn read_raw_fetch(&mut self, addr: u16) -> u8 {
        self.sync_clk();
        let v = crate::cpu::Bus::read(&mut self.fb, addr);
        if self.fb.stalled != 0 {
            self.fb.stalled = 0;
            self.fb.stalled_on_bus = 0;
        }
        let pc = self.pc();
        let clk = self.clk();
        self.obs.on_bus(BusKind::Fetch, addr, v, pc, clk, 0);
        v
    }

    /// DUMMY read (mainc64cpu.c:365-369 minus check_ba). The bus side effect of a
    /// dummy read is real (VICE reads the actual address), but the observer FILTERS
    /// DummyRead out of the trace, so we do the banked read for its side effects and
    /// emit a DummyRead record (discarded). We must NOT drain side-effect reads here
    /// (a dummy read of $DD00 is not a real PA sample in the trace contract — and
    /// `cpu.rs::load_dummy` likewise never drained them).
    #[inline]
    fn read_raw_dummy(&mut self, addr: u16) -> u8 {
        self.sync_clk();
        // Spec 850 — `Cpu` is the standing kind; only the dummy paths flip it, and flip
        // it back, so the real accesses pay nothing for it.
        self.fb.access_kind = crate::expansion::AccessKind::Dummy;
        let v = crate::cpu::Bus::read(&mut self.fb, addr);
        self.fb.access_kind = crate::expansion::AccessKind::Cpu;
        if self.fb.stalled != 0 {
            self.fb.stalled = 0;
            self.fb.stalled_on_bus = 0;
        }
        let pc = self.pc();
        let clk = self.clk();
        self.obs.on_bus(BusKind::DummyRead, addr, v, pc, clk, 0);
        v
    }

    /// DUMMY write (mainc64cpu.c:382-388 minus the $ff00 reu hook). The RMW dummy
    /// write-back: VICE writes the OLD value, then the real STORE writes the new.
    /// For RAM that nets to the new value; for IO the shadow takes the old then new.
    /// DummyWrite is filtered out of the trace by the observer.
    #[inline]
    fn write_raw_dummy(&mut self, addr: u16, value: u8) {
        self.sync_clk();
        let port_pre_old = if addr < 0x0002 {
            crate::cpu::Bus::read(&mut self.fb, addr)
        } else {
            0
        };
        self.fb.access_kind = crate::expansion::AccessKind::Dummy;
        crate::cpu::Bus::write(&mut self.fb, addr, value);
        self.fb.access_kind = crate::expansion::AccessKind::Cpu;
        let land = self.fb.wr_land;
        let old = if land == crate::full::LAND_RAM { self.fb.wr_old } else { 0 };
        let pc = self.pc();
        let clk = self.clk();
        self.obs.on_bus(BusKind::DummyWrite, addr, value, pc, clk, old);
        // reverse-debug Phase 1b — the RMW dummy write-back is a real bus store; record
        // it so the undo restores `old` even if the instruction is interrupted between
        // the dummy and the real write. The real `write_raw` records a second entry
        // (old→new); `who_wrote`'s intra-instruction "last write wins" picks the real one.
        if let Some(dr) = self.delta_ring.as_deref_mut() {
            match land {
                crate::full::LAND_RAM => dr.record_write(addr, old, value),
                crate::full::LAND_IO => dr.record_write(addr, 0, value),
                crate::full::LAND_PORT => dr.record_write(addr, port_pre_old, value),
                _ => {}
            }
        }
    }

    /// check_ba (mainc64cpu.c:194-208) — the VIC BA cycle-steal. Reuses the
    /// FullBus's `check_ba_before_read` (= `vicii_steal_cycles`, which ticks the
    /// VIC + advances the shared clk + CIAs per stolen cycle). Returns the stolen
    /// count; the SC core's Exec adds it to `core.clk`. The `check_ba_low` /
    /// last_opcode_info ENABLES_IRQ steal-signal for SH*/CLI is not surfaced by the
    /// stock-machine VIC steal (no DMA controller wired), so we leave `loi`
    /// untouched — matching the old `Cpu6510` path, which also never set it.
    #[inline]
    fn check_ba(&mut self, _last_opcode_info: &mut u32, _check_ba_low: bool) -> u64 {
        self.sync_clk();
        let stolen = if O::RECORDS_VIC {
            self.fb.check_ba_g::<true>()
        } else {
            crate::cpu::Bus::check_ba_before_read(&mut self.fb)
        };
        // Spec 850 — the stall the next read is stretched over, handed to the port.
        if stolen != 0 {
            self.fb.stalled = stolen;
            self.fb.stalled_on_bus = self.fb.vic.last_steal_on_bus;
            // `maincpu_steal_cycles` (mainc64cpu.c:127-129): the alarms that fell due
            // while the VIC held the bus run before the CPU's access.
            let clk = self.fb.clk;
            self.fb.process_cia_alarms(clk);
        }
        stolen as u64
    }

    /// CLK_INC's per-cycle VIC tick (c64cpusc.c:47-51). The core has already
    /// incremented `core.clk` to `clk` and now ticks the VIC one cycle. We advance
    /// the VIC + both CIAs to `clk` (= `FullBus::tick` semantics, but pinned to the
    /// core's authoritative clk rather than self-incrementing the FullBus clock).
    #[inline]
    fn vic_cycle(&mut self, clk: u64) {
        let vbank = self.fb.vic_bank_base();
        let view = crate::vic::VicMemView {
            ram: self.fb.ram,
            char_rom: Some(self.fb.char_rom),
            color_ram: &self.fb.io[0x0800..0x0c00],
            vbank,
            romh: crate::full::vic_romh_window(
                self.fb.config.ultimax,
                self.fb.cartridge.as_deref(),
            ),
            kawari: self.fb.kawari.as_deref(),
        };
        if O::RECORDS_VIC {
            self.fb.vic.tick_g::<true>(&view);
        } else {
            self.fb.vic.tick(&view);
        }
        self.fb.kawari_cycle();
        self.fb.clk = clk;
        self.fb.cia1.clk = clk;
        self.fb.cia2.clk = clk;
    }

    /// PROCESS_ALARMS / `interrupt_delay` (`mainc64cpu.c:97-101`): dispatch every CIA
    /// alarm due at or before `clk` — one compare per chip when nothing is due.
    #[inline]
    fn process_alarms(&mut self, clk: u64) {
        self.fb.process_cia_alarms(clk);
        if self.fb.port_active {
            self.fb.process_cart_alarms(clk);
        }
    }

    /// The CIAs' `cia_set_int_clk` calls since the last replay, into IntStatus at their
    /// own clocks: CIA1 on /IRQ, CIA2 on /NMI.
    #[inline]
    fn drain_cia_int(&mut self, int: &mut IntStatus) {
        self.fb.drain_cia_int(int);
    }
    #[inline]
    fn vic_irq_line(&self) -> bool {
        self.fb.vic.irq_line
    }
    #[inline]
    fn expansion_irq_line(&self) -> bool {
        self.fb.port_lines().irq
    }
    #[inline]
    fn expansion_nmi_line(&self) -> bool {
        self.fb.port_lines().nmi
    }
    #[inline]
    fn expansion_active(&self) -> bool {
        self.fb.port_active
    }
    #[inline]
    fn restore_nmi_press(&self, clk: u64) -> bool {
        self.fb.keyboard.restore_press_edge(clk)
    }
    #[inline]
    fn nmi_vector_fetch(&mut self) {
        if self.fb.port_active {
            self.fb.cart_nmi_vector_fetch();
        }
    }

    /// cpu_reset (mainc64cpu.c:631-651) — invoked on the IK_RESET dispatch. The
    /// C64 reset vector ($FFFC/$FFFD) is read by DO_INTERRUPT itself (through
    /// `load`); there is no extra state to seed here for the stock machine (the
    /// power-on clk offset is set by the Machine's cold_reset). No-op.
    #[inline]
    fn cpu_reset(&mut self) {}

    /// Tracing hook (dtv:1822-1833) — called right after the opcode + operands are
    /// fetched (reg_pc still at the opcode address), BEFORE the opcode body runs.
    /// We capture the opcode-PC + opcode + operand bytes so the run loop can emit
    /// the `on_instruction` CPU_STEP record with the right fields (the verbatim
    /// core has no post-instruction register hook; the run loop reads the live regs
    /// after `execute` returns and pairs them with this fetch capture).
    #[inline]
    fn debug_maincpu(&mut self, pc: u16, clk: u64, op: u8, p1: u8, p2hi: u8) {
        self.fetch = Some((pc, op, p1, p2hi, clk));
        self.cur_op = (pc, op);
        self.fetched = true;
    }

    /// Interrupt-serviced hook — forwards the verbatim core's DO_INTERRUPT
    /// vector-selection event into the [`Observer`]. This is the ONLY producer of
    /// `Observer::on_interrupt` on the full SC path (the CPU-isolated `cpu.rs`
    /// path fires it directly from `service_interrupt`). Stamped with the
    /// (vector, clk) the core chose (= cpu65xx-vice.ts onInterruptServiced).
    #[inline]
    fn on_interrupt(&mut self, vector: u16, clk: u64) {
        self.obs.on_interrupt(vector, clk);
    }
}

/// Drive the C64 verbatim SC core for one whole instruction (plus any pending
/// interrupt / reset dispatch that runs first in the prologue), emitting the
/// `on_instruction` retire record for the executed opcode. Returns the JAM
/// disposition from [`c64_6510core_execute`].
///
/// `on_instruction` parity (= `cpu.rs`): the CPU_STEP record carries the
/// POST-instruction registers, the opcode-PC, the opcode, and the two raw operand
/// bytes, stamped at the clk `cpu.rs` used — which is the post-instruction clk
/// MINUS 1 (cpu.rs emitted `self.clk` BEFORE the retiring cycle's trailing tick;
/// the verbatim core's final `clk_inc` has already run by the time `execute`
/// returns, so we subtract that one trailing cycle). The `(opcode_pc, opcode, p1,
/// p2hi)` come from the `debug_maincpu` fetch capture; `p2hi` is the operand high
/// byte for 3-byte opcodes (0 for 1/2-byte, matching `cpu.rs`'s `b2`).
pub fn execute_one<O: Observer>(
    core: &mut C64Core6510,
    bus: &mut FullScBus<'_, '_, '_, '_, O>,
    int: &mut IntStatus,
) -> i32 {
    bus.fetch = None;
    // reverse-debug Phase 1b — open the full-delta undo entry with the CPU PRE-state
    // BEFORE the instruction runs (the state reverse-step lands on). The pre-PC is the
    // live reg_pc (= the opcode address, before any fetch advances it); `p` is the
    // COMPOSITE status (all flags intact — byte-exact restore, unlike the trace `p`).
    // Each store inside the instruction appends via `record_write`; `commit` publishes
    // it at retire. `begin` reads the pre-state cheaply (a few field copies into a
    // scratch); on the disabled path it is a single early-return.
    let pre_pc = core.reg_pc;
    let pre_a = core.reg_a;
    let pre_x = core.reg_x;
    let pre_y = core.reg_y;
    let pre_sp = core.reg_sp;
    let pre_p = core.status();
    let pre_clk = core.clk;
    // Spec 927 §5.10 — a co-processor frozen during the last C64 instruction replays the
    // clocks it owes from its next clock on.
    if let Some(k) = bus.fb.kawari.as_deref_mut() {
        if k.cp_frozen.is_some() {
            k.coproc_release();
        }
    }
    if let Some(dr) = bus.delta_ring.as_deref_mut() {
        dr.begin(pre_pc, pre_a, pre_x, pre_y, pre_sp, pre_p, pre_clk);
        // Spec 927 — Kawari logs its VRAM and DMA writes for this instruction only.
        if let Some(k) = bus.fb.kawari.as_deref_mut() {
            k.write_log.clear();
            k.log_writes = dr.enabled();
        }
    }
    let result = c64_6510core_execute(core, bus, int);
    if let Some((opcode_pc, opcode, _p1, _p2hi, _fetch_clk)) = bus.fetch.take() {
        // POST-instruction clk minus the one trailing clk_inc, reproducing
        // cpu.rs's pre-final-tick stamp (the CPU_STEP `cycle` field).
        let clk = core.clk.wrapping_sub(1);
        // The CPU_STEP record carries b1=operand-lo, b2=operand-hi, read from memory
        // at opcode_pc+1 / opcode_pc+2 (= cpu.rs `continue_instruction_cycle`'s
        // `bus.read(prev_pc+1/+2)` at the retire boundary, with the post-instruction
        // banking) — and 0 for the bytes the opcode does not have. JSR ($20) is a
        // 3-byte opcode whose high byte is fetched late (not in FETCH_OPCODE), so a
        // re-read from memory is the only source that is always correct.
        let nbytes = OPERAND_BYTES[opcode as usize];
        let b1 = if nbytes >= 1 {
            crate::cpu::Bus::read(&mut bus.fb, opcode_pc.wrapping_add(1))
        } else {
            0
        };
        let b2 = if nbytes >= 2 {
            crate::cpu::Bus::read(&mut bus.fb, opcode_pc.wrapping_add(2))
        } else {
            0
        };
        // `cpu.rs` emitted the RAW `reg_p` (with the N/Z shadows masked OUT — the
        // TS oracle's CPU_STEP `p` field carries only the non-N/Z flags + UNUSED,
        // NOT the composite status). The verbatim core's `reg_p` is likewise
        // P with P_ZERO|P_SIGN masked out.
        //
        // B-FLAG (bit 4) — trace-representation parity, NOT an execution change. The
        // verbatim VICE core RETAINS the BREAK bit in `reg_p` after a `PLP`/`RTI` pull
        // (PHP/BRK push B=1; PLP's `SET_STATUS` keeps it — c64_6510core `set_p` only
        // masks N/Z), so PLP-of-a-PHP'd-status leaves B=1 in `reg_p`. TS's
        // `Cpu65xxVice` CLEARS bit 4 on PLP (cpu.rs `set_flags(v & !0x10)`), so its
        // CPU_STEP `p` never carries B. The bit is execution-irrelevant — `php()`/
        // `brk()` re-OR `P_BREAK` on every push regardless of the stored value — so
        // masking it ONLY in this emitted trace record (never in the live `reg_p` the
        // core executes on) makes the `p` field match the TS single-path oracle
        // without perturbing the machine. Fixes `iso-trace-stack-flow` (PHP/PLP).
        const P_BREAK: u8 = 0x10;
        let p_field = core.reg_p & !P_BREAK;
        bus.obs.on_instruction(
            opcode_pc,
            opcode,
            b1,
            b2,
            core.reg_a,
            core.reg_x,
            core.reg_y,
            core.reg_sp,
            p_field,
            clk,
        );
        // reverse-debug Phase 1a — feed the always-on CPU-history ring with the SAME
        // retired-instruction fields (no second decode/step). Independent of `obs`:
        // the ring records even when tracing is off (NullSink) or a non-trace observer
        // (the breakpoint registry) is attached. The push is a few field stores into a
        // pre-allocated slab (CpuHistoryRing::push), zero-alloc on this ~1 MHz path.
        if let Some(ring) = bus.cpu_history.as_deref_mut() {
            ring.push(
                opcode_pc,
                opcode,
                b1,
                b2,
                core.reg_a,
                core.reg_x,
                core.reg_y,
                core.reg_sp,
                p_field,
                clk,
            );
        }
        // reverse-debug Phase 1b — stamp the SAME decoded opcode + operand bytes onto
        // the in-flight delta entry (opened by `begin` pre-execute, published by
        // `commit` below). Reuses the exact `opcode`/`b1`/`b2` locals — no re-fetch, no
        // extra read — so a `build_from_ring` trace carries a REAL disasm column
        // (LDA/STA/JMP/…) instead of opcode-0 (= BRK for every row). An interrupt-only
        // dispatch never enters this `fetch` block, so its entry keeps opcode 0.
        if let Some(dr) = bus.delta_ring.as_deref_mut() {
            dr.set_opcode(opcode, b1, b2);
        }
    }
    // TRX64 feature-request #2 — capture the WRITER's caller chain (top return-stack
    // frames) so `whowrote` can attribute a write done by a SHARED primitive (a common
    // copy/store/loader) to its CALL SITE, not just the leaf PC. Captured ONLY for
    // instructions that actually WROTE (the load/branch/compare majority pays nothing):
    // we gate on the in-flight write count, then read the top frames straight from RAM
    // (the 6502 stack is always $0100-$01FF = RAM, so this is a side-effect-free,
    // O(3) read). The frames live at the PRE-state SP (`pre_sp`): a JSR stacks PCL@sp+1,
    // PCH@sp+2 (high byte at the higher address), and RTS returns to that address + 1 —
    // so each frame's return address is `(PCH<<8 | PCL) + 1`. `depth` = how many of the
    // ≤3 frames fit before the stack underflows ($01FF).
    if bus.delta_ring.as_deref().map(|dr| dr.in_flight_write_count()).unwrap_or(0) > 0 {
        let ram = &bus.fb.ram;
        let mut chain = crate::delta_ring::CallerChain::default();
        // The 6502 stack grows DOWN: a push writes $0100+SP then SP--, so after a JSR
        // (PCH then PCL pushed) the SP points at the next free slot and the topmost
        // frame's bytes are at $0100+((SP+1)&FF) = PCL, $0100+((SP+2)&FF) = PCH. We walk
        // upward (SP += 2) for up to 3 frames, reading each frame's return address
        // (`(PCH<<8|PCL)+1`). Stop once SP reaches the empty-stack top ($FF/$FE — no more
        // pushed bytes above it). Addresses are masked to the $0100 page (RAM, so the
        // read is side-effect-free). Best-effort: a leaf that wasn't reached via JSR
        // reads whatever sits above SP, but the innermost frame is the high-value one and
        // the field report explicitly frames this as a heuristic top-of-stack snapshot.
        let mut sp = pre_sp;
        for k in 0..3usize {
            // An empty stack (SP == $FF) has no frame above it. SP == $FE has exactly one
            // frame (its 2 bytes at $01FF/$0100), which we DO read; the next iteration's
            // SP wraps to $00 → caught by the `sp == 0xFF`-equivalent guard below.
            if sp == 0xff {
                break;
            }
            // `sp` is u8, so `wrapping_add` keeps the offset within the $0100 page; add
            // the page base after masking to 0..=$FF.
            let lo = ram[0x0100 + sp.wrapping_add(1) as usize];
            let hi = ram[0x0100 + sp.wrapping_add(2) as usize];
            chain.frames[k] = u16::from_le_bytes([lo, hi]).wrapping_add(1);
            chain.depth = (k + 1) as u8;
            // Advance past this frame; if it would wrap past the top of the page the
            // stack is exhausted — no further frame.
            if sp >= 0xfe {
                break;
            }
            sp = sp.wrapping_add(2);
        }
        if let Some(dr) = bus.delta_ring.as_deref_mut() {
            dr.set_caller_chain(chain);
        }
    }
    // reverse-debug Phase 1b — publish the full-delta entry. Committed UNCONDITIONALLY
    // after the execute (not only inside the `fetch` block): an interrupt-only dispatch
    // (no normal opcode body) still pushed PCH/PCL/P onto the stack via `write_raw`, and
    // those pushes must be undoable as part of this execute's atomic delta. `commit`
    // pairs the recorded writes with the pre-state header `begin` opened (a no-op when
    // the ring is disabled or `begin` never ran).
    if let Some(dr) = bus.delta_ring.as_deref_mut() {
        if core.step_prologue_only && core.clk == pre_clk {
            // The monitor's boundary check took no interrupt: no cycle ran, nothing to undo.
            dr.abort();
        } else {
            // Spec 927 — Kawari's writes of this instruction join its entry.
            if let Some(k) = bus.fb.kawari.as_deref_mut() {
                for (space, addr, old, new) in k.write_log.drain(..) {
                    dr.record_space_write(space, addr, old, new);
                }
            }
            dr.commit();
        }
    }
    result
}
