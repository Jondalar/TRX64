//! Spec 927 §5.10 — Kawari's co-processor as a debug target, the daemon's half: the verbs
//! that run the machine for it (`z`, `n`, `ret`, `until`, `sd`, `sf`, `nf`), its `chis`,
//! the refusals (`rstep`, `g <addr>`), and what the gated run does for its breakpoints,
//! its observers, the VRAM watches and the `kawari-coproc` trace domain.
//!
//! The co-processor is clocked by the machine, so every one of these runs the C64 and all
//! that is clocked with it; the core stops at the co-processor's instruction boundary and
//! the run returns at the C64's (`RunStop::Coproc`).

use super::*;
use trx64_core::kawari::{CoprocDebug, CoprocGoal, CoprocStep, CoprocStop, StepKind, VramSource};
use trx64_monitor::coproc as mc;

/// A co-processor goal reached, or not: the C64 cycles it ran, why it stopped (`None`:
/// the cap), the co-processor instructions it completed.
pub(crate) struct GoalRun {
    pub cyc: u64,
    pub stop: Option<CoprocStop>,
    pub steps: u64,
}

/// One run segment of a goal, in C64 cycles: the steps are drained between segments, so a
/// long `until` holds at most one segment's worth.
const GOAL_SEGMENT: u64 = 20_000;

/// Run the machine until the co-processor reaches `goal`, or `cap` C64 cycles. `with_bps`:
/// its numbered breakpoints stop the goal (`until`, `n`, `ret`; a step is a step). Every
/// completed instruction goes to `on_step`, and to its flow tracker when `feed_flow`.
pub(crate) fn run_goal(
    st: &mut State,
    verb: &str,
    goal: CoprocGoal,
    with_bps: bool,
    cap: u64,
    feed_flow: bool,
    mut on_step: impl FnMut(&CoprocStep),
) -> Result<GoalRun, String> {
    mc::runnable(&st.session.machine, verb)?;
    if !full_machine_gate(&st.session) {
        return Err(format!(
            "{verb}: the co-processor runs on the full machine only — this session is a declared exerciser"
        ));
    }
    st.session.running = false;
    let mut d = CoprocDebug::with_goal(Some(goal));
    d.record_steps = true;
    if with_bps {
        let bps: Vec<u16> = st.mon.coproc_breakpoints.entries.iter().filter(|e| e.enabled).map(|e| e.pc).collect();
        if !bps.is_empty() {
            d.exec = Some(CoprocDebug::exec_table(bps));
        }
    }
    let State { session, mon, .. } = &mut *st;
    let m = &mut session.machine;
    m.kawari_coproc_debug(Some(d))?;
    let start = m.clk;
    let mut steps = 0u64;
    // Clocks a stop left owed run first: the goal may lie inside them.
    m.kawari_coproc_catch_up();
    loop {
        let mut d = m.kawari_coproc_debug(None)?.ok_or("the co-processor's debug state went missing")?;
        if feed_flow {
            mc::apply_steps(&mut mon.coproc_flow, &d.steps);
        }
        for s in &d.steps {
            on_step(s);
        }
        steps += d.steps.len() as u64;
        d.steps.clear();
        let elapsed = m.clk.wrapping_sub(start);
        if d.stop.is_some() || elapsed >= cap {
            return Ok(GoalRun { cyc: elapsed, stop: d.stop, steps });
        }
        m.kawari_coproc_debug(Some(d))?;
        let seg = GOAL_SEGMENT.min(cap - elapsed);
        let max_instr = seg.div_ceil(2) * m.turbo_divider() + 1000;
        m.run_for_full_capped_dbg(seg, max_instr, None, None, None, &mut NullSink, |_, _, _, _, _, _, _| {});
    }
}

/// The instruction the co-processor stands on, listed as its core decodes it.
fn landing(st: &mut State) -> (u16, String) {
    let m = &st.session.machine;
    let pc = m.kawari_coproc_status().map_or(0, |c| c.insn_pc);
    let (_, line) = mc::disasm_line(m, pc);
    st.mon.state.disasm_cursor = Some(pc);
    (pc, line)
}

fn why(stop: Option<CoprocStop>) -> StopWhy {
    match stop {
        Some(CoprocStop::Exec(_)) => StopWhy::UserBp,
        Some(_) => StopWhy::Clean,
        None => StopWhy::Cap,
    }
}

/// The caps, in C64 cycles. A step ends within a few hundred cycles unless the 6510 or an
/// engine holds the port the whole time; `next`/`return` and `until` are the C64's verbs'
/// budgets.
const STEP_CAP: u64 = 10_000_000;
const OVER_CAP: u64 = 20_000_000;
const UNTIL_CAP: u64 = 200_000_000;

/// `z`, `n`, `ret` on the co-processor.
fn step(st: &mut State, tag: &str, goal: CoprocGoal) -> Result<String, String> {
    let (with_bps, cap) = match goal {
        CoprocGoal::Steps(_) => (false, STEP_CAP),
        _ => (true, OVER_CAP),
    };
    let r = run_goal(st, tag, goal, with_bps, cap, true, |_| {})?;
    let (_, line) = landing(st);
    Ok(land_line(&line, &format!("coproc {tag}"), r.cyc, st.mon.coproc_flow.current_flow(), why(r.stop)))
}

/// `until <addr>` on the co-processor: its next instruction boundary at the address, or one
/// of its breakpoints.
fn until(st: &mut State, toks: &[String]) -> Result<String, String> {
    let addr = toks
        .get(1)
        .and_then(|t| parse_hex(t))
        .map(|v| (v & 0xffff) as u16)
        .ok_or("until: usage: until <addr>")?;
    let r = run_goal(st, "until", CoprocGoal::Until(addr), true, UNTIL_CAP, true, |_| {})?;
    let (pc, _) = landing(st);
    Ok(match r.stop {
        Some(_) => format!("coproc until ${addr:04x} reached -> .V:{pc:04x} ({} instr, {} cyc)", r.steps, r.cyc),
        None => format!("coproc until ${addr:04x} NOT reached ({} instr, {} cyc, pc=${pc:04x})", r.steps, r.cyc),
    })
}

/// `sd [n]` on the co-processor: n of its instructions, the path they took (each address
/// once, loops folded), then the machine put back where it was.
fn sd(st: &mut State, toks: &[String]) -> Result<String, String> {
    let n = toks
        .get(1)
        .and_then(|t| t.parse::<i64>().ok())
        .filter(|n| *n != 0)
        .unwrap_or(50)
        .clamp(1, 100_000) as u32;
    mc::runnable(&st.session.machine, "sd")?;
    let cp = trx64_core::c64re_snapshot::capture_runtime_checkpoint(&st.session.machine, "", "", None, None, None, None);
    let was_running = st.session.running;
    let mut order: Vec<u16> = Vec::new();
    let mut count: std::collections::HashMap<u16, u32> = std::collections::HashMap::new();
    let r = run_goal(st, "sd", CoprocGoal::Steps(n), false, STEP_CAP + n as u64 * 1_000, false, |s| {
        if s.kind == StepKind::Op {
            if !count.contains_key(&s.pc) {
                order.push(s.pc);
            }
            *count.entry(s.pc).or_insert(0) += 1;
        }
    });
    let land = st.session.machine.kawari_coproc_status().map_or(0, |c| c.insn_pc);
    let restore_err = trx64_core::c64re_snapshot::restore_runtime_checkpoint(&mut st.session.machine, &cp).err();
    st.session.machine.sync_after_monitor();
    st.session.running = was_running;
    let r = r?;
    let m = &st.session.machine;
    let mut lines: Vec<String> = order
        .iter()
        .map(|&pc| {
            let (_, line) = mc::disasm_line(m, pc);
            match count[&pc] {
                1 => line,
                c => format!("{line}   x{c}"),
            }
        })
        .collect();
    lines.push(format!(
        "-- sd coproc: {} steps, {} distinct addrs -> .V:{land:04x}{}",
        r.steps,
        order.len(),
        if r.stop.is_none() { "  (CAP)" } else { "" }
    ));
    if let Some(e) = restore_err {
        lines.push(format!("(sd: could not restore — machine ADVANCED) [{e}]"));
    }
    Ok(lines.join("\n"))
}

/// `sf` / `nf` on the co-processor: step into / over until it is in the focused flow.
fn focus_step(st: &mut State, over: bool) -> Result<String, String> {
    let want = st.mon.coproc_flow.effective_focus();
    let bps: std::collections::HashSet<u16> = st.mon.coproc_breakpoints.entries.iter().map(|e| e.pc).collect();
    const FOCUS_CAP: u64 = 1_000_000;
    let mut why = StopWhy::Cap;
    let mut cyc = 0u64;
    for _ in 0..FOCUS_CAP {
        let goal = if over { CoprocGoal::Over } else { CoprocGoal::Steps(1) };
        let r = run_goal(st, if over { "nextf" } else { "stepf" }, goal, over, if over { OVER_CAP } else { STEP_CAP }, true, |_| {})?;
        cyc = r.cyc;
        match r.stop {
            None => break,
            Some(CoprocStop::Exec(_)) => {
                why = StopWhy::UserBp;
                break;
            }
            Some(_) => {}
        }
        let pc = st.session.machine.kawari_coproc_status().map_or(0, |c| c.insn_pc);
        if bps.contains(&pc) {
            why = StopWhy::UserBp;
            break;
        }
        if st.mon.coproc_flow.current_flow() == want {
            why = StopWhy::Clean;
            break;
        }
    }
    let (_, line) = landing(st);
    let tag = format!("coproc {}:{}", if over { "nextf" } else { "stepf" }, want.tag());
    Ok(land_line(&line, &tag, cyc, st.mon.coproc_flow.current_flow(), why))
}

/// `chis [cyc] | chis <s> <e>` on the co-processor: its live history ring, the
/// instructions completed in the last `cyc` C64 cycles (default 4000) or in a window.
fn chis(st: &mut State, toks: &[String]) -> Result<String, String> {
    let num = |i: usize| toks.get(i).filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())).and_then(|t| t.parse::<u64>().ok());
    let m = &st.session.machine;
    if !m.kawari_enabled() {
        return Err("chis: the machine has no Kawari".into());
    }
    let Some((_, newest)) = m.kawari_coproc_history_span() else {
        return Ok(mc::format_chis(&[], "# co-processor history (live ring)"));
    };
    let (lo, hi, what) = match (num(1), num(2)) {
        (Some(s), Some(e)) => (s.min(e), s.max(e), format!("cycles {}–{}", s.min(e), s.max(e))),
        (Some(c), None) => (newest.saturating_sub(c), newest, format!("last {c} cycles")),
        _ => (newest.saturating_sub(4000), newest, "last 4000 cycles".to_string()),
    };
    let entries = m.kawari_coproc_history_window(lo, hi);
    Ok(mc::format_chis(&entries, &format!("# co-processor history (live ring) — {what}, {} instr", entries.len())))
}

/// The daemon verbs `device coproc` turns to the co-processor. `None`: not one of them —
/// the verb runs as on the C64 (`g`/`x` resume the machine).
pub(crate) fn monitor_verb(st: &mut State, op: &str, toks: &[String]) -> Option<Result<String, String>> {
    Some(match op {
        "z" | "step" | "si" => step(st, "step", CoprocGoal::Steps(1)),
        "n" | "next" | "so" => step(st, "next", CoprocGoal::Over),
        "ret" | "return" => step(st, "return", CoprocGoal::Return),
        "until" => until(st, toks),
        "sd" => sd(st, toks),
        "sf" | "stepf" => focus_step(st, false),
        "nf" | "nextf" => focus_step(st, true),
        "chis" => chis(st, toks),
        "rstep" | "reverse" => Err(
            "rstep: reverse-step undoes the C64 only — it does not restore Kawari's co-processor. `device c64` to rstep the C64."
                .into(),
        ),
        "g" if toks.len() > 1 => Err(
            "g <addr>: on `device coproc` an address would be the co-processor's — set it with `r pc=<addr>`, then `g` resumes the machine"
                .into(),
        ),
        _ => return None,
    })
}

/// What the gated run checks for the co-processor: its registry (exec and bus), the VRAM
/// registry, the tables they arm in the core, and whether its steps feed the trace.
pub(crate) struct CoprocArm<'a> {
    pub coproc: &'a mut observers::ObserverRegistry,
    pub vram: &'a mut observers::ObserverRegistry,
    pub tables: Option<CoprocDebug>,
    pub trace: bool,
}

impl CoprocArm<'_> {
    /// Install what the run checks; `false` when there is nothing to install (Kawari off,
    /// nothing armed, no trace domain).
    pub fn install(&mut self, m: &mut trx64_core::Machine) -> bool {
        if !m.kawari_enabled() || (self.tables.is_none() && !self.trace) {
            return false;
        }
        self.coproc.clear_halt();
        self.vram.clear_halt();
        let mut d = self.tables.take().unwrap_or_default();
        d.record_steps = self.trace;
        m.kawari_coproc_debug(Some(d)).is_ok()
    }

    /// The co-processor stopped the run (`RunStop::Coproc`): its exec stop and its watch
    /// hits through the registries' conditions and actions. `Some` when one of them asks
    /// for the halt; else its state goes back in and the run goes on.
    pub fn service(&mut self, m: &mut trx64_core::Machine) -> Option<BreakRun> {
        let mut d = m.kawari_coproc_debug(None).ok().flatten()?;
        let stop = d.stop.take();
        let hits = std::mem::take(&mut d.hits);
        let Some(c) = m.kawari_coproc_status() else {
            let _ = m.kawari_coproc_debug(Some(d));
            return None;
        };
        let c64 = observers::CpuSnapshot::from_machine(m);
        let [a, x, y, s, p] = c.next;
        self.coproc.set_env(observers::CpuSnapshot { a, x, y, pc: c.insn_pc, sp: s, fl: p, rl: c64.rl, cy: m.clk });
        self.vram.set_env(c64);
        let mut exec_halt = false;
        if let Some(CoprocStop::Exec(pc)) = stop {
            let addrs = self.coproc.exec_log_addrs(pc);
            if !addrs.is_empty() {
                let peeks = addrs.iter().map(|&a| (a, mc::peek(m, a))).collect();
                self.coproc.set_exec_peeks(peeks);
            }
            exec_halt = self.coproc.on_exec(pc);
        }
        for h in &hits {
            let kind = if h.store { BusKind::Write } else { BusKind::Read };
            // The co-processor's own access sees its registers; another master's is the
            // C64's doing (its port, or an engine it started), so the C64's registers.
            let cx = if h.source == VramSource::Coproc {
                let [a, x, y, sp, p] = h.regs;
                trx64_core::AccessCtx { pc: h.insn_pc, clk: h.clk, a, x, y, sp, p }
            } else {
                trx64_core::AccessCtx { pc: c64.pc, clk: h.clk, a: c64.a, x: c64.x, y: c64.y, sp: c64.sp, p: c64.fl }
            };
            if h.vram {
                self.vram.on_access_from(kind, h.addr, h.value, cx, h.source.name());
            } else {
                self.coproc.on_access_policy(kind, h.addr, h.value, cx);
            }
        }
        let watch_halt = self.coproc.halt_requested || self.vram.halt_requested;
        let _ = m.kawari_coproc_debug(Some(d));
        if !exec_halt && !watch_halt {
            return None;
        }
        let which = if exec_halt || self.coproc.halt_requested { &self.coproc } else { &self.vram };
        Some(BreakRun {
            halted: true,
            reason: if exec_halt { "breakpoint" } else { "observer" },
            which: which.last_halt.as_ref().map(|h| h.name.clone()),
            pc: c.insn_pc,
            coproc: true,
        })
    }
}

/// The steps the co-processor recorded during a traced segment, into the trace (op 0x38).
/// A no-op unless the `kawari-coproc` channel is armed and a debug state records them.
pub(crate) fn drain_trace_steps(m: &mut trx64_core::Machine, tracing: &mut TracingObserver) {
    if !tracing.channels.kawari_coproc {
        return;
    }
    let Ok(Some(mut d)) = m.kawari_coproc_debug(None) else { return };
    for s in d.steps.drain(..) {
        if s.kind == StepKind::Op {
            tracing.emit_kawari_step(s.clk, s.pc, s.opcode, s.a, s.x, s.y, s.s, s.p, s.b1, s.b2);
        }
    }
    let _ = m.kawari_coproc_debug(Some(d));
}

/// A free run with a trace (`run_cycle_budget`): when the `kawari-coproc` channel is armed,
/// a debug state that only records the co-processor's steps; `false` when none was put in.
pub(crate) fn arm_trace(m: &mut trx64_core::Machine, channels: &TraceChannels) -> bool {
    if !channels.kawari_coproc || !m.kawari_enabled() {
        return false;
    }
    let mut d = CoprocDebug::default();
    d.record_steps = true;
    m.kawari_coproc_debug(Some(d)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::super::kawari_c1_tests::{call, on, state};
    use super::*;

    /// `monitor/exec`: the output, or the error text.
    fn mon(st: &SharedState, cmd: &str) -> String {
        let r = call(st, "monitor/exec", json!({ "command": cmd }));
        r.get("output").or_else(|| r.get("error")).and_then(|v| v.as_str()).unwrap_or("").to_string()
    }

    fn status(st: &SharedState) -> trx64_core::kawari::CoprocStatus {
        st.lock().unwrap().session.machine.kawari_coproc_status().expect("kawari on")
    }

    /// Kawari on, the co-processor's program in VRAM (held in reset, as from power-on):
    /// $1000 LDA #$05 / LDX #$07 / JSR $1010 / STA $2000 / JMP $100A, $1010 INX / $1A /
    /// RTS. The 6510 waits in SEI / JMP * at $C000.
    fn setup() -> SharedState {
        let st = state();
        on(&st);
        {
            let mut g = st.lock().unwrap();
            let m = &mut g.session.machine;
            m.kawari_write_vram(0x1000, &[0xa9, 0x05, 0xa2, 0x07, 0x20, 0x10, 0x10, 0x8d, 0x00, 0x20, 0x4c, 0x0a, 0x10]).unwrap();
            m.kawari_write_vram(0x1010, &[0xe8, 0x1a, 0x60]).unwrap();
            m.poke(0xc000, &[0x78, 0x4c, 0x01, 0xc0]);
            m.c64_core.reg_pc = 0xc000;
            m.cpu6510.reg_pc = 0xc000;
        }
        st
    }

    /// Start vector $1000, out of reset (CPU_CTRL = `ctrl`).
    fn start(st: &SharedState, ctrl: u8) {
        let mut g = st.lock().unwrap();
        let m = &mut g.session.machine;
        m.kawari_write_overlay(0x20, 0x00).unwrap();
        m.kawari_write_overlay(0x21, 0x10).unwrap();
        m.kawari_write_overlay(0x22, ctrl).unwrap();
    }

    /// The machine running, one gated advance (what the run loop does each frame).
    fn advance(st: &SharedState, cycles: u64) {
        let mut g = st.lock().unwrap();
        g.session.running = true;
        stream_debug_gated_advance(&mut g, cycles);
    }

    #[test]
    fn z_n_ret_and_until_run_the_machine_to_the_coprocs_next_boundary() {
        let st = setup();
        start(&st, 0);
        mon(&st, "device coproc");
        let clk0 = st.lock().unwrap().session.machine.clk;
        // The reset sequence is one step; then each `z` is one instruction.
        let out = mon(&st, "z");
        assert!(out.starts_with("$1000") && out.contains("(coproc step, "), "{out}");
        assert!(st.lock().unwrap().session.machine.clk > clk0, "the machine ran for it");
        assert!(mon(&st, "z").starts_with("$1002"));
        let c = status(&st);
        assert_eq!((c.insn_pc, c.next[0]), (0x1002, 0x05), "LDA #$05 done, nothing more");
        assert!(mon(&st, "z").starts_with("$1004"));
        // `n` over the JSR: the subroutine ran (INX), it stands after the call.
        let out = mon(&st, "n");
        assert!(out.starts_with("$1007") && out.contains("(coproc next, "), "{out}");
        assert_eq!(status(&st).next[1], 0x08);
        // `z` into it, `ret` out of it.
        mon(&st, "r pc=1004");
        assert!(mon(&st, "z").starts_with("$1010"));
        let out = mon(&st, "ret");
        assert!(out.starts_with("$1007") && out.contains("(coproc return, "), "{out}");
        let out = mon(&st, "until 100a");
        assert!(out.starts_with("coproc until $100a reached -> .V:100a ("), "{out}");
        assert_eq!(status(&st).insn_pc, 0x100a);
        // A step lands on the next instruction even on a breakpoint's address.
        mon(&st, "bk 100a");
        assert!(mon(&st, "z").starts_with("$100a"), "JMP $100A: the next one is itself");
        assert_eq!(st.lock().unwrap().mon.state.disasm_cursor, Some(0x100a));
        assert!(!st.lock().unwrap().session.running, "a step leaves the machine paused");
    }

    #[test]
    fn a_coproc_in_reset_or_held_refuses_and_rstep_and_g_addr_refuse_by_name() {
        let st = setup();
        mon(&st, "device coproc");
        for v in ["z", "n", "ret", "until 1000", "sd", "nf"] {
            let out = mon(&st, v);
            assert!(out.contains("held in reset (CPU_CTRL bit 0)"), "{v}: {out}");
        }
        start(&st, 0x08);
        let out = mon(&st, "z");
        assert!(out.contains("held (CPU_CTRL bit 3)"), "{out}");
        let out = mon(&st, "rstep");
        assert!(out.starts_with("rstep: reverse-step undoes the C64 only"), "{out}");
        assert!(mon(&st, "g 1000").contains("`r pc=<addr>`"));
        // Kawari switched off under `device coproc`: the C64 does not answer for it.
        call(&st, "session/kawari", json!({ "on": false }));
        let out = mon(&st, "z");
        assert!(out.contains("the machine has no Kawari now"), "{out}");
    }

    #[test]
    fn sd_lists_the_coprocs_path_and_puts_the_machine_back() {
        let st = setup();
        start(&st, 0);
        mon(&st, "device coproc");
        mon(&st, "z");
        let clk = st.lock().unwrap().session.machine.clk;
        let c = status(&st);
        let out = mon(&st, "sd 4");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 5, "{out}");
        for (l, want) in lines.iter().zip(["$1000", "$1002", "$1004", "$1010"]) {
            assert!(l.starts_with(want), "{out}");
        }
        assert_eq!(lines[4], "-- sd coproc: 4 steps, 4 distinct addrs -> .V:1011");
        let after = status(&st);
        assert_eq!((after.insn_pc, after.next), (c.insn_pc, c.next), "put back");
        assert_eq!(st.lock().unwrap().session.machine.clk, clk);
        assert!(mon(&st, "flow").contains("current=main"), "the flow is untouched");
        // And the loop folds.
        mon(&st, "until 100a");
        let out = mon(&st, "sd 5");
        assert!(out.starts_with("$100a") && out.lines().next().unwrap().ends_with("   x5"), "{out}");
    }

    #[test]
    fn a_coproc_breakpoint_stops_the_running_machine_at_its_pc() {
        let st = setup();
        start(&st, 0);
        mon(&st, "device coproc");
        assert!(mon(&st, "bk 1010").starts_with("co-processor bk #1 set at $1010"));
        mon(&st, "device c64");
        advance(&st, 100_000);
        let g = st.lock().unwrap();
        let stop = g.last_halt_stop.clone().expect("it stopped");
        assert_eq!((stop["device"].as_str(), stop["reason"].as_str()), (Some("coproc"), Some("breakpoint")), "{stop}");
        assert_eq!((stop["pc"].as_u64(), stop["breakpointId"].as_u64()), (Some(0x1010), Some(1)), "{stop}");
        assert_eq!(stop["coproc"]["insnPc"], json!(0x1010));
        assert!(!g.session.running);
        let c = g.session.machine.kawari_coproc_status().unwrap();
        assert!(c.frozen && c.at_boundary && c.insn_pc == 0x1010, "{c:?}");
        assert_eq!(c.next[1], 0x07, "stopped before INX");
        drop(g);
        // `g` resumes past it; the loop never comes back.
        mon(&st, "g");
        advance(&st, 50_000);
        assert_ne!(status(&st).insn_pc, 0x1010);
        assert!(st.lock().unwrap().session.running, "no second stop");
    }

    #[test]
    fn obs_on_the_coproc_bus_and_its_pc_see_its_registers_and_every_action() {
        let st = setup();
        start(&st, 0);
        mon(&st, "device coproc");
        // A false condition on its registers does not stop; a log runs on every hit.
        mon(&st, "obs no when store 2000 if a==$06 do break");
        mon(&st, "obs lg when store 2000 do log");
        mon(&st, "obs ex when exec 1007 if x==$08 do log x");
        advance(&st, 20_000);
        assert!(st.lock().unwrap().session.running, "nothing stopped it");
        let log = mon(&st, "obs log");
        assert!(log.contains("coproc store $2000=$05") && log.contains("coproc exec $1007"), "{log}");
        // A break on its store, with the condition true, stops at the next boundary.
        mon(&st, "r pc=1000");
        mon(&st, "obs st when store 2000 if a==$05 do break");
        advance(&st, 20_000);
        let g = st.lock().unwrap();
        let stop = g.last_halt_stop.clone().expect("it stopped");
        assert_eq!((stop["device"].as_str(), stop["reason"].as_str(), stop["breakpoint"].as_str()), (Some("coproc"), Some("observer"), Some("st")), "{stop}");
        assert_eq!(stop["pc"].as_u64(), Some(0x100a), "the boundary after the STA");
        assert_eq!(g.mon.coproc_observers.last_halt.as_ref().unwrap().message, "coproc store $2000=$05");
        assert!(g.mon.observers.last_halt.is_none(), "the C64's registry saw nothing");
    }

    #[test]
    fn a_vram_watch_names_its_source_in_the_stop_and_the_log() {
        let st = setup();
        start(&st, 0);
        // device c64: the VRAM watch is no CPU's.
        mon(&st, "obs v when store vram 2000 do break");
        advance(&st, 20_000);
        let g = st.lock().unwrap();
        let stop = g.last_halt_stop.clone().expect("it stopped");
        assert_eq!((stop["device"].as_str(), stop["breakpoint"].as_str()), (Some("coproc"), Some("v")), "{stop}");
        assert_eq!(g.mon.vram_observers.last_halt.as_ref().unwrap().message, "vram store $2000=$05 by coproc");
        drop(g);
        mon(&st, "obs v del");
        // The C64 through its port, at $C100: unlock, port 1 at $2100, write $07.
        mon(&st, "obs w when store vram 2100 do log");
        {
            let mut g = st.lock().unwrap();
            let mut prog: Vec<u8> = Vec::new();
            for (val, reg) in [(b'V', 0x3f), (b'I', 0x3f), (b'C', 0x3f), (b'2', 0x3f), (0x00, 0x39), (0x21, 0x3a), (0x07, 0x3b)] {
                prog.extend_from_slice(&[0xa9, val, 0x8d, reg, 0xd0]);
            }
            prog.extend_from_slice(&[0x4c, 0x23, 0xc1]);
            g.session.machine.poke(0xc100, &prog);
            g.session.machine.c64_core.reg_pc = 0xc100;
            g.session.machine.cpu6510.reg_pc = 0xc100;
        }
        advance(&st, 5_000);
        let log = mon(&st, "obs log");
        assert!(log.contains("vram store $2100=$07 by c64 port"), "{log}");
    }

    #[test]
    fn chis_and_whowrote_vram_read_the_coprocs_live_rings() {
        let st = setup();
        st.lock().unwrap().session.machine.delta_ring.set_enabled(true);
        start(&st, 0);
        mon(&st, "device coproc");
        mon(&st, "until 100a");
        let out = mon(&st, "chis");
        assert!(out.starts_with("# co-processor history (live ring)"), "{out}");
        let rows: Vec<&str> = out.lines().skip(1).collect();
        assert!(rows.iter().any(|l| l.contains("$1002") && l.contains("a=05 x=07")), "{out}");
        assert!(rows.last().unwrap().contains("$1007"), "it ends with the last completed: {out}");
        let w = mon(&st, "whowrote vram 2000");
        assert!(w.contains("the co-processor at $1007") && w.contains("($00 -> $05)"), "{w}");
        assert_eq!(mon(&st, "whowrote 2000"), w, "on device coproc its space is VRAM");
    }

    #[test]
    fn the_kawari_coproc_trace_domain_records_each_instruction() {
        let st = setup();
        start(&st, 0);
        let dir = std::env::temp_dir().join(format!("trx64_coproc_trace_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("t.duckdb");
        call(&st, "trace/start_domains", json!({ "domains": ["kawari-coproc"], "output": out.to_string_lossy() }));
        call(&st, "session/run", json!({ "cycles": 200 }));
        call(&st, "trace/run/stop", json!({}));
        let mut rows: Vec<(u16, u8, Option<u8>)> = Vec::new();
        trx64_traceindex::decode::stream_retrace(&dir.join("t.c64retrace"), |e| {
            if e.op == 0x38 {
                rows.push((e.pc.unwrap(), e.opcode.unwrap(), e.a));
            }
        })
        .unwrap();
        assert!(rows.len() > 10, "{rows:?}");
        assert_eq!(&rows[..3], &[(0x1000, 0xa9, Some(0x05)), (0x1002, 0xa2, Some(0x05)), (0x1004, 0x20, Some(0x05))]);
        assert!(rows.iter().any(|r| r.0 == 0x1007), "the store after the call");
        assert!(st.lock().unwrap().session.machine.kawari_coproc_debug(None).unwrap().is_none(), "nothing left installed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
