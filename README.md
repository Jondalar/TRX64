# TRX64

A headless, cycle-accurate Commodore 64 + 1541 / 1570 / 1571 / 1581 runtime in Rust.

**A daemon + API, N front ends.** Headless, API-first: every capability is a
JSON-RPC method, so a script or an LLM agent drives it as completely as a person does. One
machine per process, shared by every client connected to it.

Several user interfaces: **`trx64cli`**, a terminal cockpit with a native emulator
window that links the runtime in-process, and
**[C64RE](https://github.com/Jondalar/C64ReverseEngineeringMCP)**, a reverse-engineering
workbench in the browser.

Tested against multi-stage games, custom fastloaders and cartridges.

![The trx64cli cockpit and the emulator window](docs/img/cockpit.png)

*`trx64cli` — terminal cockpit, native emulator window, standalone.*

C64RE is the sibling project: capability lives here, meaning and memory live there. Either
works without the other.

![The C64RE workbench driving TRX64](docs/img/c64re-workbench.png)

*C64RE — embedded via WS in the browser, live CPU, VIC, SID, drive and cart panels.*

---

## Install

Binaries for macOS, Linux and Windows (x86_64, arm64):
**[Releases](https://github.com/Jondalar/TRX64/releases)** — archives hold `trx64cli`
and `trx64-daemon`. C64 ROMs are not included: put your own in `~/.trx64/roms`, or point
`trx64cli` at them with `--rom-dir`.

```sh
brew install jondalar/trx64/trx64
```

From source: `cargo build --release`. Builds natively (for Windows it uses MSVC).

**Versions** (pre-1.0). A **minor** version breaks something that worked: a wire method or
parameter removed or renamed, an answer a client reads changed in shape or meaning, a new
wire protocol epoch (`trx64-runtime/N`), `.c64re` snapshot compatibility, or the daemon's
command line changed incompatibly. A **patch** version adds and fixes: new methods, new
optional parameters, new fields in an answer, new command-line flags, and every fix.
Nothing that worked stops working in a patch.

---

## Capabilities

- **Rewind** — play the machine backwards, stop anywhere, run on. Each
  step restores registers, RAM, I/O and the medium
- **Reverse stepping** — `rstep` undoes the last instructions, byte-exact
- **`whowrote <addr>`** — PC, cycle, old → new
- **JAM triage** — crash PC → wild jump → stack corruptor
- **Observers** — watch an address for exec, read or write; condition, action
  Indirect addressing included: `sta ($fb),y`, `lda ($f0,x)`, `jmp ($5000)`
- **Traces** — CPU, drive, IEC and memory to a binary log; query as swimlanes, memory
  maps or data-flow taint
- **Marks & sandboxes** — name a point, jump back to it, branch, discard.
- **Cartridges** — generic 8K/16K/Ultimax, Ocean, Magic Desk, Magic Desk 16, Action Replay V5/V6,
  EasyFlash, EasyFlash 3, GMod2, GMod4, MegaByter, TwoMegabyter, C64MegaCart. Flash and EEPROM writes survive a reset
  and a snapshot round trip. The EasyFlash 3 has its eight slots, its mode register and its
  three buttons (`cart button menu|reset|special`). The Action Replay freezes a running program
  and returns to it (`cart button freeze`).
- **Disks** — `.d64` / `.g64`, 35 to 42 tracks, in a 1541, 1570 or 1571; `.d71` / `.g71`, both
  sides, in a 1571 (a 1570 is single-sided and refuses them); `.d81`, 80 to 83 tracks, in a 1581.
  Two drive positions, each a 1541, 1570, 1571 or 1581, chosen with the drive switched off. Drive-side
  writes reach the host file. Ejecting a disk from a 1541 darkens its write-protect sensor
  first, so the DOS sees the disk change as it does on the drive. The 1581 DOS
  (`dos1581-318045-02.bin`, or `1581.bin` / `1581.rom`) is not included; it is looked up in every ROM
  directory, not only the one the KERNAL came from, and a drive cannot become a 1581 without it
  (the refusal names the file and the directories searched). The 1571 and 1570 DOS
  (`dos1571-310654-05.bin`, `dos1570-315090-01.bin`) are looked up and refused the same way.
- **A folder on the bus** — a host directory as an IEC device at unit 8-11, beside the
  1541s, on the real serial lines (`device/folder_attach`). The stock KERNAL loads, saves
  and lists through it; memory commands are refused, so a program that still uploads
  drivecode stops visibly. The folder is a hard disk: never in a snapshot, never rewound.
  With `profile: "sd2iec"` it behaves on the wire like an SD2IEC, and opens D64/D81 images.
- **Expansion port** — REU (1700/1764/1750, oversized to 16 MB), GeoRAM, and the Ultimate
  Command Interface. Devices, not cartridges: several at once, and a host can lend its own RAM.
  On the Ultimate the REU answers at `$DF00-$DF1F` only, leaving `$DF20-$DFFF` to the sampler.
- **Machines** — `trx64-daemon --machine c64|u64|128`. `u64` is the Ultimate 64 / Elite II /
  C64 Ultimate: the turbo registers, and a CPU that really runs — at the speeds measured on a C64
  Ultimate (the menu's 48 and 64 MHz run 47× and 63× PHI2), with `$D031` bit 7 turning the badline
  stalls off, interrupts taken at the turbo clock, and I/O costing what it costs there (CIA and
  IO1/IO2 one bus cycle each, VIC/SID/colour RAM fast).
- **PAL, NTSC and the C64C** — `--model c64-pal|c64-ntsc|c64-paln|c64c-pal|c64c-ntsc` (or `--video pal|ntsc`). A C64 model
  is a row of `crates/trx64-core/models.toml`: the VIC-II and its cycle table, the frame, the
  clock, the mains the TOD counts, the ROMs. NTSC is the 6567R8 — 65 cycles × 263 lines at
  1 022 730 Hz, ~59.83 frames/s, a 384×247 picture whose bottom rows are raster lines 0–11.
  `model <row>` switches a running machine at the next frame; the program keeps its state and
  the standard it detected at boot. The C64C rows (`c64c-pal` 8565, `c64c-ntsc` 8562) run on the
  custom-IC glue logic: some VIC bank switches through `$DD00` take a cycle to settle, and every
  write to a colour register (`$D020`-`$D02E`) leaves a light-grey dot on the beam, even when it
  writes the value the register already holds. The first-revision rows need KERNAL rev1/rev2,
  which TRX64 does not have; they are listed and refused by name.
- **Kawari VIC-II** — `--kawari`, or `kawari on|off` at the next frame: the VIC-II replacement
  in full, as the large board with every feature. 64 KiB video RAM with its ports, copy, fill,
  DMA and blitter, the math unit, the hires modes (80 columns, 640×200, 640×200×4, 320×200×16,
  160×200×16), enhanced multicolour chars and sprites, an RGB palette applied per pixel, the
  6502 co-processor, the settings EEPROM and the 2 MiB flash (kept in `~/.trx64/kawari/`
  unless bound). Locked, it is the stock VIC-II. While it is on the picture is RGB and
  768 pixels wide. Dumps, the rewind ring and the VIC tools carry it, and the monitor debugs
  the co-processor like the C64 CPU (`device coproc`).
- **Shared sessions** — one machine, several clients, human and agent at once.
- **Snapshots** — `.c64re` full machine, `.c64rering` the reverse-debug buffers.

TRX64 includes reSID and DuckDB. The always-on reverse-debug rings cost ~92 MB at boot: ten
seconds of undo history on every C64 model, the faster NTSC clock included. `revdepth <s>`
rebuilds them to that depth throughout — ~158 MB at 10 seconds, ~945 MB at 60.

---

## Standalone: the CLI cockpit

Terminal cockpit plus a native window in modern TUI style.

```sh
trx64cli                      # cockpit
trx64cli --window             # cockpit + emulator window
trx64cli mon "d c000"         # one-shot, prints and exits
trx64cli disasm game.prg      # static disassembly, no machine, no ROMs
```

Three namespaces on one command line: 
`/` drives the machine
`!` the filesystem
bare line goes to the monitor 

```
/power on · /reset · /run · /pause · /warp on · /mount game.d64 · /window
F9 ◀| one frame back   F10 ◀◀ play back   F11 ⏸/▶   F12 |▶ one frame forward
```

Details: [`crates/trx64-cli/README.md`](crates/trx64-cli/README.md).

---

## Monitor commands

Superset based on VICE. Full reference: **[MONITOR.md](MONITOR.md)**;
`help` prints the live list.

| | |
|---|---|
| **Run** | `g [addr]` go · `z`/`n` step into/over · `until <addr>` · `ret` |
| **Memory** | `m`/`d`/`a` dump / disassemble / assemble · `>` write · `f` fill · `t` transfer · `h` hunt |
| **Bank lens** | `m io d000`, `m ram e000` — see what the CPU sees, or the RAM under it |
| **Breakpoints** | `bk` exec · `wa`/`ws` watch read/write · `obs` conditional observers |
| **CPU** | `r` registers · `chis` history · `bt` backtrace · `flow` IRQ/NMI focus |
| **Reverse** | `rstep` step back · `whowrote <addr>` · `chis` · `crash` triage |
| **Time** | `mark <name>` · `goto <name>` · `frame ±N` · `play back\|fwd` · `cadence` · `window <s>` |
| **State** | `dump`/`undump` `.c64re` · `ringdump`/`ringload` · `trace on\|off` |
| **Analysis** | `map` memory map · `taint` · `swimlane` · `diff <a> <b>` |
| **Drive** | `device drive8` then `r`/`m`/`d` — the drive's own 6502, 1541, 1570, 1571 or 1581 · `iec` every device on the bus · `folder [unit]` a folder device |
| **Expansion** | `reu` / `georam` the device decoded · `uci` the command interface · `turbo` the machine |

---

## Daemon & API

```sh
trx64-daemon --project <dir> --port 4312      # the machine runs; A/V goes to subscribed clients
trx64-daemon --machine u64 --reu 512          # an Ultimate with a 512 KiB REU
trx64-daemon --georam 512                     # GeoRAM instead — the port holds one device
trx64-daemon --machine u64 --speed-table u64  # the first Ultimate 64 (default: u64ii)
trx64-daemon --model c64-ntsc                 # an NTSC C64 (--video ntsc is the same)
trx64-daemon --idle-exit 600                  # end after 10 min with no request, A/V viewer or trace
trx64-daemon --scratch /tmp/run1              # never write a disk, cartridge or folder back: work on copies in that dir
```

`--scratch <dir>` is for a machine that is only there to try something: every medium it is
handed by a path, by any method and at any time (mount, swap, ingress, the monitor's `mount` and
`swapcrt`, a folder device, a snapshot's embedded disk), is opened from a copy in `<dir>`, and
every write — a `SAVE` to a disk, an EasyFlash flash write, eject, `media/persist`, the exit
work — goes into that copy. The machine reads its own writes back; the file you named is never
opened for writing. `session/state` reports `noWriteback` and `scratchDir`. The directory is
yours and is left in place when the daemon ends. Without the option the daemon writes back as
before.

JSON-RPC 2.0 over WebSocket. One machine per process, serving one project: `ping` names it,
and `project/set` moves the daemon to another one in place — media written back and ejected,
the machine cold-started, every client told (`project/changed`).
`vic/line_trace` answers, for a frozen inspect checkpoint, what the VIC and the CPU did on a
raster line cycle by cycle — replayed in a clone of the machine, never on the live one —
and `vic/frame_map` the whole frame: the cell grid, the stores to the VIC, the objects on the
screen with their memory, and the raster techniques the frame uses.

```json
{ "jsonrpc": "2.0", "id": 1, "method": "session/create", "params": { "model": "c64-pal" } }
```

`session/models` lists every model with whether it runs here and what it lacks;
`session/model { "name": "c64-ntsc" }` switches the running machine at the next frame
boundary. `session/state` says which machine it is: `model`, `videoStandard`, `chip`,
`cyclesPerLine`, `linesPerFrame`, `cyclesPerFrame`, `cpuHz`, `frameRate`. Snapshots and
checkpoints record the model, and restoring one puts the machine back on it.

A typical flow: `session/create` → `debug/run` → `monitor/exec` / `trace/*` / `vic/inspect`
→ `checkpoint/*` to scrub → `snapshot/dump` to persist.

**One way to run.** Every daemon free-runs from startup, with or without a client: one run
loop advances the machine, gated only on `running` and the pace, and does the per-frame work
(checkpoint anchors, recorder, observers, breakpoints, JAM stop) once per frame of machine
time, however a client chunks its calls. The A/V push is one more consumer of that loop —
frames and audio go out to the clients that subscribe, nothing more. A run may be given a stop:
`debug/run { "cycles": N, "pace": "warp", "wait": true }` stops on exactly the cycle N cycles
on (or at a breakpoint or watchpoint, or a JAM), and with `wait` the call returns when it has;
without `wait` the stop is pushed (`debug/paused`, `debug/breakpoint_hit`). `session/run
{ "cycles": N }` is the old name for the same run, as fast as possible. Power on, the resets, a
cartridge insert or eject, and a model or project switch run nothing: they leave the machine
at the reset vector (cycle 0 after a power cycle), running, so a breakpoint on `$FCE2` or on a
cartridge's cold start stops it there. There is no second kind of daemon: a sandbox is this
daemon, started for a purpose.

For embedding in the Apple universe, `trx64-ffi` exposes a typed uniffi library (Swift bindings):
both drive positions, 1541, 1570, 1571 or 1581, D71 and D81 media and folder devices included —
[`crates/trx64-ffi/API.md`](crates/trx64-ffi/API.md).

`runtime/swap_disk_and_continue` changes a disk the way a person does: eject, wait, insert,
wait, press the key the program asks for, and report whether the screen moved on.

**Embedding in Rust.** `trx64-core` is a library: build a `Machine`, feed it ROMs, run it. Beyond
media and input it has these places where a host plugs in its own hardware:

- **Drives** — two positions on the bus, each a 1541, 1570, 1571 or 1581 (`set_drive_type`, only while
  that drive is off), with their own power, reset and unit 8-11. `attach_folder` puts a host
  directory on the bus as a device of its own.
- **`IecDevice`** — your own line-level device on the serial bus (`attach_iec_device`, slots
  4-11). It is caught up to the exact cycle of every `$DD00` access, gets every ATN edge at its
  cycle, and keeps running while the C64 is held or in reset. The folder device is built on it.
- **`FdcController`** — your own disk controller in place of a 1581's WD1772
  (`attach_fdc_controller`, with the drive off), for hosts that keep the disk image themselves
  and serve it sector by sector. It sees the WD registers at the drive's cycle, side select and
  motor, and drives ready, disk change and write protect.

- **Paddles, the 1351 mouse, extra fire buttons** — `set_pot(port, x, y)` / `clear_pot(port)`:
  the byte the SID's POTX/POTY read for that control port. The SID answers the port CIA 1
  selects (`$DC00` bits 6/7) and takes a new value every 512 cycles, as the chip does. Nothing
  set reads `$FF`, an open line. Monitor `pot`; daemon `session/pot_set` / `session/pot_clear`.

A device or controller may keep its state out of snapshots; a snapshot then names what it
left out.

**Formats:** `.c64re` machine snapshot, `.c64rering` reverse-debug buffers, `.c64retrace`
trace log. VICE `.vsf` snapshots convert both ways (`trx64cli convert-vsf`, `convert-c64re`);
`.reu` images load with `--reu-image`.

### Environment switches

Everything below is read once, when a machine is built. Each defaults to ON and is turned off
with `0`, `off`, `false` or `no` — they exist to take a feature out of the hot path, or to put
the old behaviour back when something misbehaves.

| variable | default | what it does |
|---|---|---|
| `TRX64_CPUHISTORY` | on | The always-on reverse-debug rings: the last N instructions (`chis`) and the full-delta undo ring behind `reverse_step` / `who_wrote`. Off means both are inert — no recording, no reverse step, no ring dump. The per-frame checkpoint ring and its rewind transport are a different thing and stay. |
| `TRX64_REVERSE_SECONDS` | `10` | How deep those rings reach, in seconds of a 1 MHz machine. At turbo the same ring covers that many seconds of CPU time, so at 64 MHz it is about a sixtieth of the wall time. |
| `TRX64_TURBO_FASTPATH` | on | Above 1 MHz, instructions that neither advance the PHI2 clock nor touch anything but RAM run back to back inside one bus. No effect at 1 MHz. |
| `TRX64_BIND` | `127.0.0.1` | The address the daemon binds. `0.0.0.0` in the container image. |

---

## What to expect

This is my (dkl / Jondalar) personal emulator I developed for my own needs when
reverse engineering C64 games. You might need different features or things -
and you are invited to contribute code. Use issues here on GitHub please. PRs only to contributors,
please reach out if you want to send code.

I will not answer feature requests without sample code / structured requirements and I
have no capabilities to give real support.

---

## License

**GPL-3.0-or-later** — see [LICENSE](LICENSE). The emulation cores are a source-faithful
port of [VICE](https://vice-emu.sourceforge.io/) (GPL-2.0-or-later, used under "or later").
Credits in [THANKS.md](THANKS.md).

> At the request of Count Zero on behalf of the CSDb staff, any CSDb association has been
> removed. For TRX64 or C64RE, please reach out via GitHub.
