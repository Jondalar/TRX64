//! Spec 927 §5.10 — the co-processor as a debug target: boundaries, steps, the freeze and
//! its replay, breakpoints, bus and VRAM watches, register sets, the history and the
//! store attribution.
//!
//! SPDX-License-Identifier: GPL-3.0-only — derived from vicii-kawari, see `mod.rs`.

use super::*;
use crate::kawari_cpu::op_info;

type Ram = Box<[u8; 0x10000]>;

fn rig() -> (VicII, Kawari, Ram) {
    (VicII::new(), Kawari::power_on(1), Box::new([0u8; 0x10000]))
}

fn w(v: &mut VicII, k: &mut Kawari, addr: u16, val: u8) {
    io_write(v, Some(k), addr, val, false);
}

fn r(v: &mut VicII, k: &mut Kawari, addr: u16) -> u8 {
    io_read(v, Some(k), addr)
}

fn unlock(v: &mut VicII, k: &mut Kawari) {
    for &b in b"VIC2" {
        w(v, k, 0xd03f, b);
    }
}

fn start(k: &mut Kawari, start: u16, speed: u8) {
    k.overlay_poke(0x20, start as u8);
    k.overlay_poke(0x21, (start >> 8) as u8);
    k.overlay_poke(0x2b, speed);
    k.overlay_poke(0x22, 0x00);
}

/// ```text
/// 1000 LDA #$05      1007 STA $2000     1010 INX
/// 1002 LDX #$07      100A JMP $100A     1011 *ASL A   ($1A)
/// 1004 JSR $1010                        1012 RTS
/// ```
fn program(k: &mut Kawari) {
    k.vram[0x1000..0x100d].copy_from_slice(&[
        0xa9, 0x05, 0xa2, 0x07, 0x20, 0x10, 0x10, 0x8d, 0x00, 0x20, 0x4c, 0x0a, 0x10,
    ]);
    k.vram[0x1010..0x1013].copy_from_slice(&[0xe8, 0x1a, 0x60]);
}

/// Run until the co-processor stops (or `max` cycles), as the run loop does: the "C64
/// instruction" is one cycle here, so the stop is honoured after the cycle it happened in.
fn run(v: &mut VicII, k: &mut Kawari, ram: &mut Ram, d: CoprocDebug, max: usize) -> (CoprocDebug, usize) {
    k.coproc_debug_swap(Some(d));
    k.clear_debug_attention();
    let mut n = 0;
    if !k.coproc_catch_up() {
        while n < max {
            k.cycle(v, ram);
            n += 1;
            if k.debug_attention() {
                break;
            }
        }
    }
    k.clear_debug_attention();
    k.coproc_release();
    (k.coproc_debug_swap(None).unwrap(), n)
}

fn goal(g: CoprocGoal) -> CoprocDebug {
    CoprocDebug::with_goal(Some(g))
}

fn step(v: &mut VicII, k: &mut Kawari, ram: &mut Ram) -> u16 {
    let (d, _) = run(v, k, ram, goal(CoprocGoal::Steps(1)), 1000);
    assert_eq!(d.stop, Some(CoprocStop::Goal), "a step reaches the next boundary");
    k.coproc_status().insn_pc
}

fn started() -> (VicII, Kawari, Ram) {
    let (mut v, mut k, mut ram) = rig();
    program(&mut k);
    start(&mut k, 0x1000, 0);
    // The reset sequence is one step: it ends at the start vector.
    assert_eq!(step(&mut v, &mut k, &mut ram), 0x1000);
    (v, k, ram)
}

#[test]
fn the_disassembler_reads_the_cores_own_decode() {
    let i = |op| {
        let o = op_info(op);
        (o.mnemonic, o.mode, o.len)
    };
    assert_eq!(i(0xa9), ("LDA", "imm", 2));
    assert_eq!(i(0x20), ("JSR", "abs", 3));
    assert_eq!(i(0x6c), ("JMP", "ind", 3));
    assert_eq!(i(0xb6), ("LDX", "zpy", 2));
    assert_eq!(i(0x0a), ("ASL", "acc", 1));
    // What the NMOS part leaves undocumented, as this core runs it:
    assert_eq!(i(0x1a), ("*ASL", "acc", 1), "shift that sets only C");
    assert_eq!(i(0x7a), ("*ROR", "acc", 1));
    assert_eq!(i(0x89), ("NOP", "imm", 2), "a store with no write cycle in FETCH");
    assert_eq!(i(0x9c), ("STY", "absx", 3));
    assert_eq!(i(0x9e), ("STX", "absy", 3));
    assert_eq!(i(0x0c), ("NOP", "imp", 1), "no casex item: one DECODE cycle");
    assert_eq!(i(0x04), ("NOP", "zp", 2));
    assert_eq!(i(0x80), ("NOP", "imm", 2));
    assert_eq!(i(0x1f), ("NOP", "absx", 3));
}

#[test]
fn a_step_runs_exactly_one_instruction_and_steps_into_a_jsr() {
    let (mut v, mut k, mut ram) = started();
    assert_eq!(step(&mut v, &mut k, &mut ram), 0x1002);
    assert_eq!(k.coproc_status().next[0], 0x05, "LDA's A, as the next instruction sees it");
    assert_eq!(step(&mut v, &mut k, &mut ram), 0x1004);
    assert_eq!(k.coproc_status().next[1], 0x07);
    assert_eq!(step(&mut v, &mut k, &mut ram), 0x1010, "into the JSR");
    assert_eq!(step(&mut v, &mut k, &mut ram), 0x1011);
    assert_eq!(k.coproc_status().next[1], 0x08);
    assert!(k.coproc_status().frozen);
}

#[test]
fn steps_inside_one_c64_instruction_do_not_move_the_c64() {
    // At speed 0 one cycle holds about a dozen accesses: the second step is found in the
    // clocks the first one left owed.
    let (mut v, mut k, mut ram) = started();
    let (_, n1) = run(&mut v, &mut k, &mut ram, goal(CoprocGoal::Steps(1)), 1000);
    let (d, n2) = run(&mut v, &mut k, &mut ram, goal(CoprocGoal::Steps(1)), 1000);
    assert_eq!(d.stop, Some(CoprocStop::Goal));
    assert!(n1 <= 1 && n2 == 0, "{n1} {n2}");
}

#[test]
fn a_stopped_and_resumed_core_ends_where_an_unstopped_one_does() {
    // The owed clocks carry their stalls: the 6510 reads the port every few cycles in
    // both runs.
    let mut a = rig();
    let mut b = rig();
    let mut stops = 0;
    for (v, k, _) in [&mut a, &mut b] {
        unlock(v, k);
        program(k);
        w(v, k, 0xd03a, 0x30); // port 1 at $3000, away from the program's stores
        start(k, 0x1000, 0);
    }
    let total = 200;
    for c in 0..total {
        if c % 7 == 3 {
            r(&mut a.0, &mut a.1, 0xd03b);
        }
        a.1.cycle(&mut a.0, &mut a.2);
    }
    // `b` stops every 3 instructions, its 6510 port reads at the same cycles.
    let mut c = 0;
    while c < total {
        b.1.coproc_debug_swap(Some(goal(CoprocGoal::Steps(3))));
        if b.1.coproc_catch_up() {
            b.1.coproc_release();
            continue;
        }
        while c < total {
            if c % 7 == 3 {
                r(&mut b.0, &mut b.1, 0xd03b);
            }
            b.1.cycle(&mut b.0, &mut b.2);
            c += 1;
            if b.1.debug_attention() {
                stops += 1;
                break;
            }
        }
        b.1.clear_debug_attention();
        b.1.coproc_release();
        b.1.coproc_debug_swap(None);
    }
    assert!(stops > 20, "it did stop: {stops}");
    b.1.coproc_catch_up();
    assert!(!b.1.coproc_frozen(), "nothing installed: the replay runs out");
    let (ka, kb) = (&a.1, &b.1);
    assert_eq!(ka.cpu, kb.cpu, "the core");
    assert_eq!(ka.cp.addr_r, kb.cp.addr_r);
    assert_eq!(ka.cp.acc_cnt, kb.cp.acc_cnt);
    assert_eq!(&ka.vram[..0x4000], &kb.vram[..0x4000], "VRAM");
}

#[test]
fn step_over_runs_a_jsr_through_and_return_leaves_the_frame() {
    let (mut v, mut k, mut ram) = started();
    step(&mut v, &mut k, &mut ram);
    step(&mut v, &mut k, &mut ram);
    let (d, _) = run(&mut v, &mut k, &mut ram, goal(CoprocGoal::Over), 1000);
    assert_eq!(d.stop, Some(CoprocStop::Goal));
    assert_eq!(k.coproc_status().insn_pc, 0x1007, "over the JSR");
    assert_eq!(k.coproc_status().next[1], 0x08, "the subroutine ran");

    let (mut v, mut k, mut ram) = started();
    for _ in 0..4 {
        step(&mut v, &mut k, &mut ram);
    }
    assert_eq!(k.coproc_status().insn_pc, 0x1011);
    let (d, _) = run(&mut v, &mut k, &mut ram, goal(CoprocGoal::Return), 1000);
    assert_eq!(d.stop, Some(CoprocStop::Goal));
    assert_eq!(k.coproc_status().insn_pc, 0x1007, "back from the frame");
}

#[test]
fn until_and_breakpoints_stop_at_the_address_before_it_runs() {
    let (mut v, mut k, mut ram) = started();
    let (d, _) = run(&mut v, &mut k, &mut ram, goal(CoprocGoal::Until(0x1012)), 1000);
    assert_eq!((d.stop, k.coproc_status().insn_pc), (Some(CoprocStop::Goal), 0x1012));

    let (mut v, mut k, mut ram) = started();
    let mut d = CoprocDebug::default();
    d.exec = Some(CoprocDebug::exec_table([0x1010]));
    let (d, _) = run(&mut v, &mut k, &mut ram, d, 1000);
    assert_eq!(d.stop, Some(CoprocStop::Exec(0x1010)));
    assert_eq!(k.coproc_status().insn_pc, 0x1010);
    assert_eq!(k.coproc_status().next[1], 0x07, "INX has not run");
    // A step from a breakpoint is a step, not a re-hit.
    assert_eq!(step(&mut v, &mut k, &mut ram), 0x1011);
}

#[test]
fn a_store_watch_on_its_bus_names_the_instruction_and_stops_after_it() {
    let (mut v, mut k, mut ram) = started();
    let mut d = CoprocDebug::default();
    d.bus = Some(CoprocDebug::watch_table([(0x2000, 0x2000, WATCH_STORE)]));
    let (d, _) = run(&mut v, &mut k, &mut ram, d, 1000);
    assert_eq!(d.stop, Some(CoprocStop::Watch));
    let h = d.hits[0];
    assert_eq!((h.vram, h.store, h.addr, h.value, h.source, h.insn_pc), (false, true, 0x2000, 0x05, VramSource::Coproc, 0x1007));
    assert_eq!(k.coproc_status().insn_pc, 0x100a, "at the boundary after the STA");
    assert_eq!(k.vram[0x2000], 0x05);
}

#[test]
fn a_load_watch_sees_the_operand_fetch_and_the_reset_shadow_only_on_the_bus() {
    let (mut v, mut k, mut ram) = rig();
    program(&mut k);
    let mut d = CoprocDebug::default();
    d.bus = Some(CoprocDebug::watch_table([(0xfffc, 0xfffd, WATCH_LOAD)]));
    d.vram = Some(CoprocDebug::watch_table([(0xfffc, 0xfffd, WATCH_LOAD), (0x1001, 0x1001, WATCH_LOAD)]));
    start(&mut k, 0x1000, 0);
    let (d, _) = run(&mut v, &mut k, &mut ram, d, 1000);
    assert_eq!(d.stop, Some(CoprocStop::Watch));
    assert!(d.hits.iter().all(|h| !h.vram), "the vector shadow is not VRAM: {:?}", d.hits);
    assert_eq!(d.hits.len(), 2);
    let mut d2 = CoprocDebug::default();
    d2.vram = Some(CoprocDebug::watch_table([(0x1001, 0x1001, WATCH_LOAD)]));
    let (d2, _) = run(&mut v, &mut k, &mut ram, d2, 1000);
    let h = d2.hits[0];
    assert_eq!((h.vram, h.store, h.addr, h.value, h.insn_pc), (true, false, 0x1001, 0x05, 0x1000));
}

#[test]
fn a_vram_watch_names_every_source() {
    let (mut v, mut k, mut ram) = rig();
    unlock(&mut v, &mut k);
    let mut d = CoprocDebug::default();
    d.vram = Some(CoprocDebug::watch_table([(0x0000, 0xffff, WATCH_LOAD | WATCH_STORE)]));
    k.coproc_debug_swap(Some(d));
    let sources = |k: &mut Kawari| -> Vec<(VramSource, bool)> {
        let mut d = k.coproc_debug_swap(None).unwrap();
        let s = d.hits.iter().map(|h| (h.source, h.store)).collect();
        d.hits.clear();
        k.coproc_debug_swap(Some(d));
        s
    };
    // The 6510's port: a store, then a load.
    w(&mut v, &mut k, 0xd03a, 0x40);
    w(&mut v, &mut k, 0xd03b, 0x11);
    k.cycle(&mut v, &mut ram);
    let _ = r(&mut v, &mut k, 0xd03b);
    let s = sources(&mut k);
    assert!(s.contains(&(VramSource::Port, true)) && s.contains(&(VramSource::Port, false)), "{s:?}");
    assert!(k.debug_attention());
    k.clear_debug_attention();
    // Copy: load and store; fill: store.
    let engine = |v: &mut VicII, k: &mut Kawari, p1: u16, p2: u16, n: u16, op: u8| {
        w(v, k, 0xd03f, 0x00);
        w(v, k, 0xd03a, (p1 >> 8) as u8);
        w(v, k, 0xd039, p1 as u8);
        w(v, k, 0xd03d, (p2 >> 8) as u8);
        w(v, k, 0xd03c, p2 as u8);
        w(v, k, 0xd035, n as u8);
        w(v, k, 0xd036, (n >> 8) as u8);
        w(v, k, 0xd03f, 0x0f);
        w(v, k, 0xd03b, op);
    };
    engine(&mut v, &mut k, 0x2000, 0x1000, 4, 0x01);
    for _ in 0..3 {
        k.cycle(&mut v, &mut ram);
    }
    let s = sources(&mut k);
    assert!(s.contains(&(VramSource::Copy, true)) && s.contains(&(VramSource::Copy, false)), "{s:?}");
    engine(&mut v, &mut k, 0x3000, 0x0077, 4, 0x04);
    for _ in 0..3 {
        k.cycle(&mut v, &mut ram);
    }
    assert!(sources(&mut k).contains(&(VramSource::Fill, true)));
    // The co-processor's own store.
    program(&mut k);
    start(&mut k, 0x1000, 0);
    for _ in 0..40 {
        k.cycle(&mut v, &mut ram);
    }
    let s = sources(&mut k);
    assert!(s.contains(&(VramSource::Coproc, true)) && s.contains(&(VramSource::Coproc, false)), "{s:?}");
    for src in [VramSource::Port, VramSource::Copy, VramSource::Fill, VramSource::Coproc] {
        assert_eq!(VramSource::from_code(src as u8), Some(src), "{}", src.name());
    }
}

#[test]
fn a_register_set_lands_at_a_boundary_and_the_next_instruction_sees_it() {
    let (mut v, mut k, mut ram) = started();
    step(&mut v, &mut k, &mut ram); // at $1002, LDA ran
    k.coproc_set(CoprocSet { a: Some(0x42), pc: Some(0x1007), ..Default::default() }).unwrap();
    let st = k.coproc_status();
    assert_eq!((st.insn_pc, st.next[0]), (0x1007, 0x42), "PC landed, A shown pending");
    assert_eq!(step(&mut v, &mut k, &mut ram), 0x100a, "the STA at the new PC ran");
    assert_eq!(k.vram[0x2000], 0x42, "with the new A");
    assert!(k.coproc_pending_set().is_none());
    // Held in reset: refused by name.
    k.overlay_poke(0x22, 0x01);
    assert!(k.coproc_set(CoprocSet { a: Some(1), ..Default::default() }).unwrap_err().contains("reset"));
}

#[test]
fn the_history_holds_the_executed_instructions_with_their_registers() {
    let (mut v, mut k, mut ram) = started();
    for _ in 0..4 {
        step(&mut v, &mut k, &mut ram);
    }
    let mut h = Vec::new();
    k.coproc_history(16, &mut h);
    let pcs: Vec<u16> = h.iter().map(|e| e.pc).collect();
    assert_eq!(pcs, vec![0x1000, 0x1002, 0x1004, 0x1010]);
    assert_eq!((h[0].opcode, h[0].b1, h[0].a), (0xa9, 0x05, 0x05));
    assert_eq!((h[2].b1, h[2].b2), (0x10, 0x10));
    assert_eq!(h[3].x, 0x08);
}

#[test]
fn the_machine_stops_at_the_c64_boundary_and_whowrote_vram_names_the_coproc() {
    let mut m = crate::Machine::new();
    m.set_kawari(true).unwrap();
    m.delta_ring.set_enabled(true);
    m.poke(0x1000, &[0x4c, 0x00, 0x10]); // the C64 waits: JMP *
    m.c64_core.reg_pc = 0x1000;
    {
        let k = m.kawari.as_deref_mut().unwrap();
        program(k);
        start(k, 0x1000, 0);
    }
    let mut d = CoprocDebug::default();
    d.bus = Some(CoprocDebug::watch_table([(0x2000, 0x2000, WATCH_STORE)]));
    m.kawari_coproc_debug(Some(d)).unwrap();
    let stop = m.run_for_full_capped_dbg(100_000, 100_000, None, None, None, &mut crate::NullSink, |_, _, _, _, _, _, _| {});
    assert_eq!(stop, crate::RunStop::Coproc);
    let d = m.kawari_coproc_debug(None).unwrap().unwrap();
    assert_eq!(d.stop, Some(CoprocStop::Watch));
    assert_eq!(m.kawari_coproc_status().unwrap().insn_pc, 0x100a);
    let w = m.kawari_who_wrote_vram(0x2000, 4);
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!((w[0].source, w[0].coproc_pc, w[0].new_value), (Some(VramSource::Coproc), Some(0x1007), 0x05));
    assert_eq!(w[0].c64_pc, 0x1000);
    // The checkpoint carries the freeze; the run goes on from it.
    let cp = crate::c64re_snapshot::capture_runtime_checkpoint(&m, "", "", None, None, None, None);
    crate::c64re_snapshot::restore_runtime_checkpoint(&mut m, &cp).unwrap();
    assert!(m.kawari_coproc_status().unwrap().frozen);
    m.run_for_full_capped(2_000, 1_000, &mut crate::NullSink, |_, _, _, _, _, _, _| {});
    assert!(!m.kawari_coproc_status().unwrap().frozen, "the replay ran at the next instruction");
}
