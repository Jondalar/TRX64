# trx64-cli — cross-platform TUI cockpit + emulator window

A single Rust binary that drives the TRX64 C64 runtime **in-process**: a terminal
**cockpit** (ratatui) for control + debugging, and an optional native **emulator
window** (winit + cpal) to play and watch the live machine. No daemon, no WebSocket, no
FFI — it links the runtime library and calls it directly. One machine, shared by the
cockpit, the per-frame pump, and the window.

It runs on macOS, Linux and Windows (x86_64 and arm64).

---

## Quick start

```bash
# the TUI cockpit (default)
cargo run -p trx64-cli --release

# cockpit + the emulator window at launch
cargo run -p trx64-cli --release -- --window

# an NTSC C64 (`--model c64-ntsc`; also c64-paln) — cockpit, mon, boot and sandbox alike
cargo run -p trx64-cli --release -- --video ntsc --window

# with a Kawari VIC-II on (the cockpit, mon and boot); its EEPROM and flash live in
# ~/.trx64/kawari/eeprom.bin and flash.bin unless bound with --kawari-eeprom / --kawari-flash
cargo run -p trx64-cli --release -- --kawari --window

# one-shot: run a single command, print, exit (scripting / CI)
cargo run -p trx64-cli --release -- mon "d c000"

# static disasm of a PRG / raw image — machine-free, no ROMs
cargo run -p trx64-cli --release -- disasm game.prg
cargo run -p trx64-cli --release -- disasm dump.bin --load-address '$c000' --count 32 --json
```

The other subcommands each build a machine of their own in this process — no daemon, no
shared session:

| subcommand | what it does |
|---|---|
| `sandbox` | load bytes (`--load`, `--load-hex`, `--seed <.c64re>`), call a routine at `--entry` to its return or a `--sentinel`, harvest RAM (`--harvest`); `--batch` runs many |
| `boot` | boot a disk or cart (`--disk`), type into it (`--type`), run `--cycles`, write a `.c64re` (`--dump`) |
| `diff` | component diff of two `.c64re` snapshots (`--exclude`, `--component`, `--lane`, `--preset`) |
| `convert-vsf` | a VICE `.vsf` snapshot into a `.c64re` |
| `convert-c64re` | a `.c64re` into a `.vsf` VICE x64sc loads |

`--rom-dir <dir>` overrides the ROM directory (KERNAL/BASIC/CHARGEN + 1541; optionally the 1581, 1571 and 1570 DOS: `dos1581-318045-02.bin`, `dos1571-310654-05.bin`, `dos1570-315090-01.bin`). Without it,
these are tried in order — the same list, in the same order, as the daemon uses:

1. `$C64RE_ROOT/resources/roms`
2. `roms/` next to the executable — the self-contained handout layout
3. **`~/.trx64/roms`** — the set that survives a package upgrade
4. `roms/` in the working directory

Number 3 matters for a package-managed install: under Homebrew the binary lives in the
Cellar, so a `roms/` folder beside it is deleted by the next `brew upgrade`. To make that
painless, a handout folder **seeds** `~/.trx64/roms` on its first run — once, never
overwriting an existing set, and it prints a line saying it did. Afterwards every TRX64
binary on the machine finds ROMs with no configuration. The handout copy still wins over
the seeded one, so a set you place next to a binary is never shadowed by an older copy.

The machine is **powered on and running** at startup — a real C64 boots when switched
on. `/pause` freezes it; `/run` resumes.

---

## Install — run it as `trx64cli`

The binary is named **`trx64cli`** (no dash). Three ways to get it, all platforms:

```bash
brew install jondalar/trx64/trx64
```

**Prebuilt** — [Releases](https://github.com/Jondalar/TRX64/releases), macOS,
Linux and Windows (x86_64 and arm64). Unpack and put `trx64cli` on your `PATH`.

**From source** — `cargo install --path crates/trx64-cli` builds in release mode and drops
it into `~/.cargo/bin` (`%USERPROFILE%\.cargo\bin\trx64cli.exe` on Windows), which rustup
already put on your `PATH`.

> **ROMs are not bundled.** `trx64cli` needs `resources/roms` (KERNAL/BASIC/CHARGEN +
> 1541; a drive switched to a 1581, 1571 or 1570 also needs its own DOS file) — Commodore IP, never shipped in the binary or a release. Install them separately
> (the ROM script) and point `--rom-dir` at them (or keep them under
> `$C64RE_ROOT/resources/roms`).

---

## Three namespaces: bash for the emulator

The command line has three namespaces, picked by the first character:

| You type | Goes to |
|---|---|
| a **bare line** (`d c000`, `r`, `bk e000`, `g`, `trace on`, `whowrote d020`) | the **monitor** — the full VICE superset |
| a **`/`-prefixed** line (`/run`, `/mount disk.d64`, `/reset`) | a **VM / machine command** |
| a **`!`-prefixed** line (`!ls`, `!cd docs`, `!load "game.prg"`) | the **filesystem** — the monitor's file shell, re-prefixed |

The monitor is the surface you live in, so it's frictionless (no prefix). Machine and
meta commands are `/`-namespaced — discoverable (`/help`) and collision-free. The
filesystem verbs sit behind `!`, like a coding tool's shell escape.

> **`!` is a cockpit routing layer only.** The FS verbs (`pwd cd ls dir mkdir rmdir
> load save bload bsave`) live in the shared monitor and stay **bare-callable**
> everywhere else (WebSocket, C64RE `runtime_monitor`). In *this cockpit* a bare FS
> verb prints a one-line nudge to the `!` form, so `/`, `!`, and bare read cleanly.

### `/`-commands

| command | action |
|---|---|
| `/power on` · `/power off` | cold boot / halt + reset to powered-off |
| `/reset [cold\|warm]` | power-cycle (fresh DRAM) / RESET line (RAM kept) — boots + runs |
| `/run` | resume free-running |
| `/run <prg>` | load + autostart a `.prg` |
| `/pause` · `/step` | freeze / single-step one instruction |
| `/mount <path>` · `/eject [cart\|disk\|<unit>]` (`/umount`) | insert a `.d64`/`.g64`/`.d81` (disk swaps live), a `.crt` (cold-boots), a `.prg` or a `.c64re` — the type is read from the file's content / eject the cart, the disk at unit 8, or the disk at `<unit>`; bare: whatever is in, cart first |
| `/folder attach <unit> <path> [ultimate\|vice\|sd2iec] [ro] [boot=<file>] [open_us=<N>] [sector_us=<N>]` · `/folder detach <unit>` | put a host folder (or, with `sd2iec`, an SD2IEC: a folder of `.d64`/`.d81` images or one image, read-only) on the bus at unit 8-11, or take it off; a powered drive at that unit refuses, so `/drivepower 8 off` first; a relative path resolves against `!cd`; bare `/folder [unit]` shows the folder devices |
| `/load <prg>` | load a `.prg` into RAM (no run) |
| `/warp on\|off` | 8× / real-time pacing (the model's frame rate) |
| `/kawari [on\|off]` | the Kawari VIC-II: its state, or switch it at the next frame boundary (never a power cycle); the window follows |
| `/joystick off\|port1\|port2` | route WASD+Space to the joystick (off = type) |
| `/window` | spawn the native emulator window |
| `/dump <path>` · `/restore <path>` (`/undump`) | write / load a `.c64re` snapshot |
| `/ringdump <path>` · `/ringload <path>` | write / load a `.c64rering` reverse-debug buffer |
| `/settings` | read-only status (pacing / warp / joystick / disk / cart) |
| `/help` · `/quit` | list commands / exit |

### `!`-commands (the filesystem)

The monitor's file shell, re-prefixed with `!`. Paths are rooted at the project dir.

| command | action |
|---|---|
| `!pwd` · `!cd [dir]` · `!ls` (`!dir`) `[dir]` | print / change / list (`!cd` no arg = project dir) |
| `!mkdir <dir>` · `!rmdir <dir>` | make (recursive) / remove an empty directory |
| `!load [vram] "<f>" [addr]` · `!save [vram] "<f>" <a1> <a2>` | PRG load into RAM / save a RAM range as a PRG; `vram` = the Kawari's video RAM |
| `!bload [vram] "<f>" <addr>` · `!bsave [vram] "<f>" <a1> <a2>` | raw binary load / save (no header); `vram` = the Kawari's video RAM |

Everything else (a bare line) is sent verbatim to the monitor — see
**[MONITOR.md](../../MONITOR.md)** for the full command reference (disassemble/dump/
assemble, breakpoints + observers, flow/backtrace, tracing, memory-map / taint /
swimlanes, and the reverse-debug verbs `rstep` / `whowrote` / `diff` / `chis` / crash
triage). Or run `help` (bare) in the cockpit for the live verb list.

### Media semantics (CRT ≠ Disk)

`/mount` and `/eject` behave like the real hardware — a disk swap and a cartridge
change are not the same event:

- **Disk mount** (`.d64`/`.g64`/`.d81`) swaps the medium only — **no reset, no
  power-cycle**. The floppy state and the running program survive, exactly like sliding
  a new disk into a live 1541.
- **CRT mount** (`.crt`) is a **power-cycle cold boot**: power off → insert → power on.
  Atomic, and the cockpit's run-state is reconciled so the machine visibly boots the
  cart (the pump resumes).
- **`/eject`** targets what's actually mounted (cart first, else disk). Ejecting a
  cartridge power-cycles (RAM wiped, like pulling a cart from a real C64); ejecting a
  disk just removes the medium.

---

## The cockpit

```
┌ CPU ───────────┐┌ MACHINE ───────┐┌ VIC ───────────┐
│ PC A X Y SP P  ││ run/pause warp ││ raster mode bg ││
└────────────────┘└────────────────┘└────────────────┘
┌ FLOW / VECTORS ────────────────────────────────────┐   IRQ/NMI vectors · stop reason
┌ OUTPUT / LOG ──────────────────────────────────────┐   command echoes + results
┌ command: > _ ──────────────────────────────────────┐
```

The panels refresh ~20 Hz from the live machine. The MACHINE panel shows RUNNING/PAUSED
(the host pump's authority), the pacing, and the cycle count.

### Cockpit UX

- **Mouse wheel** scrolls the OUTPUT/LOG pane. Any new output snaps back to the live
  tail; a `▲N` indicator in the title shows you're in scrollback.
- **↑ / ↓** walk the command history — persisted to `~/.trx64/history`, consecutive
  duplicates deduped, capped at ~2000 lines.
- **Tab** completes namespace-aware: `/`-verbs, `!`-verbs, or bare monitor verbs by
  prefix, and **paths** for any path argument (through quotes + spaces). A single match
  fills in (dir → trailing `/`, file → trailing space); an ambiguous prefix fills the
  longest common prefix and lists the candidates — path candidates **colored by
  filetype** (below).
- **← / → / Home / End** move the cursor; **Backspace / Delete** edit anywhere in the
  line (editing a recalled history line detaches it).
- **Readline muscles:** Ctrl-A (home), Ctrl-E (end), Ctrl-K (kill to end), Ctrl-U (kill
  to start), Ctrl-W (delete word before), Ctrl-L (clear the log).
- **Ctrl-C** clears a non-empty line (bash convention) or quits when the line is empty;
  **Ctrl-D** deletes forward, or quits on an empty line (EOF).

### Filetype colors (LS_COLORS-lite)

`!ls` output and Tab path-candidate lists are colored by type:

| color | filetypes |
|---|---|
| blue + bold | directories |
| yellow | `.crt` (cartridge) |
| cyan | `.d64` / `.g64` / `.d81` / `.p64` (disk image) |
| green | `.prg` / `.bin` (program / raw) |
| magenta | `.c64re` / `.c64retrace` / `.c64rering` (snapshot / trace / ring) |
| gray | `.asm` / `.tass` / `.md` / `.json` (source / text) |

---

## The emulator window (`--window` or `/window`)

A native window showing the live C64, on the same machine as the cockpit — **play in the
window, debug in the cockpit at the same time**.

- **Video** — the VIC framebuffer at the model's canvas (384×272 PAL, 384×247 NTSC), blitted
  at the model's frame rate (~50 Hz PAL, ~60 Hz NTSC). With a Kawari VIC-II on (`--kawari`,
  `/kawari on`) the frame is RGB and 768 pixels wide; the window keeps the picture's shape,
  opens at 768×544 either way, and when Kawari is switched it follows at once (its minimum
  becomes 768×544, so every one of the Kawari's pixels is shown). A `boot --render`
  screenshot is 768×544 PAL either way.
- **Audio** — the runtime's persistent reSID engine, drained per frame into a ring and
  played via cpal (pre-roll + governor, underrun = silence; mirrors the SwiftUI app's
  AudioOutput).
- **Keyboard** — **symbolic mapping**: printable keys map by the
  host-layout-resolved character (correct on QWERTZ etc. — no Y/Z swap, right
  punctuation); special keys map by physical position, the left edge as on the C64:

  | host key | C64 key |
  |---|---|
  | ESC | ← |
  | `^` (below ESC) | CTRL |
  | Tab | RUN/STOP |
  | Control | C= (the Commodore key, as in VICE) |
  | Shift left / right | SHIFT left / right |
  | Return · Backspace · Home | RETURN · DEL · CLR/HOME |
  | F1–F8 | F1–F8 (F2/F4/F6/F8 = SHIFT + F1/F3/F5/F7) |
  | arrow keys | the cursor keys (up/left = SHIFT + down/right) |

  Cmd is not mapped. RESTORE has no host key.
- **Joystick** — off by default (so WASD/Space type). `/joystick port1|port2` routes
  **WASD = directions, Space = fire** to that port; `/joystick off` returns them to the
  keyboard.

> The window and the cockpit are separate OS windows — only the focused one receives
> keys. Click the window to type into the C64, click the terminal to drive the cockpit.

---

## Run-state model

The host pump is the clock: a `/run`/`/pause` flag drives a per-frame loop that advances
the machine by **real wall-clock time** (so it runs at the model's true rate — PAL or NTSC
— and audio stays at 44100 Hz). Daemon-side run intents are reconciled automatically — `/mount` and the
monitor `g`/`x` continue both resume the machine. A **JAM/KIL** halts cleanly (PC frozen
at the opcode, the FLOW line shows the stop) instead of hanging, so you can then
`whowrote` / `rstep` / triage the crash.

---

## Architecture

`trx64-cli` links `trx64-daemon`'s `[lib]` target and calls `dispatch()` + the A/V-pull
helpers directly. The winit `EventLoop` owns the main thread (a macOS requirement); the
cockpit and the per-frame pump run on worker threads; audio runs on cpal's thread — all
sharing one `Arc<Mutex<State>>`.
