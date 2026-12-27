//! Spec 927 §5.10 — `device coproc`: Kawari's co-processor as a debug target. The parts the
//! library answers on its own — the registers and their set, the stack scan, the flow
//! frames, the VRAM writers, the history listing — and what a host needs to run it (the
//! refusal of a co-processor that cannot run, the flow classification of its steps). The
//! verbs that run the machine (`z`, `n`, `ret`, `until`, `sd`, `sf`, `nf`, `chis`) are the
//! host's, as they are for the C64.

use trx64_core::kawari::{CoprocSet, CoprocStatus, CoprocStep, StepKind, VramSource};
use trx64_core::Machine;

use crate::addr_spans::{self, Role, Space};
use crate::session::{FlowKind, FlowTracker, MonitorSession, StepClass};
use crate::verbs::{coproc_peek, coproc_state_name, parse_hex};

/// The verbs `device coproc` takes. Every other verb acts on the C64 and is refused there.
pub const VERBS: &[&str] = &[
    "r", "registers", "m", "d", "disass", "df", "sd", "a", "asm", "asm-file", "z", "step", "si", "n",
    "next", "so", "ret", "return", "until", "bk", "break", "b", "del", "delete", "obs", "o", "ignore",
    "flow", "focus", "sf", "stepf", "nf", "nextf", "bt", "chis", "whowrote", "g", "x", "rstep", "help",
    "?",
];

/// The co-processor's status, or why a verb that runs it cannot: Kawari off, RESET or HOLD
/// set in CPU_CTRL.
pub fn runnable(m: &Machine, verb: &str) -> Result<CoprocStatus, String> {
    let c = m.kawari_coproc_status().ok_or_else(|| format!("{verb}: the machine has no Kawari"))?;
    if c.reset {
        return Err(format!(
            "{verb}: the co-processor is held in reset (CPU_CTRL bit 0) — it runs once its program is started"
        ));
    }
    if c.hold {
        return Err(format!("{verb}: the co-processor is held (CPU_CTRL bit 3) — it runs once HOLD is cleared"));
    }
    Ok(c)
}

/// A byte of the co-processor's space, without side effects.
pub fn peek(m: &Machine, addr: u16) -> u8 {
    let start = m.kawari_coproc_status().map_or(0, |c| c.start);
    coproc_peek(m, start, addr)
}

/// One disassembly line at `addr`, as the core decodes it.
pub fn disasm_line(m: &Machine, addr: u16) -> (u16, String) {
    let start = m.kawari_coproc_status().map_or(0, |c| c.start);
    addr_spans::disasm_line_coproc(|a| coproc_peek(m, start, a), addr)
}

fn flags(p: u8) -> String {
    ['N', 'V', '-', 'B', 'D', 'I', 'Z', 'C']
        .iter()
        .enumerate()
        .map(|(i, &f)| if (p >> (7 - i)) & 1 != 0 { f } else { f.to_ascii_lowercase() })
        .collect()
}

/// `r` on the co-processor: the panel, or a set (`r a=05 pc=1000`).
pub fn registers(mon: &mut MonitorSession, m: &mut Machine, toks: &[String]) -> Result<String, String> {
    let sets: Vec<&String> = toks[1..].iter().filter(|t| t.contains('=')).collect();
    if !sets.is_empty() {
        let mut set = CoprocSet::default();
        let mut done = Vec::new();
        for pair in sets {
            let (reg, val) = pair.split_once('=').unwrap_or(("", ""));
            let v = parse_hex(val).ok_or_else(|| format!("r: bad {pair}"))?;
            match reg.to_ascii_lowercase().as_str() {
                "a" | "ac" => set.a = Some(v as u8),
                "x" | "xr" => set.x = Some(v as u8),
                "y" | "yr" => set.y = Some(v as u8),
                "sp" | "s" => set.s = Some(v as u8),
                "p" | "fl" | "flags" => set.p = Some(v as u8),
                "pc" => set.pc = Some(v as u16),
                other => return Err(format!("r: unknown register '{other}' (a x y sp p pc)")),
            }
            done.push(pair.to_ascii_lowercase());
        }
        m.kawari_coproc_set(set).map_err(|e| format!("r: {e}"))?;
        let c = m.kawari_coproc_status().ok_or("r: the machine has no Kawari")?;
        if c.at_boundary {
            mon.state.disasm_cursor = Some(c.insn_pc);
        }
        return Ok(format!(
            "set {}  ({})",
            done.join(" "),
            if c.at_boundary {
                "between instructions: the next one sees them"
            } else {
                "mid-instruction: they land at its end"
            }
        ));
    }
    let c = m.kawari_coproc_status().ok_or("r: the machine has no Kawari")?;
    let [a, x, y, s, p] = c.next;
    let mut ctrl: Vec<&str> = Vec::new();
    for (on, name) in [(c.reset, "reset"), (c.irq, "irq"), (c.nmi, "nmi"), (c.hold, "hold")] {
        if on {
            ctrl.push(name);
        }
    }
    let ctrl = if ctrl.is_empty() { "running".to_string() } else { ctrl.join(" ") };
    let at = if c.in_reset_sequence {
        "reset sequence".to_string()
    } else if c.at_boundary {
        format!("between instructions{}", if c.frozen { ", stopped by the monitor" } else { "" })
    } else {
        format!("in the instruction, {}", coproc_state_name(c.state))
    };
    Ok(format!(
        "kawari co-processor\n  \
         ADDR AC XR YR SP NV-BDIZC  flow\n\
         .;{} {:02x} {:02x} {:02x} {:02x} {}  {}\n  \
         {}{}\n  \
         ctrl {}  speed {} ({} clocks per access)  start {}{}\n  \
         next access: {} ${:04x}",
        addr_spans::mark(&format!("{:04x}", c.insn_pc), c.insn_pc, Space::Vram, Role::Pc, None, 1),
        a,
        x,
        y,
        s,
        flags(p),
        mon.coproc_flow.current_flow().tag(),
        at,
        if c.set_pending { "  (a register set is still to land)" } else { "" },
        ctrl,
        c.speed,
        1 + (1u32 << c.speed),
        addr_spans::addr4(c.start, Space::Vram, Role::Target),
        if c.stalled { "  stalled (the 6510 or an engine holds the port)" } else { "" },
        if c.we_r { "write" } else { "read" },
        c.addr_r,
    ))
}

/// `bt` on the co-processor: its stack page in VRAM scanned for return addresses, then the
/// exact interrupt frames its stepping saw.
pub fn bt(mon: &MonitorSession, m: &Machine) -> Result<String, String> {
    let c = m.kawari_coproc_status().ok_or("bt: the machine has no Kawari")?;
    let sp = c.next[3] as u32;
    let mut lines = vec!["backtrace (co-processor stack in VRAM — best-effort; refine with `chis`):".to_string()];
    let mut found = 0;
    let mut a: u32 = 0x0100 + ((sp + 1) & 0xff);
    while a <= 0x01ff && found < 16 {
        let lo = peek(m, a as u16) as u32;
        let hi = peek(m, ((a + 1) & 0xffff) as u16) as u32;
        let ret = (((hi << 8) | lo) + 1) & 0xffff;
        lines.push(format!(
            "  {}: -> {}  (JSR return?)",
            addr_spans::addr4(a as u16, Space::Vram, Role::Memory),
            addr_spans::addr4(ret as u16, Space::Vram, Role::Pc)
        ));
        found += 1;
        a += 2;
    }
    if found == 0 {
        lines.push("  (stack empty — SP at top)".to_string());
    }
    if !mon.coproc_flow.stack.is_empty() {
        lines.push("flow frames (exact, from stepping):".to_string());
        for fr in &mon.coproc_flow.stack {
            lines.push(format!(
                "  {} @ {}",
                fr.kind.tag(),
                addr_spans::addr4(fr.entered_at_pc, Space::Vram, Role::Pc)
            ));
        }
    }
    Ok(lines.join("\n"))
}

/// How one co-processor step moves the flow tracker: an interrupt entry or a BRK opens a
/// frame, an RTI closes one, the reset sequence clears them.
pub fn step_class(s: &CoprocStep) -> Option<StepClass> {
    let (is_int, is_rti, flow) = match s.kind {
        StepKind::Irq => (true, false, FlowKind::Irq),
        StepKind::Nmi => (true, false, FlowKind::Nmi),
        StepKind::Reset => return None,
        StepKind::Op if s.opcode == 0x00 => (true, false, FlowKind::Brk),
        StepKind::Op => (false, s.opcode == 0x40, FlowKind::Main),
    };
    Some(StepClass { is_int, is_rti, flow, pc0: s.pc, pc1: s.pc_after, cycle_abs: s.clk })
}

/// Feed a run's steps into the co-processor's flow tracker.
pub fn apply_steps(flow: &mut FlowTracker, steps: &[CoprocStep]) {
    for s in steps {
        match step_class(s) {
            Some(c) => flow.apply(&c),
            None => flow.reset(),
        }
    }
}

/// `whowrote vram <addr> [n]`: the VRAM writes the delta ring holds, newest first, with
/// their source; a co-processor store names its instruction.
pub fn whowrote_vram(m: &Machine, addr: u16, limit: usize) -> Result<String, String> {
    if !m.kawari_enabled() {
        return Err("whowrote vram: the machine has no Kawari — `kawari on` first".into());
    }
    let hits = m.kawari_who_wrote_vram(addr, limit);
    if hits.is_empty() {
        return Ok(format!(
            "whowrote vram ${addr:04x}: no writer in the live delta ring (window not covered, or never written since the last reset)."
        ));
    }
    let mut lines = vec![format!(
        "whowrote vram {}: {} writer(s) in the live ring (newest first):",
        addr_spans::addr4(addr, Space::Vram, Role::Memory),
        hits.len()
    )];
    for h in &hits {
        let who = match (h.source, h.coproc_pc) {
            (Some(VramSource::Coproc), Some(pc)) => {
                format!("the co-processor at {}", addr_spans::addr4(pc, Space::Vram, Role::Pc))
            }
            (Some(src), _) => format!("the {}", src.name()),
            (None, _) => "an unnamed writer".to_string(),
        };
        lines.push(format!(
            "  {} <- {} during C64 {} @ cyc {}  (${:02x} -> ${:02x})",
            addr_spans::addr4(h.addr, Space::Vram, Role::Memory),
            who,
            addr_spans::addr4(h.c64_pc, Space::C64, Role::Pc),
            h.cycle,
            h.old_value,
            h.new_value
        ));
    }
    Ok(lines.join("\n"))
}

/// `chis` from the co-processor's history ring: its instructions with the registers each
/// left, stamped with the C64 cycle it completed in.
pub fn format_chis(entries: &[trx64_core::CpuHistEntry], header: &str) -> String {
    let mut out = String::from(header);
    if entries.is_empty() {
        out.push_str("\n(co-processor history empty)");
        return out;
    }
    for e in entries {
        let (pc, op, b1, b2) = (e.pc, e.opcode, e.b1, e.b2);
        let read = move |a: u16| match a.wrapping_sub(pc) {
            0 => op,
            1 => b1,
            2 => b2,
            _ => 0,
        };
        let (_, line) = addr_spans::disasm_line_coproc(read, pc);
        out.push_str(&format!(
            "\nc{:<10} {}  a={:02x} x={:02x} y={:02x} sp={:02x} p={:02x}",
            e.cycle,
            addr_spans::pad_right(&line, 30),
            e.a,
            e.x,
            e.y,
            e.sp,
            e.p
        ));
    }
    out
}
