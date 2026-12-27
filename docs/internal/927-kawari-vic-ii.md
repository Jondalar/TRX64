# 927 — Kawari VIC-II

**Status:** BUILT (2026-12-27), on main — every decision in §5 taken and built: the core (switch,
state, dispatcher, register file, math, ports, overlay, IRQ bit 4, engines and DMA, reset,
checkpoint/ring/delta ring), the picture (hires fetch and badline gate, modes 0–4, RGB per pixel,
enhanced MC chars and sprites, collisions, the 1040/768 frame), the co-processor (Arlet's 6502
in `kawari_cpu.rs` behind the `videoram_cpu.v` wrapper), the EEPROM and the W25Q16 flash with
their image files, the dump with the flash image, the doors (daemon verbs, RGB stream, web
player, FFI, CLI) and the monitor (§5.10: the co-processor as a debug target, VRAM watchpoints,
the VIC tools in the 768-wide frame). Open before it is archived: the owner's test, and the gaps
the build reported, each the owner's decision (`rstep` for the co-processor refuses by name
until decided).
**Source:** owner, 2026-12-27: "Ich möchte, dass wir Kawari in vollem Umfang supporten … Neuer
Bildpfad dazu, I/O register, Coprozessor".
**Kawari is a TRX64 feature:** a setting of the machine in TRX64 itself, not a separate build or
branch. "The VICE fork" in this spec means only Randy Rossi's `vicii-kawari-vice`
(github.com/randyrossi/vicii-kawari-vice), the template for structure and names (§5.1); "the RTL"
means the Kawari Verilog (github.com/randyrossi/vicii-kawari).
**Inventory:** [`inventory-927-kawari.md`](inventory-927-kawari.md) — every feature, register,
mode, timing rule and deviation, with file:line references into the RTL, the VICE fork and
TRX64. This spec decides; the inventory is the evidence.

## 1. Goal

TRX64 can be a C64 with a Kawari VIC-II, Randy Rossi's FPGA replacement for the 6567/6569. A
program that unlocks Kawari gets all of it, as on a board:

- the 64 KiB video RAM;
- the two VRAM ports;
- copy/fill;
- DRAM↔VRAM DMA;
- the blitter;
- the 16-bit math unit;
- the hires modes: 80-column text with cursor, 640×200 colour cells, 320×200×16, 640×200×4, 160×200×16;
- the enhanced multicolour mode and the enhanced sprites;
- the programmable RGB palette and lumas;
- the 6502 co-processor;
- the settings EEPROM.

A program that never unlocks it sees a 6567/6569, unchanged. The picture reaches every client:
daemon stream, FFI, CLI, web player, screenshots, ring and snapshots.

## 2. Assessment

- **Size:** large. It is the biggest VIC change since the port. Measured on the reference: the
  VICE fork adds about 3,500 lines of C to `viciisc`. Of these, about 1,800 are registers, ports,
  engines and math (`vicii-mem.c`), about 600 the co-processor, and about 350 the hires drawing.
  TRX64's VIC is a verbatim port of the same `viciisc`, so the fork maps onto `vic.rs` /
  `vic_draw.rs` file by file.
- **The hardest part is not Kawari itself but the wider picture.** Hires is 16 pixels per CPU
  cycle, and about 20 places in TRX64 assume a 520/384-pixel line and a fixed 16-colour palette:
  the stream format, FFI, CLI, web player, ring budget, snapshots, inspect and line trace.
- **The reference is split.** The fork is a C re-implementation. Randy's own notes say the RTL
  wins where they differ, and the inventory found real differences (§6 there). Among them:
  - **Math:** the fork overwrites the operands and computes only on a `$D033` write. The RTL has
    a separate result and recomputes all the time (checked: fork `vicii-mem.c:1609-1645`
    against RTL `registers_common.vi:800-830`).
  - **DMA:** the fork's DMA moves 2 bytes per cycle on idle lines and none on display lines.
    The RTL moves 1 byte per idle phi1 slot, and goes through the PLA view.
  - **Co-processor:** the fork runs whole instructions, without the RDY stalls or Arlet's reset
    pushes.
  - **Overlay:** the fork treats it as plain RAM; the version/CAP registers are writable there.
  - **Engine start:** the fork tests for value ==; the RTL uses bit priority.
  - **Badlines:** the fork gates them in hires on the DEN latch, against `vicii.v:562-572`.
  - **Locked Kawari:** in the fork, a program that never unlocks it does not see stock VICE: the
    Kawari palette applies, the canvas is 704 wide, and `$D02F-$D034` take writes while locked.
- **Collisions in TRX64:** the unlocked Kawari owns `$D02F-$D03F`. TRX64's U64/C128 speed
  profiles decode `$D030`, `$D031`, `$D03C` and the `$D07A/B` mirrors. The FPGA core broke
  `ball.prg` on exactly the `$D03C` overlap.
- **Licences:** TRX64 is GPL-3.0-or-later.
  - The fork's C (VICE, GPL-2.0-or-later) can be ported.
  - The Kawari RTL is GPL-3.0-only, so code translated from it is GPL-3.0-only. That is
    compatible, and it is noted in the files concerned.
  - Arlet Ottens' 6502 core has a permissive notice.
- **A hardware comparison exists:** the owner's TRX64-Ultimate-Kawari core (`trx64uk.cor`) runs
  the same RTL configuration on the C64 Ultimate, and has run Randy's programs and Impossible
  Mission Kawari. Owner-run comparisons against it are possible; for a detail, the RTL decides.

## 3. Scope

Everything in §1. Out of scope only by a decision in §5. No part is left silently: each item of
the inventory's §11.1 (A–N) is built or decided against here.

## 4. Architecture, as proposed

- **Kawari is a VIC option:** a machine setting, default off. Off means today's 6569/6567,
  bit-identical. On means a Kawari that is locked until a program unlocks it.
- **Kawari's state lives beside `VicII`, not in it:** VRAM, registers, overlay, EEPROM and the
  co-processor. A warm reset rebuilds the VIC (`lib.rs:1636`), but Kawari keeps VRAM, the unlock
  and the co-processor, as the RTL does. HIRES_RESET clears only the hires mode, the bases and the
  cursor.
- **Pixel path:** 16 pixels per cycle when Kawari is on, as the fork draws it. Legacy pixels are
  doubled, and the hires buffer overrides them. The frame buffer becomes 1040 wide (65×16), the
  canvas 768 (§5.3).
- **Palette:** a runtime RGB palette, looked up per pixel (§5.4); the frame carries RGB where
  Kawari is on. With Kawari off it is today's fixed palette.
- **The co-processor is its own 6502 instance,** like the drive CPUs. It is clocked at the RTL's
  ratio and synchronised at every Kawari register, port or engine access.
- **The engines run cycle-stepped,** in the slots the RTL uses. DMA reads and writes C64 memory
  through the PLA view, in VIC slots.
- **Doors, API first:**
  - a monitor VRAM lens and a co-processor device;
  - the overlay in `io`;
  - the daemon/FFI/MCP calls;
  - the stream format version that carries width and palette;
  - checkpoints and the ring with VRAM.
  - The `.vsf` export drops Kawari, as VICE has no module for it.

## 5. Decisions (owner, 2026-12-27)

1. **Reference — DECIDED (owner, 2026-12-27):** the fork gives the structure and the names,
   because it patches the `viciisc` that TRX64 ported. Where the fork and the RTL differ, the
   behaviour follows the RTL; each such place is listed in the inventory's §6 and cited in the code.
2. **Which Kawari — DECIDED (owner, 2026-12-27):** upstream main 1.20, the Large board, the full
   build: 64K, hires, math, blitter, co-processor, enhanced sprites, configurable RGB and luma,
   EEPROM (with HIRES_RESET). This is the configuration of `trx64uk`, so the two compare one to
   one. It reports CAP $DF/$03 and version 1.20, as the board does, not the fork's values. The
   variant name ($90-$9F) is "TRX64" (owner, 2026-12-27): upstream forbids "main" for forks,
   programs test the CAP bits, and an updater does not take TRX64 for a board.
3. **Canvas width — DECIDED (owner, 2026-12-27): 768** with Kawari on (PAL 768×272, NTSC
   768×247): 2× today's 384 with the same border, as the board's doubled line shows it; not the
   fork's 704. The frame buffer is 1040 wide (65×16).
4. **Palette — DECIDED (owner, 2026-12-27):** the picture is the RGB output (RGB666, DVI/VGA).
   The colour is looked up per pixel, as the RTL does (follows from §5.1), so a palette write
   mid-line takes effect mid-line. Luma, phase, amplitude, black level and burst are stored, read
   back, masked and persisted exactly, but they do not change the picture: no composite model.
5. **Co-processor — DECIDED (owner, 2026-12-27):** a port of Arlet Ottens' state machine from the
   RTL's `cpu6502.v`, as its own 6502 instance beside the C64's CPU, as the drive CPUs are: exact
   cycles, RDY stalls (on engines and on the 6510's VRAM port accesses), the reset sequence with
   its three stack writes, the opcode aliases, and no reset by a C64 reset. The VICE fork supplies
   only the registers ($20-$2B) and the wiring. Arlet's notice is permissive.
6. **Flash — DECIDED (owner, 2026-12-27): in.** `$D034` in full:
   - the "SPI" unlock and the bit-bang path to both chips: the settings EEPROM (M95160) and the
     2 MiB SPI flash (W25Q16);
   - the bulk transfer between flash and VRAM, in the RTL's blocks: 16 pages of 256 bytes = 4 KiB
     (`H/common.vh` `FLASH_PAGE_RANGE 3:0` in every build; its comments and `FLASH_WRITE`'s say 16 KiB,
     the code does not);
   - the busy, verify and lock bits.

   How:
   - The flash reuses TRX64's SPI flash device (`spi_flash.rs`, the GMod4's, ported from VICE's
     `spi-flash.c`), with W25Q16 as a further type and the commands the RTL and the updater need.
   - Both images persist like a cartridge's flash and EEPROM. Owner, 2026-12-27: with no file
     bound they live at a fixed place, `~/.trx64/kawari/eeprom.bin` and `flash.bin` (next to
     `~/.trx64/roms`), so Kawari's settings survive a restart as on the board; an explicit bind
     wins, and a sandbox writes only scratch copies.
   - An updater runs as on a board; what it writes changes nothing but the image.
   - Owner, 2026-12-27: Kawari goes into the dump whole. A checkpoint carries the registers,
     the VRAM, the co-processor, the EEPROM and the flash image (`kawariFlash`, pooled by the
     ring like a cartridge's flash, so an unchanged image is one copy). A restore writes a
     changed image back to the flash file. VICE's `.vsf` has no Kawari module and leaves it out.
7. **Turbo registers — DECIDED (owner, 2026-12-27): one dispatcher.**
   - **Where:** one place in TRX64 decodes `$D02F-$D03F` (every mirror in `$D000-$D3FF`) and
     `$D07A/$D07B` and decides who answers each access.
   - **Kawari unlocked:** Kawari owns them all.
   - **Kawari locked:** the active speed profile's registers answer (U64: `$D030`, `$D031`, the
     `$D03C` SCPU detect, `$D07A/B`; C128: `$D02F/$D030`), each only when its own switch is on.
   - **`$D03F` writes:** they always reach Kawari's sequence detector, so the unlock ("VIC2", a
     sequence, not one value) gets through in every profile.
   - **Same rule as `trx64uk`:** PORT.md patch 29 there, `c64_turbo.v` `kw_ext`.
   - **Tests:** Kawari's `ball.prg` (`inc $D03C`) and the U64/C128 turbo gates.

8. **Version pin — DECIDED (owner, 2026-12-27, with §5.2):** upstream `914f725` and the fork
   `3a77c9f`. A later upstream change is a new decision, not a silent drift.
9. **A saved chip model TRX64 cannot run — DECIDED (owner, 2026-12-27):** at Kawari power-on
   the EEPROM's saved chip (`$1F`) selects the machine's model, as on the board. When that model
   cannot run in this build (6567R56A, `c64-old-ntsc`, always; 6569R1, `c64-old-pal`, when its
   ROM set is missing), Kawari switches on anyway: the machine keeps its model, Kawari runs the
   chip the model's VIC maps to, the EEPROM keeps the saved value, and every status door names
   the chip the EEPROM asked for (`chip_wanted`). A machine on a row that is none of the four
   chips (C64C, PAL-N) keeps its model the same way. **Not built, by this decision:** the
   6567R56A model itself (64 cycles per line, the old light-pen IRQ, the old luminances). It is
   a VIC model of its own, missing without Kawari too, and gets its own spec if wanted.
10. **The monitor — DECIDED (owner, 2026-12-27): the full program for the co-processor.**
    `device coproc` becomes a debug target like the C64 CPU (the drives stay read-inspect):
    - `r` reads and sets its registers; a set lands at a co-processor instruction boundary.
    - `z`, `n`, `ret`, `until`, `sd`: the machine runs (the C64 and all that is clocked with
      it) until the co-processor reaches its next instruction, steps over a JSR, returns, or
      reaches the address. A co-processor in reset or held refuses by name.
    - `bk` and `obs … when exec|load|store` on the co-processor's PC and bus, with conditions
      on its registers and every action (`break`, `log`, `mark`, `cmd`, `trace`).
    - VRAM watchpoints from every source (`obs … when load|store vram …`): the C64's ports,
      the copy, fill, DMA and blitter engines, the co-processor, the bulk flash, and for a load
      the VIC's own fetch; the stop and the log name the source.
    - `d`, `df`, `sd` decode as Arlet's core executes, undocumented opcodes included, from the
      core's own decode.
    - `a`, `asm`, `asm-file` assemble into the co-processor's space.
    - `flow`, `focus`, `sf`, `nf`, `bt` for its IRQ, NMI and stack; `chis` from a live history
      ring; a `kawari-coproc` trace domain; `whowrote vram <addr>`.
    - The VIC tools see Kawari: `vic/inspect`, `vic/line_trace`, `vic/frame_map` and the origin
      join work in the 768-wide frame and the hires modes with their VRAM addresses; `screen`
      and `bitmap` read the hires text and bitmap modes.

    **Built (branch `spec-927-mon`):** every bullet above but the VIC tools. The core freezes
    the co-processor at its instruction boundary (`kawari/debug.rs`: a goal, an exec table,
    bus and VRAM watch tables, a step record) and the run returns at the end of the C64
    instruction (`RunStop::Coproc`); the clocks it did not take are replayed before it goes
    on. Deviation of the replay: a VRAM byte another master changed in the frozen window is
    read at its new value, and the bulk flash engine reads its own address there. Watch
    conditions see the registers of whoever made the access (the co-processor's for its own,
    the C64's for its port and the engines it started). Trace op `0x38` KAWARI_CPU_STEP
    (CPU_STEP's layout, the C64 clock) carries the `kawari-coproc` domain; its rows have
    their own channel (`kawari_pc`) and stay out of the `instructions` view. **Open:** `rstep`
    for the co-processor (with the known gap that reverse-step does not restore Kawari's
    register state) — the owner decides; until then it refuses on `device coproc`. C64RE's
    `.c64retrace` reader does not know op `0x38` yet.

## 6. Build order, as proposed (each step complete, with its tests)

1. Switch, state, unlock, the register file, math, ports with their timing, the overlay, IRQ
   bit 4, turbo precedence and reset semantics, with the monitor lens and `io`.
2. Checkpoint and ring carry Kawari, so nothing after this step can lose VRAM in a rewind.
3. Copy/fill, blitter, DMA in VIC slots.
4. The wide frame path through every consumer, with legacy pixels doubled. Proof: a locked
   Kawari leaves today's picture unchanged, on the 6-game set and the VIC corpus, before any
   hires pixel exists.
5. Hires fetch and badline gate, modes 0–4, cursor, hires collisions.
6. Runtime palette and lumas.
7. Enhanced multicolour and enhanced sprites.
8. Co-processor.
9. EEPROM, persist, `$D034` with the SPI flash.
10. The oracle runs, last: they are the heavy CPU work the owner wants at the end.

## 7. Tests and oracles

- **Randy's test programs** (upstream `disks/util/tests/`, cc65): regtest, mathtest, copyfill,
  dma, blitter, coproc, hires, enhspr, caps, reactivate, sprcoll. They print PASS/FAIL, and that
  is scraped. Built from source in the test, not committed as binaries unless their licence
  allows it.
- **The fork's** `tests/kawari-raster-palette`, with its reference PNGs, for per-line palettes.
- **Demos and utilities** (`disks/demo/`, `disks/util/` with the 80-column driver) as real flows.
  So is Impossible Mission Kawari, the owner's own copy, never in the repo.
- **A locked Kawari equals today's VIC:** the 6-game screenshot set and the existing VIC gates,
  unchanged.
- **Owner-run comparisons** against `trx64uk` on the C64 Ultimate, where a detail is in doubt.

## 8. Acceptance

A program that unlocks Kawari runs as on a board: Randy's test programs pass, the demos and the
80-column utility show their pictures through every client, the co-processor runs its test, and
settings persist across a power cycle. A program that does not unlock it sees no change. Each
part listed in §3 is built or was decided against in §5.
