# Features

One line per feature, as of 0.14.14. Details: [`README.md`](../README.md), monitor:
[`MONITOR.md`](../MONITOR.md), Swift API: [`crates/trx64-ffi/API.md`](../crates/trx64-ffi/API.md).

## Machine

- C64 models as rows of `crates/trx64-core/models.toml`: PAL 6569, NTSC 6567R8, PAL-N 6572, C64C PAL 8565 and C64C NTSC 8562 (`--model c64-pal|c64-ntsc|c64-paln|c64c-pal|c64c-ntsc`, `--video pal|ntsc`).
- The C64C rows run: the 8565/8562 VIC-II with its grey dot (every write to `$D020`-`$D02E` puts one colour-15 pixel on the beam, a redundant write included; none on the 6569/6567) and the custom-IC glue logic (a `$DD00` bank switch such as bank 1 to 2 passes through bank 3 for one cycle; a bank-bit change through `DDRA` can hold the old bank a cycle). Its pending cycle rides checkpoints, `.c64re` dumps and VICE snapshots; the glue type is the model row's. First-revision rows are listed and refused by name (KERNAL rev1/rev2 missing).
- CIA 1 and CIA 2 ported from VICE's CIA core: the 6526 of the C64 rows (the 6526A is there for the C64C rows), its interrupt delay line, shift register and time-of-day clock on the model's mains; the keyboard matrix as VICE solves it, ghost keys included.
- `model <row>` / `session/model`: switch a running machine at the next frame boundary; snapshots and checkpoints record the model.
- `--machine c64|u64|128` (daemon): `u64` is the Ultimate 64, Elite II and C64 Ultimate: speed register at `$D031`, CPU to 63× PHI2 — the menu's 64 MHz, as measured (`--speed-table u64ii`, default) or 48 MHz (`u64`, first generation, unmeasured); 1 MHz for 2^22 PHI2 cycles (4.26 s) after a reset, as on the device.
- `$D031`: speed index in bits 0-3, bit 7 set = no badline stalls (at every speed, 1 MHz included). A program's write and a menu change (`Machine::set_u64_turbo`) set the same state; the later one wins. After a reset in "U64 Turbo Registers" mode `$D031` reads `$00` — 1 MHz with stalls — until one of them sets a speed; "Off" and "Manual" read `$FF` and run the menu speed.
- Under turbo, IRQ and NMI are taken by the 6502's own rule at the turbo clock (two CPU cycles, then the end of the instruction), the IRQ line arriving a quarter PHI2 cycle late as measured; CIA timers, TOD and the raster stay on PHI2.
- Turbo access costs as measured on a C64 Ultimate: RAM, ROM, VIC, SID and colour RAM at the turbo clock (a VIC/SID read or SID write needs two slots of the Ultimate's 64-slot grid, so it costs an extra CPU cycle at 63×, sometimes at 32-47×); CIA 1/2, IO1 and IO2 one PHI2 bus cycle each, IO1/IO2 issued earlier than a CIA, a write earlier than a read.
- `$D030`/`$D031` decode in every `$40` mirror; "TurboEnable Bit" mode (`$D030` loads the menu speed or 1 MHz); `$D07A`/`$D07B` (and `$D0FA`/`$D0FB`) switch to 1 MHz / the menu speed; `$D0BC` (and `$D03C`/`$D07C`/`$D0FC`) reads `$01` with SuperCPU Detect. Any change to the Ultimate's settings (`set_u64_turbo`, a model switch) re-applies the menu speed, and in TurboEnable mode sets the enable bit.
- The turbo state rides in `.c64re` dumps and the checkpoint ring; an older `u64` dump restores as a reset leaves it, with a note.
- `128`: the VIC-IIe `$D02F`/`$D030` pair with VICE's read-back masks, for turbo probes.
- Power on/off, cold and warm reset (`/power`, `/reset cold|warm`, `session/power`, `session/reset`).
- Pacing: realtime at the model's frame rate, warp (8×), fixed ratio (`/warp`, `session/set_pacing`).
- One machine per process, shared by every client; `project/set` moves the daemon to another project.

## Video

- VIC-II per cycle, ported from VICE x64sc; colodore palette.
- Canvas 384×272 PAL, 384×247 NTSC; PNG screenshots (`session/screenshot`).
- Colour registers (`$D020`-`$D02E`: border, background, multicolour, sprite colours) change per VIC pixel under U64 turbo, sampled once per pixel on the grid measured on a C64 Ultimate.
- Native window (`trx64cli --window`, `/window`), aspect-locked resizing.
- Kawari VIC-II (`--kawari`, `kawari on|off`, switched at a frame boundary): 64 KiB video RAM, ports, copy/fill/DMA/blitter, math, hires modes, enhanced MC chars and sprites, RGB palette per pixel, the 6502 co-processor, EEPROM and 2 MiB flash in `~/.trx64/kawari/`; the picture is RGB, 768 wide, while it is on.
- `vic/inspect`, `vic/line_trace` (one raster line cycle by cycle, replayed in a clone), `vic/frame_map`. With a Kawari they work in the 768-wide frame: a pixel of a hires mode names the VRAM bytes that drew it and its RGB, the line trace shows the hires fetches with their VRAM addresses, the hires badline and the DMA slots, the frame map the hires pictures with their VRAM ranges.
- `bitmap` renders a RAM range as hires, charset or sprites; `bitmap vram` reads Kawari's video RAM, with Kawari's 640×200, 640×200×4, 320×200×16 and 160×200×16 layouts. `screen` decodes Kawari's 80×25 text from VRAM.

## Sound

- reSID, 6581, mono 44.1 kHz: in the window (cpal), on the WebSocket stream, and pulled over the FFI.
- `audio/export`: a stretch of SID output to WAV.
- Several SIDs through an address decode table (`set_sid_map`, Rust API); the daemon, window and FFI play the first one.

## Cartridges

- 12 CRT hardware types: generic 8K/16K/Ultimax, Ocean, Magic Desk, Magic Desk 16, Action Replay, EasyFlash, EasyFlash 3, GMod2, GMod4, MegaByter, TwoMegabyter, C64MegaCart.
- Action Replay V5 and V6 (CRT type 1, mnemonic `ar`; the same board as V4.2): four 8 KB ROM banks and 8 KB RAM, as `.crt` or as a 32 KB `.bin` (mounted with `cart_type` `ar`). It boots in bank 0 as an 8K cartridge into its own start-up screen. The `$DE00` register sets GAME, EXROM, the bank, RAM in place of ROM at `$8000-$9FFF` and in the `$DF00` page, the kill bit and the freeze release; a read of `$DE00` rewrites the register with the byte on the bus, as the hardware does. The freeze button is `cart button freeze [cycle]` in the monitor, the `cart/button` call and `cartButton` in the Swift API: on the cycle of the press (or on `cycle`, held until the clock gets there) the cartridge pulls NMI and when the CPU takes the NMI (after its stack pushes, before the vector fetch) switches to Ultimax with its RAM at `$8000`, so the NMI vector comes out of its ROM and the freezer menu runs; writing the register with bit 6 lets NMI go and the program resumes where it stopped. The same press at the same cycle is the same run. Unlike VICE, which switches three cycles after the NMI whatever the CPU is doing, the switch waits for the CPU to take the NMI, so the instruction in flight always completes against the normal map, in BASIC or KERNAL code too (VICE's way broke about one press in thirty on a BASIC loop). A monitor peek or a state read never fires the read side effect. Registers, the freeze state and the 8 KB cartridge RAM are part of a checkpoint and of a `.c64re` dump; the RAM is never written back into the `.crt`. The cart status carries a `freezer` object (`active`, `register`, `mode`, `ram`, `nmi`, `frozen`, `pendingFreezeAt`). Not emulated: Action Replay MK1 to MK4, Retro Replay, Final Cartridge III.
- GMod4: CRT type 91, an unofficial number. VICE 3.11 uses 87, the earlier number, for Magic Desk Plus; an older GMod4 `.crt` with 87 still loads (told apart by EXROM / GAME), a Magic Desk Plus one is refused. The CRT revision selects the hardware: 0 is the first generation (4, 8 or 16 MiB), 1 is the 2026 hardware with two bank contexts (`cartconv -s 1`). For a raw `.bin`: `--cart-type gmod4` or `gmod4-rev1`.
- EasyFlash 3 (CRT type 90, mnemonic `ef3`): one 8 MB MX29LV640EB with eight slots of 64 banks, selected with `$DE01`; the cartridge lines and boot flag from `$DE02`; the 256-byte IO2 RAM; the version register at `$DE08`; the mode register at `$DE0F` for EasyFlash with and without a reset and for off. The three buttons — Menu, Reset, Special — are `cart button <menu|reset|special>` in the monitor, the `cart/button` call and `cartButton` in the Swift API; a cartridge without buttons refuses by name. The chip has its 8 KB boot blocks and its 64 KB sectors, answers the status polling of a program or erase in progress, and runs the EF3's own EAPI driver unchanged. KERNAL, AR/RR/NP, SS5 and C128 modes are not emulated: a program that selects one gets the cartridge switched off, and the cart status says so (`ef3Mode.notEmulated`). USB reads as no data, not ready.
- Protovision MegaByter (CRT type 86): MX29F800CB bottom-boot sectors. A sector erase clears banks 0-1, bank 2, bank 3, banks 4-7, or 8 banks from bank 8 on.
- Protovision TwoMegabyter (CRT type 89, mnemonic `twomegabyter` / `tmb`): 2 MiB MX29F016 flash in 128 banks of 16 KB (ROML and ROMH). `$DE00` selects the bank, `$DE02` the mode (0 = 16K, 1 = Ultimax, 2 = 8K, 3 = off), decoded on address bit 1; both power up as 0, and reads of `$DE00-$DFFF` are open bus. The chip answers autoselect (`$C2`/`$AD`), program, sector erase (32 sectors of 64 KB) and chip erase, written through ROML and, in Ultimax, through ROMH at `$E000`. Raw `.bin` images are 16 KB per bank.
- C64MegaCart (CRT type 88): M29F160FT top-boot sectors. A sector erase clears 8 banks up to bank 247, then banks 248-251, bank 252, bank 253, or banks 254-255.
- Type 232: a 4 MB EasyFlash for development, TRX64 only.
- Flash writes (EasyFlash, EasyFlash 3, GMod2, MegaByter, TwoMegabyter, C64MegaCart, GMod4 SPI) and the GMod2 EEPROM survive reset and snapshots.
- Written flash goes back into the file it came from (`savecrt`, eject, automatic save): a `.crt` keeps its CHIP packets and gets new ones for new banks, a raw `.bin` stays a raw `.bin` (an EasyFlash 3 one becomes a `.crt`). A GMod2 `.crt` holds the EEPROM in a CHIP packet at `$DE00`; a GMod2 `.bin` holds the flash only.
- `savecrt` writes the flash back to the `.crt` (an EasyFlash or TwoMegabyter bank programmed at runtime that the file had no CHIP packet for is appended as a new packet); `swapcrt` swaps the image with no reset. Mounting power-cycles, ejecting cold-resets.
- Raw `.bin` images in the sandbox (`sandbox --cart --cart-type`).
- REU 1700/1764/1750 and oversized up to 16 MB (`--reu`), GeoRAM (`--georam`), preload with `--reu-image`. On `--machine u64` the REU answers at `$DF00-$DF1F` only, as on the Ultimate; elsewhere its registers repeat up to `$DFFF` like a 17xx.
- Ultimate Command Interface on the `u64` machine (`uci`).

## Drives and IEC

- 1541 with its own 6502, VIAs and GCR rotation ported from VICE; `.d64` 35-42 tracks with or without error bytes, `.g64`.
- 1581 with a 2 MHz 6502, 8520 CIA and WD1772 with an MFM surface; `.d81` 80-83 tracks. The 1581 DOS ROM is not included; it is looked up in every ROM directory, and a position cannot become a 1581, or power on as one, without it (the error names the file and the directories).
- 1570 and 1571 with their own 6502, two VIAs, CIA 6526 and WD1770 ported from VICE: 2 MHz (VIA1 PA5), side select (PA2), the track-0 sensor and the fast-serial direction (PA1); `.d71` (70 tracks, with or without error bytes) and `.g71`, both sides, written back like a D64/G64; a `.d64`/`.g64` runs in 1541 mode. A 1570 is the single-sided board with its own DOS and refuses a D71/G71. The 1571 DOS (`dos1571-310654-05.bin`) and the 1570 DOS (`dos1570-315090-01.bin`) are not included; they are looked up in every ROM directory like the 1581's. Checkpoints carry the board, its side, clock and all 168 half-track slots. The C64 side of burst (a C128) and the 1571CR are not modelled.
- Two drive positions, A at unit 8 and B off at 9; each a 1541, 1570, 1571 or 1581, type changed only while off (`session/drive_type`).
- Per drive: power, reset pulse or held reset, stopped clock, unit jumpers 8-11 (`drivepower`, `session/drive_*`).
- Disk writes go back to the host file (`.d64`, `.g64`, `.d71`, `.g71`, `.d81`); media type read from file content.
- Disk swap live, no reset (`/mount`, `media/swap`, `eject <unit>`); a 1541 eject darkens the write-protect sensor, so the DOS sees the disk change.
- `runtime/swap_disk_and_continue`: eject, settle, insert, type the confirm key, compare screens.
- Host folder as an IEC device at unit 8-11 (`device/folder_attach`): LOAD, SAVE, directory, subdirectories, scratch, rename, read-only option.
- The folder device refuses `M-W`/`M-E`/`M-R`, block commands, `U1`/`U2`; Ultimate or VICE bus timing.
- SD2IEC at unit 8-11 (`device/folder_attach` with `profile: "sd2iec"`, or `/folder attach 9 <path> sd2iec` in `trx64cli`): the standard serial protocol as sd2iec's `iec.c` (2013 mirror) does it, waits without timeout included. `path` is a folder whose `.d64`/`.d81` files open with `CD:name` and close with `CD:←`, or one image; images are read-only. `open_us` (10000) and `sector_us` (1000) are the card's times, assumed, not measured. A C64 with a JiffyDOS KERNAL loads, lists and saves through it: the probe is answered and the data bytes then go over JiffyDOS's byte protocol, LOAD included (a `device/folder_event` reports the switch). No other fast loader.

## Input

- Host keyboard mapped by character; ESC = ←, `^` = CTRL, Tab = RUN/STOP, host Control = C=, F2/F4/F6/F8 = SHIFT + F1/F3/F5/F7; Cmd and RESTORE not mapped.
- Joysticks on both ports (`/joystick port1|port2`: WASD + Space; `session/joystick_set`).
- POT lines for paddles, the 1351 mouse and extra fire buttons: the host sets the byte (`pot`, `session/pot_set`, `session/pot_clear`, `set_pot`).
- Typed text and held keys (`session/type`, `session/key_down`, `key_up`).

## Time machine

- `.c64re` full machine snapshots (`dump`, `undump`, `snapshot/*`) in the C64 Ultimate's format: its chip block, RAM, colour RAM, the cartridge once as it stands at the freeze (flash the game has written included), drive A and the GMod2 EEPROM, plus a TRX64 section with the rest (SID, VIC internals, both drives with their disks, the REU, the folder devices), so a TRX64 file comes back exactly, a disk or a flash cartridge stands in the file with no outside path, and a CRT write-back keeps its packet layout. The files the C64 Ultimate writes load too, into a fresh machine: CPU, CIAs, VIC registers, RAM, cartridge and flash come in, the SID starts silent, a disk image or `.crt` the file names is looked for as named and then by name beside the file (a disk is mounted write-protected when the file says so, never written back), drive A's RAM, 6502 registers and VIAs come in over the image, and the answer carries a report of what came in, what only roughly and what the board's file does not hold (the SID, the VIC's internals, the drive head position). Files of the earlier format (gzipped JSON) still load.
- VICE `.vsf` in and out (`trx64cli convert-vsf`, `convert-c64re`, `vsf/load`, `vsf/save`).
- Checkpoint ring of full machine states, 60 s default (`cadence`, `window`); rewind transport (`play back|fwd`, `frame ±N`, `goto`, F9-F12).
- Marks: named, pinned points that survive cutting the future (`mark`, `marks`, `goto <name>`).
- Always-on reverse ring, 10 s default (`rstep`, `whowrote`, `chis`, `revdepth`); `ringdump`/`ringload` carry it with its marks as a `.c64rering`.
- Checkpoint diffs (`diff`, `trx64cli diff`), sandbox runs (`sandbox/run`, `sandbox/runMany` — patches plus timed inputs, each run on a machine of its own, with the RAM it wrote next to its I/O; `trx64cli sandbox`), overlays (`runtime/overlay_run` — RAM patches, or a byte in any bank of any banked cartridge, flash or ROM, without programming the flash; the next anchor restore takes the patch back), scenarios (`runtime/scenario_*`, `batch/*`).

## Debugging

- Monitor based on VICE, same verbs in the cockpit, over WebSocket and through the FFI (`monitor/exec`).
- Bank lens `cpu|ram|rom|io|cart|vram` on `m`/`d`; `device drive<unit>` reads a drive CPU; `device coproc` debugs the Kawari co-processor (registers, step, breakpoints, observers, history, trace domain `kawari-coproc`); `obs … vram` watches the Kawari video RAM from every source.
- Breakpoints (`bk`), observers on exec, load or store with conditions and actions (`obs`).
- Step into, over, until, return (until and step over end at the caller's cycle budget and report cycles and instructions); flow focus on main, IRQ, NMI or BRK (`focus`, `sf`, `nf`, `flow`, `bt`); JAM auto-break with `triage`, `traprules`.
- Traces of CPU, drive CPU, IEC, VIC, memory, drive mechanism and cartridge reads to `.c64retrace`, indexed into DuckDB (`trace`, `tracedb`, `traceindex`); stack pulls are data reads like any other; the drive's block reads carry both clocks and the header/data split, credited to the sector under the head. Each capture names the media it ran on by sha256 — the cartridge (with its CRT hardware type, bank count and header name) and the disk in each drive — in its header, and records a disk going in or out at its cycle; a cartridge change is a power cycle, so a capture ends there and says so (`trace_media` in the index). `session/state` reports the same hashes.
- `tracering` builds a trace after the fact from the reverse ring; `map`, `taint`, `swimlane` analyse a trace.
- Bus and device reports: `iec`, `io`, `drive`, `cart`, `folder`, `pot`, `reu`, `georam`, `uci`, `turbo`.
- `trx64cli disasm`: static disassembly of a PRG or raw image, no ROMs.

## Embedding

- `trx64-daemon`: JSON-RPC 2.0 over WebSocket (`--port`, `--bind`), binary video and audio frames to subscribed clients; the machine free-runs from startup whether or not anyone is attached, and `debug/run {cycles, pace, wait}` is the one bounded run; `--idle-exit <s>` ends an unused daemon (no request, no A/V subscriber, no recording trace), persisting its media first, and `daemon/keep_alive` holds it; `--scratch <dir>` makes it never write a medium back — every disk, cartridge or folder it is handed by a path, through any method, is opened from a copy in that directory and only the copy is written (`session/state.noWriteback`, `scratchDir`); `daemon/shutdown`, SIGTERM and SIGINT end it cleanly the same way (media persisted, a recording trace finished, exit 0).
- `trx64cli`: terminal cockpit that links the runtime in-process; `mon "<cmd>"` for one-shot use.
- Rust: `trx64-core::Machine`, `trx64-monitor` as a library.
- `IecDevice`: a host's own device on the serial bus at slots 4-11 (`attach_iec_device`).
- `FdcController`: a host's own controller in place of a 1581's WD1772 (`attach_fdc_controller`).
- `ExpansionDevice`: a host's own expansion port device; REU and GeoRAM on host-owned RAM (`attach_reu_borrowed`).
- Swift via uniffi (`trx64-ffi`): session, run, input, media, both drives, folder devices, trace, checkpoints, reverse debug, snapshots, events; `call` reaches every other JSON-RPC method.

## Platforms

- macOS, Linux and Windows, each x86_64 and arm64; `trx64cli` and `trx64-daemon` in each archive.
- Homebrew tap `jondalar/trx64` (macOS and Linux, x86_64 and arm64).
- C64 ROMs are not included (`trx64cli --rom-dir`, or `~/.trx64/roms` for both binaries).
