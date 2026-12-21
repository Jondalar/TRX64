# Closed specs — what was decided, and why

`docs/` holds OPEN work only. A spec that shipped moves here, because a folder of
finished plans reads to every visitor as a backlog and the reader has no way to tell
which is which. What survives the move is the DECISION — the thing that would otherwise
be re-derived from an argument nobody remembers having.

Numbers are shared with C64RE; the registry is
[`../../../../C64ReverseEngineeringMCP/specs/README.md`](../../../../C64ReverseEngineeringMCP/specs/README.md).

---

## The overlay workflow — 776 → 795 → 796 → 797

**776** asked for the active experiment loop: `run → intervene → diff`, as against the
passive one (`run → rewind → diff two existing checkpoints`) that already worked. It was
never built under its own number. Three specs delivered it instead, and the charter sat
at PROPOSED until 2026-08-12 reading like open work:

* **795** lifted `overlay_run` from RAM-only to cartridge banks, with an explicit space
  and bank, ephemeral. The prerequisite: you cannot intervene in banked code you cannot
  reach.
* **796** made the experiment a THING — a live scenario-bound overlay branch with an
  accumulating patch set and 794's evaluation folded in. Daemon-side candidate store,
  seven MCP tools.
* **797** turned a candidate into a build-ready delta, which is the bridge back to
  meaning: an experiment you cannot express as source is a result you cannot keep.

**Decision:** the loop is the three of them. If something is still missing, it belongs
to 796 as a slice, not to a fourth charter.

## Verification without an oracle — 794

The TS runtime and VICE stopped being the authority (2026-07-15), then stopped being
anything at all (2026-08-12, Spec 806 over in C64RE). That removed the answer to "is this
still right?" and 794 replaced it: a checkpoint-level equivalence verdict between two
runs of THIS runtime, with an explicit exclusion mask — floppy RAM included, because a
drive that legitimately differs would otherwise make every verdict red.

**Decision:** regression protection is self-comparison plus the gates, never an external
emulator. The techniques from the oracle era survive as rules, not as a dependency.

## Snapshots and media — 792, 793

**792** was a real defect with a long tail: `read_color_ram` captured `ram[$D800]`
(RAM-under-IO) instead of `io_shadow[$0800]` (the real colour RAM), so every restored
snapshot had wrong per-cell colour and multicolour flags — rooms turned to garbage after
an undump. Fixed in `acec8bc`. **Snapshots taken before that fix have the wrong colour
RAM baked in and cannot be repaired; re-dump them.**

**793** made an undump materialise its embedded media instead of assuming the original
file is still where it was.

**Decision:** a snapshot is only as good as the state it captured. Where a chip's state
is shadowed, read the shadow, not the RAM underneath — that is the class of bug 792 was.

## Cartridges — 790, 803's shipped half

**790** gave a bare `.bin` a typed attach, so a cartridge without a CRT container still
says what mapper it is instead of being guessed at.

**Decision:** the container is not the type. A `.crt` header names one; a `.bin` needs
telling, and inferring it from size is how a MagicDesk becomes an Ocean.

## Cheats — 798

Snapshot-diff → decrementer → the candidate. Subsumes the older 762, which had proposed
the same thing and was never built. Full automatic cheat codegen still waits on a real
target to try it against.

**Decision:** 762 is closed by 798, not deferred. Two numbers for one idea is how both
end up half-done.

## Trace reading — 802

`trx64-traceindex` reads the binary trace natively; the sidecar process is deleted. A
trace that needs a second process to be readable is a trace that is unreadable whenever
that process is missing.

## A paused machine still has a picture — 837

Issue #13: a cockpit stuck on "No frame yet" after an `undump`, curable only by killing the daemon.
The stream renders only while the machine runs, so a client that ARRIVED during a pause started a loop
that drew nothing, for ever. Every operation that leaves a machine paused already asked for a present;
nothing asked on arrival.

**Decision:** a new subscriber sets the existing `force_present_frame` one-shot — one frame on arrival,
not a stream, and no second mechanism beside the one the paused branch already had. Noticing a stream
that dies while the machine runs is C64RE's half.

## The empty expansion port — 840

Found while scoping issue #19 (REU): with no cartridge, `$DE00-$DFFF` read the write-through I/O
shadow, so an empty port behaved like RAM and every write-read-compare probe found a device that was
not there.

**Decision:** an unclaimed read there returns the VIC's last phi1 fetch (`viciisc/vicii-phi1.c:34`), at
all four sites — the CPU read, the peek, both monitor lenses — because a debugger that shows the last
write hides exactly the evidence it exists to show. Spec 850 builds on it: a device that declines a read
leaves the open bus, never the shadow.

## The expansion port as a device interface — 850

UE2 runs the Ultimate firmware on TRX64 and needed the Ultimate Command Interface on the port; the only
way in was a fake cartridge, which the machine then believed in everywhere. None of the six requests was
specific to UCI, so the port got an interface: a place for the machine profile's own device and one for
a host's, side-effect-free peeks, `RunStop::Device`, a write snoop that sees `$FF00` whatever the banking
(VICE's REU hook, which TRX64's core had claimed and never had), one `INT_SRC_EXPANSION` sampled per
cycle, and CPU hold as a run state with a reset flavour.

**Decision:** nothing on the port is a cartridge, and a stock machine pays nothing for the port existing.
The second half was measured, not assumed: the first build cost 6 % and was brought back to noise by
putting every port step behind one flag computed per run. A device is told how long a read was stalled
and how much of that stall had its address on the bus (43 and 3 on a badline); what that means is the
device's business. A DMA engine is not part of this — the REU spec ports VICE's `reu.c`.

## The U64 machine profile and a faster CPU — 851

The owner wanted one start parameter — "Default C64, optional U64/UE2/128" — and turbo while at it.
`--machine c64|u64|128`: `u64` is one machine for U64, Elite II and C64 Ultimate, which differ only in
the speed table. The turbo registers follow the firmware's own layout, which exposed 815 reading
`$D031 = $80` (1 MHz, badline timing) as turbo.

**Decision:** `clk` stays the PHI2 clock everything is keyed on. A faster CPU is a divider in `clk_inc`,
ported from VICE's TurboMaster, so timers, raster, rings and traces never learn the CPU got faster, and a
stock machine pays nothing. What the closed core does not reveal — `$D031` read-back, I/O stretching,
the exact `$D0BC` value — is modelled minimally and gated, not guessed richly.

## The Ultimate Command Interface as U64 hardware — 852

The owner decided where UCI lives: in TRX64, as part of the U64, with no fake cartridge and no separate
model inside UE2 — the block is one open VHDL entity on every Ultimate firmware target.
`command_protocol.vhd` was ported one to one onto 850's port: registers whose reads have side effects,
the IRQ, freeze as the hold line, the `$FF00` trigger and the `$D038`/`$D036` unlock through the snoop,
and the firmware side as an API a host maps onto `CMD_IF_BASE`.

**Decision:** the `u64` profile owns the block, disabled at power-on as the firmware itself defaults, so
standalone TRX64 reads the open bus and a program probing for UCI takes its no-UCI path instead of
waiting on a server that does not exist. The block survives a C64 reset — only the FPGA reset clears it
— and is in no snapshot: its other half is the firmware, so every restore puts it back to power-on. What
only the hardware can answer stays a stated assumption: what the unlock tolerates in between, and that a
read the VIC stretched counts once per cycle its address was on the bus (4 on a badline, not 44).

**The second of those is DISPROVED, 2026-09-17, fixed in 0.7.2.** A read the VIC stretched counts ONCE,
not once per cycle on the bus. The assumption lost the C64 a byte on every stalled read: UBoot64 asked
for its own 24480-byte file over UCI DOS, got 24279, and hung waiting for a remainder the firmware had
already sent — stopping at a byte that moved with the badline every run. A BA-stretched read is one 6502
bus cycle, so one completed read consumes one byte. The gate case that should have caught it asserted
the assumption itself and therefore confirmed it; it is now two cases, one of them a difference test.
The unlock question stands. Detail under Spec 852's DISPROVED note.

## A device that drives the bus — 853

Issue #19 asked for the REU and was closed by 840: the cruncher jammed because an empty
port echoed writes, not because an REU was missing. What remained was the feature, and it
is a want rather than a defect — which is why it could wait for the decisions instead of
being rushed.

**Decision:** VICE's `reu.c` is the reference, ported exactly, including the parts that
read like mistakes — the 1700's own wrap, the "hacked REU" above 512 KB where the REC chip
still wraps at 512 KB, the Half-Autoload-Bug, and verify's three documented weirdnesses.
Where VICE and the Ultimate's closed VHDL differ, VICE wins.

**Decision (owner, 2026-09-16):** the REU is a CORE device, on `c64` and not only `u64`;
its RAM is OUT of the checkpoint ring and IN the `.c64re` dump; nothing is written back to
the filesystem; GeoRAM is in scope, because it is the same shelf at the opposite cost — no
DMA at all, 723 lines against `reu.c`'s 1688.

**Decision:** ring and snapshot are two different things, and the split is an option on
the one capture rather than a second serializer — Spec 807 had drawn that line already.
16 MB in a 32 MiB ring would not shrink it, it would destroy it. And where a restore
cannot cover the expansion RAM it SAYS so: 792's lesson was that the silence is the
defect, not the gap. That is also why an absent node leaves the device alone instead of
ejecting it the way a missing cartridge node does.

**Decision:** 850's two device places became a list. VICE answered this first with its IO
Slot, where any number coexist because they claim no `game`/`exrom` and map only into
IO1/IO2 — and the core did not have to be opened for it, because a device that holds
several satisfies the same trait.

## The expansion RAM the host owns — 854

UE2's integration of 853 was green, and it came back with the one thing 853 §5 had left to
the bridge: on the U64 the REU's RAM is the firmware's DDR, and the firmware preloads an
image by writing there with its own CPU. A device that allocates its own sixteen megabytes
gives two copies, and every preload lands in the one the C64 never reads.

**Decision:** 853 stays closed and this is a SECOND storage mode, not a correction. Owning
the RAM is right for a standalone machine and is what makes a `.c64re` dump round-trip;
854 adds the borrowed store, the same shape the bridge already uses for the cartridge.

**Decision:** the store is a trait the device HOLDS, not a borrow threaded through a call.
GeoRAM decided it — it reads its RAM on every `$DE00-$DEFF` access, not only during a
transfer, so a store passed into `run_dma` would serve the REU and not it. And a `'static`
device cannot hold a `&mut [u8]` without putting a lifetime on `Machine` and every call
site in the crate.

**Decision:** "nothing lent" is not an error state. It reads the floating-bus latch and
drops writes — the behaviour 853 already had for an address with no DRAM behind it — so a
bridge that lends only around bus accesses is in the normal case between them, not a
broken one. And a borrowed store is in no snapshot: those bytes belong to the host's memory
image, which persists them itself.

---

Everything here is finished. If a row's subject turns out to be open after all, it needs
a NEW number from the registry — not a reopening, because a spec that closes twice
teaches everyone that "closed" means nothing.

## A faster CPU pays per PHI2 cycle, not per instruction — 856

The owner, on the UE2 emulator: the core holds at 1 MHz and collapses as the MHz setting goes
up. 851's turbo is CPU-only, so 64 MHz is 64× the 6502 work, and that part is simply the price
of a software CPU. What was charged on top: the run loop synchronised at every INSTRUCTION
boundary — CIA catch-up, interrupt restamp, drive and SID sync, the bus rebuilt — and at
64 MHz almost all of those boundaries find `clk` where it was. UE2's profile of a real 64 MHz
demo put that work at about 40 % of the emulation thread.

**Decision:** batch instructions inside one bus while the clock has not moved AND nothing but
RAM was touched. "The clock moved" alone is not enough: within one PHI2 cycle the boundary
restamp is the only path an IRQ acknowledge has to `IntStatus`, and without it every handler
at 64 MHz storms. The access flag is deliberately conservative — IO, cartridge windows, the
processor port, snooped addresses — so cartridge-ROM code gets no fast path; a false positive
costs one sync, a missed one breaks interrupts.

**Decision:** at a divider of 1 the batch cannot run twice, so the stock machine's path is the
one it had. The gate is exact equality, fast path off against on, over the instruction stream,
every bus record and every interrupt — a batched instruction that kept the previous opcode's
pre-fetch state was invisible in the machine state and wrong in every trace, and only the bus
records caught it. Both failure kinds were provoked before the gate was trusted.

Measured on a RAM loop at 64 MHz: 0.86× → 1.40× real time with the reverse rings off. On the
real thing — UltimateDemo2026 at 64 MHz in UE2 — 0.72–0.98× became real time in every window,
and the audio underruns stopped. The rings stay per instruction; that cost is theirs and has
its own switch. What dominates now is the CIA timer update, which this change barely touched:
its cost is the real per-PHI2 advance, not the repeats.

## More than one SID — 855

A C64 program could only ever talk to one SID at `$D400`, while the U64 decodes up to eight
across `$D400-$D7FF` and `$DE00-$DFFF` from its firmware's socket and UltiSID registers.

**Decision:** TRX64 carries N SID instances and a per-block mapping (a 32-byte block to a chip,
optionally ahead of the expansion port); the host builds the map. TRX64's half — handles, the
map, reads through chip 0's model, the host door for the others, the `.c64re` snapshot — was
gated in `sid_multi_gate` (sixteen cases). UE2 built its half against it: the map from the
firmware's decoders, one reSID per receiver, the mixer, readback through the door; checked by
unit tests, a bridge test, firmware-in-the-loop smokes (a second SID alone at 1000.0 Hz) and an
8-SID demo by ear. Closed 2026-09-19 when UE2 confirmed; stereo, filter curves and socket 2 stay
deliberately unbuilt on UE2's side. Spec: [855-more-than-one-sid.md](855-more-than-one-sid.md).

## The CIA alarm is a comparison, not an update — 857

> Since Spec 888 the CIAs are VICE's ciacore (`ciacore.rs`), alarm-driven by construction; the
> check-off path and its `TRX64_CIA_ALARM_CHECK` switch are gone, and `cia.rs` with them.

UE2's profile after 856 left one item at the top: the CIA timer update, 12–16 % of the
emulation thread, which 856 had barely moved. VICE's cycle-exact core checks alarms in every
instruction prologue and every cycle by COMPARING against the next pending alarm; TRX64 has no
alarm context and called `Cia::update_to` there instead — which is VICE's register-access
catch-up. At 64 MHz that ran about thirty-six times per PHI2 cycle, at 1 MHz three times.

**Decision:** catch a CIA up only when an alarm is due, and treat a running timer with no
prediction as due — exactly the case the old code repaired lazily. Measured, alternating A/B,
9 of 9 pairs: booted at 1 MHz 10.53× → 13.33× real time, RAM loop at 64 MHz 0.97× → 1.22×. On
UE2's demo the process CPU per window fell from 76/85/69/97 % to 66/74/59/81 % and
`Ciat::update` left the profile's top thirty entirely.

**Decision:** the alarms must first carry what the catch-up carried, in its own commit and
provably neutral. Timer B's alarm was predicted on every write and never dispatched; a cascade
step did not re-predict it; `peek` and the snapshot capture read counters that were current only
because of the catch-up. Those readers now work on a copy caught up to `checked_clk`, the clock
the machine last checked the alarms at — **not** `Cia::clk`, which is the TOD tick counter and
runs one ahead of the CPU.

**The gate that made this safe is two things, not one.** Lockstep equality between check off and
check on cannot show that the preparation left the old path alone, because it moves both sides
at once. So the gate also freezes digests of the pre-857 behaviour. They earned it twice: they
caught the `Cia::clk` mistake immediately, and the restore case diverged at 64 MHz on untouched
code — checkpoints did not carry the turbo phase, a defect since 851, fixed in its own commit.

**Measured after the release, alternating against a `v0.7.2` worktree:** +18 % warp throughput on
a stock 1 MHz machine (4 of 4 pairs), and with the check switched off **6 % below 0.7.2** (3 of
3). The preparation is not free, so the kill switch is a fallback for behaviour, not a way back
to the old speed — UE2 had seen the same in their measurement and could not separate it from
noise.

## A second video standard — 863

PAL/6569 was the only machine, by decision, and the frame length was a constant in both
repos. The owner: "NTSC Mode support in TRX64 und ein Switch im C64RE dafür."

**Decision:** a C64 model is a **row of `crates/trx64-core/models.toml`** — VICE's model
table, read at startup; code holds only building blocks, and a row naming one that does not
exist (the 6526A CIA, the custom glue logic, KERNAL rev1/rev2) is refused by name rather than
approximated. `c64-pal`, `c64-ntsc` (6567R8: 65 cycles x 263 lines, 17095 cycles/frame,
1022730 Hz, 60 Hz TOD) and `c64-paln` run; the three cycle-table families are ported 1:1 from
VICE's chip model, `Machine::timing()` is the single source every frame and clock consumer
reads, and NTSC's display window wraps past raster 0 where the chip puts it. PAL stayed
bit-identical (the 7-game screenshots byte-for-byte). **A model change is never a power
cycle:** it is a transplant at the frame boundary, so the program keeps RAM, CPU, CIA, SID and
the standard it detected at boot — `session/model`, the monitor verb, the Live-tab selector
and `session/create {model}` all go through it. Every snapshot, checkpoint and journal entry
carries its model and restores onto it. The palette stays Colodore for every row. Closed
2026-09-20 when both halves merged. Spec: [863-ntsc.md](863-ntsc.md).

## Turbo/speed registers — 815

A C64 release PROBES for a turbo machine — `$D031`, then the `$D02F`/`$D030` pair — and on a
plain C64 every one of those reads `$FF`, so its whole turbo half is unreachable.

**Decision:** the registers with VICE's read-back masks, and a machine profile (`c64` default,
`128`, `u64`) as both a parameter and a monitor verb; the claim belongs to the session and
survives reset and power-cycle, because a cartridge probes inside the boot warm-up. What a set
speed bit does to the PICTURE split by profile: on `u64` nothing — the VIC keeps its bus slots
(Gideon Zweijtzer, 1541ultimate#665, via UE2 2026-09-19), which is what TRX64 does; on `128`
the real machine shows bars with colour RAM intact, and whether they are stable or move decides
the model. There is no C128 to measure on, so that half is closed **deliberately unbuilt** and
the gate asserting an IDENTICAL picture marks the hole. Closed 2026-09-19. Spec:
[815-turbo-speed-registers.md](815-turbo-speed-registers.md).

## The local quality gate — 783

The gates existed (the seven-game gate, `iso_vic_gate`, `vic_collision_gate`, `cart_mapper_gate`,
the conformance oracle, the screenshot oracles) and nothing ran them.

**Decision:** no CI; the gate runs locally. `core.hooksPath=hooks` points git at `hooks/pre-push`,
which calls `scripts/gate.sh` and blocks the push on red; 783.2 decides which pushes need the
full gate. The hook is the only thing that runs the tests. Built 2026-08-14. Spec:
[783-local-quality-gate-enforcement.md](783-local-quality-gate-enforcement.md).

## The binary checkpoint ring — 807

The per-frame capture encoded two VIC framebuffers it then threw away, and a ring entry held a
live `serde_json::Value`.

**Decision:** move the file format off the per-frame path — JSON + base64 is how a checkpoint is
persisted and transmitted, not how it is held. Capture 167 → 64 µs, ring entry 208.9 → 97.7 KiB,
and a `cadence` verb sets capture rate and ring cap together. The spec's premise did not survive
its baseline: JSON was never the CPU barrier, it was an 11× memory tax. The `.c64re` format and
every WS response stayed byte-identical. One measured follow-up is left in §8 (a base64 round
trip between capture and ring, ~50 µs, not blocking). Merged to main. Spec:
[807-binary-checkpoint-ring.md](807-binary-checkpoint-ring.md).

## The split and the capability cut — the charter, 774

The 2026-06-29 plan had three parts: TRX64 as the runtime, a `trx64-mcp` server beside
C64RE's, and the static decode/parse/classify capability migrating into `trx64-static`.

**Decision:** only the first survived. TRX64 is the only runtime (Spec 806) — for `trx64cli`,
C64RE and the UE2 emulator — and C64RE's `runtime_*` tools are its permanent door. There is
no `trx64-mcp` (owner, 2026-09-19). Static analysis stays C64RE's, in TS: media parsing was
dropped 2026-08-11 (the drive must refuse what the workbench must read), the classifiers
2026-09-19; `trx64-static` keeps only the decoder the runtime's monitor and `trx64cli disasm`
use. Closed 2026-09-19. Docs: [spec-c64re-trx64-split-charter.md](spec-c64re-trx64-split-charter.md),
[capability-cut-decisions.md](capability-cut-decisions.md).

## A colour per pixel under turbo — 868

Aleksi Eeben's UPic technique writes 384 values to `$D020` per raster line, one per VIC
pixel, which a 64 MHz CPU can do; the VIC sampled the register once per PHI2 cycle.

**Decision:** on the U64 profile with a turbo divider above 1, a colour store fills eight
per-cycle slots from `turbo_phase`, applied where a token is resolved into a colour, so the
6569's one-pixel latency rides the same pipeline and every C64/C128 stays byte-identical to
VICE. It revised 851's turbo timing: the divider is adopted at the next PHI2 edge and a speed
write restarts the sub-PHI2 phase. A residual of single-pixel anomalies, ~100× the hardware
capture's rate and no longer at multiples of 8, is recorded open in §9 with no hypothesis left.
Merged 2026-09-21. Spec: [868-a-colour-per-pixel-under-turbo.md](868-a-colour-per-pixel-under-turbo.md).

## The drive as a part — 870

**Decision:** the 1541 is a part a host operates like the U64's FPGA drive: power on/off with
the IEC lines released when off; its own reset, a C64 reset reaching it only over a
connectable reset line (default connected); stopped (powered, clock frozen, outputs kept);
ROM from bytes, in force at power-on; unit 8-11 via the VIA1 jumper bits. Defaults
byte-identical to before. The drive checkpoint became cycle-exact on restore and carries the
disk as written; every path that could keep a write from the host file was closed. Merged
2026-09-23 (v0.8.8). Spec: [870-the-drive-as-a-part.md](870-the-drive-as-a-part.md).

## A second drive on the bus — 871

**Decision:** position B beside A on the one IEC bus, off by default, addressed by unit on the
wire and in the monitor; two powered drives at one unit are refused. With B on and idle,
Green Beret, MOTM and Scramble differ, because every 1541 answers ATN in hardware, as in VICE;
the seven-game gate compares pixels for the B-on run and names those three. B on costs ~10%
frame time. Merged 2026-09-23 (v0.8.8). Spec: [871-a-second-drive-on-the-bus.md](871-a-second-drive-on-the-bus.md).

## A 1581 drive — 872

**Decision:** a 1581 as a drive type beside the 1541 in positions A/B: 6502 at 2 MHz, 8 KiB RAM,
32 KiB ROM at power-on, 8520 CIA (FLAG and serial shift register ported from VICE; the C64's
CIAs byte-identical), WD177x and a byte-level MFM surface ported from VICE, D81 lazy
write-back. Drive type chosen per position, refused while powered. `.vsf` stays 1541-only.
Merged 2026-09-23. Spec: [872-a-1581-drive.md](872-a-1581-drive.md).

## A folder on the bus — 873

**Decision:** a device kind on the line-level IEC bus with no drive CPU: serves a host folder
(LOAD/SAVE/OPEN, command channel, directory), answers ATN like a 1541, refuses M-W/M-E and
block commands. Writes go straight to the host folder; a checkpoint holds the device and the
pointer, never the folder's contents. Ultimate timing and refusal codes by default. Fast
protocols, REL and partitions out of scope. Merged 2026-09-23.
Spec: [873-a-folder-on-the-bus.md](873-a-folder-on-the-bus.md).

## The 1570 and 1571 drives — 924

**Decision:** the 1570/1571 is a board of its own beside the 1581 (`Drive1571`; the 1570 is the
same board with one head), so the 1541's path stays bit-identical; a board enum names it, and
`iec::DriveType` stays the IEC line class. Ported from VICE exactly: 6502, two VIAs, CIA 6526,
WD1770, 2 MHz, side select, D71/G71 on both sides with write-back, a D64 in a 1571; where VICE
is odd TRX64 follows it (a 1570 refuses D71/G71, the unit-8 check for the D64 side-2 fill). A
1571 on a C64 starts in 1541 mode; side 2 after `U0>M1`, as the ROM decides. A D71 mount is
refused by a 1541 naming the 1571, as a D81 is; C64RE fits the board. `.c64re` carries all 168
G71 half-tracks; format 2's board section stays a 1541. Burst: drive side in, the C64 mod out;
1571CR out. Built 2026-12-21, TRX64 0.14.10. Spec: [924-1570-1571-drives.md](924-1570-1571-drives.md),
mapping: [mapping-924-1570-1571.md](mapping-924-1570-1571.md).

## An SD2IEC on the bus — 891

**Decision:** an SD2IEC is its own line module next to the folder device, not a timing profile:
sd2iec's `iec.c` differs in behaviour (no timeouts on its waits, EOI under ATN, TALK aborted by
DATA low, a fixed turnaround, the JiffyDOS probe). sd2iec is GPL-2.0-only, so its behaviour is
re-implemented, never its code. D64/D81 images through `FolderSource`, read-only; card times are
two settable numbers, assumed. JiffyDOS is built (receive, send, LOAD), read from the JiffyDOS
KERNAL and 1541-II ROM and from sd2iec; a JiffyDOS 1541 on the true drive is the test oracle, and
the commercial ROMs stay out of the repo (`TRX64_JIFFYDOS_DIR`). Other fast loaders out. The
reporter's hang was their own bug, so the acceptance became the positive case. Built 2026-12-20
(device: Mike, PR #29). Spec: [891-sd2iec-device.md](891-sd2iec-device.md).

## A device of the host's own on the bus — 874

**Decision:** a public `IecDevice` trait: a host plugs its own line-level device into a bus slot
(4-11), caught up at every drive sync point, ATN edges at their cycle, running while the C64 is
held or in reset; a device may opt out of checkpoints, and the checkpoint names it. The folder
device became the first implementor, byte-identical. Built for UE2's U64 IEC processor. Merged
2026-09-24. Spec: [874-a-host-device-on-the-bus.md](874-a-host-device-on-the-bus.md).

## A controller of the host's own in the 1581 — 875

**Decision:** `FdcController`: a host replaces a 1581's WD1772 (UE2: the U64 FPGA's wd177x, the
firmware serving sectors from the open D81). Register window `$6000-$7FFF` at the drive cycle,
side/motor out, ready, disk change and write protect in, drive reset and power notified.
Fitted only with the position off; media operations refused while fitted; the checkpoint
leaves out disk and WD and names that. TRX64's WD1772 stays the default. Merged 2026-09-24
(v0.9.1). Spec: [875-a-host-controller-in-the-1581.md](875-a-host-controller-in-the-1581.md).

## The POT lines — 876

**Decision:** SID `$D419`/`$D41A` answer the port CIA1 PA6/PA7 selects (both: VICE's parallel
rule; neither: `$FF`), latched on a 512-cycle grid from power-on; `set_pot`/`clear_pot` take the
host's finished byte (paddles, 1351, extra fire buttons); the default is `$FF` instead of `$80`.
Monitor `pot`, daemon `session/pot_set`/`pot_clear`. Merged 2026-09-24.
Spec: [876-the-pot-lines.md](876-the-pot-lines.md).

## Marks and sandboxes — 809

A named point you can iterate FROM, and N isolated machines from it. Marks shipped first
and held: a pinned, labelled anchor that survives PLAY cutting the future, capped at 32
with a refusal rather than a silently shrinking window, carried by `ringdump`.

The sandbox half was reported shipped and was not. `sandbox/run` dispatched `overlay_run`,
which restores into the live session and pauses it — so every "sandbox" run rewound,
patched and stopped the machine the human was watching, while the door's comment said the
live machine was never used. G7 existed as a line in the spec and not as a test, so the
comment was believed. Found by reading the code while writing C64RE's 884, reopened as
§9, and built: runs restore into clones on their own threads, the lock is held only to
take the snapshot and to file the results, and G7 is a test that was run against the old
handler first and went red. The same reading found `endAnchorId` holding the START anchor,
mark names accepted by two doors out of many, and `nearestMark` specified and never built.
Then the rest: copy-on-write media per run, decided on the bytes and proved with real
writes to a disk and to EasyFlash flash (G7b), and a two-pass block assembler over the
existing one-line one, proved by round-tripping every documented opcode through `d` (G6).

**Decision:** a capability is not shipped until the test that would catch its opposite
exists. A comment that states an invariant is a claim; G7 was the test that turns it into
a property, and until 2026-09-26 it was only a line in a spec.

## The daemon ends itself when nobody uses it — 887

C64RE starts the shared daemon detached so it survives an MCP reconnect, and nothing ever
ended it: every closed or killed session left one running. `--idle-exit <s>` (off by
default) ends the daemon once, for the whole window, no request arrived, no A/V stream
subscriber was connected and no trace was recording; a subscriber or a trace holds the
clock at "now". An RPC-only client connects with `?av=0` and holds nothing. Before exiting it persists the cartridge and both drives' disks exactly as eject
does. `daemon/keep_alive {seconds | null}` holds it; `ping` and `session/state` carry
`idleExit {armedSeconds, deadlineMs, keptAliveUntilMs, keptForever, holding}` with
`holding` = `"subscriber"` | `"trace"` | null.

**Decision:** an open socket is not use. The first build counted every connection, and
C64RE's MCP keeps one socket for its whole life, so any open Claude window would have held
the daemon forever — the leftover 887 exists to remove. Only an A/V subscriber holds it;
since streaming daemons subscribe every connection on connect, an RPC-only client says so
with `?av=0` (and stops receiving frames it never used). A daemon that ends itself must not lose a user's
write, so media persist first; the machine state itself is lost, which the owner accepted
because the next tool call starts a fresh daemon.

## One CIA core — 888

TRX64 issue #3: writing the ICR mask (`$DC0D = $7F`) released a pending CIA 1 IRQ and cleared
IR, where a 6526 and VICE keep both until `$DC0D` is read. The cause was not one line: the C64's
CIAs ran `cia.rs`, grown in June 2026 increment by increment until a few iso exercisers matched
the TS oracle, with the IRQ line a level test of flags AND mask. 872 had recorded that gap and
planned ONE CIA (D1b: `cia.rs` grows from `core/ciacore.c`); the build ported `ciacore.c` 1:1 into a
second file for the 1581 alone, and nobody noticed the deviation at merge. Now CIA 1 and CIA 2 run
on `ciacore.rs` with `c64cia1.c` / `c64cia2.c` ported as `c64cia.rs`, the model per row (6526 on
the C64, 6526A on the C64C), the interrupt line replayed from `cia_set_int_clk`, snapshots carrying
the whole context (old records converted with a note), and `cia.rs` deleted.

**Decision:** a spec's plan that the build quietly replaces with a second implementation is a
defect of the merge, not a design choice — check the build against the spec's decisions before
merging, and say so when it deviates. TOD takes the deterministic `#else` branch of VICE's
`ciacore_inttod` rather than `TODRANDOM`: runs must replay identically for rewind and replay.


## Turbo as measured — 890

TRX64's U64 turbo was built from the menu labels and from VICE's TurboMaster: `$D031` bit 7 read
as "badline timing on", the top speeds as 48/64, the interrupt delay counted in PHI2 cycles. The
owner's C64 Ultimate (core 1.50) measured otherwise in three rounds: bit 7 removes the badline
stalls, the top speeds are 47/63 CPU cycles per PHI2 (a 64-slot grid with one reserved slot),
interrupts are taken in CPU cycles at the turbo clock, I/O is a PHI2 bus cycle that must be issued
a lead ahead (IO1/IO2 ~480 ns more than a CIA), the menu and a program's `$D031` write share one
state (last write wins), and the post-reset hold is 2^22 PHI2 cycles. The device's own
measurement programs are the gate (`turbo_as_measured_gate`); 1 MHz stayed byte-identical.

**Decision:** on the U64 profile the device is the reference, not VICE and not the menu text —
where they disagree, the measurement wins. Two constants are fitted inside a measured range
(the 16× IRQ delay, the PHI2 edge on the slot grid) and say so; what the data does not pin is
listed as open in the spec, not guessed.

## EasyFlash 3 — 892

An EasyFlash 3 image (CRT type 90, shared with TRX64-Ultimate: 8 slots × 64 banks, slot-major
CHIP packets) runs as skoe's CPLD 1.1.1 does it: `$DE01` slots, EF banking with `$DE02`'s no-VIC
bit and a boot flag instead of a jumper, the once-writable `$DE0F`, the three buttons, and one
MX29LV640EB with its 8 KB boot blocks, so the cartridge's own EAPI runs unchanged. The owner
scoped out the KERNAL, freezer and C128 modes and USB; a program that selects one gets the kill
state and a "not emulated" notice.

**Decision:** a mode the emulator does not have takes the cartridge away rather than leaving
it half-working — the program meets what a device without that mode would give it, and the
status says why. The image's own EAPI is never swapped for EF3: the replacement exists for
EasyFlash 1 drivers written against real-hardware timing, and the EF3 driver runs against the
emulated chip as it is.

## Input at a cycle, and a probe over frames — 901

Key and joystick input can be scheduled for an absolute cycle (`at_cycle` on
`session/key_down|key_up|joystick_set|joystick_clear`); a CIA1 read answers from that schedule
at its own cycle, so a press can land anywhere in a frame, also inside one run call.
`session/frame_probe` samples addresses at a raster line once per frame over a window, in one
call, as a change-only series or an assertion that stops at the first wrong frame, and stops at
armed breakpoints and watchpoints like `session/run`.

**Decision:** the daemon stays deterministic and takes the cycle from its caller — jitter,
offsets and sweeps are the caller's (C64RE 899). The probe samples at the first instruction
boundary at or after its target and reports where it actually sampled, instead of pretending
to sub-instruction precision the core does not have.

## The daemon ends cleanly however it is asked — 902

`daemon/shutdown` ends the daemon on request: the reply (with the media it wrote back) reaches
the caller, then the connection closes and the process exits 0. SIGTERM, SIGINT, the Windows
console events and the idle exit run the same exit work, once: stop the run, end a recording
trace, write back a dirty cartridge and disks. Before this a signal killed the daemon on the
default action and lost any unsaved cartridge or disk write.

**Decision:** one exit path for every way the daemon can be ended, so no way of stopping it is
lossy. The request exists because Windows has no SIGTERM; C64RE asks first and kills only after.

## A sandbox run plays inputs; the candidate RPCs are gone — 905

`sandbox/run` and each run of `sandbox/runMany` take `inputs` — the scenario input list
(keyboard, joysticks, model), cycles counted from the run's anchor — and play them in the clone
inside the run's budget. The scenario player has one target over a bare machine; the live
session's target delegates to it, so an input means the same live and in a sandbox. The
`runtime/candidate_*` RPCs are removed and refused by name: they restored an anchor into the
shared machine, patched it there and left it patched.

**Decision:** trying variants never moves the shared machine. Patches + inputs + anchor run in
sandboxes, many at once; what a candidate *was* is meaning and memory and lives in C64RE.
Removing the RPCs is breaking, so the release that carries this is a minor.

## A block read is filed under its own sector — 907

The 1541 read-set credits the bytes a loader latches to the sector whose header the head last
passed — not the one ahead — with header and data bytes apart, and nothing is lost across
`session/run` calls or at trace stop. The new record BLOCK_READ2 (0x37) carries the C64 clock
next to the drive clock; 0x35 still decodes.

**Decision:** the C64 clock goes into the record rather than an offset, because the drive and
the C64 run at different rates and a drive reset restarts the drive clock. A custom loader that
reads one block after a standard header is now credited to that block's sector.

---

## Action Replay V5/V6 — 913

CRT type 1 (and a 32 KiB `.bin`) is a port of VICE's `actionreplay.c`, with the freeze as
shared machinery: a cartridge can hold NMI, has a button that takes effect on the cycle of
the press (VICE's random delay of up to a frame is dropped, so a press is a reproducible
point), and switches itself three cycles after the NMI. The cartridge's state, RAM
included, rides the checkpoint and the `.c64re` dump.

**Decision:** the cartridge's switch to ultimax follows the CPU, not the clock: VICE switches
three cycles after the NMI, mid-instruction, which broke about 3 % of presses on a BASIC loop;
here it happens at the NMI's vector fetch, after the stack pushes (owner, 2026-10-16). A
deliberate deviation from VICE, recorded in the spec.

## Protovision TwoMegabyter — 918

A TwoMegabyter image (CRT type 89, shared with TRX64-Ultimate, TRX_CRT_cli and C64RE: 2 MiB
MX29F016, 128 × 16 KiB banks over ROML and ROMH) runs as Protovision's flash API 1.0.0 uses it:
`$DE00` bank, `$DE02` mode (bit 0 EXROM, bit 1 GAME: 16K, Ultimax, 8K, off), A1 decoding,
flash written through ROML and through ROMH at `$E000` in Ultimax, written banks persisted even
without a CHIP packet. Built so a TwoMegabyter game built by us can be looked at before one
exists, and so the U64 emulator and the firmware's trex_crt app can build on it.

**Decision:** Protovision's code has no licence, so it never enters this repo; behaviour is
re-implemented and the tests use our own 6502. Mode 2 = 8K, write-only registers and A1
decoding are taken from the shared descriptor, not observed; one place changes if hardware says
otherwise.

