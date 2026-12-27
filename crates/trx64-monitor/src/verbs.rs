//! Spec 864 §2 — the verbs.
//!
//! One implementation of what a monitor command means, against a host's machine. The
//! dispatch below sees every line first, because the monitor is modal: `a` swallows the
//! next line, an empty line leaves the mode, and a second copy of that knowledge is how
//! two hosts start behaving differently.
//!
//! [`try_exec`] answers `None` for a line this crate does not own, and the host's own
//! dispatch takes it from there. That is how the move stays honest while it is only
//! half done: every verb that has arrived here prints exactly what it printed in the
//! daemon, and the golden transcript is what says so.

use serde_json::Value;
use trx64_core::Machine;
use trx64_static::disasm6502::instr_len;

use crate::addr_spans::{self, Role as SpanRole, Space as SpanSpace};
use crate::assembler;
use crate::host::Device;
use crate::host::{MachineEffect, MonitorHost};
use crate::observers;
use crate::session::{BpEntry, MonitorSession, MonitorState, TrapRule};

/// reverse-debug Phase 2 — render a [`TriageChain`] as monitor text lines (the JAM
/// drop-in + the `triage` verb print this). The first line is the compact causal chain;
/// the rest break out the crash point, the wild transfer, and the corruptor slot(s) with
/// their confidence tags, so a low-confidence guess never looks like a pinned fact.
pub fn format_triage_lines(chain: &trx64_core::crash_triage::TriageChain) -> Vec<String> {
    use trx64_core::crash_triage::TransferKind;
    let mut lines = Vec::new();
    lines.push("── crash triage (reverse-debug Phase 2) ──────────────────────".to_string());
    // The compact one-line chain.
    lines.push(chain.summary.clone());
    // TRX64 feature-request #1 — the PINNED loop/halt onset, surfaced even after the
    // spin-storm evicted the entry transfer from the live history ring.
    if let Some(lo) = chain.loop_onset {
        lines.push(format!(
            "  loop entry: ${:04X} -> ${:04X} @cyc {}  (entered via op ${:02X}; A=${:02X} X=${:02X} Y=${:02X} SP=${:02X} P=${:02X})",
            lo.src_pc, lo.dst_pc, lo.cycle, lo.src_opcode, lo.a, lo.x, lo.y, lo.sp, lo.p
        ));
        lines.push(
            "            ↑ pinned at loop onset — survives the spin-storm that evicts the live ring."
                .to_string(),
        );
    }
    // Crash point + lead-in.
    lines.push(format!(
        "  crash:    JAM @ ${:04X}  op ${:02X}",
        chain.crash.pc, chain.crash.opcode
    ));
    if !chain.crash.lead_in.is_empty() {
        let trail: Vec<String> = chain
            .crash
            .lead_in
            .iter()
            .map(|e| format!("${:04X}", e.pc))
            .collect();
        lines.push(format!("  lead-in:  {}", trail.join(" → ")));
    }
    // The wild transfer.
    lines.push(format!(
        "  transfer: {} @ ${:04X} → ${:04X}  [{}]",
        chain.transfer.kind.as_str(),
        chain.transfer.at_pc,
        chain.transfer.landed_pc,
        chain.transfer.confidence.as_str()
    ));
    lines.push(format!("            {}", chain.transfer.note));
    // The corruptor slots (only present for a stack pop).
    if chain.transfer.kind.is_stack_pop() {
        for slot in &chain.corruptor_slots {
            if let (Some(pc), Some(cyc), Some(old), Some(new)) = (
                slot.writer_pc,
                slot.writer_cycle,
                slot.writer_old,
                slot.writer_new,
            ) {
                lines.push(format!(
                    "  slot ${:04X}=${:02X}  ← written by ${:04X} @ cyc {} (${:02X}→${:02X})  [{}]",
                    slot.addr, slot.value, pc, cyc, old, new, slot.confidence.as_str()
                ));
            } else {
                lines.push(format!(
                    "  slot ${:04X}=${:02X}  ← no writer in the live ring  [{}]",
                    slot.addr, slot.value, slot.confidence.as_str()
                ));
            }
        }
        if chain.pinned_corruptor {
            lines.push(
                "  ⇒ corruptor PINNED — the cited instruction put the bad byte on the stack."
                    .to_string(),
            );
        } else {
            lines.push(
                "  ⇒ corruptor NOT pinned (low confidence) — the bad return byte was stacked \
                 before the reverse window, or is a genuine return. Inspect manually."
                    .to_string(),
            );
        }
    } else if !matches!(chain.transfer.kind, TransferKind::Unknown) {
        lines.push(
            "  ⇒ not a stack smash — no stack corruptor to attribute (see the transfer note)."
                .to_string(),
        );
    }
    lines
}

/// TRX64 feature-request #4 — parse project-supplied on-trap dump rules from JSON. The
/// project file is either a single rule object or an array of them:
///   `{ "pc":"$088F", "label":"loader miss",
///      "dump":[["k1","$0A80",1],["k2","$0A81",1]],
///      "decode":"k2 bit7 => DIRECT-overlay miss" }`
/// Addresses/PC accept `$`-prefixed or bare hex; `len` defaults to 1 and clamps 1..=8.
/// Returns the parsed rules (NO built-in engine knowledge — the project owns the bytes)
/// or an error string describing the first malformed field.
pub fn parse_trap_rules(json: &Value) -> Result<Vec<TrapRule>, String> {
    let arr: Vec<&Value> = match json {
        Value::Array(a) => a.iter().collect(),
        Value::Object(_) => vec![json],
        _ => return Err("traprules: expected a JSON object or an array of objects".into()),
    };
    let hex16 = |v: &Value, field: &str| -> Result<u16, String> {
        let s = v.as_str().ok_or_else(|| format!("traprules: `{field}` must be a hex string"))?;
        parse_hex(s)
            .map(|n| (n & 0xffff) as u16)
            .ok_or_else(|| format!("traprules: `{field}`=\"{s}\" is not hex"))
    };
    let mut out = Vec::new();
    for (i, r) in arr.into_iter().enumerate() {
        let obj = r
            .as_object()
            .ok_or_else(|| format!("traprules: rule #{i} is not an object"))?;
        let pc = hex16(obj.get("pc").ok_or_else(|| format!("traprules: rule #{i} missing `pc`"))?, "pc")?;
        let label = obj
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or("trap")
            .to_string();
        let decode = obj.get("decode").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut dump = Vec::new();
        if let Some(d) = obj.get("dump") {
            let items = d
                .as_array()
                .ok_or_else(|| format!("traprules: rule #{i} `dump` must be an array"))?;
            for (j, item) in items.iter().enumerate() {
                let t = item
                    .as_array()
                    .ok_or_else(|| format!("traprules: rule #{i} dump[{j}] must be [name, addr, len?]"))?;
                let name = t
                    .first()
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| format!("traprules: rule #{i} dump[{j}][0] (name) must be a string"))?
                    .to_string();
                let addr = hex16(
                    t.get(1).ok_or_else(|| format!("traprules: rule #{i} dump[{j}] missing addr"))?,
                    "dump addr",
                )?;
                let len = t
                    .get(2)
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1)
                    .clamp(1, 8) as u8;
                dump.push((name, addr, len));
            }
        }
        out.push(TrapRule { pc, label, dump, decode });
    }
    Ok(out)
}

/// TRX64 feature-request #4 — render the diagnostic emit for a trap rule, reading the
/// `dump` bytes from the live machine (side-effect-free banked peek) and formatting
/// `label: name=$XX name2=$YYYY (decode)`. A multi-byte field is shown LE as one value.
/// Read-only.
pub fn format_trap_rule_emit(rule: &TrapRule, m: &trx64_core::Machine) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (name, addr, len) in &rule.dump {
        let mut val: u64 = 0;
        for k in 0..*len as u16 {
            let b = m.read_full(addr.wrapping_add(k)) as u64;
            val |= b << (8 * k); // little-endian
        }
        let width = (*len as usize) * 2;
        parts.push(format!("{name}=${val:0width$X}"));
    }
    let mut s = format!("{}: {}", rule.label, parts.join(" "));
    if !rule.decode.is_empty() {
        s.push_str(&format!(" ({})", rule.decode));
    }
    s
}

/// Spec 754 §3.3k — control-flow classification for the `df` static walk. 1:1 with
/// monitor-flow-disasm.ts `classify`: JMP abs / JMP (ind) / JSR / RTS / RTI / BRK /
/// conditional branch / normal. `target` carries the abs operand (or, for JMP(ind),
/// the POINTER address; for a branch, the resolved relative target).
pub enum CfKind {
    Normal,
    Jmp,
    JmpInd,
    Jsr,
    Rts,
    Rti,
    Brk,
    Branch,
}
pub struct CfInfo {
    pub size: u16,
    pub kind: CfKind,
    pub target: Option<u16>,
}
pub fn classify_cf(read: impl Fn(u16) -> u8, addr: u16) -> CfInfo {
    let op = read(addr);
    let size = instr_len(op) as u16;
    let abs = || -> u16 {
        (read(addr.wrapping_add(1)) as u16) | ((read(addr.wrapping_add(2)) as u16) << 8)
    };
    match op {
        0x4c => CfInfo { size, kind: CfKind::Jmp, target: Some(abs()) }, // JMP abs
        0x6c => CfInfo { size, kind: CfKind::JmpInd, target: Some(abs()) }, // JMP (ind)
        0x20 => CfInfo { size, kind: CfKind::Jsr, target: Some(abs()) }, // JSR abs
        0x60 => CfInfo { size, kind: CfKind::Rts, target: None },
        0x40 => CfInfo { size, kind: CfKind::Rti, target: None },
        0x00 => CfInfo { size, kind: CfKind::Brk, target: None },
        // Conditional branches BPL/BMI/BVC/BVS/BCC/BCS/BNE/BEQ.
        0x10 | 0x30 | 0x50 | 0x70 | 0x90 | 0xb0 | 0xd0 | 0xf0 => {
            let rel = read(addr.wrapping_add(1));
            let off = if rel < 0x80 { rel as i32 } else { rel as i32 - 256 };
            let target = ((addr as i32) + 2 + off) as u16;
            CfInfo { size, kind: CfKind::Branch, target: Some(target) }
        }
        _ => CfInfo { size, kind: CfKind::Normal, target: None },
    }
}

/// Screen-code → ASCII for the `screen` decode (display only). 1:1 with
/// monitor-shell.ts scToAscii: ignore the reverse-video bit, @ for 0, A-Z for 1-26,
/// space for 32, the punctuation/digit range 33-63 verbatim, '.' otherwise.
pub fn sc_to_ascii(sc: u8) -> char {
    let c = sc & 0x7f; // ignore the reverse-video bit
    if c == 0 {
        '@'
    } else if (1..=26).contains(&c) {
        (64 + c) as char // A-Z
    } else if c == 32 {
        ' '
    } else if (33..=63).contains(&c) {
        c as char // !"#…digits…?
    } else {
        '.'
    }
}

/// The 40x25 text screen as the monitor's `screen` verb decodes it.
pub struct TextScreen {
    /// The screen matrix address the rows were read from.
    pub base: u16,
    pub vic_bank: u16,
    pub d018: u8,
    /// 25 rows of 40 characters, screen code → ASCII by [`sc_to_ascii`].
    pub rows: Vec<String>,
}

/// Decode the text screen at the LIVE screen pointer: VIC bank from CIA2 $DD00 (PA
/// bits 0..1 are inverted) + the $D018 matrix nibble, the matrix read from RAM (the
/// VIC reads RAM directly). Side-effect free (peek lanes). The monitor's `screen`
/// verb and the daemon's `runtime/swap_disk_and_continue` both read the screen here.
pub fn text_screen(m: &Machine) -> TextScreen {
    let dd00 = m.peek_lens(0xdd00, "io") & 0x03;
    let vic_bank = ((3 - dd00) as u16) * 0x4000;
    let d018 = m.peek_lens(0xd018, "io");
    let base = vic_bank.wrapping_add((((d018 >> 4) & 0x0f) as u16) * 0x0400);
    let rows = (0u16..25)
        .map(|row| {
            (0u16..40)
                .map(|col| sc_to_ascii(m.peek_lens(base.wrapping_add(row * 40 + col), "ram")))
                .collect()
        })
        .collect();
    TextScreen { base, vic_bank, d018, rows }
}

/// Spec 927 — Kawari's 80 × 25 text screen (hires mode 0): the matrix in VRAM at
/// `matrix_base << 11`, 80 cells a row (`KawariVideo::fetch_addrs`: the char pointer is
/// `{matrix_base, vc}`, `vc` counting 80 a row). `None` without a Kawari.
pub fn kawari_text_screen(m: &Machine) -> Option<KawariTextScreen> {
    let k = m.kawari.as_deref()?;
    let base = (k.hires_matrix_base as u16) << 11;
    let at = |vc: u16| k.vram[(base | (vc & 0x7ff)) as usize];
    let rows = (0u16..25).map(|row| (0u16..80).map(|col| sc_to_ascii(at(row * 80 + col))).collect()).collect();
    Some(KawariTextScreen {
        matrix: base,
        colour: (k.hires_color_base as u16) << 11,
        charset: (k.hires_char_pixel_base as u16) << 12,
        drawn: k.activated && k.hires_enabled && k.hires_mode == 0,
        rows,
    })
}

/// [`kawari_text_screen`]'s answer.
pub struct KawariTextScreen {
    /// The VRAM addresses of the matrix, the attributes and the charset (both halves).
    pub matrix: u16,
    pub colour: u16,
    pub charset: u16,
    /// Kawari draws this screen now (unlocked, hires on, mode 0).
    pub drawn: bool,
    /// 25 rows of 80 characters.
    pub rows: Vec<String>,
}

/// A monitor read through the bank lens, honouring the `sidefx` toggle.
///
/// Default (`sidefx off`) is the peek lane — looking must not change the machine. With
/// `sidefx on` the reference performs the LIVE read for the cpu/io lenses, so that
/// inspecting a register does to the machine exactly what the CPU would. That toggle was
/// stored and never consulted here, which made the monitor's own `sidefx = on (monitor
/// reads are LIVE — I/O side effects)` reply untrue.
///
/// Spec 927 — `vram` is Kawari's 64 KiB video RAM, read through the door
/// (`Machine::kawari_read_vram`), which has no side effect under either toggle. With
/// Kawari off it reads `$ff`; the verbs refuse the lens first ([`need_vram`]).
pub fn monitor_read(mon: &MonitorState, m: &mut Machine, addr: u16, lens: &str) -> u8 {
    if lens == "vram" {
        return m.kawari_read_vram(addr).unwrap_or(0xff);
    }
    if mon.sidefx_on && matches!(lens, "cpu" | "io") {
        m.read_full_live(addr)
    } else {
        m.peek_lens(addr, lens)
    }
}

/// A monitor write through the bank lens. The WRITE is the library's — it is the
/// machine's own memory, and every host's machine is the same `trx64_core::Machine`.
/// What a host makes of it is the host's, through [`MonitorHost::on_machine_write`].
pub fn monitor_write(host: &mut dyn MonitorHost, addr: u16, bytes: &[u8], lens: &str) {
    match lens {
        "ram" => {
            host.machine().poke(addr, bytes);
        }
        "io" => {
            host.machine().poke_io(addr, bytes);
        }
        // Spec 927 — Kawari's video RAM, through the door. It refuses with Kawari off,
        // and so does every verb that takes the lens, before it gets here.
        "vram" => {
            let _ = host.machine().kawari_write_vram(addr, bytes);
        }
        _ => {
            let m = host.machine();
            for (i, b) in bytes.iter().enumerate() {
                m.write_full(addr.wrapping_add(i as u16), *b);
            }
        }
    }
    host.on_machine_write(lens);
}

/// Spec 927 — the `vram` lens is Kawari's video RAM: refuse it, by name, on a machine
/// without a Kawari, instead of dumping `$ff`s that look like memory.
pub fn need_vram(m: &Machine, verb: &str, lens: &str) -> Result<(), String> {
    if lens == "vram" && !m.kawari_enabled() {
        return Err(format!("{verb}: the vram lens is Kawari's video RAM, and this machine has no Kawari — `kawari on` first"));
    }
    Ok(())
}

/// Spec 927 C3 — the file verbs' optional lens: `load | save | bload | bsave [vram] "<f>" …`,
/// as `f`/`t`/`c`/`h` take one first. Returns whether the line names the `vram` lens, and
/// the line with that word taken out (`bload vram "x" 1000` → `bload "x" 1000`), which the
/// host's file parser then reads as before. A file that is really called `vram` is quoted
/// (`bload "vram" 1000`): a quoted name is never a lens.
pub fn file_verb_lens(cmd: &str) -> (bool, String) {
    let cmd = cmd.trim();
    let Some((verb, rest)) = cmd.split_once(char::is_whitespace) else {
        return (false, cmd.to_string());
    };
    let rest = rest.trim_start();
    let (first, after) = match rest.split_once(char::is_whitespace) {
        Some((f, a)) => (f, a.trim_start()),
        None => (rest, ""),
    };
    if first.eq_ignore_ascii_case("vram") {
        let line = if after.is_empty() { verb.to_string() } else { format!("{verb} {after}") };
        return (true, line);
    }
    (false, cmd.to_string())
}

/// Spec 927 — a byte as the Kawari co-processor reads it: its whole 16-bit space is VRAM,
/// except that a read of `$FFFC/$FFFD` answers CPU_START (`coproc.rs`, `a >> 1 == 0x7ffe`).
/// `start` is the co-processor's start register.
pub fn coproc_peek(m: &Machine, start: u16, addr: u16) -> u8 {
    match addr {
        0xfffc => start as u8,
        0xfffd => (start >> 8) as u8,
        _ => m.kawari_read_vram(addr).unwrap_or(0xff),
    }
}

/// The co-processor core's microcode states by number (`kawari_cpu.rs`, `ABS0` = 0 …
/// `ZPX1` = 49), for the `r` panel.
const COPROC_STATES: [&str; 50] = [
    "ABS0", "ABS1", "ABSX0", "ABSX1", "ABSX2", "BRA0", "BRA1", "BRA2", "BRK0", "BRK1", "BRK2", "BRK3",
    "DECODE", "FETCH", "INDX0", "INDX1", "INDX2", "INDX3", "INDY0", "INDY1", "INDY2", "INDY3", "JMP0",
    "JMP1", "JMPI0", "JMPI1", "JSR0", "JSR1", "JSR2", "JSR3", "PULL0", "PULL1", "PULL2", "PUSH0",
    "PUSH1", "READ", "REG", "RTI0", "RTI1", "RTI2", "RTI3", "RTI4", "RTS0", "RTS1", "RTS2", "RTS3",
    "WRITE", "ZP0", "ZPX0", "ZPX1",
];

/// The name of a co-processor microcode state.
pub fn coproc_state_name(state: u8) -> &'static str {
    COPROC_STATES.get(state as usize).copied().unwrap_or("?")
}

/// Kawari's chip model numbers (`$1F` / `chip`), as the board names them.
fn kawari_chip_name(chip: u8) -> &'static str {
    match chip {
        0 => "6567R8",
        1 => "6569R3",
        2 => "6567R56A",
        3 => "6569R1",
        _ => "?",
    }
}

/// Spec 927 — the `kawari` report: off, or the chip, its lock, ports, engines,
/// co-processor and the two images.
pub fn kawari_report(m: &Machine) -> String {
    let Some(k) = m.kawari_status() else {
        return "kawari: off — the VIC-II is the model's. `kawari on` puts a Kawari in at the next frame boundary".into();
    };
    let lock = if k.unlocked {
        "unlocked — Kawari answers $d02f-$d03f".to_string()
    } else {
        format!("locked ({} of 4 unlock bytes seen) — $d02f-$d03f answer as without it", k.activation_ctr)
    };
    let busy = |b: bool| if b { "busy" } else { "idle" };
    let mut out = vec![
        format!(
            "kawari: on, {lock}\n  chip {} ({})  version {}.{}  cap ${:02x}/${:02x}",
            kawari_chip_name(k.chip),
            k.chip,
            trx64_core::kawari::VERSION_MAJOR,
            trx64_core::kawari::VERSION_MINOR,
            trx64_core::kawari::CAP_LO,
            trx64_core::kawari::CAP_HI
        ),
    ];
    if let Some(w) = k.chip_wanted {
        out.push(format!(
            "  the EEPROM asks for chip {} ({w}); this machine keeps model {}",
            kawari_chip_name(w),
            m.model().name
        ));
    }
    out.extend([
        format!(
            "  flags ${:02x}  video mode ${:02x}/${:02x}\n  port 1 ${:02x}{:02x} inc ${:02x}   port 2 ${:02x}{:02x} inc ${:02x}",
            k.flags, k.video_mode1, k.video_mode2, k.port1[1], k.port1[0], k.port1[2], k.port2[1], k.port2[0], k.port2[2]
        ),
        format!(
            "  engines: copy {}  fill {}  dma {}  blit {}",
            busy(k.copy_busy), busy(k.fill_busy), busy(k.dma_busy), busy(k.blit_busy)
        ),
    ]);
    if let Some(c) = m.kawari_coproc_status() {
        out.push(format!(
            "  coproc: pc ${:04x}  {}{}{}{}  speed {}  start ${:04x}{}   (`device coproc` for r/m/d)",
            c.pc,
            if c.reset { "reset" } else { "running" },
            if c.hold { " hold" } else { "" },
            if c.irq { " irq" } else { "" },
            if c.nmi { " nmi" } else { "" },
            c.speed,
            c.start,
            if c.stalled { "  stalled" } else { "" }
        ));
    }
    let (ed, fd) = m.kawari_images_dirty().unwrap_or((false, false));
    let dirty = |d: bool| if d { "changed since loaded" } else { "clean" };
    out.push(format!(
        "  eeprom {} bytes, {}{}   flash {} bytes, {}{}{}",
        m.kawari_eeprom_image().map_or(0, |i| i.len()),
        dirty(ed),
        if k.eeprom_busy { ", busy" } else { "" },
        m.kawari_flash_image().map_or(0, |i| i.len()),
        dirty(fd),
        if k.flash_busy { ", busy" } else { "" },
        if k.flash_verify_error { ", verify error" } else { "" }
    ));
    out.join("\n")
}

/// T2.8 — the `help`/`?` text. VERBATIM copy of the monitor-shell.ts help block
/// (the help simply LISTS every verb of the VICE-superset, including ones whose
/// runtime bridges are deferred in this daemon — the help text itself is identical
/// regardless of which bridges are wired, so it is reproduced 1:1).
/// Anchored full-string glob match supporting `*` (any run, incl. empty) and `?`
/// (exactly one char) — the observer on/off/del wildcard (monitor-shell.ts:912-914
/// globMatches, where the pattern is `^` + escaped-name with `*`→".*", `?`→"."` +
/// `$`). Observer names are plain identifiers, so this character walk is equivalent.
pub fn glob_full_match(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    // Classic two-pointer glob match with backtracking over `*`.
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi;
            mark = ti;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn monitor_help_text() -> String {
    [
        "monitor (VICE-superset):",
        "  EXEC",
        "    g [addr]         go/resume the run-loop (PC=addr); Pause button halts",
        "    x                exit/resume (= g)",
        "    until <addr>     run until PC=addr, then stop (synchronous)",
        "    z / step         step into — may enter IRQ/NMI (VICE-correct)",
        "    n / next         step over — skips JSR + runs THROUGH IRQ/NMI",
        "    ret / return     run until current frame returns (RTS/RTI)",
        "    focus [m]        flow focus: auto|main|irq|nmi|brk|clear (C64RE)",
        "    sf / nf          step into/over, stop only in focused flow (C64RE)",
        "    flow             interrupt/trap flow frame stack (panel)",
        "    bt               backtrace (stack scan + flow frames)",
        "    reset [cold]     warm reset (the RESET line, RAM kept); `reset cold` power-cycles",
        "  MEMORY (bank lens: cpu|ram|rom|io|cart|vram, default cpu = what CPU sees; vram = the Kawari VIC-II's 64 KiB video RAM, with Kawari on)",
        "    m [lens] <a> [b] memory dump ($20/row + petscii; default len $800)",
        "    d [lens] [a] [end] disassemble: a..end range (VICE), or ~16 from a/PC",
        "    sd [n]           step+disasm: the REAL executed path, loops folded (dynamic)",
        "    df [-i] [a] [n]  follow-disasm: walk control flow (static); -i asks at branches (df t|f|b)",
        "    screen [vram]    decode the 40x25 text screen (real screen pointer); Kawari's 80x25 from VRAM",
        "    io [1|addr]      I/O area per device: register hex (peek) + state details (VICE io); with Kawari on also its $d02f-$d03f, the lock and the 256-byte overlay, side-effect free",
        "    iec              the serial bus: ATN/CLK/DATA, their level, and WHICH side is pulling each one low, plus both ends as their CPUs see them ($DD00 and the 1541's $1800). A released line is high and any device may pull it low, so \"who is low\" is per-device, not a bus-wide state. Answers the only question an IEC stall ever asks.",
        "    folder [unit]    a folder device on the bus: its protocol state, open channels and last status",
        "    folder attach <unit> <path> [ultimate|vice|sd2iec] [ro] [boot=<file>] [open_us=<N>] [sector_us=<N>] · folder detach <unit>  put a folder (or, with sd2iec, a card of .d64/.d81 images) on the bus at unit 8-11, or take it off. A powered drive at that unit refuses: `drivepower <unit> off` first",
        "    pot [<1|2> <x> <y> | <1|2> off]  the POT lines ($D419/$D41A): the selection CIA1 drives, each port's value or open, what a read answers now, cycles to the next sample, reads. With a port: set its x/y bytes (final, $FF = open) or clear it",
        "    bitmap [vram] <a> [w h] [hires|charset|sprite|640x200|640x200x4|320x200x16|160x200x16]  render a memory range to a PNG (scrub gfx); vram and the Kawari hires layouts",
        "    bank [lens]      show/set the sticky default lens for m/d/wr",
        "    wr [lens] <a> <b..>  write exactly these bytes from a",
        "    f [lens] <a> <b> <d..>  fill range a..b with repeating data (lens default cpu, e.g. `f vram 0000 03ff 20`)",
        "    a <a> [instr]    assemble; `a c000` enters assemble mode (type lines, empty exits)",
        "    asm <a> [<<TAG]  assemble a BLOCK at a: lines are collected until `end` (or TAG), then assembled as one — labels (`loop:`), `name = value`, `*`, `<`/`>`, `+`/`-`, `.byte`, `.word`, one `*=`/`.org` before the first byte. Not a build system: no includes, no macros.",
        "    asm-file <path> [a]  the same, from a file (the file's `*=` gives the address if a is omitted)",
        "    t [lens] <a> <b> <dst>  move/copy a..b to dst (overlap-safe), both in one lens (default cpu)",
        "    c [lens] <a> <b> <dst>  compare a..b vs dst (list diffs), both in one lens (default cpu)",
        "    h [lens] <a> <b> <d..>  hunt for a byte pattern (xx = wildcard; lens default cpu)",
        "  BREAKPOINTS / OBSERVERS",
        "    bk               list breakpoints (#num $addr)",
        "    bk <a> | bk -<a> set / remove breakpoint (by addr)",
        "    del <n..> | del  delete by #num / delete all",
        "    obs <name> when exec|load|store [vram] <a[..b]> [if <cond>] do <action> [fields]",
        "      vram: Kawari's video RAM from every source (c64 port, copy, fill, dma, blitter, coproc, flash; a load also the vic fetch) — the log and the stop name it",
        "      actions: break | log [fields] | mark [\"label\"] | cmd \"<cmd>\" | trace [domains]|off",
        "      log fields: a/x/y/sp/pc/fl or $addr[:w]  e.g. `do log $fd $fe $ff a x y`",
        "      trace domains: c64-cpu|drive8-cpu|iec|vic|memory|kawari-coproc (default c64-cpu+memory)",
        "        bracket: `obs c when exec $4000 do trace` … `obs c2 when exec $4100 do trace off`",
        "    obs | obs log    list observers / show log lines",
        "    obs <name> on|off|del   (name may glob: `obs * del` = all, `obs c* off`)",
        "    ignore <name> [n]",
        "      cond: a/x/y/pc/sp/fl/rl/val/addr  == != < > <= >= && || ( )",
        "  CPU",
        "    r                registers (+ flow + IRQ/NMI vectors)",
        "    r a=$42 x=$10    set registers (a/x/y/sp/pc/fl)",
        "    sidefx [on|off]  monitor read side effects (default off = peek)",
        "    device [c64|drive<unit>|coproc]  target the C64, the drive CPU at a unit, 1541, 1570, 1571 or 1581 (drive8 … drive11, read-inspect r/m/d), or the Kawari co-processor with Kawari on (coproc: its 6502 over the video RAM, a debug target — see CO-PROCESSOR)",
        "  CO-PROCESSOR (`device coproc`, Kawari on: these verbs act on Kawari's 6502, every other verb is refused there)",
        "    r [a=.. pc=..]   its registers and where it stands; a set lands at its next instruction boundary",
        "    z|n|ret|until <a>  the machine runs (the C64 and all clocked with it) until the co-processor reaches its next instruction, steps over a JSR, returns, or reaches a; sd [n] steps and lists",
        "    bk|del|obs       on its PC and bus (cond: its a/x/y/sp/fl); g runs on to the next stop",
        "    d|df|a|asm|asm-file  decode as its core executes (undocumented opcodes included); assemble into VRAM",
        "    flow|focus|sf|nf|bt|chis  its IRQ/NMI/BRK frames, its stack page in VRAM, its instruction history",
        "      refused: a co-processor in reset or held (CPU_CTRL) does not run; rstep undoes the C64 only",
        "  STATE / TRACE",
        "    dump|snapshot <p>  write a .c64re snapshot; undump|loadsnapshot <p>  restore it",
        "    savecrt [\"<p>\"]  write live flash state to the mounted .crt (or to <p> as a copy)",
        "    swapcrt \"<p>\"    hot-swap the .crt, NO reset (same mapper: bank/ctrl carried) — build iteration",
        "    trace on|off|status|mark   live trace gate",
        "    tracedb start|stop|status|mark   declarative trace",
        "    traceindex [path]   build the .duckdb index for the current/last (or <path>) .c64retrace so it is queryable (oldest->newest, no event cap)",
        "    tracering <s> <e> [path]  build a .c64retrace from the ALWAYS-ON reverse ring, AFTER the fact — the window you did not arm a trace for. `revdepth` says how far back the ring reaches; a start older than that silently begins where the ring does.",
        "  ANALYSIS (need a trace — `trace on` first)",
        "    map [cpu]        memory map: free RAM / persistence surface",
        "    taint <a> [cyc]  data-flow taint backward from (cyc,addr)",
        "    swimlane [list|name] [s] [e]  trace lanes (cpu/irq/nmi/io/1541): list / newest / by name; tail ~2000cy",
        "                     `swimlane <s> <e>` with no covering trace → auto checkpoint-ring replay",
        "    chis [cyc] | chis <s> <e>  cpu instruction history: LIVE cpuhistory ring first (works while a trace is active), falls back to the captured trace; last N cyc (default 4000) or a window",
        "  REVERSE-DEBUG (always-on full-delta ring — no pre-arming; inspect-backward only)",
        "    rstep [n] | reverse [n]   UNDO the last n instructions (default 1): restore CPU+RAM+IO bytes to before them; reports the landed regs + writes rolled back",
        "    whowrote <addr> [n]       last n writer(s) of <addr> from the ring (newest first): PC + cycle + old->new + caller chain (top return frames -> identifies the CALLER of a shared store). Emits `ring_exhausted: true` + a depth hint on a miss past a wrapped ring.",
        "    whowrote [vram] <addr> [n]  the VRAM writer(s): the source (c64 port, copy, fill, dma, blitter, coproc and its instruction, flash) and the C64 PC and cycle; plain `whowrote <addr>` on `device coproc`",
        "    triage [pc]               guided crash-triage: causal chain (crash -> wild RTS/JMP transfer -> stack corruptor) from the rings; auto-printed on a JAM. Confidence-tagged. Surfaces a PINNED `loop entry: $SRC -> $DST` for a tight-loop/halt; `ring_exhausted` when the transfer is older than the ring.",
        "    traprules <path> | traprules [clear]   load/list/clear project on-trap dump rules (JSON {pc,label,dump:[[name,addr,len]],decode}); auto-emits `label: name=$XX (decode)` on reaching that PC (JAM / breakpoint)",
        "    revdepth [seconds]        report / set the always-on reverse-ring depth: rebuilds the delta+cpuhistory rings (DISCARDS history; future capture only; 1..=600s). TRX64_REVERSE_SECONDS = boot default",
        "    diff <idA> <idB>          typed by-ID diff of two checkpoint anchors (RAM runs + per-chip register changes). READ-ONLY (live machine unchanged). ids from `checkpoint/list`",
        "  MEDIA + DRIVE (the same verbs on every front-end)",
        "    mount <path>              put a .d64/.g64/.d71/.g71/.d81/.crt/.prg/.c64re in the machine. The TYPE comes from the file's CONTENT, not its extension; a relative path resolves against `pwd`/`cd`. A cartridge power-cycles, a disk does not.",
        "    eject [cart|disk|<unit>]  take it out (`eject 9`: the disk in the drive at unit 9). Bare `eject` targets whatever is actually in (cartridge first, else the disk). Both persist to the host file FIRST — a disk eject leaves the drive turning, a cartridge eject cold-resets the machine (that is what pulling a cart does).",
        "    drive [unit]              live status of the drive at that unit (default 8): motor, track, LED, what is mounted, whether it is dirty",
        "    cart                      cartridge live status: type, bank, read/write activity — null when nothing is inserted",
        "    cart button <menu|reset|special|freeze> [cycle]  press and release a button on the cartridge (EasyFlash 3: menu = into the boot menu, slot 0 / bank 0; reset = restart the current slot; special = restart with boot off. Action Replay: freeze = stop the running program and enter the freezer menu, on the cycle of the press or on [cycle]). The cartridge's own reset runs, RAM kept; the C64's reset is `reset`. A cartridge without buttons refuses by name.",
        "    drivepower [unit] [on|off]  on/off switches that drive's power (a second drive at one unit is refused). Bare: power-on-reset the drive 6502 ONLY (DOS re-runs power-on init). The C64 side is untouched. Every scrap of drive-side state goes: open channels, a fastloader's uploaded drivecode, a half-written sector. It is the way out of a wedged fastloader without power-cycling the machine someone is watching.",
        "    recent                    the media this daemon has had mounted lately (daemon state, not project history)",
        "  MACHINE (the same verbs on every front-end — the cockpit\'s `/` prefix is input sugar)",
        "    run                       resume the machine (from a rewound point: cuts the anchors ahead)",
        "    pause                     stop the machine AND the transport; prints the ringbuffer range",
        "    warp on|off               8\u{00d7} pacing / real time (the model's frame rate)",
        "    rawframe on|off           an anchor stores no picture, so stepping onto one REDRAWS it: two frames, keep the second, because the first is cut into wherever the anchor landed in the raster. That discards a ONE-FRAME event — a border opened for a frame, a bad raster split — so it looks like the ring never caught it. `on` keeps the FIRST frame, seam and all. Anchors that sit on a frame boundary use the first either way (whole, nothing lost). `transport/status` reports which you are looking at as `shownFrame`.",
        "    reset [warm|cold] · power on|off",
        "    model                     which C64 this is (model, video standard, VIC-II, frame, clock), and every model this build knows — with what a model that cannot run is missing",
        "    model <row>               switch the running machine to another model (c64-pal, c64-ntsc, c64-paln …) at the next frame boundary. Not a power cycle: the program keeps its state and the standard it detected at boot; `reset` or `power off`/`on` afterwards for a clean start on the new model. The model survives reset and power cycles.",
        "    turbo                     which machine this session CLAIMS to be, so a release's turbo code path is reachable at all. A C64 answers $FF at $D02F-$D03F, the probe fails, and everything behind it is dead code.",
        "    turbo mode c64|128|u64    c64 (default) = open bus. 128 = the VIC-IIe pair $D02F/$D030 with VICE's read-back masks. u64 = an extended speed register at $D031. Survives a reset: it is machine identity, not chip state.",
        "    turbo on|off              set/clear the speed bit the way the release would ($D030 bit 0, or $D031)",
        "    turbo speed $NN           the extended speed value (u64 profile): the CPU runs at the clock it selects from the speed table",
        "                              On 128 the speed bit is STORED, not acted on: the CPU stays at 1 MHz and the picture is unchanged.",
        "    kawari [on|off]           the Kawari VIC-II: off, or on with its lock, chip, ports, engines, co-processor and EEPROM/flash images. on|off switches it at the next frame boundary (raster line 0), never a power cycle; it powers on locked, so a program that does not unlock it sees the model's VIC-II",
        "    reu                       the REU on the expansion port, read-only: size, status, command, addresses, length, IRQ line",
        "    georam                    the GeoRAM, read-only: size, bank, window (either verb reports whichever device is attached)",
        "    uci                       the Ultimate Command Interface on the u64 profile, read-only: enabled, window, state, pointers, lengths, the IRQ and freeze lines, events the firmware has not taken. Disabled without a firmware, so the window reads open bus.",
        "  MARKS (a named, pinned point you can iterate FROM)",
        "    mark <name>               name + pin the anchor you are standing on (max 32)",
        "    marks                     list them with cycle, frame, how far back, and the window cost",
        "    unmark <name>             drop the name and the pin",
        "    goto <name>               jump to a mark (goto also takes a frame or c<cycle>)",
        "    A mark survives PLAY cutting the future, which is what lets you go there, try",
        "    something, come back and try differently. `ringdump` carries marks, so a",
        "    .c64rering is a session WITH its bookmarks.",
        "    identify <path>           what a file IS, from its content: c64re|crt|g64|d64|d71|g71|d81|prg (+ whether a PRG would autostart)",
        "  REWIND TRANSPORT (plays the MACHINE backwards, not cached pictures)",
        "    play back|fwd [speed]     play through the anchors; every step is a real restore, so registers/memory/drive are correct at every frame. `play fwd` at the head just runs.",
        "    pause                     stop where you are — the machine IS there, no second step needed",
        "    frame -N | +N             step N anchors (stops at the ends, never wraps)",
        "    goto <frame> | goto c<cyc>  jump to a position; a cycle lands on the anchor at-or-before it",
        "    rewind                    mode + position + window + anchors held, and the key legend",
        "    keys: F9 one back | F10 play back | F11 pause/play | F12 one forward",
        "    Watching is free: replaying keeps the anchors. Only an INTERVENTION (a write, a key, a resumed run) truncates the future — the mode line then says CUT and how many anchors went.",
        "  CHECKPOINT RING (the scrub/filmstrip buffer — full machine states, NOT the delta ring)",
        "    cadence                   report the capture rate, window, entry cap and how many anchors are held",
        "    window [seconds]          how far back you want to reach (default 60s, max 600) — recomputes the cap AND the byte budget",
        "    cadence <frames> [secs]   set the rate AND retune the cap together (`cadence 1` = one full checkpoint per frame). States the expected memory (~98 KiB/anchor) before spending it. 1..=3000 frames, window 1..=600s",
        "    ringdump <path>           serialize the WHOLE reverse-debug buffer (checkpoint+delta+cpuhistory rings) → one gzipped .c64rering file (the tester->dev hand-off)",
        "    ringload <path>           restore a .c64rering: reconstruct the rings + restore the machine to its current anchor; scrub/rstep/whowrote/chis/diff then work on it",
        "  NAMES — none here: TRX64 holds no symbols. Every monitor/exec reply says WHERE it",
        "  printed each address (spans: line, column, address, space, role); C64RE names them.",
        "  FILE (rooted at the project dir; relative paths off the session cwd)",
        "    pwd | cd [dir] | ls [dir]   FS shell (cd with no arg = project dir)",
        "    mkdir <dir> | rmdir <dir>   make / remove a directory",
        "    load [vram] \"<f>\" [addr]   load a PRG into RAM (2-byte header, or override addr); vram = into the Kawari's video RAM",
        "    save [vram] \"<f>\" <a1> <a2>  save a1..a2 as a PRG (2-byte load addr = a1); vram = from the Kawari's video RAM",
        "    bload [vram] \"<f>\" <addr>   raw binary load (no header); vram wraps at $ffff",
        "    bsave [vram] \"<f>\" <a1> <a2>  raw binary save (no header), e.g. `bsave vram \"hires.bin\" 0000 7fff`",
        "    (a file named vram is quoted: `bload \"vram\" 1000`; a save never writes a medium the daemon was handed under --scratch)",
    ]
    .join("\n")
}

/// Spec 876 — the `pot` report.
fn pot_report(m: &trx64_core::Machine) -> String {
    let pa = m.cia1.pa_out();
    let sel = trx64_core::pot::select(pa);
    let which = ["neither port", "port 1", "port 2", "both ports (parallel)"][sel as usize];
    let port = |p: u8| match m.pot(p) {
        Some((x, y)) => format!("x=${x:02x} y=${y:02x}"),
        None => "open".to_string(),
    };
    let clk = m.c64_core.clk;
    format!(
        "pot: selected {which} (CIA1 port A out ${pa:02x}: PA6={} PA7={})\n  port 1: {}\n  port 2: {}\n  latch: $d419=${:02x} $d41a=${:02x}\n  next sample in {} cycles\n  reads: {}",
        (pa >> 6) & 1,
        (pa >> 7) & 1,
        port(1),
        port(2),
        m.pot_peek(0),
        m.pot_peek(1),
        trx64_core::pot::PotLines::cycles_to_next_sample(clk),
        m.pot_lines().reads,
    )
}

/// The first double-quoted substring of a command (= the TS
/// `[...cmd.matchAll(/"([^"]*)"/g)].map(m => m[1])[0]`). `None` when unquoted.
/// Render the `do <action>` description of an observer spec for the `obs`/`o`/`reg`
/// list + the registration echo — 1:1 with the c64re `doDesc` (monitor-shell.ts:
/// 996-1000) and the `fmt` `do ...` segment (monitor-shell.ts:899).
pub fn obs_do_desc(spec: &observers::ObsSpec) -> String {
    match spec.action {
        observers::ObsAction::Log => match &spec.log_exprs {
            Some(exprs) if !exprs.is_empty() => {
                let fields: Vec<String> = exprs
                    .iter()
                    .map(|e| match e {
                        observers::LogExpr::Reg(r) => match r {
                            observers::RegName::A => "a".into(),
                            observers::RegName::X => "x".into(),
                            observers::RegName::Y => "y".into(),
                            observers::RegName::Sp => "sp".into(),
                            observers::RegName::Pc => "pc".into(),
                            observers::RegName::Fl => "fl".into(),
                        },
                        observers::LogExpr::Mem { addr, word } => {
                            format!("${:x}{}", addr, if *word { ":w" } else { "" })
                        }
                    })
                    .collect();
                format!("log {}", fields.join(" "))
            }
            _ => "log".into(),
        },
        observers::ObsAction::Cmd => {
            format!("cmd \"{}\"", spec.cmd_src.clone().unwrap_or_default())
        }
        observers::ObsAction::Mark => {
            format!("mark \"{}\"", spec.mark_label.clone().unwrap_or_default())
        }
        observers::ObsAction::Trace => match &spec.trace_scope {
            Some(ts) if ts.off => "trace off".into(),
            Some(ts) => format!("trace {}", ts.domains.join(" ")),
            None => "trace".into(),
        },
        observers::ObsAction::Break => "break".into(),
    }
}

pub fn quoted_first(cmd: &str) -> Option<String> {
    let start = cmd.find('"')?;
    let rest = &cmd[start + 1..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Modal assemble prompt at `addr` (= monitor-shell.ts `asmPrompt`): VICE-style
/// `.cXXXX  ` (dot, lower-case 4-hex, two trailing spaces).
pub fn asm_prompt(addr: u16) -> String {
    format!(".{:04x}  ", addr & 0xffff)
}

/// Assemble one instruction at `addr` and write it (= monitor-shell.ts `assembleAt`,
/// :191-204). On success: poke the bytes via the CPU write path, advance BOTH the
/// modal assemble cursor and the disasm cursor (→ stay in mode), set `pending_prompt`
/// to the next prompt, and return the `addr  bb bb  <disasm>` listing line. On error:
/// return the error (cursor unchanged; the caller re-shows the prompt). The bytes are
/// written through `poke` (raw RAM), matching the TS `s.c64Bus.write` for RAM targets;
/// the disassembly read-back uses the cpu lens, 1:1 with the TS `disasmLine(peek cpu)`.
pub fn assemble_at(
    mon: &mut MonitorSession,
    host: &mut dyn MonitorHost,
    addr: u16,
    text: &str,
) -> Result<String, String> {
    let r = assembler::assemble_line(text, addr).map_err(|e| format!("a: {e}"))?;
    // Spec 927 §5.10 — on `device coproc` the instruction goes into the co-processor's
    // space, VRAM.
    let coproc = mon.state.device == Device::Coproc.name();
    if coproc {
        host.machine().kawari_write_vram(addr, &r.bytes).map_err(|e| format!("a: {e}"))?;
        host.on_machine_write("vram");
    } else {
        host.machine().poke(addr, &r.bytes);
        host.on_machine_write("ram");
    }
    let next = addr.wrapping_add(r.size);
    mon.state.asm_cursor = Some(next);
    mon.state.disasm_cursor = Some(next);
    mon.state.pending_prompt = Some(asm_prompt(next));
    let bytes_col: String = r.bytes.iter().map(|b| format!("{:02x}", b)).collect::<Vec<_>>().join(" ");
    let m = host.machine();
    let (_, back) = if coproc {
        crate::coproc::disasm_line(m, addr)
    } else {
        addr_spans::disasm_line(|a| m.peek_lens(a, "cpu"), addr, SpanSpace::C64)
    };
    Ok(format!("{:04x}  {:<11}  {}", addr, bytes_col, back))
}

/// Spec 809 §5 — assemble a whole block at `origin` and write it (`asm` / `asm-file`).
/// Nothing is written unless the WHOLE block assembles: a patch half in memory is worse
/// than none. The answer names the range, the size and the labels, so the next command
/// can refer to what was just defined.
pub fn assemble_block_at(
    mon: &mut MonitorSession,
    host: &mut dyn MonitorHost,
    origin: u16,
    source: &str,
    who: &str,
) -> Result<String, String> {
    let b = assembler::assemble_block(source, origin);
    if !b.errors.is_empty() {
        let lines: Vec<String> = b.errors.iter().map(|(n, e)| format!("{who}: line {n}: {e}")).collect();
        return Err(format!("{}\n{who}: nothing written", lines.join("\n")));
    }
    if b.bytes.is_empty() {
        return Ok(format!("{who}: the block assembled to no bytes — nothing written"));
    }
    // Spec 927 §5.10 — on `device coproc` the block goes into VRAM, the co-processor's
    // space.
    if mon.state.device == Device::Coproc.name() {
        host.machine().kawari_write_vram(b.origin, &b.bytes).map_err(|e| format!("{who}: {e}"))?;
        host.on_machine_write("vram");
    } else {
        host.machine().poke(b.origin, &b.bytes);
        host.on_machine_write("ram");
    }
    mon.state.disasm_cursor = Some(b.origin);
    let last = b.origin.wrapping_add(b.bytes.len() as u16 - 1);
    let mut out = format!("{who}: ${:04x}-${:04x}  {} bytes", b.origin, last, b.bytes.len());
    if !b.labels.is_empty() {
        let l: Vec<String> = b.labels.iter().map(|(k, v)| format!("{k}=${v:04x}")).collect();
        out.push_str(&format!("\n{who}: labels  {}", l.join("  ")));
    }
    Ok(out)
}

/// Spec 809 §5 — where an `asm-file` block goes: the address given, or — with none — the
/// file's own `*=`/`.org`, which the assembler then applies. Reading the file is the
/// HOST's (a file verb resolves paths against the host's cwd, like `bload`); this is the
/// part every host shares.
pub fn asm_file_origin(source: &str, path: &str, origin_tok: Option<&String>) -> Result<u16, String> {
    if let Some(t) = origin_tok {
        return parse_hex(t)
            .filter(|v| *v <= 0xffff)
            .map(|v| v as u16)
            .ok_or_else(|| "asm-file: usage: asm-file <path> [addr]".to_string());
    }
    let has_org = source.to_ascii_lowercase().lines().any(|l| {
        let t = l.split(';').next().unwrap_or("").trim();
        t.starts_with("*=") || t.starts_with("* =") || t.starts_with(".org")
    });
    if has_org {
        Ok(0)
    } else {
        Err(format!("asm-file: no address — give one (`asm-file {path} c000`) or start the file with `*= $c000`"))
    }
}

/// `focus [auto|main|irq|nmi|brk|clear]` over one CPU's flow tracker; `space` is where its
/// addresses live.
fn focus_verb(flow: &mut crate::session::FlowTracker, space: SpanSpace, arg: String) -> Result<String, String> {
    if arg.is_empty() {
        let stack = if flow.stack.is_empty() {
            "  (main — no interrupt/trap frame active)".to_string()
        } else {
            flow.stack
                .iter()
                .map(|f| {
                    // This port's frame records the RETURN pc where the reference
                    // records the entry SP; report what we actually have.
                    format!(
                        "  {}  enter={} ret={}",
                        f.kind.tag(),
                        addr_spans::addr4(f.entered_at_pc, space, SpanRole::Pc),
                        addr_spans::addr4(f.return_pc, space, SpanRole::Pc)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        return Ok(format!("focus = {} (current flow: {})\nflow stack:\n{stack}", flow.focus, flow.current_flow().tag()));
    }
    if matches!(arg.as_str(), "auto" | "main" | "irq" | "nmi" | "brk" | "none" | "clear") {
        flow.focus = if arg == "clear" { "none".to_string() } else { arg };
        Ok(format!("focus = {}", flow.focus))
    } else {
        Err(format!("focus: expected auto|main|irq|nmi|brk|clear, got '{arg}'"))
    }
}

/// Parse a hex token (optional leading `$`).
pub fn parse_hex(tok: &str) -> Option<u32> {
    let t = tok.strip_prefix('$').unwrap_or(tok);
    u32::from_str_radix(t, 16).ok()
}

/// Map a TRX64 [`trx64_core::cart::MapperType`] to the c64re
/// HeadlessCartridgeMapperType string (cartridge.ts) the cart_status `type` field
/// carries, so the wire value matches the TS daemon.
pub fn mapper_type_str(t: trx64_core::cart::MapperType) -> &'static str {
    use trx64_core::cart::MapperType::*;
    match t {
        Normal8k => "normal_8k",
        Normal16k => "normal_16k",
        Ultimax => "ultimax",
        Ocean => "ocean",
        MagicDesk => "magicdesk",
        MagicDesk16 => "magicdesk16",
        EasyFlash => "easyflash",
        EasyFlashXl => "easyflash_xl",
        Gmod2 => "gmod2",
        MegaByter => "megabyter",
        TwoMegabyter => "twomegabyter",
        C64MegaCart => "c64megacart",
        Gmod4 => "gmod4",
        Gmod4Rev1 => "gmod4_rev1",
        EasyFlash3 => "easyflash3",
        ActionReplay => "action-replay",
        // Spec 790 S2 — the self-configuring harness before it locks a concrete
        // family (post-lock it delegates `mapper_type()` and never returns this).
        SelfConfig => "self_config",
    }
}

/// Spec 853 D11 — the monitor's `reu` report. Without it a stalled transfer is a black
/// box, which is the complaint 852 D6 answered for UCI.
pub fn reu_report(m: &trx64_core::Machine) -> String {
    let yn = |b: bool| if b { "yes" } else { "no" };
    if let Some(s) = m.reu().map(|r| r.status()) {
        let kind = match s.status & 0x10 {
            0 => "1700-class (64K chips)",
            _ => "1764/1750-class (256K chips)",
        };
        let ttype = match s.command & 0x03 {
            0 => "stash (C64 -> REU)",
            1 => "fetch (REU -> C64)",
            2 => "swap",
            _ => "verify",
        };
        let mut out = format!(
            "reu: {} KiB, {kind}\n  status   ${:02X}  verify-error {}  end-of-block {}  irq-pending {}\n",
            s.size_kb,
            s.status,
            yn(s.status & 0x20 != 0),
            yn(s.status & 0x40 != 0),
            yn(s.status & 0x80 != 0),
        );
        out.push_str(&format!(
            "  command  ${:02X}  {ttype}  autoload {}  $FF00-trigger {}\n",
            s.command,
            yn(s.command & 0x20 != 0),
            if s.command & 0x10 != 0 { "disabled" } else { "enabled" },
        ));
        out.push_str(&format!(
            "  C64 ${:04X}  REU ${:02X}:{:04X}  length ${:04X}\n",
            s.base_computer, s.bank_reu, s.base_reu, s.transfer_length
        ));
        out.push_str(&format!(
            "  int-mask ${:02X}  addr-control ${:02X}  IRQ line {}\n",
            s.int_mask, s.address_control, yn(s.irq)
        ));
        out.push_str(&format!(
            "  armed for $FF00 {}  transfer pending {}\n",
            yn(s.armed_for_ff00),
            yn(s.dma_pending)
        ));
        if m.expansion_ram_uncovered() {
            out.push_str(
                "  NOTE the last restore did NOT cover the REU RAM: the ring\n                 \x20      carries the registers, never the 16 MB. The C64 is restored, this is not.\n",
            );
        }
        return out;
    }
    if let Some(g) = m.georam().map(|x| x.status()) {
        let mut out = format!(
            "georam: {} KiB, bank {} window {} -> ${:06X}\n  window at $DE00-$DEFF; the two registers at $DFFE/$DFFF are WRITE ONLY\n",
            g.size_kb,
            g.bank,
            g.window,
            g.bank as u32 * 16384 + g.window as u32 * 256
        );
        if m.expansion_ram_uncovered() {
            out.push_str("  NOTE the last restore did NOT cover the GeoRAM RAM.\n");
        }
        return out;
    }
    "reu: nothing on the expansion port. Start the daemon with --reu 512 (or --georam 512); \
     an empty port reads the open bus, not RAM."
        .to_string()
}

/// Spec 852 D6 — the monitor's `uci` report.
pub fn uci_report(m: &trx64_core::Machine) -> String {
    let Some(s) = m.uci_status() else {
        return format!(
            "uci: machine={} — no command interface: the UCI block is part of the u64 profile. \
             `turbo mode u64`, or start the daemon with --machine u64.",
            m.speed_profile().name()
        );
    };
    let yn = |b: bool| if b { "yes" } else { "no" };
    let state = match s.state {
        0 => "00 idle",
        1 => "01 busy (the firmware has the command)",
        2 => "10 data, last",
        _ => "11 data, more to come",
    };
    let mut out = if s.enabled {
        format!(
            "uci: machine=u64  block=ENABLED  window=${:04X}-${:04X} (control ${:04X})",
            s.window,
            s.window + 7,
            s.window + 4
        )
    } else {
        "uci: machine=u64  block=disabled — the window reads open bus (the firmware's power-on \
         default; without a firmware nothing enables it)"
            .to_string()
    };
    out.push_str(&format!(
        "\n  slot base=${:02X}  routed io1={} io2={}  bus id=${:02X}",
        s.slot_base,
        yn(s.routed_io1),
        yn(s.routed_io2),
        s.bus_id
    ));
    out.push_str(&format!(
        "\n  state={state}  control=${:02X}  response valid={}  status valid={}  error={}  \
         abort={}  data accepted={}  new command={}",
        s.status_byte,
        yn(s.response_valid),
        yn(s.status_valid),
        yn(s.error),
        yn(s.abort),
        yn(s.data_accepted),
        yn(s.new_command)
    ));
    out.push_str(&format!(
        "\n  command length={}  response ptr=${:03X} len={}  status ptr=${:03X} len={}",
        s.command_length, s.response_pointer, s.response_length, s.status_pointer, s.status_length
    ));
    out.push_str(&format!(
        "\n  lines: irq={} (command irq enable={})  freeze={}  trigger={}  firmware irq={} (mask %{:03b})",
        yn(s.irq),
        yn(s.cmd_irq_en),
        yn(s.freeze),
        yn(s.trigger),
        yn(s.firmware_irq),
        s.irq_mask
    ));
    out.push_str(&format!(
        "\n  events not taken by a firmware: c64_reset={} unlock={}",
        yn(s.pending.c64_reset),
        yn(s.pending.unlock)
    ));
    out
}

/// Spec 864 §4 — what a command does to the C64 and its timeline.
///
/// The library classifies, because the classification is a property of the PARSE: `r`
/// alone only reads the registers, `r a=$42` writes one, and the difference is a `=`.
/// A host that held its own verb list would hold a stale one within a release — which
/// is the reason this exists rather than the verb string crossing the boundary.
///
/// It is named for what it measures. A host verb that changes a great deal of the
/// HOST's world and none of the C64 declares `Observes`, and that is exactly true.
/// [`classify`] for a session that may be in a MODE. The verb alone cannot say what a
/// line does once the monitor is modal: in `a` mode `lda #1` is written to memory, and in
/// an `asm` block the terminator writes the whole block, yet neither starts with a
/// mutating verb. Today the verb that ENTERS the mode (`a`, `asm`) already cuts the
/// future (Spec 808), and nothing can move the transport while a mode is open, so the
/// verb-only answer did no harm — this is here so each line is classified for what it
/// does, not for what the line before it did. The host asks this one.
pub fn classify_in(state: &crate::session::MonitorState, command: &str) -> MachineEffect {
    let cmd = command.trim();
    if let Some(block) = &state.asm_block {
        return if cmd.eq_ignore_ascii_case(&block.end) { MachineEffect::Mutates } else { MachineEffect::Observes };
    }
    if state.asm_cursor.is_some() && !cmd.is_empty() {
        return MachineEffect::Mutates;
    }
    classify(command)
}

pub fn classify(command: &str) -> MachineEffect {
    let verb = command
        .trim()
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    // A reset REPLACES the machine — the anchors are about a machine that no longer
    // exists, so they go entirely. Everything below merely diverges from a rewound
    // position and truncates the future.
    if verb == "reset" {
        return MachineEffect::Replaces;
    }
    const MUTATORS: [&str; 13] = [
        "wr", "a", "asm", "asm-file", "f", "c", "t", "r", "g", "x", "step", "n", "next",
    ];
    // Spec 876 — `pot <port> …` changes what the C64 will read; bare `pot` only reports.
    if verb == "pot" && command.split_whitespace().nth(1).is_some() {
        return MachineEffect::Mutates;
    }
    // Spec 927 — `kawari on|off` changes the chip the machine runs (and runs it to the
    // frame boundary); bare `kawari` only reports.
    if verb == "kawari" && command.split_whitespace().nth(1).is_some() {
        return MachineEffect::Mutates;
    }
    if MUTATORS.contains(&verb.as_str()) {
        // `r` with no argument only READS the registers; only `r <reg>=<v>` writes.
        // This one line is why the classification cannot live on the host side.
        if verb != "r" || command.contains('=') {
            return MachineEffect::Mutates;
        }
    }
    MachineEffect::Observes
}

/// The verbs this crate owns today. A line whose verb is not here falls through to the
/// host's own dispatch — the honest shape while the move is half done, and the shape
/// §6 keeps afterwards for a host's own verbs.
const OWNED: [&str; 45] = [
    "asm",
    "r",
    "registers",
    "wr",
    "m",
    "mem",
    "d",
    "disass",
    "screen",
    "f",
    "fill",
    "a",
    "t",
    "move",
    "c",
    "compare",
    "h",
    "hunt",
    "bank",
    "sidefx",
    "obs",
    "o",
    "ignore",
    "bk",
    "break",
    "b",
    "del",
    "delete",
    "flow",
    "io",
    "iec",
    "folder",
    "focus",
    "bt",
    "triage",
    "df",
    "whowrote",
    "revdepth",
    "reu",
    "georam",
    "uci",
    "pot",
    "kawari",
    "help",
    "?",
];

/// Run one monitor line against a host.
///
/// `None` means "not a verb this crate owns"; the host answers it. Everything before
/// that point — the prompt, the assemble mode, the selected device — is decided HERE,
/// because it is what makes the monitor modal, and a second copy of it is how two hosts
/// start behaving differently.
pub fn try_exec(
    mon: &mut MonitorSession,
    host: &mut dyn MonitorHost,
    command: &str,
) -> Option<Result<String, String>> {
    // Clear any prompt carried from a prior command; a modal verb re-sets it below.
    mon.state.pending_prompt = None;
    let cmd = command.trim().to_string();

    // ---- Modal assemble interception (Spec 754 §3.3c). 1:1 with monitor-shell.ts
    // :218-223. A session in assemble mode treats EVERY line as an instruction (no
    // verb dispatch); an empty line EXITS. A bad instruction stays in mode + re-shows
    // the prompt (friendlier than VICE, which silently drops out — intentional). This
    // runs BEFORE the empty-line no-op below because in mode an empty line is the
    // explicit exit, not a no-op.
    // ---- Spec 809 §5 — `asm` block mode: collect until the terminator, then assemble the
    // whole block. Runs first: inside a block every line is source, including one that
    // happens to look like a verb.
    if let Some(block) = mon.state.asm_block.as_mut() {
        if cmd.eq_ignore_ascii_case(&block.end) {
            let block = mon.state.asm_block.take().unwrap();
            return Some(assemble_block_at(mon, host, block.origin, &block.lines.join("\n"), "asm"));
        }
        block.lines.push(command.to_string());
        mon.state.pending_prompt = Some(format!("asm {}> ", block.end));
        return Some(Ok(String::new()));
    }

    if let Some(at) = mon.state.asm_cursor {
        if cmd.is_empty() {
            mon.state.asm_cursor = None;
            return Some(Ok(String::new()));
        }
        match assemble_at(mon, host, at, &cmd) {
            Ok(out) => return Some(Ok(out)),
            Err(e) => {
                // Re-show the prompt at the UNCHANGED cursor (cursor not advanced).
                mon.state.pending_prompt = Some(asm_prompt(at));
                return Some(Err(e));
            }
        }
    }

    if cmd.is_empty() {
        return Some(Ok(String::new()));
    }
    let toks: Vec<String> = cmd.split_whitespace().map(|s| s.to_string()).collect();
    let op = toks[0].to_ascii_lowercase();

    // readByte/writeByte (= monitor-shell readByte/writeByte). When device=drive8
    // the read-inspect verbs r/m/d peek the 1541 drive CPU address space
    // (drive_peek); the C64 path is unchanged otherwise.
    // (closures borrow the machine; defined per-branch to satisfy the borrow checker)
    let device = mon.state.device.clone();

    // ---- device target (Spec 754 §3.3i / audit ws-trace-monitor-misc-8) ----------
    // Sticky inspect target: `device` shows / `device c64|drive8` sets. While
    // device=drive8 the monitor is READ-INSPECT only — only r/m/d (+ device/help)
    // act on the 1541 CPU; every other verb is blocked with a clear message (so it
    // can't silently mutate the C64). 1:1 with monitor-shell.ts:233-245.
    if op == "device" || op == "dev" {
        // Spec 864 — ASK THE HOST. This used to compare against the literals "c64" and
        // "drive8", so a host that offered a third device could never be switched to it:
        // the second host's `device fw` answered the usage line, and `devices()` was
        // never called by anything. The list a host offers is now the list the verb
        // accepts and the list it prints.
        let offered = host.devices();
        let names = offered.iter().map(|d| d.name()).collect::<Vec<_>>().join(" | ");
        let arg = toks.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        if arg.is_empty() {
            let coproc = if offered.contains(&Device::Coproc) { "; coproc debugs Kawari's co-processor" } else { "" };
            return Some(Ok(format!("device: {device}   ({names} — the drives are read-inspect r/m/d{coproc})")));
        }
        match Device::from_name(&arg, &offered) {
            Some(d) => {
                mon.state.device = d.name().to_string();
                return Some(Ok(format!("device: {}", d.name())));
            }
            None => return Some(Err(format!("device: usage: device {names}"))),
        }
    }
    let offered = host.devices();
    if let Err(e) = device_gate(&device, &offered, &op) {
        return Some(Err(e));
    }

    if !OWNED.contains(&op.as_str()) {
        return None;
    }
    Some(exec_owned(mon, host, &cmd, &toks, &op))
}

/// The gate every verb passes after `device`: the selected device must still be there, and
/// every device but the C64 is read-inspect.
///
/// Spec 754 §3.3i, generalised by Spec 864 — allow r/m/d (+ help/?) on a device that is not
/// the C64, block anything that would act on the C64 instead. Keyed on the DEVICE rather
/// than on the literal "drive8", so a host device is gated too instead of falling through as
/// if it were the C64. One function, because [`kawari_switch_request`] must answer exactly
/// as [`try_exec`] decides.
fn device_gate(device: &str, offered: &[Device], op: &str) -> Result<(), String> {
    if Device::drive_unit(device).is_some() && Device::from_name(device, offered).is_none() {
        // The drive selected earlier was switched off or moved: say so, rather than
        // letting r/m/d answer for the C64 under a drive's name.
        return Err(format!(
            "device {device}: no powered drive answers to that unit now. `device` lists what is there."
        ));
    }
    if device == Device::Coproc.name() && Device::from_name(device, offered).is_none() {
        // Kawari was switched off since `device coproc`: the C64 must not answer for it.
        return Err(format!(
            "device {device}: the machine has no Kawari now, so no co-processor. `device c64` first."
        ));
    }
    let selected = Device::from_name(device, offered).unwrap_or(Device::C64);
    // Spec 927 §5.10 — the co-processor is a debug target: its verbs act on it, every
    // other verb would act on the C64.
    if selected == Device::Coproc {
        if !crate::coproc::VERBS.contains(&op) {
            return Err(format!(
                "device coproc: `{op}` acts on the C64, not the co-processor. `device c64` first."
            ));
        }
        return Ok(());
    }
    if selected.is_read_inspect() && !matches!(op, "r" | "m" | "d" | "help" | "?") {
        return Err(format!(
            "device {device}: read-inspect only (r/m/d). `device c64` first to use `{op}`."
        ));
    }
    Ok(())
}

/// Spec 927 C3 — whether [`try_exec`] would run this line as `kawari on` (`Some(true)`) or
/// `kawari off` (`Some(false)`); `None` for anything else.
///
/// A host whose switch needs more than its host borrow can carry performs the switch BEFORE
/// `try_exec`, on this answer, and hands the outcome to the verb through
/// [`MonitorHost::switch_kawari`]. The daemon is that host: its switch runs the machine to
/// the frame boundary on its own run path, whose breakpoints and observers live in the
/// monitor state the library holds during `try_exec`. The answer applies the gates
/// `try_exec` applies before a verb — an open `asm` block or assemble mode takes the line as
/// source, and a device other than the C64 is read-inspect — so a switch performed on it is
/// one the verb was going to ask for.
pub fn kawari_switch_request(mon: &MonitorSession, offered: &[Device], command: &str) -> Option<bool> {
    if mon.state.asm_block.is_some() || mon.state.asm_cursor.is_some() {
        return None;
    }
    let mut toks = command.split_whitespace();
    if !toks.next()?.eq_ignore_ascii_case("kawari") {
        return None;
    }
    let on = match toks.next()?.to_ascii_lowercase().as_str() {
        "on" => true,
        "off" => false,
        _ => return None,
    };
    device_gate(&mon.state.device, offered, "kawari").ok()?;
    Some(on)
}

fn exec_owned(
    mon: &mut MonitorSession,
    host: &mut dyn MonitorHost,
    cmd: &str,
    toks: &[String],
    op: &str,
) -> Result<String, String> {
    // --- TS-local helpers (closures over no state — pure parsers/formatters). ---
    // parseAddr: hex with optional `$`, masked to 16 bits; None on non-hex.
    let parse_addr = |t: Option<&String>| -> Option<u16> {
        t.and_then(|t| parse_hex(t)).map(|v| (v & 0xffff) as u16)
    };
    // parseByte: hex $00-$FF; None if out of range / non-hex.
    let parse_byte = |t: Option<&String>| -> Option<u8> {
        t.and_then(|t| parse_hex(t)).and_then(|v| if v <= 0xff { Some(v as u8) } else { None })
    };
    const LENSES: [&str; 6] = ["cpu", "ram", "rom", "io", "cart", "vram"];
    // lensOf: a bank word; `default` → the sticky default. None if absent/other.
    let bank_default = mon.state.bank_default.clone();
    let lens_of = |t: Option<&String>| -> Option<String> {
        let t = t?;
        let l = t.to_ascii_lowercase();
        if l == "default" {
            return Some(bank_default.clone());
        }
        if LENSES.contains(&l.as_str()) { Some(l) } else { None }
    };

    // sidefx OFF (default) → side-effect-free peek; ON → the LIVE read the CPU would
    // do, via `monitor_read` → `Machine::read_full_live`. The toggle used to be stored
    // and never consulted, so the monitor answered "reads are LIVE" while every read
    // stayed a peek. It covers the inspection verbs (m/c/t/h); `d`/`sd`/`bitmap` render
    // through a plain `Fn(u16) -> u8` and stay peeks, which is also the sane reading —
    // a listing should not alter the machine it describes.


    let device = mon.state.device.clone();

    match op {
        // ---- Registers (Spec 754 §3.3d). `r` shows; `r a=$42 x=$10` sets. ----
        "r" | "registers" => {
            let flow_now = mon.flow.current_flow();
            // audit ws-trace-monitor-misc-8 — device drive8: the 1541 CPU registers
            // (read-only). 1:1 with monitor-shell.ts:481-488 (drive_pc / a / x / y / sp
            // / flags / drive_clk + track/halftrack), so the panel is unambiguously the
            // DRIVE core (header "1541 (drive 8)"), distinct from the C64 panel.
            // Spec 927 §5.10 — device coproc: the Kawari co-processor's registers, its
            // place in the instruction and the control bits the 6510 set; `r a=05 pc=1000`
            // sets them, landing at an instruction boundary.
            if device == Device::Coproc.name() {
                return crate::coproc::registers(mon, host.machine(), toks);
            }
            if let Some(unit) = Device::drive_unit(&device) {
                let m = host.machine();
                let drv = m.drive(m.position_at_unit(unit).ok_or("no drive at that unit")?);
                let c = drv.cpu();
                let flags = c.status();
                let names = ['N', 'V', '-', 'B', 'D', 'I', 'Z', 'C'];
                let flags_str: String = names
                    .iter()
                    .enumerate()
                    .map(|(i, &f)| {
                        if (flags >> (7 - i)) & 1 != 0 { f } else { f.to_ascii_lowercase() }
                    })
                    .collect();
                let led = drv.led_on();
                // Spec 872 — a 1581: its head in physical track and side, the WD's
                // registers and the CIA's glue, instead of a GCR half-track.
                if let Some(b) = drv.board_1581() {
                    let (t, side) = b.head();
                    let w = b.wd();
                    let p = b.ports();
                    // Spec 875 §9 — a host's controller in the socket is named; without
                    // one the output is what it always was.
                    let controller = b.host_fdc().map(|h| format!("\n  controller {}", h.name())).unwrap_or_default();
                    return Ok(format!(
                        "1581 (drive {unit})\n  \
                         ADDR AC XR YR SP NV-BDIZC  clk\n\
                         .;{} {:02x} {:02x} {:02x} {:02x} {}  {}\n  \
                         track {} side {} (logical track {})  motor {}  led {}\n  \
                         wd track {:02x} sector {:02x} data {:02x} status {:02x} cmd {:02x}{}{}",
                        addr_spans::mark(&format!("{:04x}", c.reg_pc), c.reg_pc, SpanSpace::Drive(unit), SpanRole::Pc, None, 1),
                        c.reg_a, c.reg_x, c.reg_y, c.reg_sp, flags_str, drv.drive_clk,
                        t, side, t as u32 + 1,
                        if p.motor_on { "on" } else { "off" },
                        if led { "on" } else { "off" },
                        w.track, w.sector, w.data, w.status, w.command,
                        if w.busy { "  busy" } else { "" },
                        controller
                    ));
                }
                // Spec 924 — a 1570/1571: the head's half-track and side (side 2 numbers on from
                // track 36), the clock it runs at, the WD1770's registers and the CIA's ports.
                if let Some(b) = drv.board_1571() {
                    let rot = drv.rotation();
                    let halftrack = rot.current_half_track;
                    let track = halftrack / 2;
                    let w = &b.wd;
                    return Ok(format!(
                        "{} (drive {unit})\n  \
                         ADDR AC XR YR SP NV-BDIZC  clk\n\
                         .;{} {:02x} {:02x} {:02x} {:02x} {}  {}\n  \
                         track {} (halftrack {}) side {} (physical track {})  {} MHz  led {}\n  \
                         wd track {:02x} sector {:02x} data {:02x} status {:02x} cmd {:02x}\n  \
                         cia pra {:02x} prb {:02x}  fast serial {}",
                        b.name(),
                        addr_spans::mark(&format!("{:04x}", c.reg_pc), c.reg_pc, SpanSpace::Drive(unit), SpanRole::Pc, None, 1),
                        c.reg_a, c.reg_x, c.reg_y, c.reg_sp, flags_str, drv.drive_clk,
                        track, halftrack, rot.side, track + 35 * rot.side as u32,
                        b.clock_frequency,
                        if led { "on" } else { "off" },
                        w.track, w.sector, w.data, w.status, w.cmd,
                        b.cia.peek(0x4000), b.cia.peek(0x4001),
                        if b.fast_dir() { "out" } else { "in" }
                    ));
                }
                let halftrack = drv.rotation.current_half_track;
                // NO `+ 1`: the field's own doc says "current_half_track (2..=84).
                // Power-on 36 (T18)", so half-track 36 IS track 18. The extra one showed
                // the head a whole track further out than it was.
                let track = halftrack / 2;
                return Ok(format!(
                    "1541 (drive {unit})\n  \
                     ADDR AC XR YR SP NV-BDIZC  clk\n\
                     .;{} {:02x} {:02x} {:02x} {:02x} {}  {}\n  \
                     track {} (halftrack {})  led {}",
                    addr_spans::mark(&format!("{:04x}", c.reg_pc), c.reg_pc, SpanSpace::Drive(unit), SpanRole::Pc, None, 1),
                    c.reg_a, c.reg_x, c.reg_y, c.reg_sp, flags_str, drv.drive_clk,
                    track, halftrack,
                    if led { "on" } else { "off" }
                ));
            }
            let sets: Vec<&String> = toks[1..].iter().filter(|t| t.contains('=')).collect();
            if !sets.is_empty() {
                let mut done = Vec::new();
                for pair in sets {
                    let mut it = pair.splitn(2, '=');
                    let reg = it.next().unwrap_or("").to_ascii_lowercase();
                    let val_s = it.next().unwrap_or("");
                    let v = match parse_hex(val_s) {
                        Some(v) => v,
                        None => {
                            done.push(format!("bad {pair}"));
                            continue;
                        }
                    };
                    // Every register goes to BOTH cores: `cpu6510` is what the register
                    // view reads, `c64_core` is what the full machine executes and what
                    // `sync_snapshot_sc` copies back over `cpu6510` after a run.
                    let m = host.machine();
                    match reg.as_str() {
                        "a" | "ac" => { m.cpu6510.reg_a = v as u8; m.c64_core.reg_a = v as u8; done.push(format!("a=${:02x}", v as u8)); }
                        "x" | "xr" => { m.cpu6510.reg_x = v as u8; m.c64_core.reg_x = v as u8; done.push(format!("x=${:02x}", v as u8)); }
                        "y" | "yr" => { m.cpu6510.reg_y = v as u8; m.c64_core.reg_y = v as u8; done.push(format!("y=${:02x}", v as u8)); }
                        "sp" => { m.cpu6510.reg_sp = v as u8; m.c64_core.reg_sp = v as u8; done.push(format!("sp=${:02x}", v as u8)); }
                        "pc" => {
                            m.cpu6510.reg_pc = v as u16;
                            m.c64_core.reg_pc = v as u16;
                            mon.state.disasm_cursor = Some(v as u16);
                            done.push(format!("pc=${:04x}", v as u16));
                        }
                        "p" | "fl" | "flags" => {
                            let c = &mut m.cpu6510;
                            c.reg_p = (v as u8) & !0xa2;
                            c.flag_n = (v as u8) & 0x80;
                            c.flag_z = if (v as u8) & 0x02 != 0 { 0 } else { 1 };
                            m.c64_core.set_status_composite(v as u8);
                            done.push(format!("fl=${:02x}", v as u8));
                        }
                        _ => done.push(format!("unknown reg '{reg}'")),
                    }
                }
                host.machine().sync_after_monitor();
                host.on_machine_write("cpu");
                Ok(format!("set {}", done.join(" ")))
            } else {
                // Registers view (Spec 754 §3.3d, variant B): the VICE register line
                // with the flow column, then a PLA-port line and an IRQ/NMI vectors
                // line. 1:1 with monitor-shell.ts `r`. TRX64 has no FlowTracker, so
                // `flow` is reported as MAIN (the common post-boot case — no fabricated
                // interrupt frame; an honest constant, not a faked stack).
                let m = &host.machine();
                let c = &m.cpu6510;
                // flags string: NV-BDIZC, upper if set / lower if clear (= disasmLine).
                let flags = c.flags();
                let names = ['N', 'V', '-', 'B', 'D', 'I', 'Z', 'C'];
                let flags_str: String = names
                    .iter()
                    .enumerate()
                    .map(|(i, &f)| {
                        if (flags >> (7 - i)) & 1 != 0 { f } else { f.to_ascii_lowercase() }
                    })
                    .collect();
                // Vectors via the cpu lens (KERNAL banked) — peek, no side effect.
                let pk = |a: u16| m.peek_lens(a, "cpu");
                let w16 = |lo: u16, hi: u16| (pk(lo) as u16) | ((pk(hi) as u16) << 8);
                let irq_hw = w16(0xfffe, 0xffff);
                let nmi_hw = w16(0xfffa, 0xfffb);
                let cinv = w16(0x0314, 0x0315);
                let nmiv = w16(0x0318, 0x0319);
                // PLA banking latches: $00 = direction, $01 = port value (low 3 bits
                // select LORAM/HIRAM/CHAREN).
                let ddr = m.port_dir;
                let port = m.port_data;
                let loram = port & 1;
                let hiram = (port >> 1) & 1;
                let charen = (port >> 2) & 1;
                // The flow column was the literal string "MAIN", so the panel claimed
                // main flow while the CPU sat inside an interrupt handler — the one place
                // you look to find out. The tracker is right there and `flow`/`bt`
                // already read it.
                let flow = flow_now.tag().to_ascii_uppercase();
                // Spec 804 — the PC and the vectors' contents are marked, so a client can
                // name them without reading the panel's columns.
                let (c64, pc_role, tgt, memr) = (SpanSpace::C64, SpanRole::Pc, SpanRole::Target, SpanRole::Memory);
                Ok(format!(
                    "  ADDR AC XR YR SP NV-BDIZC  flow\n\
                     .;{} {:02x} {:02x} {:02x} {:02x} {}  {}\n  \
                     port  $00=${:02x} $01=${:02x}  LORAM={} HIRAM={} CHAREN={}\n  \
                     vectors  IRQ hw={}  CINV {}->{}     NMI hw={}  NMIV {}->{}",
                    addr_spans::mark(&format!("{:04x}", c.reg_pc), c.reg_pc, c64, pc_role, None, 1),
                    c.reg_a, c.reg_x, c.reg_y, c.reg_sp, flags_str, flow,
                    ddr, port, loram, hiram, charen,
                    addr_spans::addr4(irq_hw, c64, tgt),
                    addr_spans::addr4(0x0314, c64, memr),
                    addr_spans::addr4(cinv, c64, tgt),
                    addr_spans::addr4(nmi_hw, c64, tgt),
                    addr_spans::addr4(0x0318, c64, memr),
                    addr_spans::addr4(nmiv, c64, tgt)
                ))
            }
        }

        // ---- Memory edit: wr [lens] <addr> <byte..> --------------------------
        "wr" => {
            let mut i = 1;
            // All five bank words plus `default`, via the same `lens_of` the read verbs
            // use. Recognising only cpu/ram/io meant `wr rom c000 ea` parsed "rom" as the
            // ADDRESS and failed with "bad address", and the sticky `bank <lens>` default
            // had no effect on writes at all.
            let lens_tok = lens_of(toks.get(i));
            let lens = lens_tok.clone().unwrap_or_else(|| mon.state.bank_default.clone());
            if lens_tok.is_some() {
                i += 1;
            }
            let addr = parse_addr(toks.get(i)).ok_or("wr: usage: wr [lens] <addr> <byte..>")? as u16;
            i += 1;
            let bytes: Result<Vec<u8>, String> = toks[i..]
                .iter()
                .map(|t| parse_byte(Some(t)).ok_or_else(|| "wr: need >=1 byte value ($00-$FF)".to_string()))
                .collect();
            let bytes = bytes?;
            if bytes.is_empty() {
                return Err("wr: need >=1 byte value ($00-$FF)".into());
            }
            need_vram(host.machine(), "wr", &lens)?;
            monitor_write(host, addr, &bytes, &lens);
            Ok(format!("wrote {} byte(s) @ ${addr:04x} ({lens})", bytes.len()))
        }

        // ---- Memory dump: m [lens] [addr] [end] (§3.3b bank lens). -----------
        // $20 bytes/row + PETSCII column, default length $800. peek (no side fx).
        "m" | "mem" => {
            let mut i = 1;
            let lens_tok = lens_of(toks.get(i));
            let lens = lens_tok.clone().unwrap_or_else(|| mon.state.bank_default.clone());
            if lens_tok.is_some() {
                i += 1;
            }
            // A token that is PRESENT but unparseable must not fall through to the
            // cursor: `m 1000xyz` then dumped some unrelated region and called it a
            // success. Absent → cursor (the documented default); present-and-bad → say so.
            let start = match toks.get(i) {
                Some(t) => parse_addr(Some(t)).ok_or_else(|| format!("m: bad address '{t}'"))?,
                None => mon.state.mem_cursor.unwrap_or(0),
            };
            let end = parse_addr(toks.get(i + 1))
                .unwrap_or_else(|| std::cmp::min(0xffff, start as u32 + 0x7ff) as u16);
            // Spec 927 — device coproc reads what the co-processor reads (VRAM, with its
            // start vector at $FFFC/$FFFD); the vram lens reads VRAM as it is.
            let coproc_start = if device == Device::Coproc.name() {
                Some(host.machine().kawari_coproc_status().ok_or("m: the machine has no Kawari")?.start)
            } else {
                need_vram(host.machine(), "m", &lens)?;
                None
            };
            let mut lines: Vec<String> = Vec::new();
            // for (a = start & ~0x1f; a <= end; a += 32)
            let mut a: u32 = (start & !0x1f) as u32;
            let end_u = end as u32;
            while a <= end_u {
                let mut bytes: Vec<String> = Vec::new();
                let mut ascii = String::new();
                let mut row_len: u16 = 0;
                for j in 0..32u32 {
                    let aj = a + j;
                    if aj > end_u {
                        break;
                    }
                    // device drive8: peek the 1541 CPU address space (read-inspect),
                    // else the C64 banked lens (monitor-shell.ts:150-156 driveProbe).
                    let b = if let Some(unit) = Device::drive_unit(&device) {
                        let m = host.machine();
                        m.drive(m.position_at_unit(unit).ok_or("no drive at that unit")?).drive_peek((aj & 0xffff) as u16)
                    } else if let Some(start) = coproc_start {
                        coproc_peek(host.machine(), start, (aj & 0xffff) as u16)
                    } else {
                        monitor_read(&mon.state, host.machine(), (aj & 0xffff) as u16, &lens)
                    };
                    bytes.push(format!("{:02x}", b));
                    ascii.push(if (0x20..0x7f).contains(&b) { b as char } else { '.' });
                    row_len += 1;
                }
                let lens_letter = if lens == "cpu" {
                    'C'
                } else {
                    lens.chars().next().unwrap().to_ascii_uppercase()
                };
                // Spec 804 — the row address is a RANGE span: the row shows `row_len`
                // bytes from it, read through `lens` (the drive has no lens).
                let row_addr = (a & 0xffff) as u16;
                let row_mark = if let Some(unit) = Device::drive_unit(&device) {
                    addr_spans::mark(&format!("{row_addr:04x}"), row_addr, SpanSpace::Drive(unit), SpanRole::Memory, None, row_len)
                } else if coproc_start.is_some() || lens == "vram" {
                    addr_spans::mark(&format!("{row_addr:04x}"), row_addr, SpanSpace::Vram, SpanRole::Memory, None, row_len)
                } else {
                    addr_spans::mark(&format!("{row_addr:04x}"), row_addr, SpanSpace::C64, SpanRole::Memory, Some(&lens), row_len)
                };
                lines.push(format!(
                    ">{}:{}  {}  {}",
                    lens_letter,
                    row_mark,
                    format!("{:<96}", bytes.join(" ")),
                    ascii
                ));
                a += 32;
            }
            mon.state.mem_cursor = Some(((end as u32 + 1) & 0xffff) as u16);
            Ok(lines.join("\n"))
        }

        // ---- Disassembly: d [lens] [addr] [count|end] ------------------------
        "d" | "disass" => {
            let mut i = 1;
            let lens_tok = lens_of(toks.get(i));
            let lens = lens_tok.clone().unwrap_or_else(|| mon.state.bank_default.clone());
            if lens_tok.is_some() {
                i += 1;
            }
            // Spec 927 — device coproc: the co-processor's own view and PC.
            let coproc = if device == Device::Coproc.name() {
                Some(host.machine().kawari_coproc_status().ok_or("d: the machine has no Kawari")?)
            } else {
                need_vram(host.machine(), "d", &lens)?;
                None
            };
            let default_pc = if let Some(unit) = Device::drive_unit(&mon.state.device) {
                let m = host.machine();
                m.drive(m.position_at_unit(unit).ok_or("no drive at that unit")?).cpu().reg_pc
            } else if let Some(c) = &coproc {
                c.insn_pc
            } else {
                host.machine().cpu6510.reg_pc
            };
            let start = parse_addr(toks.get(i))
                .or(mon.state.disasm_cursor)
                .unwrap_or(default_pc);
            // `d <start> <end>` = RANGE (VICE). The 2nd arg, present, is an END addr.
            let end: Option<u16> = if toks.get(i + 1).is_some() {
                Some(parse_addr(toks.get(i + 1)).ok_or("d: bad end address")?)
            } else {
                None
            };
            if let Some(e) = end {
                if e < (start & 0xffff) {
                    return Err(format!("d: end ${:04x} < start ${:04x}", e, start & 0xffff));
                }
            }
            // The `<-- PC` marker belongs to the CPU whose space this is: the 6510's PC
            // means nothing in VRAM, so the vram lens marks none.
            let pc: Option<u16> = match &coproc {
                Some(c) => Some(c.insn_pc),
                None if lens == "vram" => None,
                None => Some(host.machine().cpu6510.reg_pc),
            };
            // device drive8: disassemble the 1541 CPU address space (read-inspect).
            let drive_unit = Device::drive_unit(&device);
            // Spec 804 — no names here: the addresses are marked with their space (and
            // the lens they were read through), and C64RE names them. That is also what
            // closes the old leak of C64 labels into the drive's listing.
            let (space, span_lens) = match drive_unit {
                Some(u) => (SpanSpace::Drive(u), None),
                None if coproc.is_some() || lens == "vram" => (SpanSpace::Vram, None),
                None => (SpanSpace::C64, Some(lens.as_str())),
            };
            let coproc_start = coproc.as_ref().map(|c| c.start);
            // Peek, deliberately, even under `sidefx on`: the renderer wants a plain
            // `Fn(u16) -> u8`, and a side-effecting read cannot be one — it needs &mut.
            // Reading a whole listing through live I/O would also mean a disassembly
            // silently changing the machine it is describing. `sidefx` covers the
            // inspection verbs (m/c/t/h) where the reference's own example lives.
            // `host.machine()` hands out `&mut Machine`, so a closure that calls it is
            // `FnMut`; the renderer wants `Fn`. Reborrow it shared once, here.
            let mach: &Machine = host.machine();
            let drive = match drive_unit {
                Some(u) => Some(mach.drive(mach.position_at_unit(u).ok_or("no drive at that unit")?)),
                None => None,
            };
            let read = |x: u16| {
                if let Some(drv) = drive {
                    drv.drive_peek(x)
                } else if let Some(start) = coproc_start {
                    coproc_peek(mach, start, x)
                } else if lens == "vram" {
                    mach.kawari_read_vram(x).unwrap_or(0xff)
                } else {
                    mach.peek_lens(x, &lens)
                }
            };
            // Spec 927 §5.10 — the co-processor's listing decodes as its core does.
            let line_at = |a: u16| {
                if coproc_start.is_some() {
                    addr_spans::disasm_line_coproc(read, a)
                } else {
                    addr_spans::disasm_line_in(read, a, space, span_lens)
                }
            };
            let mut lines: Vec<String> = Vec::new();
            let mut a = start & 0xffff;
            const MAX: usize = 4096;
            let mut n = 0usize;
            if let Some(e) = end {
                let e = e & 0xffff;
                while a <= e && n < MAX {
                    let (size, line) = line_at(a);
                    lines.push(if Some(a) == pc { format!("{line} <-- PC") } else { line });
                    a = a.wrapping_add(size);
                    n += 1;
                    if a == 0 {
                        break; // wrapped past $FFFF
                    }
                }
                if a <= e && n >= MAX {
                    lines.push(format!(
                        "… (truncated at ${:04x} — `d ${:04x} ${:04x}` to continue)",
                        a, a, e
                    ));
                }
            } else {
                while n < 16 {
                    let (size, line) = line_at(a);
                    lines.push(if Some(a) == pc { format!("{line} <-- PC") } else { line });
                    a = a.wrapping_add(size);
                    n += 1;
                }
            }
            mon.state.disasm_cursor = Some(a);
            Ok(lines.join("\n"))
        }

        // ---- screen — decode the 40x25 text screen (audit ws-trace-monitor-misc-10).
        // Reads the LIVE screen pointer: VIC bank from CIA2 $DD00 (PA bits 0..1 are
        // inverted) + the $D018 matrix nibble. Then decodes the 40×25 screen-RAM matrix
        // (screen-code → ASCII) into a `|<40 chars>|` grid. 1:1 with monitor-shell.ts
        // :731-742 (base computation, scToAscii, header, grid). $DD00/$D018 are read
        // via the io lens; the matrix is read from RAM (the VIC reads RAM directly).
        //
        // Spec 927 — `screen vram` decodes Kawari's 80×25 text screen from VRAM; while
        // Kawari draws it (unlocked, hires mode 0) a plain `screen` does too. In a hires
        // bitmap mode the stock screen is decoded with a line saying what draws over it.
        "screen" => {
            let want_vram = toks.get(1).is_some_and(|t| t.eq_ignore_ascii_case("vram"));
            if want_vram {
                need_vram(host.machine(), "screen", "vram")?;
            }
            let m = host.machine();
            if let Some(t) = kawari_text_screen(m).filter(|t| want_vram || t.drawn) {
                let mut lines: Vec<String> = vec![format!(
                    "screen @ vram ${:04x}  (Kawari 80x25, attributes vram ${:04x}, charset vram ${:04x}{})",
                    t.matrix,
                    t.colour,
                    t.charset,
                    if t.drawn { "" } else { ", not drawn now" }
                )];
                lines.extend(t.rows.iter().map(|r| format!("|{r}|")));
                return Ok(lines.join("\n"));
            }
            let t = text_screen(m);
            let mut lines: Vec<String> = vec![format!(
                "screen @ ${:04x}  (VIC bank ${:04x}, $D018=${:02x})",
                t.base, t.vic_bank, t.d018
            )];
            lines.extend(t.rows.iter().map(|r| format!("|{r}|")));
            if let Some(k) = m.kawari.as_deref().filter(|k| k.activated && k.hires_enabled) {
                lines.push(format!(
                    "(Kawari draws {} over this screen — `bitmap vram` renders it)",
                    trx64_core::kawari::inspect::hires_mode_name(k.hires_mode)
                ));
            }
            Ok(lines.join("\n"))
        }

        // ---- f <start> <end> <data..> — fill the range, repeating the data. --
        "f" | "fill" => {
            // Spec 927 — an optional lens first (`vram` above all); without one the verb
            // reads and writes through the cpu lens, as it always did.
            let lens_tok = lens_of(toks.get(1));
            let o = lens_tok.is_some() as usize;
            let lens = lens_tok.unwrap_or_else(|| "cpu".to_string());
            need_vram(host.machine(), "f", &lens)?;
            let start = parse_addr(toks.get(1 + o)).ok_or("f: usage: f [lens] <start> <end> <byte..>")?;
            let end = parse_addr(toks.get(2 + o)).ok_or("f: usage: f [lens] <start> <end> <byte..>")?;
            let data: Vec<Option<u8>> = toks[(3 + o).min(toks.len())..].iter().map(|t| parse_byte(Some(t))).collect();
            if data.is_empty() || data.iter().any(|b| b.is_none()) {
                return Err("f: need >=1 fill byte".into());
            }
            let data: Vec<u8> = data.into_iter().map(|b| b.unwrap()).collect();
            let mut n: usize = 0;
            let mut a = start as u32;
            while a <= end as u32 {
                let b = data[n % data.len()];
                // Banked by default, like the TS reference's `writeByte(..., "cpu")` —
                // filling $D020 must reach the VIC, not the RAM under the I/O window.
                monitor_write(host, (a & 0xffff) as u16, &[b], &lens);
                n += 1;
                a += 1;
            }
            Ok(format!(
                "filled ${:04x}..${:04x} ({} bytes, pattern {}){}",
                start, end, n, data.len(),
                if lens == "cpu" { String::new() } else { format!(" ({lens})") }
            ))
        }

        // ---- a <addr> [instr] — inline 6502 assembler (Spec 754 §3.3c). ------
        // `a c000 lda #$01` assembles that line then STAYS in modal assemble at the
        // next addr; `a c000` (no instr) ENTERS modal assemble at $C000 (the modal
        // interception at the top of run_monitor then takes every following line). The
        // help advertised it but run_monitor had NO arm → `unknown command: a` (the
        // help LIED). 1:1 with monitor-shell.ts:715-728 (op==="a").
        "a" => {
            let addr = parse_addr(toks.get(1)).ok_or(
                "a: usage: a <addr> [instruction]  — enter assemble mode (empty line exits)",
            )?;
            if toks.len() < 3 {
                // Enter modal assemble at addr; the interception handles subsequent lines.
                mon.state.asm_cursor = Some(addr);
                mon.state.disasm_cursor = Some(addr);
                mon.state.pending_prompt = Some(asm_prompt(addr));
                return Ok(String::new());
            }
            // Assemble the inline instruction (the rest of the line). This leaves the
            // session in modal assemble at the next addr (= TS, which stays in mode).
            let instr = toks[2..].join(" ");
            assemble_at(mon, host, addr, &instr)
        }

        // ---- Spec 809 §5 — asm <addr> [<<TAG]: a block, two passes. ----------------
        // Typed at a prompt it enters block mode; sent as ONE command with newlines
        // (monitor/exec over RPC) the body is the rest of the command.
        "asm" => {
            let mut body = cmd.lines();
            let head: Vec<&str> = body.next().unwrap_or("").split_whitespace().collect();
            let usage = "asm: usage: asm <addr> [<<TAG]  — then the source, then `end` (or TAG)";
            let origin = parse_addr(head.get(1).map(|s| s.to_string()).as_ref()).ok_or(usage)?;
            let end = head
                .get(2)
                .and_then(|t| t.strip_prefix("<<"))
                .filter(|t| !t.is_empty())
                .unwrap_or("end")
                .to_string();
            let rest: Vec<&str> = body.collect();
            if rest.is_empty() {
                mon.state.pending_prompt = Some(format!("asm {end}> "));
                mon.state.asm_block = Some(crate::session::AsmBlockMode { origin, end, lines: vec![] });
                return Ok(String::new());
            }
            let src: Vec<&str> = rest.into_iter().take_while(|l| !l.trim().eq_ignore_ascii_case(&end)).collect();
            assemble_block_at(mon, host, origin, &src.join("\n"), "asm")
        }
        // ---- t <start> <end> <dest> — move/copy (overlap-safe). --------------
        "t" | "move" => {
            // Spec 927 — an optional lens first (`vram` above all); without one the verb
            // reads and writes through the cpu lens, as it always did.
            let lens_tok = lens_of(toks.get(1));
            let o = lens_tok.is_some() as usize;
            let lens = lens_tok.unwrap_or_else(|| "cpu".to_string());
            need_vram(host.machine(), "t", &lens)?;
            let start = parse_addr(toks.get(1 + o)).ok_or("t: usage: t [lens] <start> <end> <dest>")?;
            let end = parse_addr(toks.get(2 + o)).ok_or("t: usage: t [lens] <start> <end> <dest>")?;
            let dest = parse_addr(toks.get(3 + o)).ok_or("t: usage: t [lens] <start> <end> <dest>")?;
            // u32, NOT u16: a full-range move is 65536 bytes, and `65536 as u16` is 0 —
            // the loop then ran zero times and reported a successful move of nothing.
            let len = end as i32 - start as i32 + 1;
            if len <= 0 {
                return Err("t: end < start".into());
            }
            let len = len as u32;
            let mut buf: Vec<u8> = Vec::with_capacity(len as usize);
            for k in 0..len {
                buf.push(monitor_read(&mon.state, host.machine(), start.wrapping_add(k as u16), &lens));
            }
            for (k, b) in buf.iter().enumerate() {
                // Banked by default, matching the TS reference's "cpu" lens for t/move.
                monitor_write(host, dest.wrapping_add(k as u16), &[*b], &lens);
            }
            Ok(format!(
                "moved {len} byte(s) ${start:04x}..${end:04x} -> ${dest:04x}{}",
                if lens == "cpu" { String::new() } else { format!(" ({lens})") }
            ))
        }

        // ---- c <start> <end> <dest> — compare, list differences. -------------
        "c" | "compare" => {
            // Spec 927 — an optional lens first (`vram` above all); without one the verb
            // reads and writes through the cpu lens, as it always did.
            let lens_tok = lens_of(toks.get(1));
            let o = lens_tok.is_some() as usize;
            let lens = lens_tok.unwrap_or_else(|| "cpu".to_string());
            need_vram(host.machine(), "c", &lens)?;
            let start = parse_addr(toks.get(1 + o)).ok_or("c: usage: c [lens] <start> <end> <dest>")?;
            let end = parse_addr(toks.get(2 + o)).ok_or("c: usage: c [lens] <start> <end> <dest>")?;
            let dest = parse_addr(toks.get(3 + o)).ok_or("c: usage: c [lens] <start> <end> <dest>")?;
            let len = end as i32 - start as i32 + 1;
            if len <= 0 {
                return Err("c: end < start".into());
            }
            // u32, NOT u16: `c $0000 $ffff <dest>` is 65536 bytes, and `65536 as u16` is
            // 0 — the loop ran zero times, `diffs` stayed empty, and the answer was a
            // confident "identical" for two ranges that had never been looked at.
            let len = len as u32;
            let mut diffs: Vec<String> = Vec::new();
            for k in 0..len {
                let k = k as u16;
                let av = monitor_read(&mon.state, host.machine(), start.wrapping_add(k), &lens);
                let bv = monitor_read(&mon.state, host.machine(), dest.wrapping_add(k), &lens);
                if av != bv {
                    diffs.push(format!(
                        "  ${:04x}: {:02x} != {:02x} @${:04x}",
                        start.wrapping_add(k), av, bv, dest.wrapping_add(k)
                    ));
                }
                if diffs.len() > 64 {
                    diffs.push("  ... (truncated)".to_string());
                    break;
                }
            }
            Ok(if diffs.is_empty() {
                format!("identical (${start:04x}..${end:04x} == ${dest:04x})")
            } else {
                format!("differences:\n{}", diffs.join("\n"))
            })
        }

        // ---- h <start> <end> <byte/xx..> — hunt/search (xx or * = wildcard). --
        "h" | "hunt" => {
            // Spec 927 — an optional lens first (`vram` above all); without one the verb
            // reads and writes through the cpu lens, as it always did.
            let lens_tok = lens_of(toks.get(1));
            let o = lens_tok.is_some() as usize;
            let lens = lens_tok.unwrap_or_else(|| "cpu".to_string());
            need_vram(host.machine(), "h", &lens)?;
            let start = parse_addr(toks.get(1 + o)).ok_or("h: usage: h [lens] <start> <end> <byte/xx..>")?;
            let end = parse_addr(toks.get(2 + o)).ok_or("h: usage: h [lens] <start> <end> <byte/xx..>")?;
            let mut pat: Vec<i32> = Vec::new();
            let mut bad = toks.len() < 4 + o;
            for t in &toks[(3 + o).min(toks.len())..] {
                if t.eq_ignore_ascii_case("xx") || t == "*" {
                    pat.push(-1);
                } else if let Some(b) = parse_byte(Some(t)) {
                    pat.push(b as i32);
                } else {
                    bad = true;
                }
            }
            if pat.is_empty() || bad {
                return Err("h: need >=1 pattern byte (xx = wildcard)".into());
            }
            let mut hits: Vec<u16> = Vec::new();
            let mut a = start as i32;
            while a + (pat.len() as i32) - 1 <= end as i32 {
                let mut m = true;
                for (k, pb) in pat.iter().enumerate() {
                    if *pb != -1
                        && monitor_read(&mon.state, host.machine(), (a as u16).wrapping_add(k as u16), &lens) as i32 != *pb
                    {
                        m = false;
                        break;
                    }
                }
                if m {
                    hits.push(a as u16);
                    if hits.len() > 256 {
                        break;
                    }
                }
                a += 1;
            }
            Ok(if hits.is_empty() {
                "not found".to_string()
            } else {
                format!(
                    "found {}:\n  {}",
                    hits.len(),
                    hits.iter().map(|a| format!("${:04x}", a)).collect::<Vec<_>>().join(" ")
                )
            })
        }

        // ---- Bank lens default (§3.3b/§3.3d): bank [cpu|ram|rom|io|cart|vram]. ----
        "bank" => {
            let arg = toks.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            if arg.is_empty() {
                return Ok(format!(
                    "bank = {}  (lens for m/d/wr; one of cpu|ram|rom|io|cart|vram)",
                    mon.state.bank_default
                ));
            }
            if LENSES.contains(&arg.as_str()) {
                mon.state.bank_default = arg.clone();
                Ok(format!("bank = {arg}"))
            } else {
                Err(format!("bank: expected cpu|ram|rom|io|cart|vram, got '{arg}'"))
            }
        }

        // ---- sidefx [on|off|toggle] (§3.4). ----------------------------------
        "sidefx" => {
            let arg = toks.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "toggle".into());
            let cur = mon.state.sidefx_on;
            let next = match arg.as_str() {
                "on" => Some(true),
                "off" => Some(false),
                "toggle" => Some(!cur),
                _ => None,
            };
            let next = next.ok_or("sidefx: on|off|toggle")?;
            mon.state.sidefx_on = next;
            Ok(if next {
                "sidefx = on (m/c/t/h read LIVE — I/O side effects; d/sd/bitmap stay peeks)"
                    .to_string()
            } else {
                "sidefx = off (peek — side-effect-free, default)".to_string()
            })
        }

        // ---- Breakpoints: bk | bk <addr> | bk -<addr> | bk clear ------------
        // ---- Observers (Spec 754 §3.3e) — the full DSL the c64re REPL exposes. ----
        //   obs <name> when exec|load|store <addr[..end]> [if <cond>] do break|log|mark|cmd|trace
        //   obs | o                  list registered observers
        //   obs log                  recent `do log` lines
        //   obs <name> on|off        enable/disable
        //   obs <name> del|rm        remove
        //   ignore <name> [n]        skip the next n triggers
        // 1:1 with monitor-shell.ts:888-1001 (which dispatches `obs`/`o`/`ignore` —
        // there is NO `reg` verb, so TRX64 must not add one or it would diverge). The
        // parsed spec is stored in `st.mon.dsl_observers` (survives the per-run
        // sync_observers rebuild) and re-applied onto the live registry every run;
        // `o` / bare `obs` list that store.
        "obs" | "o" | "ignore" => {
            // Render one stored observer the way the c64re `fmt` closure does
            // (monitor-shell.ts:898): `  * name  trigger $lo[..hi] [if cond] do <do>  hits=N`.
            let fmt_obs = |spec: &observers::ObsSpec,
                           mon: &MonitorSession,
                           disabled: &std::collections::HashSet<String>|
             -> String {
                // Spec 927 §5.10 — an observer lives in its space's registry, and the
                // line says which space it watches.
                let live = mon.registry(spec.space).get(&spec.name);
                // A disabled DSL observer is absent from the live registry (not re-armed),
                // so derive `enabled` from the persisted disable-set, not the registry.
                let enabled = !disabled.contains(&spec.name);
                let hits = live.map(|o| o.hits).unwrap_or(0);
                let trig = match spec.trigger {
                    observers::ObsTrigger::Exec => "exec",
                    observers::ObsTrigger::Load => "load",
                    observers::ObsTrigger::Store => "store",
                };
                let range = if spec.hi != spec.lo {
                    format!("${:04x}..${:04x}", spec.lo, spec.hi)
                } else {
                    format!("${:04x}", spec.lo)
                };
                let trig = match spec.space {
                    observers::ObsSpace::C64 => trig.to_string(),
                    observers::ObsSpace::Coproc => format!("coproc {trig}"),
                    observers::ObsSpace::Vram => format!("{trig} vram"),
                };
                let cond = spec
                    .cond_src
                    .as_ref()
                    .map(|c| format!(" if {c}"))
                    .unwrap_or_default();
                let do_desc = obs_do_desc(spec);
                format!(
                    "  {} {}  {} {}{} do {}  hits={}",
                    if enabled { "*" } else { "o" },
                    spec.name,
                    trig,
                    range,
                    cond,
                    do_desc,
                    hits
                )
            };

            // `ignore <name> [n]` — set the per-observer ignore count.
            if op == "ignore" {
                let name = match toks.get(1) {
                    Some(n) => n.clone(),
                    None => return Err("ignore: usage: ignore <name> [n]".into()),
                };
                let n: i64 = toks.get(2).and_then(|t| t.parse().ok()).unwrap_or(1);
                let space = match mon.dsl_observers.iter().find(|o| o.name == name) {
                    Some(o) => o.space,
                    None => return Ok(format!("no observer '{name}'")),
                };
                // Mirror onto the live registry so the next run honours it; the count is
                // preserved across rebuilds via sync_observers' `prior` snapshot.
                //
                // A DISABLED observer is not in that registry at all (sync_observers skips
                // it), so there is nothing to arm — `set_ignore` returns false and the
                // count used to vanish while the reply still said "skip next N". Report
                // the real state instead of a number that will never take effect.
                if !mon.registry_mut(space).set_ignore(&name, n) {
                    return Ok(format!(
                        "ignore {name}: observer is off — `obs {name} on` first, then set the count"
                    ));
                }
                return Ok(format!("ignore {name}: skip next {n}"));
            }

            let rest: Vec<String> = toks[1..].to_vec();

            // No args (or bare `reg`/`o`) → LIST.
            if rest.is_empty() {
                // sync so the live registry reflects current enabled/hits state.
                mon.sync_all_observers();
                if mon.dsl_observers.is_empty() {
                    return Ok("no observers (obs <name> when exec|load|store <addr> [if <cond>] do break|log|mark|cmd|trace)".into());
                }
                let lines: Vec<String> = mon
                    .dsl_observers
                    .iter()
                    .map(|s| fmt_obs(s, mon, &mon.dsl_disabled))
                    .collect();
                return Ok(format!("observers:\n{}", lines.join("\n")));
            }

            // `obs log` → recent `do log` ring.
            if rest[0].eq_ignore_ascii_case("log") {
                // Spec 927 §5.10 — the co-processor's and the VRAM observers keep their
                // own rings; each follows the C64's under its name.
                let mut out: Vec<String> = Vec::new();
                for (head, logs) in [
                    ("", &mon.observers.logs),
                    ("co-processor:", &mon.coproc_observers.logs),
                    ("vram:", &mon.vram_observers.logs),
                ] {
                    if logs.is_empty() {
                        continue;
                    }
                    if !head.is_empty() {
                        out.push(head.to_string());
                    }
                    let start = logs.len().saturating_sub(40);
                    out.extend(logs[start..].iter().cloned());
                }
                if out.is_empty() {
                    return Ok("obs log: (empty)".into());
                }
                return Ok(out.join("\n"));
            }

            let name = rest[0].clone();
            let sub = rest.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();

            // A name containing `*`/`?` is a GLOB → on/off/del act on ALL matches
            // (`obs * del` = all, `obs c* off` = every observer starting "c"). 1:1 with
            // monitor-shell.ts:909-932 (audit monitor-obs-lifecycle). TRX64 previously
            // matched the name EXACTLY, so a glob matched no literal observer → "no
            // observer '*'" while the help advertised the wildcard (the help LIED).
            let is_glob = name.contains('*') || name.contains('?');
            // Expand the glob to the matching observer names. `*` = any run (incl.
            // empty), `?` = exactly one char — anchored full-string match, 1:1 with the
            // TS globMatches() regex (`^` + `*`→".*" + `?`→"." + `$`). Observer names
            // are plain identifiers (no regex metachars), so a direct glob walk suffices.
            let glob_matches = |mon: &MonitorSession| -> Vec<String> {
                mon.dsl_observers
                    .iter()
                    .map(|o| o.name.clone())
                    .filter(|n| glob_full_match(&name, n))
                    .collect()
            };

            // `obs <name> on|off` — persist the disable intent in `dsl_disabled` so it
            // survives the per-run sync_observers rebuild; re-sync to apply immediately.
            if rest.len() == 2 && (sub == "on" || sub == "off") {
                if is_glob {
                    let matches = glob_matches(mon);
                    if matches.is_empty() {
                        return Ok(format!("no observer matches '{name}'"));
                    }
                    for m in &matches {
                        if sub == "off" { mon.dsl_disabled.insert(m.clone()); }
                        else { mon.dsl_disabled.remove(m); }
                    }
                    mon.sync_all_observers();
                    return Ok(format!("{sub} {}: {}", matches.len(), matches.join(", ")));
                }
                if !mon.dsl_observers.iter().any(|o| o.name == name) {
                    return Ok(format!("no observer '{name}'"));
                }
                if sub == "off" {
                    mon.dsl_disabled.insert(name.clone());
                } else {
                    mon.dsl_disabled.remove(&name);
                }
                mon.sync_all_observers();
                return Ok(format!("obs {name} {sub}"));
            }

            // `obs <name> del|delete|rm`
            if rest.len() == 2 && (sub == "del" || sub == "delete" || sub == "rm") {
                if is_glob {
                    let matches = glob_matches(mon);
                    if matches.is_empty() {
                        return Ok(format!("no observer matches '{name}'"));
                    }
                    for m in &matches {
                        mon.dsl_observers.retain(|o| &o.name != m);
                        mon.dsl_disabled.remove(m);
                    }
                    mon.sync_all_observers();
                    return Ok(format!("deleted {}: {}", matches.len(), matches.join(", ")));
                }
                let before = mon.dsl_observers.len();
                mon.dsl_observers.retain(|o| o.name != name);
                if mon.dsl_observers.len() != before {
                    mon.dsl_disabled.remove(&name);
                    mon.sync_all_observers();
                    return Ok(format!("obs {name} deleted"));
                }
                return Ok(format!("no observer '{name}'"));
            }

            // `obs <name> when exec|load|store <addr[..end]> [if <cond>] do <action> [fields]`
            let lower: Vec<String> = rest.iter().map(|t| t.to_ascii_lowercase()).collect();
            let wi = lower.iter().position(|t| t == "when");
            let di = lower.iter().rposition(|t| t == "do");
            let ii = lower.iter().position(|t| t == "if");
            // `when` must be the token right after the name (index 1), and `do` after it.
            let (wi, di) = match (wi, di) {
                (Some(wi), Some(di)) if wi == 1 && di > wi => (wi, di),
                _ => {
                    return Err(
                        "obs: usage: obs <name> when exec|load|store [vram] <addr[..end]> [if <cond>] do break|log|mark|cmd|trace [a/x/y/$addr ...]"
                            .into(),
                    )
                }
            };
            let trig_s = lower[wi + 1].clone();
            let trigger = match trig_s.as_str() {
                "exec" => observers::ObsTrigger::Exec,
                "load" => observers::ObsTrigger::Load,
                "store" => observers::ObsTrigger::Store,
                _ => {
                    return Err(format!(
                        "obs: trigger must be exec|load|store, got '{}'",
                        rest.get(wi + 1).cloned().unwrap_or_default()
                    ))
                }
            };
            // Spec 927 §5.10 — `when load|store vram <addr>` watches Kawari's VRAM from
            // every source; on `device coproc` the trigger is the co-processor's PC / bus.
            let vram = lower.get(wi + 2).is_some_and(|t| t == "vram");
            let space = if vram {
                if trigger == observers::ObsTrigger::Exec {
                    return Err("obs: nothing executes VRAM but the co-processor — `device coproc`, then `obs <name> when exec <addr> …`".into());
                }
                if !host.machine().kawari_enabled() {
                    return Err("obs: the vram watch needs Kawari — `kawari on` first".into());
                }
                observers::ObsSpace::Vram
            } else if device == Device::Coproc.name() {
                observers::ObsSpace::Coproc
            } else {
                observers::ObsSpace::C64
            };
            let addr_tok = rest.get(wi + 2 + vram as usize).cloned().unwrap_or_default();
            let (lo_s, hi_s) = match addr_tok.split_once("..") {
                Some((a, b)) => (a.to_string(), Some(b.to_string())),
                None => (addr_tok.clone(), None),
            };
            let lo = match parse_hex(&lo_s) {
                Some(v) => (v & 0xffff) as u16,
                None => return Err(format!("obs: bad address '{addr_tok}'")),
            };
            let hi = match &hi_s {
                Some(h) => match parse_hex(h) {
                    Some(v) => (v & 0xffff) as u16,
                    None => return Err(format!("obs: bad address '{addr_tok}'")),
                },
                None => lo,
            };
            let action_s = lower.get(di + 1).cloned().unwrap_or_default();
            let action = match action_s.as_str() {
                "break" => observers::ObsAction::Break,
                "log" => observers::ObsAction::Log,
                "mark" => observers::ObsAction::Mark,
                "cmd" => observers::ObsAction::Cmd,
                "trace" => observers::ObsAction::Trace,
                _ => {
                    return Err(format!(
                        "obs: action must be break|log|mark|cmd|trace, got '{}'",
                        if action_s.is_empty() { "(none)" } else { &action_s }
                    ))
                }
            };
            // `*`/`?` reserved for the on/off/del wildcards (monitor-shell.ts:951).
            if name.contains('*') || name.contains('?') {
                return Err(format!(
                    "obs: name can't contain * or ? (reserved for wildcards) — got '{name}'"
                ));
            }
            // cond is the tokens between `if` and `do`.
            let cond_src = match ii {
                Some(ii) if ii > wi && ii < di => Some(rest[ii + 1..di].join(" ")),
                _ => None,
            };
            // do-action payloads (the tokens after `do <action>`).
            let do_toks: Vec<String> = rest[(di + 2).min(rest.len())..].to_vec();
            let mut log_exprs: Option<Vec<observers::LogExpr>> = None;
            let mut cmd_src: Option<String> = None;
            let mut mark_label: Option<String> = None;
            let mut trace_scope: Option<observers::TraceScope> = None;
            match action {
                observers::ObsAction::Log if !do_toks.is_empty() => {
                    let mut exprs: Vec<observers::LogExpr> = Vec::new();
                    for t in &do_toks {
                        let lw = t.to_ascii_lowercase();
                        let reg = match lw.as_str() {
                            "a" => Some(observers::RegName::A),
                            "x" => Some(observers::RegName::X),
                            "y" => Some(observers::RegName::Y),
                            "sp" => Some(observers::RegName::Sp),
                            "pc" => Some(observers::RegName::Pc),
                            "fl" => Some(observers::RegName::Fl),
                            _ => None,
                        };
                        if let Some(r) = reg {
                            exprs.push(observers::LogExpr::Reg(r));
                            continue;
                        }
                        let word = lw.ends_with(":w");
                        let addr_part = if word { &t[..t.len() - 2] } else { t.as_str() };
                        match parse_hex(addr_part) {
                            Some(a) => exprs.push(observers::LogExpr::Mem {
                                addr: (a & 0xffff) as u16,
                                word,
                            }),
                            None => {
                                return Err(format!(
                                    "obs: log: bad field '{t}' (use a/x/y/sp/pc/fl or $addr[:w])"
                                ))
                            }
                        }
                    }
                    log_exprs = Some(exprs);
                }
                observers::ObsAction::Cmd => {
                    // do cmd "<monitor command>" — quoted command run on each hit.
                    match quoted_first(cmd) {
                        Some(c) if !c.is_empty() => cmd_src = Some(c),
                        _ => return Err(r#"obs: cmd: usage: ... do cmd "<monitor command>""#.into()),
                    }
                }
                observers::ObsAction::Mark => {
                    // do mark ["label"] — default label = the observer name.
                    mark_label = Some(quoted_first(cmd).unwrap_or_else(|| name.clone()));
                }
                observers::ObsAction::Trace => {
                    // do trace off | do trace [domains...] — bracket model.
                    let args: Vec<String> = do_toks.iter().map(|t| t.to_ascii_lowercase()).collect();
                    if args.first().map(|s| s == "off").unwrap_or(false) {
                        trace_scope = Some(observers::TraceScope { off: true, domains: vec![] });
                    } else {
                        const ALL: [&str; 8] = [
                            "c64-cpu",
                            "drive8-cpu",
                            "iec",
                            "vic",
                            "memory",
                            "drive-mechanism",
                            "cart-read",
                            "kawari-coproc",
                        ];
                        if let Some(bad) = args.iter().find(|d| !ALL.contains(&d.as_str())) {
                            return Err(format!(
                                "obs: trace: unknown domain '{bad}' (use {} or 'off')",
                                ALL.join("|")
                            ));
                        }
                        let domains = if args.is_empty() {
                            vec!["c64-cpu".to_string(), "memory".to_string()]
                        } else {
                            args
                        };
                        trace_scope = Some(observers::TraceScope { off: false, domains });
                    }
                }
                observers::ObsAction::Break if !do_toks.is_empty() => {
                    return Err(format!(
                        "obs: 'break' takes no fields (got '{}')",
                        do_toks.join(" ")
                    ));
                }
                _ => {}
            }

            // Validate the condition NOW (so a bad cond errors at registration, like TS).
            if let Some(src) = &cond_src {
                if let Err(e) = observers::parse_cond(src) {
                    return Err(format!("obs: condition: {e}"));
                }
            }

            let spec = observers::ObsSpec {
                name: name.clone(),
                space,
                trigger,
                lo,
                hi,
                cond_src: cond_src.clone(),
                action,
                log_exprs: log_exprs.clone(),
                cmd_src: cmd_src.clone(),
                mark_label: mark_label.clone(),
                trace_scope: trace_scope.clone(),
            };
            // Replace an existing same-name registration; else append.
            if let Some(slot) = mon.dsl_observers.iter_mut().find(|o| o.name == name) {
                *slot = spec;
            } else {
                mon.dsl_observers.push(spec);
            }
            // Apply onto the live registry immediately so a running --stream loop arms it
            // on the next frame (sync_observers re-applies it thereafter).
            mon.sync_all_observers();

            let trig_str = match (trigger, space) {
                (observers::ObsTrigger::Exec, observers::ObsSpace::Coproc) => "coproc exec",
                (observers::ObsTrigger::Load, observers::ObsSpace::Coproc) => "coproc load",
                (observers::ObsTrigger::Store, observers::ObsSpace::Coproc) => "coproc store",
                (observers::ObsTrigger::Load, observers::ObsSpace::Vram) => "load vram",
                (observers::ObsTrigger::Store, observers::ObsSpace::Vram) => "store vram",
                (observers::ObsTrigger::Exec, _) => "exec",
                (observers::ObsTrigger::Load, _) => "load",
                (observers::ObsTrigger::Store, _) => "store",
            };
            let range = if hi != lo {
                format!("${lo:04x}..${hi:04x}")
            } else {
                format!("${lo:04x}")
            };
            let cond_disp = cond_src.map(|c| format!(" if {c}")).unwrap_or_default();
            let do_disp = obs_do_desc(mon.dsl_observers.last().unwrap());
            return Ok(format!("obs {name}: {trig_str} {range}{cond_disp} do {do_disp}"));
        }

        "bk" | "break" | "b" => {
            let t1 = toks.get(1);
            // Spec 927 §5.10 — on `device coproc` the breakpoints are the co-processor's:
            // they stop at its instruction boundary, at its PC.
            let coproc = device == Device::Coproc.name();
            let space = if coproc { SpanSpace::Vram } else { SpanSpace::C64 };
            let bps = if coproc { &mut mon.coproc_breakpoints } else { &mut mon.breakpoints };
            let who = if coproc { "co-processor " } else { "" };
            let out = match t1 {
                None => {
                    let list = &bps.entries;
                    Ok(if list.is_empty() {
                        format!("no {who}breakpoints (set: bk <addr>)")
                    } else {
                        let mut s = format!("{who}breakpoints:");
                        for e in list {
                            s.push_str(&format!(
                                "\n  #{}  {}",
                                e.num,
                                addr_spans::addr4(e.pc, space, SpanRole::Pc)
                            ));
                        }
                        s
                    })
                }
                Some(t1) if t1.eq_ignore_ascii_case("clear") => {
                    bps.entries.clear();
                    Ok(format!("{who}breakpoints cleared"))
                }
                Some(t1) if t1.starts_with('-') => {
                    let a = parse_addr(Some(&t1[1..].to_string()))
                        .ok_or_else(|| format!("bad address: {t1}"))?;
                    bps.entries.retain(|e| e.pc != a);
                    Ok(format!("removed bp ${:04x} ({} left)", a, bps.entries.len()))
                }
                Some(t1) => {
                    let addr = parse_addr(Some(t1)).ok_or_else(|| format!("bad address: {t1}"))?;
                    let num = bps.next_num;
                    bps.next_num += 1;
                    bps.entries.push(BpEntry { num, pc: addr, enabled: true });
                    Ok(format!(
                        "{who}bk #{} set at {} ({} total)",
                        num,
                        addr_spans::addr4(addr, space, SpanRole::Pc),
                        bps.entries.len()
                    ))
                }
            };
            if coproc {
                mon.sync_coproc_observers();
            }
            out
        }

        // ---- Delete breakpoint(s): del | del <num> ... ----------------------
        "del" | "delete" => {
            let coproc = device == Device::Coproc.name();
            let bps = if coproc { &mut mon.coproc_breakpoints } else { &mut mon.breakpoints };
            if toks.get(1).is_none() {
                bps.entries.clear();
                if coproc {
                    mon.sync_coproc_observers();
                }
                return Ok(format!("all {}breakpoints deleted", if coproc { "co-processor " } else { "" }));
            }
            let mut out: Vec<String> = Vec::new();
            for t in &toks[1..] {
                match t.parse::<u32>() {
                    Err(_) => out.push(format!("bad checknum: {t}")),
                    Ok(num) => {
                        let before = bps.entries.len();
                        bps.entries.retain(|e| e.num != num);
                        if bps.entries.len() < before {
                            out.push(format!("deleted #{num}"));
                        } else {
                            out.push(format!("no breakpoint #{num}"));
                        }
                    }
                }
            }
            if coproc {
                mon.sync_coproc_observers();
            }
            Ok(out.join("\n"))
        }

        // ---- flow / bt — Spec 754 §3.3h capability panels (audit misc-13). ----
        // Both report LIVE machine state, not a constant. `flow` now renders the
        // per-session FlowTracker (the interrupt/trap frame STACK, mutated per
        // single-step by the z/n/ret handlers) — 1:1 with monitor-shell.ts:1103-1117
        // (← FlowTracker.flowState(), stepping.ts:174-190). After a `z`-step accepts a
        // hardware IRQ the panel reports current=irq + a frame line, then pops to main
        // on the RTI. `bt` scans the ACTUAL 6502 stack page for JSR return-address
        // candidates (buildBacktrace, backtrace.ts:23-40), so it too reflects the
        // live SP + stack contents.
        "flow" => {
            // FlowTracker.render() (stepping.ts:174-190 + monitor-shell.ts:1103-1117):
            //   `flow: current=<kind>  focus=<focus>\nframes:\n<lines | placeholder>`.
            // At the cold/rest state the stack is empty → current=main; after stepping
            // into an interrupt it is state-dependent (current=irq|nmi|brk + frames).
            // Spec 927 §5.10 — on `device coproc`, the co-processor's own frames.
            if device == Device::Coproc.name() {
                return Ok(format!("co-processor {}", mon.coproc_flow.render()));
            }
            Ok(mon.flow.render())
        }

        // ---- io [1 | <addr>] — the I/O register map (monitor-shell.ts:375-411) -------
        //
        // One screen with every chip's registers side by side, which is what you want
        // when the question is "what is the machine set to right now" rather than "what
        // is at this address". Reads through the io lens, so it shows the register file
        // even when the PLA currently banks I/O out.
        "io" => {
            let arg = toks.get(1).map(|s| s.as_str());
            let want_details = arg.is_some();
            let filter: Option<u16> = match arg {
                None | Some("1") => None,
                Some(a) => Some(
                    parse_addr(Some(&a.to_string())).ok_or("io: usage: io [1 | <addr>]")?,
                ),
            };
            let mut blocks: Vec<(String, u16, u16)> = vec![
                ("VIC-II".into(), 0xd000, 0xd03f),
                ("SID".into(), 0xd400, 0xd41f),
                ("CIA1".into(), 0xdc00, 0xdc0f),
                ("CIA2".into(), 0xdd00, 0xdd0f),
            ];
            if let Some(c) = host.machine().cartridge.as_ref() {
                let nm = mapper_type_str(c.mapper_type()).to_ascii_uppercase();
                blocks.push((format!("{nm} (IO1)"), 0xde00, 0xde0f));
                blocks.push((format!("{nm} (IO2)"), 0xdf00, 0xdf0f));
            }
            let mut lines: Vec<String> = Vec::new();
            for (name, start, end) in &blocks {
                let page = start & 0xff00;
                if let Some(f) = filter {
                    if f < page || f > (page | 0xff) {
                        continue;
                    }
                }
                lines.push(format!("{name}:"));
                let mut row = *start;
                while row <= *end {
                    let mut bytes: Vec<String> = Vec::new();
                    let mut i = 0u16;
                    while i < 16 && row.wrapping_add(i) <= *end {
                        bytes.push(format!(
                            "{:02x}",
                            host.machine().peek_lens(row.wrapping_add(i), "io")
                        ));
                        i += 1;
                    }
                    lines.push(format!("  {row:04x}  {}", bytes.join(" ")));
                    row = row.wrapping_add(16);
                }
                if want_details {
                    lines.push("  No details available.".to_string());
                }
                lines.push(String::new());
            }
            // Spec 927 — the Kawari VIC-II, when the machine has one: its lock, its
            // $D02F-$D03F as a CPU read would see them (`io_peek`: Kawari's registers
            // while unlocked, else what answers without it), and the 256-byte overlay as
            // the port would read it (`kawari_read_overlay`). Peeks only: no auto
            // increment, no `dbo` change.
            let kawari_page = filter.map_or(true, |f| (0xd000..=0xd0ff).contains(&f));
            if kawari_page {
                if let Some(k) = host.machine().kawari_status() {
                    let m = &*host.machine();
                    lines.push(format!(
                        "KAWARI ({}):",
                        if k.unlocked {
                            "unlocked".to_string()
                        } else {
                            format!("locked, {} of 4 unlock bytes seen", k.activation_ctr)
                        }
                    ));
                    let regs: Vec<String> = (0xd02fu16..=0xd03f).map(|a| format!("{:02x}", m.peek_lens(a, "io"))).collect();
                    lines.push(format!("  d02f  {}", regs.join(" ")));
                    lines.push("  overlay:".to_string());
                    for row in (0u16..0x100).step_by(16) {
                        let bytes: Vec<String> = (row..row + 16)
                            .map(|i| format!("{:02x}", m.kawari_read_overlay(i as u8).unwrap_or(0xff)))
                            .collect();
                        lines.push(format!("  {row:02x}    {}", bytes.join(" ")));
                    }
                    if want_details {
                        for l in kawari_report(m).lines().skip(1) {
                            lines.push(l.to_string());
                        }
                    }
                    lines.push(String::new());
                }
            }
            if lines.is_empty() {
                return Err(format!("io: no device at ${:04x}", filter.unwrap_or(0)));
            }
            Ok(lines.join("\n").trim_end().to_string())
        }

        // ---- IEC BUS ---------------------------------------------------------------
        //
        // Three wires and a wired-AND, and until now nothing showed them. A serial
        // stall is always the same question — WHICH line is low and WHO is holding it
        // — and it was unanswerable from outside: `m dd00` returns the CIA latch, the
        // drive's $1800 peeked as zero, and the bus state lives in the IEC core where
        // no verb reached. Diagnosing a hang meant single-stepping the KERNAL until an
        // `LDA $DD00` landed in the accumulator, one byte at a time.
        //
        // A released line reads 1 and a device pulls it to 0, so "who is low" is a
        // per-device answer, not a bus-wide one. That is why the table has a column
        // per driver rather than a single state.
        "iec" => {
            let m = &host.machine();
            let cpu_bus = m.iec.cpu_bus();
            let cpu_port = m.iec.cpu_port();
            let drv_port = m.iec.drv_port();

            // cpu_bus / cpu_port bit positions (c64iec.c iec_update_cpu_bus).
            const DATA: u8 = 0x80;
            const CLK: u8 = 0x40;
            const ATN: u8 = 0x10;
            let lvl = |v: u8, bit: u8| if v & bit != 0 { "high" } else { "LOW " };
            let pull = |v: u8, bit: u8| if v & bit != 0 { "-" } else { "pulls" };

            // A column per drive on the bus — both positions, at whatever unit each
            // answers to, 1541 or 1581 — then one per IEC device (a folder, a host's
            // own), headed by its name: who is holding a line includes every one of them.
            use trx64_core::drive::DrivePosition;
            let (slot_a, slot_b) = trx64_core::drive::pair_bus_slots(m.drive(DrivePosition::A), m.drive(DrivePosition::B));
            let drives: Vec<(usize, &trx64_core::drive::Drive1541)> = [(slot_a, DrivePosition::A), (slot_b, DrivePosition::B)]
                .into_iter()
                .filter_map(|(s, p)| s.map(|s| (s, m.drive(p))))
                .collect();
            let mut columns: Vec<(String, u8)> = drives.iter().map(|(s, _)| (format!("drive {s}"), m.iec.drv_bus(*s))).collect();
            columns.extend(m.iec_devices.iter().map(|s| (s.dev.name(), m.iec.drv_bus(s.slot as usize))));
            // Every column is at least as wide as "pulls", so a cell sits under its heading.
            let width = |n: &str| n.chars().count().max(5);
            let head: String = columns.iter().map(|(n, _)| format!("   {n:<w$}", w = width(n))).collect();
            let row = |c64: &str, cells: String| format!("{c64:<5}{cells}").trim_end().to_string();
            let col = |bit: u8| -> String {
                columns.iter().map(|(n, b)| format!("   {:<w$}", pull(*b, bit), w = width(n))).collect()
            };
            let raw: String = drives
                .iter()
                .map(|(s, _)| format!("  drv_bus[{s}]=${:02x}", m.iec.drv_bus(*s)))
                .chain(std::iter::once(format!("  drv_port=${drv_port:02x}")))
                .chain(drives.iter().map(|(s, _)| format!("  drv_data[{s}]=${:02x}", m.iec.drv_data(*s))))
                .collect();
            let mut out = vec![
                "IEC BUS  (a released line is high; any device may pull it low)".to_string(),
                format!("  line   bus     {}", row("C64", head)),
                format!("  ATN    {}    {}", lvl(cpu_bus, ATN), row(pull(cpu_bus, ATN), "   (ATN is C64-only)".to_string())),
                format!("  CLK    {}    {}", lvl(cpu_port, CLK), row(pull(cpu_bus, CLK), col(CLK))),
                format!("  DATA   {}    {}", lvl(cpu_port, DATA), row(pull(cpu_bus, DATA), col(DATA))),
                String::new(),
                format!("  cpu_bus=${cpu_bus:02x}  cpu_port=${cpu_port:02x}{raw}"),
            ];

            // Both ends, as the CPUs actually see them — not as the latches read.
            let dd00 = m.read_full(0xdd00);
            let dd02 = m.peek_lens(0xdd02, "io");
            out.push(format!(
                "  C64  $DD00 = ${dd00:02x} (DDR ${dd02:02x})   bit7 DATA in={} bit6 CLK in={} \
                 bit3 ATN out={}",
                (dd00 >> 7) & 1,
                (dd00 >> 6) & 1,
                (dd02 & 0x08 != 0) as u8 * ((m.peek_lens(0xdd00, "io") >> 3) & 1)
            ));
            // A 1541's (and a 1570's, a 1571's) serial port is VIA1 port B ($1800), a 1581's
            // the CIA's ($4001); both use the same bits.
            for (slot, d) in &drives {
                let is_1581 = d.board_type() == trx64_core::iec::DriveType::Drive1581;
                let (port, ddr) = if is_1581 { (0x4001, 0x4003) } else { (0x1800, 0x1802) };
                let v = d.drive_peek(port);
                let dv = d.drive_peek(ddr);
                let board = d.board().name();
                let who = if *slot == 8 && !is_1581 { board.to_string() } else { format!("{board} unit {slot}") };
                out.push(format!(
                    "  {who} ${port:04X} = ${v:02x} (DDR ${dv:02x})   bit7 ATN in={} bit4 ATNA={} \
                     bit3 CLK out={} bit2 CLK in={} bit1 DATA out={} bit0 DATA in={}",
                    (v >> 7) & 1,
                    (v >> 4) & 1,
                    (v >> 3) & 1,
                    (v >> 2) & 1,
                    (v >> 1) & 1,
                    v & 1
                ));
            }
            Ok(out.join("\n"))
        }

        // Spec 873 — a folder device has no CPU and is not a `Device` to select; this is
        // its view: protocol state, open channels, last status.
        "folder" => {
            let m = host.machine();
            if m.folders().is_empty() {
                return Ok("no folder device on the bus".to_string());
            }
            let want = toks.get(1).and_then(|t| t.trim_start_matches('#').parse::<u8>().ok());
            let picked: Vec<String> = m.folders().into_iter().filter(|f| want.is_none_or(|u| u == f.unit)).map(|f| f.describe()).collect();
            if picked.is_empty() {
                return Err(format!("no folder device at unit {}", want.unwrap_or(0)));
            }
            Ok(picked.join("").trim_end().to_string())
        }

        // ---- Flow FOCUS (monitor-shell.ts:1075-1099) --------------------------------
        //
        // The port took `flow` — the panel that DISPLAYS the focus — and left behind the
        // four verbs that set and use it. So the panel showed `focus=auto` forever, with
        // no way to change it, and the help plus the cockpit's completion kept offering
        // verbs that answered "unknown verb". The whole point is stepping inside one
        // flow: `focus irq` then `sf` walks the raster interrupt without descending into
        // whatever main-line code it interrupted.
        "focus" => {
            let arg = toks.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            // Spec 927 §5.10 — on `device coproc`, the co-processor's flow tracker.
            if device == Device::Coproc.name() {
                return focus_verb(&mut mon.coproc_flow, SpanSpace::Vram, arg);
            }
            focus_verb(&mut mon.flow, SpanSpace::C64, arg)
        }

        "bt" => {
            // buildBacktrace (backtrace.ts): scan $0100+((sp+1)&0xff) .. $01FF in
            // 2-byte steps for JSR return-address candidates (ret = (hi<<8|lo)+1),
            // up to 16. Reads via the cpu lens (peek, no side effect). State-dependent
            // on the live SP + stack bytes — NOT a constant.
            if device == Device::Coproc.name() {
                return crate::coproc::bt(mon, host.machine());
            }
            let m = &host.machine();
            let sp = (m.cpu6510.reg_sp & 0xff) as u32;
            let mut lines: Vec<String> =
                vec!["backtrace (live stack scan — best-effort; refine with `chis`):".to_string()];
            let mut found = 0usize;
            let mut a: u32 = 0x0100 + ((sp + 1) & 0xff);
            while a <= 0x01ff && found < 16 {
                let lo = m.peek_lens((a & 0xffff) as u16, "cpu") as u32;
                let hi = m.peek_lens(((a + 1) & 0xffff) as u16, "cpu") as u32;
                let ret = (((hi << 8) | lo) + 1) & 0xffff;
                // Spec 804 — the stack slot is memory, the return address is code.
                lines.push(format!(
                    "  {}: -> {}  (JSR return?)",
                    addr_spans::addr4((a & 0xffff) as u16, SpanSpace::C64, SpanRole::Memory),
                    addr_spans::addr4(ret as u16, SpanSpace::C64, SpanRole::Pc)
                ));
                found += 1;
                a += 2;
            }
            if found == 0 {
                lines.push("  (stack empty — SP at top)".to_string());
            }
            // backtrace.ts:35-38 — append the EXACT FlowTracker IRQ/NMI/BRK frames
            // (more than VICE) when the flow stack is non-empty.
            if !mon.flow.stack.is_empty() {
                lines.push("flow frames (exact, from stepping):".to_string());
                for fr in &mon.flow.stack {
                    lines.push(format!(
                        "  {} @ {}",
                        fr.kind.tag(),
                        addr_spans::addr4(fr.entered_at_pc, SpanSpace::C64, SpanRole::Pc)
                    ));
                }
            }
            Ok(lines.join("\n"))
        }

        // reverse-debug Phase 2 — `triage [pc]`: re-run the guided crash-triage on
        // demand. Reads the always-on CPU-history + delta rings to reconstruct the
        // causal chain (crash → wild control transfer → stack corruptor). With no arg it
        // triages the LIVE (crashed) PC — the same chain the JAM drop-in auto-printed;
        // pass a hex PC to triage a specific wild address. PRAGMATIC + HONEST: each step
        // is confidence-tagged and a non-stack-pop transfer is reported without inventing
        // a stack corruptor.
        "triage" => {
            let at_pc = parse_addr(toks.get(1));
            let chain = host.machine().crash_triage(at_pc);
            // TRX64 feature-request #3 — the typed ring-exhaustion signal. The triage
            // bottomed out at the ring boundary when the wild transfer is older than the
            // ring (`ring_bound`); confirm + size it with the machine's ring state.
            let exhaustion = host.machine().ring_exhaustion(!chain.transfer.ring_bound);
            let mut lines = format_triage_lines(&chain);
            if chain.transfer.ring_bound && exhaustion.ring_exhausted {
                lines.push(format!(
                    "ring_exhausted: true   revdepth={}s   hint: {}",
                    exhaustion.revdepth_seconds, exhaustion.hint
                ));
            }
            Ok(lines.join("\n"))
        }

        // ---- Help ------------------------------------------------------------
        // ---- Spec 927 — kawari [on|off]: the Kawari VIC-II's state, and its switch. ----
        // The switch happens at the frame boundary (raster line 0), never by a power
        // cycle: the core refuses anywhere else (`Machine::set_kawari`). The HOST switches
        // (`MonitorHost::switch_kawari`): its default runs the machine to the boundary on
        // the host's own run path and switches the bare machine; a host with images, a
        // journal or a stream takes its own door's path, so the verb and that door are one.
        "kawari" => {
            let arg = toks.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            let on = match arg.as_str() {
                "" | "status" => return Ok(kawari_report(host.machine())),
                "on" => true,
                "off" => false,
                _ => return Err("kawari: usage: kawari [on|off]".into()),
            };
            if !host.switch_kawari(on).map_err(|e| format!("kawari: {e}"))? {
                return Ok(format!("kawari: already {arg}"));
            }
            let m = host.machine();
            let at = format!("line {}, cycle {}, c64 cycle {}", m.vic.raster_line, m.vic.raster_cycle + 1, m.clk);
            Ok(if on {
                let st = m.kawari_status();
                let wanted = st.as_ref().and_then(|k| k.chip_wanted).map_or(String::new(), |w| {
                    format!("; the EEPROM asks for {}, this machine keeps model {}", kawari_chip_name(w), m.model().name)
                });
                format!(
                    "kawari: on at {at} — locked until a program unlocks it ($d03f \"VIC2\"), chip {}{wanted}",
                    st.as_ref().map_or("?", |k| kawari_chip_name(k.chip))
                )
            } else {
                format!("kawari: off at {at} — the model's VIC-II")
            })
        }

        "help" | "?" => Ok(monitor_help_text()),
        // df [-i] [addr] [n] — STATIC control-flow walk (addr-first, like `d`;
        // default from the disasm cursor / PC). Follows JMP, descends JSR + returns
        // on RTS, follows an indirect JMP, loop-guarded. Conditional branch defaults
        // to fall-through + annotates the taken target. 1:1 with monitor-flow-disasm.ts
        // followDisasm (the non-interactive walk; -i interactive resolution is the
        // UI-prompt path and not exercised by the gate, so the walk runs to its limit).
        "df" => {
            let mut i = 1usize;
            // `-i` is NOT implemented here. It used to be accepted and skipped, so the
            // walk ran to its limit while the caller waited for a `branch t/f/b>` prompt
            // that would never come — and a follow-up bare `t`/`f`/`b` then landed in the
            // unrelated move/fill/break verbs. Say so instead of pretending.
            //
            // It is buildable: the modal channel exists (`pending_prompt` + the assemble
            // cursor). It is a feature, not a port fix, so it is not smuggled in here.
            if toks.get(i).map(|s| s.as_str()) == Some("-i") {
                return Err(
                    "df: -i (interactive branch walk) is not implemented — plain `df` walks \
                     fall-through to its limit"
                        .into(),
                );
            }
            // Spec 927 §5.10 — device coproc: walk the co-processor's space, decoded as
            // its core decodes (the lengths of its undocumented opcodes included).
            let coproc = if device == Device::Coproc.name() {
                Some(host.machine().kawari_coproc_status().ok_or("df: the machine has no Kawari")?)
            } else {
                None
            };
            let own_pc = coproc.as_ref().map_or(host.machine().cpu6510.reg_pc, |c| c.insn_pc);
            let default_addr = mon.state.disasm_cursor.unwrap_or(own_pc);
            let addr = parse_addr(toks.get(i)).map(|a| {
                i += 1;
                a
            });
            let addr = addr.unwrap_or(default_addr);
            let n = toks
                .get(i)
                .and_then(|t| t.parse::<i64>().ok())
                .unwrap_or(200)
                .clamp(1, 100_000) as usize;
            // Reborrow the machine shared once: `host.machine()` is `&mut`, and a
            // closure that calls it is `FnMut` where the renderer wants `Fn`.
            let mach: &Machine = host.machine();
            let coproc_start = coproc.as_ref().map(|c| c.start);
            let read = |a: u16| match coproc_start {
                Some(st) => coproc_peek(mach, st, a),
                None => mach.peek_lens(a, "cpu"),
            };
            let indent = |depth: usize| -> String { "  ".repeat(depth.min(8)) };
            let mut lines: Vec<String> = Vec::new();
            let mut a = addr & 0xffff;
            let mut stack: Vec<u16> = Vec::new();
            let mut visited: std::collections::HashSet<u16> = std::collections::HashSet::new();
            let mut remaining = n;
            while remaining > 0 {
                if visited.contains(&a) {
                    lines.push(format!("{}  | back to ${:04x} (loop)", indent(stack.len()), a));
                    break;
                }
                visited.insert(a);
                let mut cf = classify_cf(read, a);
                let (_, line) = if coproc_start.is_some() {
                    cf.size = trx64_core::kawari_cpu::op_info(read(a)).len as u16;
                    addr_spans::disasm_line_coproc(read, a)
                } else {
                    addr_spans::disasm_line(read, a, SpanSpace::C64)
                };
                lines.push(format!("{}{}", indent(stack.len()), line));
                remaining -= 1;
                match cf.kind {
                    CfKind::Jmp => {
                        a = cf.target.unwrap();
                    }
                    CfKind::JmpInd => {
                        let p = cf.target.unwrap();
                        let t = (read(p) as u16) | ((read(p.wrapping_add(1)) as u16) << 8);
                        lines.push(format!("{}  -> (${:04x}) = ${:04x}", indent(stack.len()), p, t));
                        a = t;
                    }
                    CfKind::Jsr => {
                        stack.push(a.wrapping_add(cf.size));
                        a = cf.target.unwrap();
                    }
                    CfKind::Rts | CfKind::Rti => {
                        if let Some(ret) = stack.pop() {
                            a = ret;
                        } else {
                            let kind = if matches!(cf.kind, CfKind::Rts) { "rts" } else { "rti" };
                            lines.push(format!(
                                "{}  (end — {kind}, call stack empty)",
                                indent(stack.len())
                            ));
                            break;
                        }
                    }
                    CfKind::Brk => {
                        lines.push(format!("{}  (end — BRK)", indent(stack.len())));
                        break;
                    }
                    CfKind::Branch => {
                        let fall = a.wrapping_add(cf.size);
                        // non-interactive default: fall-through + annotate the taken target.
                        lines.push(format!(
                            "{}  ; taken -> ${:04x}",
                            indent(stack.len()),
                            cf.target.unwrap()
                        ));
                        a = fall;
                    }
                    CfKind::Normal => {
                        a = a.wrapping_add(cf.size);
                    }
                }
            }
            if remaining == 0 {
                lines.push("-- df: reached step limit".to_string());
            }
            mon.state.disasm_cursor = Some(a);
            Ok(lines.join("\n"))
        }

        // reverse-debug Phase 1b — `whowrote <addr>`: the stack-crash shortcut. Scan
        // the always-on delta ring's writes BACKWARD for the last writer(s) of <addr>
        // → the instruction PC + cycle + old→new bytes, newest first.
        "whowrote" => {
            // Spec 927 §5.10 — `whowrote vram <addr> [n]`, and on `device coproc` (whose
            // whole space is VRAM) plain `whowrote <addr>`: the writer and its source.
            let vram_tok = toks.get(1).is_some_and(|t| t.eq_ignore_ascii_case("vram"));
            if vram_tok || device == Device::Coproc.name() {
                let at = if vram_tok { 2 } else { 1 };
                let addr = parse_addr(toks.get(at)).ok_or("whowrote vram: need an address, e.g. `whowrote vram 2000`")?;
                let limit = toks.get(at + 1).and_then(|s| s.parse::<usize>().ok()).unwrap_or(8).clamp(1, 64);
                return crate::coproc::whowrote_vram(host.machine(), addr, limit);
            }
            let addr = match parse_addr(toks.get(1)) {
                Some(a) => a,
                None => return Err("whowrote: need an address, e.g. `whowrote 01f5`".into()),
            };
            let limit = toks
                .get(2)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(8)
                .clamp(1, 64);
            let hits = host.machine().who_wrote(addr, limit);
            // TRX64 feature-request #3 — typed ring-exhaustion signal: a miss against a
            // WRAPPED ring means "window too short" (the writer may be older than the
            // ring), distinct from "never written / wrong address".
            let exhaustion = host.machine().ring_exhaustion(!hits.is_empty());
            if hits.is_empty() {
                let mut lines = vec![format!(
                    "whowrote ${addr:04x}: no writer in the live delta ring (window not covered, or never written since the last reset). Older history lives only in a finalized trace."
                )];
                if exhaustion.ring_exhausted {
                    lines.push(format!(
                        "ring_exhausted: true   revdepth={}s   hint: {}",
                        exhaustion.revdepth_seconds, exhaustion.hint
                    ));
                }
                return Ok(lines.join("\n"));
            }
            let mut lines = vec![format!(
                "whowrote {}: {} writer(s) in the live ring (newest first):",
                addr_spans::addr4(addr, SpanSpace::C64, SpanRole::Memory),
                hits.len()
            )];
            for h in &hits {
                // TRX64 feature-request #2 — append the CALLER CHAIN (top return-stack
                // frames the writing instruction saw) so a write by a SHARED primitive is
                // attributed to its call site, not just the leaf PC. `depth == 0` ⇒ none
                // captured (an interrupt/early-boot write with an empty/unreadable stack).
                let chain = h.caller_chain;
                let mut line = format!(
                    "  {} <- written by {} @ cyc {}  (${:02x} -> ${:02x})",
                    addr_spans::addr4(h.addr, SpanSpace::C64, SpanRole::Memory),
                    addr_spans::addr4(h.pc, SpanSpace::C64, SpanRole::Pc),
                    h.cycle, h.old_value, h.new_value
                );
                if chain.depth > 0 {
                    let frames: Vec<String> = chain.frames[..chain.depth as usize]
                        .iter()
                        .map(|f| addr_spans::addr4(*f, SpanSpace::C64, SpanRole::Pc))
                        .collect();
                    line.push_str(&format!("   caller chain: {}", frames.join(" -> ")));
                }
                lines.push(line);
            }
            Ok(lines.join("\n"))
        }

        "revdepth" => {
            let mb = |bytes: u64| (bytes as f64) / (1024.0 * 1024.0);
            match toks.get(1).and_then(|s| s.trim_start_matches('$').parse::<u64>().ok()) {
                None => {
                    let info = host.machine().reverse_depth_info();
                    Ok(format!(
                        "revdepth: {}s (~{:.1} MB) — delta {} entries / {} writes, cpuhistory {} entries\n  (pass a number to rebuild, e.g. `revdepth 30`)",
                        info.seconds, mb(info.ram_bytes),
                        info.delta_entry_capacity, info.delta_write_capacity, info.cpu_history_capacity,
                    ))
                }
                Some(s) => {
                    let clamped = (s.max(1)).min(600) as usize;
                    let info = host.machine().set_reverse_depth(clamped);
                    let mut lines = vec![format!(
                        "revdepth: rebuilt rings at {}s (~{:.1} MB) — delta {} entries / {} writes, cpuhistory {} entries",
                        info.seconds, mb(info.ram_bytes),
                        info.delta_entry_capacity, info.delta_write_capacity, info.cpu_history_capacity,
                    )];
                    if (s as usize) != info.seconds {
                        lines.push(format!("  (requested {s}s clamped to {}s; allowed 1..=600)", info.seconds));
                    }
                    lines.push("  DISCARDED current history (fresh ring); affects capture FROM NOW ON only — cannot retroactively extend history.".into());
                    if info.seconds > 120 {
                        lines.push(format!("  WARNING: {}s costs ~{:.1} MB always-on ring RAM; multi-minute depths run into GBs.", info.seconds, mb(info.ram_bytes)));
                    }
                    Ok(lines.join("\n"))
                }
            }
        }

        // Spec 852 D6 — the Ultimate Command Interface, read-only. Without it a program
        // hung in a UCI handshake is a black box. The firmware side is an API
        // (`Uci::fw_read`/`fw_write`), not a verb: a monitor that could validate a
        // command would be a firmware, and none exists here.
        // Spec 853 D11 — the REU/GeoRAM as a report. Read-only for the same reason `uci`
        // is: a verb that silently changes the device when you meant to look gets used
        // wrong once and distrusted after (815 §4).
        "reu" | "georam" => {
            if toks.len() > 1 {
                return Err(format!(
                    "{}: read-only — bare `{}` reports the device. Attach one at startup with \
                     --reu / --georam.\n{}",
                    toks[0],
                    toks[0],
                    reu_report(host.machine())
                ));
            }
            Ok(reu_report(host.machine()))
        }

        "uci" => {
            if toks.len() > 1 {
                return Err(format!(
                    "uci: read-only — bare `uci` reports the block. The firmware side is an API a \
                     host maps onto CMD_IF_BASE, not a monitor verb.\n{}",
                    uci_report(host.machine())
                ));
            }
            Ok(uci_report(host.machine()))
        }

        // Spec 876 — the POT lines. Bare `pot` reports; `pot <port> <x> <y>` / `pot <port>
        // off` are the host's `set_pot` / `clear_pot`. The bytes are final: no mapping.
        "pot" => {
            let m = host.machine();
            match toks.len() {
                1 => {}
                3 | 4 => {
                    let port = toks[1].parse::<u8>().map_err(|_| format!("pot: control port 1 or 2, not {}", toks[1]))?;
                    if toks.len() == 3 {
                        if !toks[2].eq_ignore_ascii_case("off") {
                            return Err("usage: pot [<1|2> <x> <y> | <1|2> off]".into());
                        }
                        m.clear_pot(port)?;
                    } else {
                        let byte = |t: &str| {
                            parse_hex(t).filter(|v| *v <= 0xff).map(|v| v as u8).ok_or_else(|| format!("pot: not a byte: {t}"))
                        };
                        let (x, y) = (byte(&toks[2])?, byte(&toks[3])?);
                        m.set_pot(port, x, y)?;
                    }
                }
                _ => return Err("usage: pot [<1|2> <x> <y> | <1|2> off]".into()),
            }
            Ok(pot_report(m))
        }

        // Spec 863 — which C64 this is. Bare `model` reports it and lists the rows; `model
        // <row>` switches the running machine at the next frame boundary (not a power cycle).
        _ => Err(format!("unknown command: {op}. Try 'help'.")),
    }
}
