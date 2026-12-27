# TRX64 spec board

The one place to look for what is open here. Every spec under `docs/internal/NNN-*.md` has a row,
and the row's status is checked against the file by `scripts/check-spec-board.sh` — the
board and the spec cannot disagree without something going red.

**Numbers are shared with C64RE.** The registry is `../../../C64ReverseEngineeringMCP/specs/README.md`
and the next free number comes from there. This board is the STATUS of TRX64's own
specs, never a second number registry — two registries is how a number gets used twice.

**Why this exists (2026-08-12).** TRX64 had no board. Status lived only in each file, so
nothing compared it to the tree, and four specs sat wrong for weeks: 791 said PROPOSED
with a shipped CLI command, a round-trip test and a parity probe behind it; 790 said
PROPOSED with both its slices done in their own header; 776 said PROPOSED for work three
other specs had delivered; and 783 said PROPOSED for something half built, where the
missing half is the enforcement everything else leans on. C64RE learned this the hard
way first — nine specs closed in one evening and not one needed building.

---

| # | Spec | Status | What is left |
|---|---|---|---|
| 927 | [Kawari VIC-II](927-kawari-vic-ii.md) | **BUILT** (2026-12-27, on main; open: owner test + the reported gaps) | Kawari in full: 64K VRAM, ports, copy/fill, DMA, blitter, math, hires modes (80 columns, 640×200, 320×200×16, 640×200×4, 160×200×16), enhanced MC and sprites, RGB palette and lumas, the 6502 co-processor, the EEPROM; a locked Kawari is today's VIC. Wide frame path through every client. Refined 2026-12-27: fork for structure, RTL for behaviour; main 1.20 Large full build (as trx64uk), variant TRX64; canvas 768; RGB per pixel; Arlet core as own 6502; SPI flash in; one dispatcher for the turbo registers. |
| 803 | [Large cartridges](803-large-cartridges.md) | **PARTLY BUILT** | §5.1 (SPI flash) and §5.2 (GMod4) shipped 2026-08-09. Open: AGR (§6) and the vendor questions (§5.4). GMod3 is out: it never got past a prototype (owner, 2026-10-16). |
| 808 | [Rewind transport](808-rewind-transport.md) | **PARTLY BUILT** | Play the machine backwards. The design turns on one measurement — a full restore is **177 µs** — so backward playback moves the MACHINE rather than replaying cached pictures, and every existing viewer follows for free. Built: the daemon owns the transport state, the monitor verbs, `transport/play|pause|goto|frame|toggle|status`, F9–F12 in the TUI and the window off ONE shared key table, the frame lens (a capture on an anchor can show the frame the redraw threw away), and `transport/key` — a client hands over the KEY and the daemon answers what it did or that it dropped it, which is what the browser needed since it carried no copy of the table and F9–F12 were simply dead there. **This row said PROPOSED while all of that was shipped**; the spec said it too, so the board gate stayed green on two stale claims. Open: the C64RE ribbon in the scrub UI — the browser has the keys and no visible transport controls. |
| 919 | [`.c64re` format 2](919-c64re-format-2.md) | **PARTLY BUILT** | Reads 1 and 2, writes only 2, merged. Open: S12, a TRX64 file loaded on the board. The ring file comes in its own spec once the board has built it. |
| 920 | [Turbo without the stalls: the VIC's accesses](920-turbo-vic-slots.md) | **BUILT** | At 47x and 63x with `$D031` bit 7 a badline costs about 40 turbo cycles, a sprite line 4 per sprite. Open: position in the line checked by picture only; border colour differs in that picture. |
| 864 | [The monitor as a library](864-the-monitor-as-a-library.md) | **PARTLY BUILT** (v0.8.2) | The UE2 emulator runs the unmodified U64 firmware over trx64-core and has no way to look at the 6510. Its API shows a screen and sends keys; re-implementing the verbs there would drift within a release. So the monitor becomes `crates/trx64-monitor` (core + static only) and the daemon becomes its first host: verb dispatch, formatting, MonitorState, Breakpoints, the observer registry with its condition AST, the flow tracker, the trap rules and the one-line assembler all move; the host trait keeps what only a host can mean — who advances the machine, what a mark is, where a trace goes. The lib classifies what a verb DID (reads / mutates / replaces the machine) so no host holds a verb list; reset is intercepted rather than announced, because UE2 must go through the firmware; host verbs register into the dispatch, because the monitor is modal and nothing may sit in front of it. `TeeObserver` moves to core, where a combinator over core's own trait belongs. The wire contract does not move: C64RE needs no change. 2026-09-20 **As built:** the crate (core + static, nothing else), the host trait, `TeeObserver` moved to core, and every verb that needs only a machine — the library sees each line first, so the modal prompt and assemble mode are its business on both hosts. main.rs 25350 → 22871. **Left:** run control, reset, and each verb that needs a timeline, a file or a trace sink; their service traits are still guesses, and `CpuView` is declared but not yet on any path, so `device fw` cannot answer yet. Golden transcript byte-identical throughout (one commit on that file: the one that recorded it). |

---

**804 moved to C64RE (2026-09-19) and is built there.** TRX64 holds no symbols: names are
joined in C64RE, which owns meaning. What TRX64 delivers for it — address spans on
`monitor/exec`, the banking state (`monitor/state`), the structured `monitorDisasm` fields,
`read_memory space:"drive8"` — is recorded in
`../../../C64ReverseEngineeringMCP/specs/_archive/804-symbols-joined-in-c64re.md`.

**HALF BUILT** / **PARTLY BUILT** = a named part is open, and the row says which.
**PROPOSED** = written down, nothing built.

There is no "in progress". Nothing here is being worked on right now, and a status that
claims otherwise is a lie the folder tells every visitor.

**Closed specs are not here.** When a spec is BUILT, MERGED, RESOLVED or SUPERSEDED it moves
to [`_archive/`](_archive/README.md) and its row leaves this board. A folder of finished plans reads
as a backlog, and a reader has no way to tell which is which. `_archive/README.md`
carries what was DECIDED rather than the plans themselves; that is the part that would
otherwise be re-derived from an argument nobody remembers having.

**There is no gate.** No pre-push hook, no CI test run (owner, 2026-10-16: "ALLE gates raus").
Tests are `cargo test` run by hand for what a change touches; the 7-game run is
`cargo test --release -p trx64-core --test seven_game_gate -- --ignored --nocapture`.

**This folder is the only place spec numbers, decision ids and bug ids may appear in documentation.**
User docs (`README.md`, `MONITOR.md`, `docs/*.md`), `--help`, RPC answers and monitor output carry none;
`scripts/check-public-surface.py` (run by hand) fails on them.
