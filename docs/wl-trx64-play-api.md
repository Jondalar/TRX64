# wl-trx64 Play API — consumer contract

The stable surface a web app (e.g. the Wasteland editor) codes against to **mount a
cartridge image, boot it, show the live picture, and take keyboard/joystick input** —
without touching the emulator's internals. This is the daemon's existing WS contract,
frozen and documented for consumers; **the daemon does not change for this.**

- **Provider:** the `wl-trx64` container running `trx64-daemon` (streaming, default mode).
- **Consumer:** any front-end. **The recommended path is to embed the shipped
  `<trx64-player>` web component (`web/trx64-player.js`)** — it already implements this
  whole contract (frame decode, key map, audio, reconnect). An embedder writes one tag;
  it never re-implements sections 4 and 5. See section 9. This doc specifies the wire protocol underneath it
  for anyone who must build a client from scratch (non-JS, custom UI).
- **Scope of this doc:** the methods + frame formats the play loop needs (sections 1 to 9), plus the
  **monitor** — the daemon's full VICE-superset debugger, reachable over the SAME socket
  and documented in section 10. A pure viewer can ignore section 10; anything that wants to inspect,
  break or step the running machine needs nothing beyond it.

---

## 1. Transport

**ONE WebSocket.** Two message kinds on it:

- **Control = JSON-RPC 2.0 over TEXT frames.** Request
  `{"jsonrpc":"2.0","id":<n>,"method":"<m>","params":{…}}` → response
  `{"jsonrpc":"2.0","id":<n>,"result":…}` or `{… ,"error":{"code","message"}}`.
  Server-initiated **notifications** (no `id`) also arrive as text, e.g.
  `{"method":"debug/running", …}`.
- **A/V = BINARY frames** (section 4). Every binary WS message is one video or audio frame.

There is **one live machine per container**. Every client connected to the
same container drives/sees the SAME machine — the emulator is a single shared C64, not
per-connection. `session_id` may be passed but is not required (single session).

The daemon subscribes every connection to the A/V push on connect. The machine runs whether
or not anyone is subscribed: the run loop starts with the daemon and advances it, and the push
is one more consumer of that loop. A client that only speaks JSON-RPC connects to
`ws://host:port/?av=0`: no binary frames, and it does not count as a viewer for `--idle-exit`.

**No auth on the daemon WS** — see section 7.

---

## 2. The play flow (happy path)

```
                     consumer                                wl-trx64 daemon
  Play clicked   ──► open WS  ws://<trx64>:4340  ───────────►  (accepts)
                 ──► {"method":"session/create"}          ───►  build/attach machine
                 ──► {"method":"media/mount",
                        "params":{"path":"/play/<name>.crt"}} ─►  power-cycle + boot the cart
                     ◄── BIN_VIC + BIN_AUDIO frames (~50/s) ◄──  (streams while a client is on)
  user types     ──► session/key_down / key_up  ──────────►   keyboard matrix
  user plays     ──► session/joystick_set  ──────────────►    joystick port 2
  Play closed    ──► session/close  (or just close the WS)  ─► machine stays; idle → 0% CPU
```

- The image file is written into the shared `/play` volume by the consumer's build
  step BEFORE this; `path` is the **container-side** path, identical in both containers
  by mount convention (`/play/<name>.crt`).
- After `media/mount` on a cart the machine **cold-boots and free-runs**; frames start
  flowing on their own. No explicit "run" call is needed for the view.
- Mounting a NEW cart later = call `media/mount` again (it power-cycles). To go back to a
  clean C64 without a cart, unmount/eject (see the daemon monitor; out of the play scope).

---

## 3. Control methods (the play subset)

All are JSON-RPC `method`s. `params` shown; omit `session_id` (single machine).

| method | params | returns / effect |
|---|---|---|
| `ping` | — | `{ runtime_version, version, project, idleExit }` — liveness (use for the container healthcheck); `idleExit` as in `daemon/keep_alive` |
| `daemon/keep_alive` | `{ "seconds": number \| null }` | with `--idle-exit`: hold the daemon at least `seconds` from now, `null` = never end on idle; the request itself resets the idle window. Returns `{ armed, armedSeconds, deadlineMs \| null, keptAliveUntilMs \| null, keptForever, holding: "subscriber"\|"trace"\|"request"\|null }` (epoch ms; `deadlineMs` null = it will not end: off, kept forever, or held by an A/V subscriber or a recording trace). A plain RPC connection holds nothing — only its requests reset the window. A request holds it until it is answered (a `debug/run` that waits longer than the window does not end the daemon under itself); `holding: "request"` names another client's request in progress, never the one asking. `session/state` carries the same `idleExit` |
| `daemon/shutdown` | — (params ignored) | end the daemon cleanly: stops the run, ends a recording trace like `trace/run/stop` (its `.c64retrace` complete on disk), persists a dirty cartridge and both drives' disks as eject does, replies `{ ok: true, persisted: { cartridge: path \| null, disks: [path…] }, trace: path \| null, exitCode: 0 }`, flushes the reply to the caller's socket, then exits 0 (the caller sees the reply, then the connection close). SIGTERM and SIGINT (on Windows Ctrl-C, Ctrl-Break, console close) and the idle exit run the same exit work once |
| `session/create` | `{ "model"?: "c64-pal"\|"c64-ntsc"\|…, "exerciser"?: bool }` | attaches/creates the one machine; returns session id + state. With a `model` other than the machine's, switches the machine to it at the next frame boundary (a machine that is off becomes that model at its next power-on). `exerciser: true` declares a CPU/chip exerciser — bytes poked, PC set, run cycle-exact on the CPU-isolated core without VIC, CIA keyboard scan or drive; `false` makes it a C64 again. Nothing else leaves the full machine: loading a PRG, typing or poking through the monitor never does, and a mounted disk or an inserted cartridge keeps even an exerciser on the full machine |
| `session/state` | — | `{ c64Cycles, runState:"running"\|"paused", powered:bool, noWriteback:bool, scratchDir:string\|null, media:{cart,disk}, cpu:{pc,a,x,y,sp,flags}, vic:{…}, controlOwner, sid:{regs,streaming (an A/V client is subscribed and the machine runs)}, model, videoStandard, chip, cyclesPerLine, linesPerFrame, cyclesPerFrame, cpuHz, frameRate, canvas:{width,height}, … }` — see section 3.1 |
| `session/models` | — | `{ models:[{ name, title, runs, missing, videoStandard, chip, cyclesPerLine, linesPerFrame, cyclesPerFrame, cpuHz, frameRate, … }], current }` — every C64 model, whether it runs here, and what a model that does not is missing |
| `session/model` | `{ "name": "c64-ntsc" }` | switch the running machine to another model at the next frame boundary. Not a power cycle: the program keeps its RAM, CPU, CIA and SID state and the standard it detected at boot — a clean start on the new model is `session/reset` or a power cycle afterwards. Reply: `{ from, model, switched, switchedAt:{c64Cycles,rasterLine,rasterCycle}, kept:{cpu,ram,cia,sid}, … }` |
| `media/mount` | `{ "path": "/play/x.crt" }` | mount `.crt`/`.d64`/`.g64`/`.d81` (the type is read from the content; a `.d81` needs a 1581 at that unit); a cart power-cycles + boots. Returns `{ detail:{ mapperType, name, … }, … }` |
| `session/key_down` | `{ "key": "<NAME>" }` | press one C64 key (held). `key` = PETSCII name (section 5) |
| `session/key_up` | `{ "key": "<NAME>" }` | release it |
| `session/joystick_set` | `{ "port":2, "up":bool, "down":bool, "left":bool, "right":bool, "fire":bool }` | set port-2 joystick lines (omit = false) |
| `session/joystick_clear` | `{ "port":2 }` | release all lines |
| `session/screenshot` | — | `{ dataUrl:"data:image/png;base64,…" }` — one PNG at the model's canvas (384×272 PAL, 384×247 NTSC; 768 wide with a Kawari VIC-II on). For a thumbnail; the live view uses BIN_VIC, not this |
| `session/kawari` | `{}` or `{ "on":bool }` | the Kawari VIC-II: `{}` reads its status; `on` switches it in or out at the frame boundary (the machine pauses, runs to raster line 0, switches and runs on; never a power cycle). Reply: the status plus `switched` and `switchedAt` (the cycle), or `atPowerOn` when the machine is off. `images.eeprom` / `images.flash` name each image's file (`path`, `exists`, `default`). `chip`/`chipName` is the chip Kawari runs; an EEPROM whose saved chip selects a model this build cannot run (6567R56A, or 6569R1 without its ROM set) still switches Kawari on, the machine keeps its model, and `chipWanted`/`chipWantedName` name the chip it asked for (null otherwise). The monitor's `kawari on|off` is the same switch. An armed input journal records it (`kind:"kawari"`, `detail.on`) and a replay switches at the same cycle |
| `session/kawari_images` | `{ eeprom_path?, flash_path?, eeprom_data?, flash_data?, persist?, read? }` | Kawari's EEPROM and flash. With nothing bound each uses its default file, `~/.trx64/kawari/eeprom.bin` / `flash.bin` (beside `~/.trx64/roms`). A missing file is created at switch-on with the current image. A `*_path` binds another file; `null` writes a dirty image back and returns to the default. `*_data` (base64) loads bytes; `read:"eeprom"\|"flash"` returns `data`; `persist:true` writes now. A dirty image is written back once its writes settle. A daemon run with `--scratch` reads and writes only scratch copies, the defaults included |
| `session/kawari_vram` | `{ addr, length? }` or `{ addr, bytes:[…] }` | read (default 256, at most 4096) or write Kawari's 64 KiB video RAM; the address wraps at $FFFF. The monitor's `vram` lens and `load`/`save`/`bload`/`bsave vram` reach the same RAM |
| `session/kawari_overlay` | `{ index?, length? }` or `{ index, bytes:[…] }` | Kawari's 256 overlay registers (palette, luma/phase/amplitude, display flags, the co-processor's and the enhanced sprites' registers): read as the port would, without side effects (default all 256), or write from the door (no auto-increment, never saved to the EEPROM). Refused with Kawari off |
| `session/kawari_coproc` | `{}` | Kawari's co-processor, read-only: `{ enabled, coproc }`, `coproc` null with Kawari off. `a x y s p pc` are the core's raw registers, `state` its microcode state, `inResetSequence`, the CPU_CTRL bits `reset irq nmi hold`, `speed`, `start`, `stalled`, and the bus it drives (`addr`, `write`). For a debugger: `insnPc` is the instruction it is in (between instructions, the next one), `atBoundary` whether it is between instructions, `frozen` whether a monitor stop holds it there, `setPending` whether a monitor register set is still to land, and `next {a,x,y,s,p}` the registers the next instruction sees. Its control registers are overlay registers |
| `session/close` | — | soft-close (machine + media stay; a later create re-attaches) |
| `debug/pause` / `debug/run` | `{ cycles?, pace?, wait? }` | freeze / resume. `debug/run` is the one bounded run: `cycles` pauses the machine on exactly that cycle, `pace:"warp"` runs it as fast as possible for the run, `wait:true` returns when it has stopped (`stop: {reason, pc, cycles}`; a stop of Kawari's co-processor also carries `device:"coproc"` and its `coproc` status, and `pc` is the co-processor's). `session/run { cycles }` is the same run under its old name (as fast as possible), and works while the machine free-runs |
| `session/power` | `{ "op":"off"\|"on" }` | the general switch. **off** stops the machine entirely (use it around a build that replaces the mounted file); **on** boots it back with whatever is registered |
| `session/set_pacing` | `{ "mode":"realtime"\|"warp"\|"fixed-ratio", "ratio":num }` | how fast the machine runs. `realtime` = the model's own frame rate (~50.12/s PAL, ~59.83/s NTSC; `pal` is accepted as its old name), **`warp`** = as fast as the host allows (measured ~8× on a Mac; less on a NAS, where realtime already costs ~40 % of a core). Reported back in `session/state.pacing` |
| `session/reset` | `{ "mode":"soft"\|"cold" }` | **soft** = hardware RESET line (RAM + media preserved). **cold** = full power-cycle. Default when `mode` is omitted: **cold** |
| `snapshot/dump` | `{ "path":"/dumps/x.c64re" }` | write a full state snapshot (RAM + cart + flash + framebuffer). Written BY THE DAEMON, so the path must be writable **inside the container** — see section 6.1 |
| `snapshot/undump` | `{ "path":"…" }` | restore one (power-cycles) |

**These mutate a SHARED machine.** One power-off / reset / mount stops the game for
*everyone* attached, so a consumer should treat them as privileged actions and confirm the
destructive ones. Reading state and pulling frames affects nobody.

Server **notifications** the consumer may observe (all text, no `id`): `debug/running`,
`debug/paused` (run-state changed → toggle a "running/paused" badge), `debug/stopped`, and
`av/hello` — sent when a client subscribes to the A/V stream and again whenever the machine's
model changes: `{ session_id, model, videoStandard, chip, cyclesPerLine, linesPerFrame,
cyclesPerFrame, cpuHz, frameRate, canvas:{width,height} }` — what the frames that follow are.
It is sent again when a Kawari VIC-II is switched on or off (or a restore crosses such a
switch). With Kawari on it also carries `kawari: true` and `vicFmt: 2`, and `canvas` is the
768-wide RGB canvas; with Kawari off it is exactly the hello above.

### 3.1 `session/state.media` + `powered` — know what is in the machine

A viewer must be able to ask *"what is mounted?"* **without** mounting something to find out —
mounting a cart power-cycles, so a consumer that guesses reboots someone else's game.

```json
{ "powered": true,
  "pacing": { "mode": "realtime", "ratio": 1 },
  "media": { "cart": { "path": "/play/wl.crt", "name": "WASTELAND EF BY DKL/TREX",
                       "bytes": 1050688, "mtime": 1785766446 },
             "disk": null } }
```

- `path` is the full container-side path of what is actually inserted (`null` when empty).
- Identity is **`bytes` + `mtime`** (a cheap stat), deliberately not a hash: this is polled, and
  hashing a 1 MB cart per poll would be absurd. A rebuild changes both — which is exactly the
  *"is the machine already running the cart I just built?"* test.
- `powered` reflects the power lifecycle, so a UI can draw its power button from truth after a
  page reload instead of assuming. `pacing` is there for the same reason — and because on a
  shared machine a viewer must be able to see that *someone else* engaged warp, otherwise the
  game merely looks broken-fast.

### 3.2 The VIC tools — what drew a pixel

Read-only: they answer from a frozen checkpoint (`vic/inspect/open` captures and pins one) or
from the live machine (`vic/inspect`), and never move the machine.

| method | params | returns |
|---|---|---|
| `vic/inspect` | `{ x?, y? }` (display pixel) | the live VIC: `{ mode, modeName, bank, screen, charset, bitmap, border, background, width, height, pixel }`, `pixel.rgba` the colour at the pixel |
| `vic/inspect/open` | — | captures and pins a checkpoint: `{ checkpointId, frame, provenance, runState, geometry:{ visible, displayOrigin, cell } }` |
| `vic/inspect/at` · `vic/inspect/at_capture` | `{ checkpoint_id, x, y }` | `{ node }` — what drew the pixel: `type`, `mode`, `cell`, `colorIndex`, `refs` (each `{ kind, addr, length, value?, bytes?, note? }`). `at` takes a visible-frame pixel, `at_capture` a display pixel (and captures a checkpoint without `checkpoint_id`) |
| `vic/inspect/region` | `{ checkpoint_id, region:{ x, y, width, height } }` | `{ nodes, ranges }` — the nodes the rectangle shows and the memory ranges they come from |
| `vic/inspect/origin` | `{ checkpoint_id, x, y }` | `{ node, classification, result, knowledge, medium, search }` — the pixel's bytes matched against the disk in drive 8 |
| `vic/line_trace` | `{ checkpoint_id, from?, to? }` (raster lines, at most 32) | `{ frame, lines }` — each line cycle by cycle: the VIC's two accesses, BA/AEC, the CPU's access, where the cycle's pixels land in the frame (`fbX`, `fbLine`) |
| `vic/frame_map` | `{ checkpoint_id, include_cells? }` | the whole frame: `cells` (a bit set per line × cycle, `cellBits` names them), `lines`, `writes` (stores to the VIC), `objects` (what the screen shows, with its memory ranges), `techniques` |

With a Kawari VIC-II (`session/kawari`) every coordinate is the 768-wide frame's: the display
is 640 × 200, a lores pixel two frame pixels wide (`frame.displayWidth` 640, `frame.kawari`
names the registers; `vic/inspect` `width` 768, `x` up to 639 and `kawari`; `vic/inspect/open`
`geometry.canvasScale` 2, `geometry.display`, and `cell` 8 × 8 in 80 columns for the text and
640 × 200 modes, 16 × 8 in a lores mode, `null` in the other hires modes). Every node carries
`rgb`, the colour the frame shows there, and a `kawari` block (`unlocked`, `hires`,
`rgbSource: "frame"|"palette"`). Where a hires mode draws, a node names the mode
(`kawari_text_80`, `kawari_640x200`, `kawari_320x200x16`, `kawari_640x200x4`,
`kawari_160x200x16`), its `type` is `kawari_text_cell` or `kawari_bitmap_cell`, and its refs
carry `space: "vram"` for the VRAM bytes (`vram_matrix`, `vram_attr`, `vram_charset`,
`vram_bitmap`, `vram_colour`, `vram_sprite_plane`) beside `$D037`/`$D038` and the palette entry
(`kawari_palette`, `space: "overlay"`); `kawari.data` is the picture's whole VRAM range, the one
`vic/inspect/origin` hashes (its `memoryRange` then has `space: "vram"`). The live `vic/inspect`
gives a hires pixel's node as `pixel.node`. A locked Kawari or a lores mode answers as the stock VIC
does, at x / 2. `vic/line_trace` adds a `kawari` block to each cycle (the hires counters, the
badline gate, the phi1 and phi2 hires fetches as `{ a, v }` VRAM address and byte, a DMA slot
with its C64 and VRAM address) and `hiresBadLine` to each line; a DMA slot's phi1 access is
`kdma`, and `frame.verified` also compares Kawari's RGB frame. `vic/frame_map` adds the cell
bits `kawariDma`, `hiresFetch`, `hiresBadLine`, per line `hiresBadLine` and `kawariDma`, and an
object `kind: "kawari"` per run of hires lines with its VRAM ranges (`space: "vram"`); a stock
display object a hires mode draws over has `hiddenByHires`. With Kawari off every reply is the
one above.

---

## 4. Binary frame formats (byte-exact)

Every binary WS message: **`[type:u8][seq:u32 LE]`** (5-byte envelope) + a type-specific
payload. `type` `0x01` = VIC video, `0x02` = audio. `seq` = monotonic counter per stream.

### 4.1 BIN_VIC (0x01) — one video frame

Payload after the 5-byte envelope:

```
offset  size            field
  0     u16 LE          w      (= 384; 768 with fmt 2)
  2     u16 LE          h      (= 272 PAL, 247 NTSC — the model's canvas; honour it)
  4     u8              fmt    (1 = palette-indexed, 2 = RGB24 — read it on every frame)
  5     u8              fmt 1: rsvd (= 0); fmt 2: xscale (= 2)
  6     u32 LE          cycle  (C64 CPU cycle count, truncated)
```

**fmt 1 — palette-indexed** (every frame of a stock VIC-II):

```
 10     48 bytes        palette: 16 × (R,G,B), COLODORE order, index 0..15
 58     w*h bytes       indices: one byte per pixel; the LOW NIBBLE (& 0x0F) is the
                        palette index. Row-major, top-left first.
```

Decode to RGBA: `rgb = palette[(indices[p] & 0x0F)]`, alpha = 0xFF.

**fmt 2 — RGB24** (every frame while a Kawari VIC-II is on):

```
 10     w*h*3 bytes     pixels: R, G, B per pixel. Row-major, top-left first.
```

The canvas is 768×272 PAL / 768×247 NTSC: the same window as fmt 1, twice as wide, because a
Kawari draws 16 pixels per cycle. `xscale` = 2 says a pixel is half a lores pixel wide: show the
frame at `w / xscale` × `h` to keep the picture's shape. The colour is already resolved through
the Kawari's palette. No palette block.

The stream switches between the two formats at a frame boundary, when Kawari is switched on or
off or a restore crosses such a switch, and `av/hello` announces it. With Kawari off every
frame is fmt 1, byte for byte as before, so a client that knows only fmt 1 keeps working as
long as Kawari stays off; it must skip a frame whose `fmt` it does not know.

Blit onto a w×h canvas (`putImageData`). ~50 frames/s at PAL realtime, ~60 on NTSC;
latest-frame-wins (drop if you can't keep up).

### 4.2 BIN_AUDIO (0x02) — one audio chunk

Payload after the envelope: **interleaved s16le STEREO PCM at 44100 Hz** (reSID is mono,
duplicated to L+R). Feed it to a WebAudio ring for playback. Audio is **optional/v2** for
a first consumer — the video loop stands alone.

---

## 5. Keyboard: `key` names (PETSCII matrix)

`session/key_down` / `key_up` take a `key` string = the C64 matrix key NAME (not a
browser `KeyboardEvent.key`; the consumer maps browser events → these):

- Letters `A`–`Z`, digits `0`–`9`.
- `RETURN` `SPACE` `DEL` `RUN_STOP` `HOME` `CTRL` `L_SHIFT` `R_SHIFT` `C_EQ` (Commodore key)
- Function keys `F1` `F3` `F5` `F7`; cursors `CRSR_DN` `CRSR_RT` (shift them for up/left).
- Symbols `+` `-` `*` `/` `=` `;` `:` `,` `.` `@` `POUND` `LARROW` (`←`) etc.

Send `key_down` on press, `key_up` on release. For a typed sequence with no physical
release (e.g. paste), press+release each with a small gap. (The daemon also has
`session/type` `{text}` for bulk PETSCII text — handy for LOAD/RUN.)

Joystick: WASD/arrows → `session/joystick_set {port:2, …}`; the C64 games read port 2.

---

## 6. Session lifecycle + resource shape

- **Container is permanent; sessions are the lifecycle.** Create on "Play", close on
  idle. An idle daemon (no connected client / paused machine) is **~0 % CPU**.
- **Recommended idle-kill:** the consumer closes the session (or drops the WS) after
  ~10 min with no connected viewer. The 100 %-CPU failure mode is a *free-running session
  with no one watching* — not the daemon itself.
- **Measured (QNAP native amd64):** one streaming session = **~40 % of one
  core, ~150 MiB**, 50 fps. Put `--cpus`/memory caps on the container so a busy session
  can never starve the web app.
- **One machine, shared.** Everyone attached sees and drives the SAME C64 — that is the
  design, not a limit: one person plays while another watches. It also means every mutating
  call (section 3) hits everybody. Scale-out = more containers.
- **The time-machine runs too.** In streaming mode (the container default) the checkpoint ring
  and the recorder feed automatically — that is what makes scrub/rewind possible, and it is
  already inside the ~150 MiB measured above. Tunable via env if a memory cap is tight:
  `C64RE_CHECKPOINT_RING_SECONDS` (default 10), `C64RE_CHECKPOINT_CADENCE_FRAMES` (25),
  `C64RE_CHECKPOINT_AUTOCAPTURE=0` / `C64RE_RECORDER_AUTOFEED=0` to switch them off.

### 6.1 Volumes — where a dump may be written

`/play` is mounted **read-only** on the daemon on purpose: an EasyFlash cart writes back, and
that must not modify the built `.crt`. So `snapshot/dump` cannot write there.

Give the daemon a **second volume, read-write on both sides**, and dump into that:

```
<host>/dumps  ->  daemon container   /dumps  (rw)
              ->  consumer container /dumps  (rw)   # serves the file to the browser
```

Use a **separate** host directory, NOT a subdirectory of the `/play` tree: mounting a subdir of
an already-read-only mount gives the daemon the same files under two paths with different
permissions (`/play/dumps` ro, `/dumps` rw), which only invites a write to the wrong one.

Deployed shape (both containers mount the same host dir at `/dumps`):

```
docker run -d --name wl-trx64 --restart unless-stopped \
  --network <bridge-network> --ip <static-ip> \
  -v <host>/play:/play:ro \
  -v <host>/dumps:/dumps \
  -e TRX64_BIND=0.0.0.0 wl-trx64:<version>
```

Pin the image **version**, not `:latest`, so a redeploy is deliberate and the running build is
identifiable (`ping` reports the same number). The dumps dir must be writable by the container
user (uid 1000, `trx64`); `/play` stays read-only.

A `.c64re` is a few MB (64 K RAM + cart + flash + a 520×312 framebuffer) — prune it, keep the
newest N. The consumer serves what the daemon wrote; `/play` stays read-only and the cart stays
protected.

---

## 7. Auth + networking (consumer's job)

The daemon WS has **no authentication** — it trusts its network. The consumer MUST NOT
expose the daemon port publicly. Two supported shapes:

1. **Compose-internal only** — the daemon port is reachable only on the shared bridge
   network; the browser never talks to it directly.
2. **Reverse-proxy with auth** — the web app exposes e.g. `/ws/play` and proxies it to
   `ws://<trx64>:4340`, applying its own auth (Basic-Auth / session cookie) on the
   upgrade. This is the recommended shape for a browser Play tab.

Container reachability: the daemon binds `0.0.0.0` in the image (`TRX64_BIND=0.0.0.0`);
reach it by service name / static IP on the shared bridge, or a published port on the LAN.

---

## 8. Errors + healthcheck

- JSON-RPC errors: `{ "error": { "code": <int>, "message": <str> } }`. Common: `-32602`
  (bad/missing params, e.g. `key required`, `path required`), `-32001` (state conflict,
  e.g. `session is running under the autonomous loop` — pause before a manual
  `session/run`), `-32601` (unknown method).
- **Healthcheck:** open the WS and send `ping` → expect a `result` (it names the build, the project and the idle-exit state). (Or a bare TCP connect to
  the port for a liveness-only probe.)

---

## 9. Consuming it — embed the shipped `<trx64-player>` web component

TRX64 ships the browser client alongside the daemon: **`web/trx64-player.js`**, a
self-contained, framework-free custom element. It owns the frame decode (section 4), the PETSCII
key map (section 5), audio, focus/input handling, and auto-reconnect — so a consumer never
re-implements the protocol. This is deliberate: the frame format lives with TRX64, who
defines it, and the editor stays untouched. An embedder writes **one tag**:

```html
<script type="module" src="/trx64-player.js"></script>

<!-- ws through your auth proxy (section 7); image = container-side path in /play -->
<trx64-player ws="wss://editor.example/ws/play" image="/play/wl.crt" audio></trx64-player>
```

**Attributes**

| attribute | meaning |
|---|---|
| `ws` (required) | daemon WS URL (through your auth proxy) |
| `image` | container-side path, mounted per `mount-policy` |
| `mount-policy` | `if-changed` (default) · `always` · `never` — see below |
| `audio` | enable WebAudio (starts on the first click) |
| `joystick` | start in joystick mode instead of keyboard |
| `readonly` | observer mode: render video/audio, send NO input |
| `autostart` | connect immediately instead of on first click |

**`mount-policy` — why the default is `if-changed`.** Mounting a cart power-cycles the shared
machine. A component that mounts on every connect therefore reboots the game whenever anyone
opens (or re-opens) the view. With `if-changed` the component reads `session/state` first and
mounts only when the machine is empty or running a *different* image; otherwise it just
attaches to what is already running. Use `never` for a pure viewer, `always` for the old
behaviour.

**Built-in control bar.** Above the picture the component carries **⏸ pause / ▶ run** and
**⚡ warp** (plus the ⌨/🕹 input-mode toggle). Both are drawn from `session/state` on connect
and kept live by the `debug/paused|running` notifications, so they follow what *anyone*
attached does. Both drive the shared machine, so `readonly` removes them entirely. An embedder
that wants its own bar can ignore these and drive the RPCs through `call()`.

**Methods:** `call(method, params)` (any RPC — power, reset, dump ride on this),
`mount(path)` (explicit "the build finished, take this cart"), `readState()`,
`setPaused(bool)`, `setWarp(bool)`.

**Events** (DOM `CustomEvent`, `detail` as shown) — so a control bar shows truth instead of
guessing: `trx64-connected` `{state}`, `trx64-state` `{state}`, `trx64-runstate` `{runState}`.

The editor's Play tab is then just: serve `trx64-player.js`, proxy `/ws/play` to the
daemon with auth (section 7), drop the tag into the Play panel. No decode code, no key tables.

`web/demo.html` is a zero-dependency harness that boots a cart with only this component —
the exact shape an editor embeds.

**Building a client from scratch (non-JS / custom UI):** section 4 (byte-exact frames) + section 5
(key names) are the full wire spec; `web/trx64-player.js` is the reference implementation
to read. The Play loop is: connect WS → `session/create` → `media/mount` → blit BIN_VIC
frames onto a canvas of the frame's own `w`×`h` (384×272 PAL, 384×247 NTSC; 768 wide in fmt 2) → forward keys as section 5 names.

---

Cross-links: `docker/Dockerfile` (the image), `web/trx64-player.js` (the shipped client) + `web/demo.html` (embed harness).

---

## 10. The monitor — the debug surface on the same socket

Everything above is the *play* subset. The daemon also exposes its full interactive
monitor — the VICE-superset debugger, ~130 verbs — over the **same WebSocket, on the same
machine**, with no second port, no separate session and no extra auth. A consumer that
already has a play connection has a debugger for free.

```json
→ {"jsonrpc":"2.0","id":7,"method":"monitor/exec","params":{"command":"r"}}
← {"jsonrpc":"2.0","id":7,"result":{"output":"  ADDR AC XR YR SP NV-BDIZC\n .;e5d4 00 00 0a f3 ..1....."}}
```

**⚠ The error shape is a trap.** A verb that FAILS still comes back as a *successful* RPC
— carrying `error` instead of `output`:

```json
← {"jsonrpc":"2.0","id":8,"result":{"error":"map: no trace store — …"}}
```

**Every reply also carries `spans` and `machine`.** `spans` says where the reply
printed each address — `{line, start, end, addr, space, role, lens?, len?}`, `start`/`end`
in UTF-16 units of that line, `space` `c64`|`drive8`…`drive11`, `role` `pc`|`target`|`operand`|`memory`
— so a consumer that wants names never parses a column. `machine` is the device and the
banking state (`cpuPortDirection`, `cpuPortValue`, `exrom`, `game`, `cartBank`);
`monitor/state` returns it without running a command. TRX64 itself holds no symbols.

Read only `output` and every failed command looks like it silently did nothing. (Our own
CLI cockpit had exactly that bug: monitor errors rendered as blank lines, which hid a real
fault through two rounds of debugging.) Always check `error` first. A modal verb may also
return `prompt`.

### 10.1 The verbs a play/debug consumer actually wants

| purpose | verbs |
|---|---|
| CPU + memory state | `r` (registers) · `m <from> [to]` (hex dump) · `d <addr>` (disassemble). No names: every reply carries `spans` (where it printed each address) and `machine` (device + banking) — a consumer that wants names joins them itself |
| stop / resume / step | `g` (go) · `z` (step) · `si`/`so` (step in/over) · `ret` · `until <addr>` |
| breakpoints + watches | `bk <addr>` · `watch`/`watch_read`/`watch_write` · `del`/`toggle`/`ignore` |
| what just happened | `chis` (CPU history from the live ring) · `bt` (backtrace) · `whowrote <addr>` · `whowrote vram <addr>` (Kawari) |
| Kawari's co-processor | `device coproc`, then the same verbs act on it (`r`, `z`, `n`, `ret`, `until`, `bk`, `obs`, `d`, `a`, `chis`, `bt`); `device c64` back |
| analysis | `map` (memory map) · `swimlane [from to]` · `taint <addr>` |
| media | `crt`/`disk` (status) · `swapcrt` · `eject` |
| state capture | `dump`/`undump` (`.c64re`) · `ringdump`/`ringload` (whole reverse-debug buffer) |
| the rest | `help` — the full reference, rendered by the daemon |

**`map` / `swimlane` / `taint` no longer need a capture.** The delta and CPU-history rings
record permanently, so these answer retroactively out of the ring when nothing was
captured, and say so in their first line (naming the cycle window they used). `trace on` …
`trace off` still exists and always wins — the two answer different questions: the ring
looks *backwards* over a bounded window, a capture records *forwards* for as long as you
let it run.

### 10.2 On a shared machine

The monitor mutates. `bk` + `g` stops the machine for **everyone** attached, `z` steps it
under them, and `undump` replaces the world. That is the same warning as section 3's power/reset
group, and it applies with more force here because a breakpoint fires later, when whoever
set it may no longer be looking.

Reading is free: `r`, `m`, `d`, `chis`, `map`, `swimlane`, `bt` and the media/status verbs
observe without touching the machine.
