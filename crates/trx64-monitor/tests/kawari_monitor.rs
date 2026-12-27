//! Spec 927 C2 — the monitor's Kawari doors: the `vram` lens, `io`, the `coproc`
//! device, the `kawari` switch and the help that names them.
//!
//! The host here has a machine and, for the switch, a stand-in for a host's run path:
//! `run_to_frame_boundary` lands the VIC on line 0 the way a host's own advance would.
//! A fresh `Machine::new()` stands on line 0, so most tests switch without running.

use trx64_core::Machine;
use trx64_monitor::addr_spans::{self, Space};
use trx64_monitor::host::{Device, MonitorHost};
use trx64_monitor::session::MonitorSession;
use trx64_monitor::verbs::{classify, coproc_state_name, monitor_help_text, try_exec};
use trx64_monitor::observers::{ObsSpace, ObserverRegistry};
use trx64_monitor::MachineEffect;

struct KawariHost {
    machine: Machine,
    /// Whether this host can run its machine to the frame boundary; `false` takes the
    /// trait's default (a refusal).
    can_run: bool,
    runs: usize,
}

impl KawariHost {
    fn new() -> Self {
        KawariHost { machine: Machine::new(), can_run: true, runs: 0 }
    }

    fn with_kawari() -> Self {
        let mut h = Self::new();
        assert_eq!(h.machine.vic.raster_line, 0);
        h.machine.set_kawari(true).unwrap();
        h
    }
}

impl MonitorHost for KawariHost {
    fn machine(&mut self) -> &mut Machine {
        &mut self.machine
    }

    fn run_to_frame_boundary(&mut self) -> Result<(), String> {
        if !self.can_run {
            return Err(self.unavailable("running to the frame boundary"));
        }
        self.runs += 1;
        // Stands in for the host's run path, which ends on line 0.
        self.machine.vic.raster_line = 0;
        Ok(())
    }
}

/// Run a line, plain text (the address marks removed).
fn run(mon: &mut MonitorSession, host: &mut KawariHost, line: &str) -> Result<String, String> {
    try_exec(mon, host, line)
        .unwrap_or_else(|| Err(format!("not a library verb: {line}")))
        .map(|s| addr_spans::plain(&s))
        .map_err(|e| addr_spans::plain(&e))
}

/// Run a line, marked text (for the spans).
fn run_marked(mon: &mut MonitorSession, host: &mut KawariHost, line: &str) -> String {
    try_exec(mon, host, line).expect("a library verb").expect(line)
}

#[test]
fn without_kawari_the_lens_and_the_device_refuse_and_kawari_says_off() {
    let mut mon = MonitorSession::new();
    let mut host = KawariHost::new();
    let k = run(&mut mon, &mut host, "kawari").unwrap();
    assert!(k.starts_with("kawari: off"), "{k}");
    for line in ["m vram 0000", "d vram 0000", "wr vram 0000 01", "f vram 0000 000f 01", "t vram 0 f 100", "c vram 0 f 100", "h vram 0 ffff 01"] {
        let e = run(&mut mon, &mut host, line).unwrap_err();
        assert!(e.contains("kawari on"), "{line}: {e}");
    }
    assert!(!host.devices().contains(&Device::Coproc));
    assert!(run(&mut mon, &mut host, "device coproc").is_err());
    assert!(!run(&mut mon, &mut host, "io").unwrap().contains("KAWARI"));
}

#[test]
fn kawari_on_at_line_0_switches_without_running_and_off_switches_back() {
    let mut mon = MonitorSession::new();
    let mut host = KawariHost::new();
    let on = run(&mut mon, &mut host, "kawari on").unwrap();
    assert!(on.starts_with("kawari: on at line 0"), "{on}");
    assert!(on.contains("locked"), "{on}");
    assert_eq!(host.runs, 0, "already on line 0: nothing to run");
    assert!(host.machine.kawari_enabled());
    assert_eq!(run(&mut mon, &mut host, "kawari on").unwrap(), "kawari: already on");

    let st = run(&mut mon, &mut host, "kawari").unwrap();
    assert!(st.contains("kawari: on, locked (0 of 4"), "{st}");
    assert!(st.contains("version 1.20") && st.contains("cap $df/$03"), "{st}");
    assert!(st.contains("eeprom 2048 bytes") && st.contains("flash 2097152 bytes"), "{st}");
    assert!(st.contains("coproc: pc $"), "{st}");

    let off = run(&mut mon, &mut host, "kawari off").unwrap();
    assert!(off.starts_with("kawari: off at line 0"), "{off}");
    assert!(!host.machine.kawari_enabled());

    assert_eq!(classify("kawari on"), MachineEffect::Mutates);
    assert_eq!(classify("kawari off"), MachineEffect::Mutates);
    assert_eq!(classify("kawari"), MachineEffect::Observes);
    assert!(run(&mut mon, &mut host, "kawari sideways").unwrap_err().contains("usage"));
}

#[test]
fn away_from_line_0_the_host_runs_to_the_frame_boundary_or_the_switch_refuses() {
    let mut mon = MonitorSession::new();
    let mut host = KawariHost::new();
    host.machine.vic.raster_line = 100;
    host.can_run = false;
    let e = run(&mut mon, &mut host, "kawari on").unwrap_err();
    assert!(e.contains("line 100") && e.contains("not available in this host"), "{e}");
    assert!(!host.machine.kawari_enabled(), "a refused switch changes nothing");

    host.can_run = true;
    let on = run(&mut mon, &mut host, "kawari on").unwrap();
    assert!(on.starts_with("kawari: on at line 0"), "{on}");
    assert_eq!(host.runs, 1);
}

#[test]
fn the_vram_lens_reads_writes_fills_moves_compares_and_hunts() {
    let mut mon = MonitorSession::new();
    let mut host = KawariHost::with_kawari();
    let ram_before = host.machine.ram[0x1000..0x1003].to_vec();

    run(&mut mon, &mut host, "wr vram 1000 a9 01 60").unwrap();
    assert_eq!(host.machine.kawari_read_vram(0x1000), Some(0xa9));
    assert_eq!(host.machine.kawari_read_vram(0x1002), Some(0x60));
    assert_eq!(&host.machine.ram[0x1000..0x1003], ram_before.as_slice(), "C64 RAM untouched");

    let m = run(&mut mon, &mut host, "m vram 1000 1002").unwrap();
    assert!(m.starts_with(">V:1000  a9 01 60"), "{m}");
    let marked = run_marked(&mut mon, &mut host, "m vram 1000 1002");
    let (_, spans) = addr_spans::strip(&marked);
    assert_eq!(spans[0].space, Space::Vram);
    assert_eq!(spans[0].to_json()["space"], "vram");

    let d = run(&mut mon, &mut host, "d vram 1000 1002").unwrap();
    assert!(d.contains("LDA #$01") && d.contains("RTS"), "{d}");
    assert!(!d.contains("<-- PC"), "the 6510's PC means nothing in VRAM: {d}");

    let f = run(&mut mon, &mut host, "f vram 2000 2003 11 22").unwrap();
    assert!(f.contains("(vram)"), "{f}");
    let v = |h: &KawariHost, a: u16| h.machine.kawari_read_vram(a).unwrap();
    assert_eq!([v(&host, 0x2000), v(&host, 0x2001), v(&host, 0x2002), v(&host, 0x2003)], [0x11, 0x22, 0x11, 0x22]);

    run(&mut mon, &mut host, "t vram 2000 2003 3000").unwrap();
    assert_eq!([v(&host, 0x3000), v(&host, 0x3003)], [0x11, 0x22]);
    assert!(run(&mut mon, &mut host, "c vram 2000 2003 3000").unwrap().starts_with("identical"));
    run(&mut mon, &mut host, "wr vram 3001 99").unwrap();
    let c = run(&mut mon, &mut host, "c vram 2000 2003 3000").unwrap();
    assert!(c.contains("$2001: 22 != 99 @$3001"), "{c}");

    let h = run(&mut mon, &mut host, "h vram 0000 ffff 11 22 11").unwrap();
    assert!(h.contains("$2000"), "{h}");
    assert!(!h.contains("$3000"), "$3001 was changed: {h}");

    // Without a lens the verbs stay on the cpu lens, as they always were.
    run(&mut mon, &mut host, "f 4000 4001 5a").unwrap();
    assert_eq!(host.machine.peek_lens(0x4000, "ram"), 0x5a);
    assert_ne!(v(&host, 0x4000), 0x5a);

    // The sticky lens.
    assert_eq!(run(&mut mon, &mut host, "bank vram").unwrap(), "bank = vram");
    assert!(run(&mut mon, &mut host, "m 1000 1000").unwrap().starts_with(">V:1000  a9"));
}

#[test]
fn io_shows_the_kawari_block_and_its_lock_without_side_effects() {
    let mut mon = MonitorSession::new();
    let mut host = KawariHost::with_kawari();
    let io = run(&mut mon, &mut host, "io").unwrap();
    assert!(io.contains("KAWARI (locked, 0 of 4 unlock bytes seen):"), "{io}");
    // Overlay $83/$84 = version 1.20, $87/$88 = CAP $df/$03.
    let row80 = io.lines().find(|l| l.starts_with("  80    ")).expect("overlay row $80");
    let b: Vec<&str> = row80.split_whitespace().skip(1).collect();
    assert_eq!((b[3], b[4], b[7], b[8]), ("01", "14", "df", "03"), "{row80}");

    for &c in b"VIC2" {
        host.machine.write_full(0xd03f, c);
    }
    // Port 1 at $1234, increment 1: a CPU read of $D03B would step it, a peek must not.
    host.machine.write_full(0xd039, 0x34);
    host.machine.write_full(0xd03a, 0x12);
    host.machine.write_full(0xd035, 0x01);
    let before = host.machine.kawari_status().unwrap();
    let io = run(&mut mon, &mut host, "io d02f").unwrap();
    assert!(io.contains("KAWARI (unlocked):"), "{io}");
    let regs = io.lines().find(|l| l.starts_with("  d02f  ")).expect("the $d02f row");
    assert!(regs.contains(" 34 12 "), "port 1 lo/hi at $d039/$d03a: {regs}");
    run(&mut mon, &mut host, "io 1").unwrap();
    assert_eq!(host.machine.kawari_status().unwrap(), before, "io changed Kawari");

    // A page without Kawari shows none.
    assert!(!run(&mut mon, &mut host, "io dc00").unwrap().contains("KAWARI"));
}

#[test]
fn the_coproc_device_shows_registers_memory_and_disassembly_and_refuses_c64_verbs() {
    let mut mon = MonitorSession::new();
    let mut host = KawariHost::with_kawari();
    assert!(host.devices().contains(&Device::Coproc));
    assert_eq!(Device::Coproc.name(), "coproc");
    assert!(run(&mut mon, &mut host, "device").unwrap().contains("coproc"));
    host.machine.kawari_write_overlay(0x20, 0x00).unwrap();
    host.machine.kawari_write_overlay(0x21, 0x10).unwrap();
    host.machine.kawari_write_vram(0x1000, &[0xa9, 0x01, 0x60]).unwrap();
    assert_eq!(run(&mut mon, &mut host, "device coproc").unwrap(), "device: coproc");

    let r = run(&mut mon, &mut host, "r").unwrap();
    assert!(r.starts_with("kawari co-processor"), "{r}");
    assert!(r.contains("ctrl reset") && r.contains("start $1000"), "power-on holds it in reset: {r}");
    assert!(r.contains("ADDR AC XR YR SP NV-BDIZC  flow"), "{r}");
    assert!(r.contains("reset sequence"), "{r}");
    let marked = run_marked(&mut mon, &mut host, "r");
    let (_, spans) = addr_spans::strip(&marked);
    assert!(spans.iter().all(|s| s.space == Space::Vram), "{spans:?}");
    assert!(run(&mut mon, &mut host, "r a=01").unwrap_err().contains("held in reset"), "a set needs it running");

    // Its view: VRAM, with CPU_START at $FFFC/$FFFD.
    let m = run(&mut mon, &mut host, "m fffc fffd").unwrap();
    assert!(m.contains("00 10"), "{m}");
    let d = run(&mut mon, &mut host, "d 1000 1002").unwrap();
    assert!(d.contains("LDA #$01"), "{d}");

    // What would act on the C64 is refused by name.
    assert!(run(&mut mon, &mut host, "wr 1000 00").unwrap_err().contains("acts on the C64"));
    assert!(run(&mut mon, &mut host, "kawari off").unwrap_err().contains("acts on the C64"));

    // Kawari gone: the device says so instead of answering for the C64.
    host.machine.set_kawari(false).unwrap();
    assert!(run(&mut mon, &mut host, "r").unwrap_err().contains("no Kawari now"));
    assert_eq!(run(&mut mon, &mut host, "device c64").unwrap(), "device: c64");
}

#[test]
fn the_coproc_state_names_follow_the_core() {
    use trx64_core::kawari_cpu::{ABS0, BRK0, DECODE, FETCH, ZPX1};
    assert_eq!(coproc_state_name(ABS0), "ABS0");
    assert_eq!(coproc_state_name(BRK0), "BRK0");
    assert_eq!(coproc_state_name(DECODE), "DECODE");
    assert_eq!(coproc_state_name(FETCH), "FETCH");
    assert_eq!(coproc_state_name(ZPX1), "ZPX1");
}

/// The help is the list of what answers. The daemon's walk
/// (`every_verb_the_help_advertises_actually_dispatches`) asks it of every verb; this
/// parses the help the same way and asks the library about the new one.
#[test]
fn the_help_names_the_new_verb_lens_and_device_and_the_verb_answers() {
    let help = monitor_help_text();
    for want in ["kawari [on|off]", "cpu|ram|rom|io|cart|vram", "coproc", "f [lens]", "t [lens]", "c [lens]", "h [lens]"] {
        assert!(help.contains(want), "help lacks `{want}`");
    }
    let mut verbs: Vec<String> = Vec::new();
    for line in help.lines() {
        if !line.starts_with("    ") {
            continue;
        }
        let mut toks = line.trim_start().split_whitespace();
        let first = toks.next().unwrap_or("");
        let second = toks.next().unwrap_or("");
        if first.ends_with(':') || first.ends_with(',') || second.ends_with(':') {
            continue;
        }
        for part in first.split('|') {
            let v: String = part.chars().take_while(|c| c.is_ascii_lowercase() || *c == '_').collect();
            if !v.is_empty() && !verbs.contains(&v) {
                verbs.push(v);
            }
        }
    }
    assert!(verbs.iter().any(|v| v == "kawari"), "{verbs:?}");
    assert!(!verbs.iter().any(|v| v == "vram" || v == "coproc"), "no help line may start with a non-verb: {verbs:?}");

    let mut mon = MonitorSession::new();
    let mut host = KawariHost::new();
    assert!(run(&mut mon, &mut host, "kawari").is_ok());
}

/// Spec 927 C3 — a host with its own switch (images, a journal, a stream format) takes the
/// `kawari` verb through it: the verb asks the host, prints "already" when the host says
/// nothing changed, and passes the host's refusal on by name.
#[test]
fn a_host_with_its_own_switch_takes_the_verb_through_it() {
    struct OwnSwitch {
        machine: Machine,
        calls: Vec<bool>,
        refuse: Option<String>,
    }
    impl MonitorHost for OwnSwitch {
        fn machine(&mut self) -> &mut Machine {
            &mut self.machine
        }
        fn switch_kawari(&mut self, on: bool) -> Result<bool, String> {
            self.calls.push(on);
            if let Some(e) = self.refuse.clone() {
                return Err(e);
            }
            if self.machine.kawari_enabled() == on {
                return Ok(false);
            }
            // The host's own path: here, its own advance stands in as line 0.
            self.machine.vic.raster_line = 0;
            self.machine.set_kawari(on)?;
            Ok(true)
        }
    }
    let mut mon = MonitorSession::new();
    let mut host = OwnSwitch { machine: Machine::new(), calls: Vec::new(), refuse: None };
    host.machine.vic.raster_line = 77;
    let on = try_exec(&mut mon, &mut host, "kawari on").unwrap().map(|s| addr_spans::plain(&s)).unwrap();
    assert!(on.starts_with("kawari: on at line 0"), "{on}");
    assert_eq!(host.calls, vec![true], "the verb asked the host once, and did not run the default");
    let again = try_exec(&mut mon, &mut host, "kawari on").unwrap().unwrap();
    assert_eq!(again, "kawari: already on");
    host.refuse = Some("stopped at $c000 before the raster wrapped".into());
    let e = try_exec(&mut mon, &mut host, "kawari off").unwrap().unwrap_err();
    assert_eq!(e, "kawari: stopped at $c000 before the raster wrapped");
    assert!(host.machine.kawari_enabled(), "a refused switch changes nothing");
}

/// Spec 927 C3 — the file verbs' optional `vram` lens, as the host's parser sees it.
#[test]
fn the_file_verbs_take_an_optional_vram_lens() {
    use trx64_monitor::verbs::file_verb_lens;
    assert_eq!(file_verb_lens("bload vram \"x.bin\" 1000"), (true, "bload \"x.bin\" 1000".to_string()));
    assert_eq!(file_verb_lens("bsave VRAM out.bin 0000 00ff"), (true, "bsave out.bin 0000 00ff".to_string()));
    assert_eq!(file_verb_lens("load vram \"pic.prg\""), (true, "load \"pic.prg\"".to_string()));
    assert_eq!(file_verb_lens("save vram"), (true, "save".to_string()));
    assert_eq!(file_verb_lens("bload \"vram\" 1000"), (false, "bload \"vram\" 1000".to_string()), "a quoted name is a file");
    assert_eq!(file_verb_lens("bload x.bin 1000"), (false, "bload x.bin 1000".to_string()));
    assert_eq!(file_verb_lens("bload"), (false, "bload".to_string()));
    let help = monitor_help_text();
    for verb in ["load [vram]", "save [vram]", "bload [vram]", "bsave [vram]"] {
        assert!(help.contains(verb), "help names `{verb}`");
    }
}

/// Spec 927 C3 — the question a host asks before `try_exec` when its switch cannot run
/// inside the host borrow: it answers exactly where `try_exec` would reach the verb.
#[test]
fn the_switch_request_answers_only_where_the_verb_would_run() {
    use trx64_monitor::host::default_devices;
    use trx64_monitor::verbs::kawari_switch_request;
    let mut mon = MonitorSession::new();
    let mut host = KawariHost::with_kawari();
    let offered = default_devices(&host.machine);
    assert_eq!(kawari_switch_request(&mon, &offered, "kawari on"), Some(true));
    assert_eq!(kawari_switch_request(&mon, &offered, "  KAWARI Off "), Some(false));
    assert_eq!(kawari_switch_request(&mon, &offered, "kawari"), None, "a report is not a switch");
    assert_eq!(kawari_switch_request(&mon, &offered, "kawari sideways"), None);
    assert_eq!(kawari_switch_request(&mon, &offered, "m 1000"), None);
    // The co-processor device refuses the verb, so the host must not switch.
    run(&mut mon, &mut host, "device coproc").unwrap();
    assert_eq!(kawari_switch_request(&mon, &offered, "kawari off"), None);
    run(&mut mon, &mut host, "device c64").unwrap();
    // In assemble mode the line is source.
    run(&mut mon, &mut host, "a c000").unwrap();
    assert_eq!(kawari_switch_request(&mon, &offered, "kawari off"), None);
}

/// Spec 927 §5.10 — `screen` reads Kawari's 80-column text mode from VRAM: the matrix at
/// `matrix_base << 11`, 80 cells a row. While Kawari draws it a plain `screen` decodes
/// it; `screen vram` decodes it in any mode, and refuses without a Kawari.
#[test]
fn screen_decodes_the_80_column_text_mode_from_vram() {
    let mut mon = MonitorSession::new();
    let mut host = KawariHost::with_kawari();
    // The matrix at VRAM $0800 (matrix base 1): "HI" at row 0, "OK" at the end of row 24.
    let m = &mut host.machine;
    m.kawari_write_vram(0x0800, &[0x20; 2000]).unwrap();
    m.kawari_write_vram(0x0800, &[8, 9]).unwrap();
    m.kawari_write_vram(0x0800 + 24 * 80 + 78, &[15, 11]).unwrap();
    // Locked: a plain `screen` is the stock 40x25 one, `screen vram` the 80x25 one.
    let stock = run(&mut mon, &mut host, "screen").unwrap();
    assert!(stock.starts_with("screen @ $"), "{stock}");
    let forced = run(&mut mon, &mut host, "screen vram").unwrap();
    assert!(forced.contains("not drawn now"), "{forced}");
    let m = &mut host.machine;
    for &b in b"VIC2" {
        m.write_full(0xd03f, b);
    }
    m.write_full(0xd037, 0x12); // mode 0, hires on, char pixel base 2
    m.write_full(0xd038, 0x31); // colour base 3, matrix base 1
    let out = run(&mut mon, &mut host, "screen").unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "screen @ vram $0800  (Kawari 80x25, attributes vram $1800, charset vram $2000)");
    assert_eq!(lines.len(), 26);
    assert_eq!(lines[1].len(), 82, "80 columns between the bars");
    assert!(lines[1].starts_with("|HI "), "{}", lines[1]);
    assert!(lines[25].ends_with("OK|"), "{}", lines[25]);
    // A hires bitmap mode: the stock screen, and a line naming what draws over it.
    host.machine.write_full(0xd037, 0x30);
    let out = run(&mut mon, &mut host, "screen").unwrap();
    assert!(out.starts_with("screen @ $"), "{out}");
    assert!(out.ends_with("(Kawari draws kawari_640x200 over this screen — `bitmap vram` renders it)"), "{out}");

    let mut plain = KawariHost::new();
    let err = run(&mut mon, &mut plain, "screen vram").unwrap_err();
    assert!(err.contains("no Kawari"), "{err}");
    // Without a Kawari `screen` is today's, to the byte.
    let mut a = KawariHost::new();
    let mut b = KawariHost::new();
    a.machine.poke(0x0400, &[1, 2, 3]);
    b.machine.poke(0x0400, &[1, 2, 3]);
    let t = trx64_monitor::verbs::text_screen(&b.machine);
    let mut want = vec![format!("screen @ ${:04x}  (VIC bank ${:04x}, $D018=${:02x})", t.base, t.vic_bank, t.d018)];
    want.extend(t.rows.iter().map(|r| format!("|{r}|")));
    assert_eq!(run(&mut mon, &mut a, "screen").unwrap(), want.join("\n"));
}

/// The help names the new forms.
#[test]
fn the_help_names_screen_vram_and_the_bitmap_layouts() {
    let help = monitor_help_text();
    assert!(help.contains("screen [vram]"));
    assert!(help.contains("bitmap [vram] <a>"));
    for l in ["640x200", "640x200x4", "320x200x16", "160x200x16"] {
        assert!(help.contains(l), "help names `{l}`");
    }
}

// ---- Spec 927 §5.10 — the co-processor as a debug target --------------------------------

/// ```text
/// 1000 LDA #$05      1007 STA $2000     1010 INX
/// 1002 LDX #$07      100A JMP $100A     1011 *ASL A   ($1A)
/// 1004 JSR $1010                        1012 RTS
/// ```
/// The C64 waits in `JMP *` at $C000; the co-processor is started at $1000 (CPU_CTRL 0).
fn coproc_host() -> KawariHost {
    let mut h = KawariHost::with_kawari();
    let m = &mut h.machine;
    m.kawari_write_vram(0x1000, &[0xa9, 0x05, 0xa2, 0x07, 0x20, 0x10, 0x10, 0x8d, 0x00, 0x20, 0x4c, 0x0a, 0x10]).unwrap();
    m.kawari_write_vram(0x1010, &[0xe8, 0x1a, 0x60]).unwrap();
    m.poke(0xc000, &[0x4c, 0x00, 0xc0]);
    m.c64_core.reg_pc = 0xc000;
    m.cpu6510.reg_pc = 0xc000;
    m.kawari_write_overlay(0x20, 0x00).unwrap();
    m.kawari_write_overlay(0x21, 0x10).unwrap();
    m.kawari_write_overlay(0x22, 0x00).unwrap();
    h
}

/// Run the machine until the co-processor reaches `goal` (what a host's `z`/`until` does).
fn coproc_run(m: &mut Machine, goal: trx64_core::kawari::CoprocGoal) {
    use trx64_core::kawari::CoprocDebug;
    m.kawari_coproc_debug(Some(CoprocDebug::with_goal(Some(goal)))).unwrap();
    if !m.kawari_coproc_catch_up() {
        let stop = m.run_for_full_capped_dbg(1_000_000, 1_000_000, None, None, None, &mut trx64_core::NullSink, |_, _, _, _, _, _, _| {});
        assert_eq!(stop, trx64_core::RunStop::Coproc);
    }
    m.kawari_coproc_debug(None).unwrap();
}

#[test]
fn r_sets_the_coproc_registers_at_its_instruction_boundary() {
    use trx64_core::kawari::CoprocGoal;
    let mut mon = MonitorSession::new();
    let mut host = coproc_host();
    run(&mut mon, &mut host, "device coproc").unwrap();
    // The reset sequence is one step; then it stands at $1000.
    coproc_run(&mut host.machine, CoprocGoal::Steps(1));
    let c = host.machine.kawari_coproc_status().unwrap();
    assert!(c.at_boundary && c.insn_pc == 0x1000, "{c:?}");
    let out = run(&mut mon, &mut host, "r pc=1007 a=42").unwrap();
    assert!(out.contains("between instructions"), "{out}");
    let c = host.machine.kawari_coproc_status().unwrap();
    assert_eq!((c.insn_pc, c.next[0]), (0x1007, 0x42), "the next instruction sees them");
    let r = run(&mut mon, &mut host, "r").unwrap();
    assert!(r.contains(".;1007 42 "), "{r}");
    // STA $2000 runs with A = $42.
    coproc_run(&mut host.machine, CoprocGoal::Steps(1));
    assert_eq!(host.machine.kawari_read_vram(0x2000), Some(0x42));
    assert!(run(&mut mon, &mut host, "r q=1").unwrap_err().contains("unknown register"));

    // HOLD refuses by name.
    host.machine.kawari_write_overlay(0x22, 0x08).unwrap();
    assert!(run(&mut mon, &mut host, "r a=01").unwrap_err().contains("held (CPU_CTRL bit 3)"));
}

#[test]
fn d_and_df_decode_as_the_coproc_core_executes() {
    let mut mon = MonitorSession::new();
    let mut host = coproc_host();
    run(&mut mon, &mut host, "device coproc").unwrap();
    // $1A is an accumulator shift in Arlet's core (a NOP on the NMOS 6510).
    let d = run(&mut mon, &mut host, "d 1010 1012").unwrap();
    assert!(d.contains("$1011  1a        *ASL"), "{d}");
    // $0C matches no decode item there: a one-byte NOP (a three-byte NOP abs on the NMOS
    // 6510). The listing and the walk take the core's length.
    host.machine.kawari_write_vram(0x3000, &[0x0c, 0xe8, 0x60]).unwrap();
    let d = run(&mut mon, &mut host, "d 3000 3002").unwrap();
    assert!(d.contains("$3000  0c        NOP") && d.contains("$3001  e8        INX"), "{d}");
    let df = run(&mut mon, &mut host, "df 3000 5").unwrap();
    assert!(df.contains("$3001  e8        INX") && df.contains("rts, call stack empty"), "{df}");
    let df = run(&mut mon, &mut host, "df 1000 20").unwrap();
    assert!(df.contains("\n  $1011  1a        *ASL"), "the JSR's body, indented: {df}");
    // The C64's view of the same bytes decodes as the 6510.
    run(&mut mon, &mut host, "device c64").unwrap();
    assert!(!run(&mut mon, &mut host, "d vram 1011 1011").unwrap().contains("ASL"));
}

/// Every documented NMOS opcode means the same to the co-processor's core, so the
/// assembler's output runs as written there.
#[test]
fn the_coproc_decode_agrees_with_the_6502_on_every_documented_opcode() {
    use trx64_core::kawari_cpu::op_info;
    use trx64_core::tables::MICROCODE_TABLE;
    for op in 0..=255u8 {
        let Some(e) = MICROCODE_TABLE[op as usize] else { continue };
        let i = op_info(op);
        assert_eq!(
            (i.mnemonic.to_string(), i.mode, i.len as usize),
            (e.op.to_uppercase(), e.mode, trx64_static::disasm6502::instr_len(op)),
            "opcode ${op:02x}"
        );
    }
}

#[test]
fn a_and_asm_assemble_into_the_coproc_space() {
    let mut mon = MonitorSession::new();
    let mut host = coproc_host();
    run(&mut mon, &mut host, "device coproc").unwrap();
    let ram = host.machine.ram[0x3000];
    let out = run(&mut mon, &mut host, "a 3000 lda #$01").unwrap();
    assert!(out.contains("LDA #$01"), "{out}");
    assert_eq!(
        [host.machine.kawari_read_vram(0x3000), host.machine.kawari_read_vram(0x3001)],
        [Some(0xa9), Some(0x01)]
    );
    assert_eq!(host.machine.ram[0x3000], ram, "C64 RAM untouched");
    // The assemble mode goes on in VRAM.
    run(&mut mon, &mut host, "inx").unwrap();
    assert_eq!(host.machine.kawari_read_vram(0x3002), Some(0xe8));
    run(&mut mon, &mut host, "").unwrap();
    let out = run(&mut mon, &mut host, "asm 3100\nldx #$02\nloop: dex\nbne loop\nrts\nend").unwrap();
    assert!(out.contains("$3100-$3105"), "{out}");
    let got: Vec<u8> = (0x3100..0x3106).map(|a| host.machine.kawari_read_vram(a).unwrap()).collect();
    assert_eq!(got, vec![0xa2, 0x02, 0xca, 0xd0, 0xfd, 0x60]);
}

#[test]
fn bk_and_obs_on_the_coproc_arm_its_tables_not_the_c64s() {
    use trx64_core::kawari::{WATCH_LOAD, WATCH_STORE};
    let mut mon = MonitorSession::new();
    let mut host = coproc_host();
    assert!(mon.coproc_debug_tables().is_none(), "nothing armed: nothing installed");
    run(&mut mon, &mut host, "device coproc").unwrap();
    let out = run(&mut mon, &mut host, "bk 1007").unwrap();
    assert!(out.starts_with("co-processor bk #1 set at $1007"), "{out}");
    assert!(mon.breakpoints.entries.is_empty(), "the C64's breakpoints are untouched");
    run(&mut mon, &mut host, "obs st when store 2000 if a==$05 do log").unwrap();
    run(&mut mon, &mut host, "obs ex when exec 1010..1012 do mark").unwrap();
    let d = mon.coproc_debug_tables().expect("armed");
    let exec = d.exec.as_ref().unwrap();
    assert!(exec[0x1007] && exec[0x1010] && exec[0x1012] && !exec[0x1000]);
    assert_eq!(d.bus.as_ref().unwrap()[0x2000], WATCH_STORE);
    assert!(d.vram.is_none());
    assert!(mon.observers.list().is_empty(), "no C64 observer");
    assert_eq!(mon.coproc_observers.list().len(), 3, "bp#1 + 2 observers");

    // A VRAM watch from every source, from any device.
    run(&mut mon, &mut host, "device c64").unwrap();
    let out = run(&mut mon, &mut host, "obs v when load vram 4000..4001 do break").unwrap();
    assert_eq!(out, "obs v: load vram $4000..$4001 do break");
    assert!(run(&mut mon, &mut host, "obs bad when exec vram 1000 do break").unwrap_err().contains("device coproc"));
    let d = mon.coproc_debug_tables().unwrap();
    assert_eq!(d.vram.as_ref().unwrap()[0x4001], WATCH_LOAD);
    assert_eq!(mon.registry(ObsSpace::Vram).list().len(), 1);
    let list = run(&mut mon, &mut host, "obs").unwrap();
    assert!(list.contains("st  coproc store $2000 if a==$05 do log") && list.contains("v  load vram $4000..$4001"), "{list}");
    assert_eq!(run(&mut mon, &mut host, "bk").unwrap(), "no breakpoints (set: bk <addr>)");

    // Off, delete.
    run(&mut mon, &mut host, "obs v off").unwrap();
    assert!(mon.coproc_debug_tables().unwrap().vram.is_none());
    run(&mut mon, &mut host, "obs * del").unwrap();
    run(&mut mon, &mut host, "device coproc").unwrap();
    assert!(run(&mut mon, &mut host, "del 1").unwrap().contains("deleted #1"));
    assert!(mon.coproc_debug_tables().is_none());

    // Without Kawari a VRAM watch refuses.
    host.machine.set_kawari(false).unwrap();
    run(&mut mon, &mut host, "device c64").unwrap();
    assert!(run(&mut mon, &mut host, "obs v when store vram 0 do break").unwrap_err().contains("kawari on"));
}

#[test]
fn a_vram_watch_log_and_halt_name_the_source() {
    use trx64_monitor::observers::{ObsAction, ObsSpec, ObsTrigger};
    let mut reg = ObserverRegistry::with_prefix("vram ");
    for (name, action) in [("l", ObsAction::Log), ("b", ObsAction::Break)] {
        reg.add(ObsSpec {
            space: ObsSpace::Vram,
            name: name.into(),
            trigger: ObsTrigger::Store,
            lo: 0x2000,
            hi: 0x2000,
            cond_src: None,
            action,
            log_exprs: None,
            cmd_src: None,
            mark_label: None,
            trace_scope: None,
        })
        .unwrap();
    }
    let cx = trx64_core::AccessCtx { pc: 0xc000, clk: 7, a: 1, x: 2, y: 3, sp: 0xff, p: 0x20 };
    reg.on_access_from(trx64_core::BusKind::Write, 0x2000, 0x05, cx, "copy");
    assert!(reg.logs[0].starts_with("obs l: vram store $2000=$05 by copy"), "{:?}", reg.logs);
    assert!(reg.halt_requested);
    assert_eq!(reg.last_halt.as_ref().unwrap().message, "vram store $2000=$05 by copy");
}

#[test]
fn flow_focus_and_bt_follow_the_coproc() {
    use trx64_core::kawari::{CoprocGoal, CoprocStep, StepKind};
    use trx64_monitor::coproc::apply_steps;
    let mut mon = MonitorSession::new();
    let mut host = coproc_host();
    run(&mut mon, &mut host, "device coproc").unwrap();
    let step = |kind, pc, opcode, pc_after| CoprocStep { kind, pc, opcode, b1: 0, b2: 0, pc_after, a: 0, x: 0, y: 0, s: 0xfd, p: 0x24, clk: 9 };
    apply_steps(&mut mon.coproc_flow, &[step(StepKind::Irq, 0x1000, 0, 0x4000)]);
    let f = run(&mut mon, &mut host, "flow").unwrap();
    assert!(f.contains("current=irq") && f.contains("enter=$4000 -> ret=$1000"), "{f}");
    assert!(run(&mut mon, &mut host, "focus").unwrap().contains("current flow: irq"));
    assert_eq!(run(&mut mon, &mut host, "focus main").unwrap(), "focus = main");
    assert_eq!(mon.flow.focus, "auto", "the C64's focus is untouched");
    apply_steps(&mut mon.coproc_flow, &[step(StepKind::Op, 0x4000, 0x40, 0x1000)]);
    assert!(run(&mut mon, &mut host, "flow").unwrap().contains("current=main"));
    run(&mut mon, &mut host, "device c64").unwrap();
    assert!(run(&mut mon, &mut host, "flow").unwrap().starts_with("flow: current=main"));

    // bt reads its stack page in VRAM: in the JSR at $1004, the return address $1006.
    run(&mut mon, &mut host, "device coproc").unwrap();
    coproc_run(&mut host.machine, CoprocGoal::Steps(1)); // reset sequence
    coproc_run(&mut host.machine, CoprocGoal::Until(0x1010));
    let bt = run(&mut mon, &mut host, "bt").unwrap();
    assert!(bt.contains("-> $1007"), "{bt}");
}

#[test]
fn whowrote_vram_names_the_source_and_the_coproc_instruction() {
    use trx64_core::kawari::CoprocGoal;
    let mut mon = MonitorSession::new();
    let mut host = coproc_host();
    host.machine.delta_ring.set_enabled(true);
    coproc_run(&mut host.machine, CoprocGoal::Until(0x100a));
    let w = run(&mut mon, &mut host, "whowrote vram 2000").unwrap();
    assert!(w.contains("the co-processor at $1007") && w.contains("($00 -> $05)"), "{w}");
    assert!(w.contains("during C64 $c000"), "{w}");
    run(&mut mon, &mut host, "device coproc").unwrap();
    assert_eq!(run(&mut mon, &mut host, "whowrote 2000").unwrap(), w, "its space is VRAM");
    run(&mut mon, &mut host, "device c64").unwrap();
    // The C64 through its port: unlock, port 1 at $2100, write $07.
    let mut prog: Vec<u8> = Vec::new();
    for (val, reg) in [(b'V', 0x3f), (b'I', 0x3f), (b'C', 0x3f), (b'2', 0x3f), (0x00, 0x39), (0x21, 0x3a), (0x07, 0x3b)] {
        prog.extend_from_slice(&[0xa9, val, 0x8d, reg, 0xd0]);
    }
    prog.extend_from_slice(&[0x4c, 0x23, 0xc1]);
    host.machine.poke(0xc100, &prog);
    host.machine.c64_core.reg_pc = 0xc100;
    host.machine.run_for_full_capped(2_000, 1_000, &mut trx64_core::NullSink, |_, _, _, _, _, _, _| {});
    let w = run(&mut mon, &mut host, "whowrote vram 2100").unwrap();
    assert!(w.contains("the c64 port during C64 $c120") && w.contains("($00 -> $07)"), "{w}");
    assert!(run(&mut mon, &mut host, "whowrote vram 2200").unwrap().contains("no writer"));
}

#[test]
fn the_help_names_the_coproc_debug_verbs() {
    let help = monitor_help_text();
    assert!(!help.contains("no stepping or breakpoints"), "the device line is current");
    for want in ["whowrote [vram] <addr>", "when exec|load|store [vram]", "kawari-coproc"] {
        assert!(help.contains(want), "help lacks `{want}`");
    }
}
