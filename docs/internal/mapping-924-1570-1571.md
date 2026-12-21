# 924 — mapping: VICE 1570/1571 → TRX64 (phase 1 of the port workflow)

**Status:** phase 1 — mapping and architecture proposal. No production code. Phase 2 (the port) starts
after the owner has taken the decisions in §7.
**Spec:** `924-1570-1571-drives.md` (D1-D10 binding).
**Reference:** VICE 3.10 source at `vice/src` (read in this session; ported exactly — every function,
path, field name, call order).

## 0. How this was made

Every VICE function that carries a verdict below was read, in this session, from the C source — not from a
comment and not from `vice-1541-arch.md`. Read in full: `iec/memiec.c`, `iec/via1d1541.c`,
`iec/glue1571.c`, `iec/cia1571d.c`, `iec/wd1770.c`, `iec/iec.c`, `iec/iecrom.c`, `iecieee/iecieee.c`,
`drivesync.c`, `drive-check.c`, `driveimage.c`, `diskimage/fsimage-dxx.c`, `fsimage-gcr.c`,
`fsimage-check.c`, `c64/c64fastiec.c`. Read for the 1570/1571 paths: `drive.c` (init, type switch,
`drive_set_half_track`, `drive_gcr_data_writeback`, `drive_move_head`), `drivemem.c`, `drivecpu.c`
(execute, snapshot), `rotation.c` (init/reset/tables/`rotate_disk`/`gcr_cycle`/`simple`; the
`rotation_1541_gcr` circuit loop only for what `frequency` touches), `drive-snapshot.c`, `driverom.c`,
`diskimage.c` (speed map and size tables), `fsimage-probe.c` (D71, GCR), `fsimage-create.c` (D71, G71),
`fdd.c` (init, rotate, seek_pulse, index/track0/motor), `core/viacore.c` (reset).

The TRX64 column was read from the worktree at `main` (8ce11b2). Where the TRX64 body was not re-read in
this phase (`wd177x.rs` type II/III, the `rotation_1541_gcr` circuit) the note says so: the verdict then
rests on the port's own gates, and phase 2 re-runs them (step 4, step 3).

Verdicts: **MATCH** — TRX64 already does exactly this, for the 1571 as it stands. **PARTIAL** — the
function exists for the 1541/1581 and needs the 1571 branch or a field. **MISSING** — nothing in TRX64.

## 1. What TRX64 already has — precisely

Reusable **as is**:

- `drive_6510core.rs` — `DriveCore6510`, the drive 6502 (the same core for 1541 and 1581). One change
  outside the core's code: `DRIVE_NUM_INT_SOURCES = 2` (`drive_6510core.rs:119`) must be 3 (VIA1, VIA2,
  CIA); `IntStatus.pending_int[]` is the only thing sized by it.
- `viacore.rs` — the whole 6522 core. Not touched. `Via2dBackend` (`viacore.rs:2040-2380`) is the 1571's
  VIA2 as it stands: `via2d.c` has no drive-type branch.
- `ciacore.rs` — the 6526/8520 core: `CiaCore::new` is the 6526 with BCD TOD (`ciacore.rs:670`),
  `set_timing` (`:739`), `reset`/`disable` (`:993`/`:983`), `set_flag` (`:1710`), `set_sdr` (`:1715`),
  snapshot write/read (`:2007`/`:2112`), the `CiaBackend` trait (`:540`) with `store_sdr`, `set_sp`,
  `set_cnt` hooks. Model 6526 is VICE's default (`ciacore.c:2029`, `model = 0`) and the drive CIAs never
  change it.
- `wd177x.rs` / `fdd.rs` — `wd1770.c` + `fdd.c`, 1:1 (header, Spec 872). The 1571 takes the WD1770, not
  the 1581's WD1772 (two small changes, rows E1 and E13).
- `iec.rs` — `DriveType::Drive1541` is "the default VICE branch" of every `switch (unit->type)` in
  `iecbus.c` (verified: `iecbus.c:236-290` lists only 1581/2000/4000/CMDHD explicitly; 1570/1571 fall into
  `default`). So a 1570/1571 is `Drive1541` as far as the IEC line behaviour goes. No change to the
  formulas.
- `gcr.rs` — the GCR codec (`gcr_convert_sector_to_gcr`, `gcr_read_sector`, `gcr_find_sync`), the
  `GCR-1571` header check in `fsimage_gcr_seek_half_track` (`gcr.rs:1065-1100`), the 168 ceiling
  (`G64_MAX_GCR_TRACKS`, `:1060`), the D64 size tables.
- `drive_snapshot.rs` — already writes `current_half_track + side*84` (`:274`) and reads up to 168
  GCRIMAGE slots (`MAX_GCR_TRACKS`, `:67`); the DRIVE module carries a `clock_frequency` byte (written as
  constant 1) and the `type` dword.
- `drive1581.rs` — the pattern for a board: own `DriveCore6510` + `IntStatus`, own `IecbusT` (VICE's
  `iecbus` pointer), own bus struct (`Bus1581`), own `run_cycles` that multiplies the machine's
  `sync_factor` by `clock_frequency` (`drive1581.rs:604`), `FastSerialLog` (`:43`) for the fast-serial
  drive side, own reset/power-on/ROM latch, own snapshot functions.

**Present but 1541-only (side 0, 84 slots):**

- `rotation.rs` — the engine. The 2 MHz paths exist (`rotation.rs:981`, `:992`, `:1054`: `frequency` picks
  400000/200000, `<<3`/`<<4`, `ROT_SPEED_BPS[frequency]`) but **nothing ever sets `frequency`** (it is 0
  from `Rotation::new`, `:327`) and there is no `rotation_init`. `set_half_track(num)` (`:1222`) forces
  `side = 0` and indexes `tracks[current_half_track-2]`; the same index is recomputed at nine sites
  (`:443, :458-462, :492, :550, :569, :623, :703`, and the write-back `:1280-1315`). `dirty_half_track`
  carries no side. `complicated_image_loaded` is set for G64 only (`:1364-1430`).
- `gcr.rs` — `GcrImage.tracks` is 84 slots (`from_d64` `:287`, `from_g64` `:409`). `from_d64` is D64 only,
  with no 1571 case and no error-info map; `write_dxx_half_track` (`:842`) is D64 only and keeps the old
  sector bytes when a sector does not decode (a deliberate TRX64 deviation from `fsimage_dxx_write_half_track`,
  recorded in its comment).
- `viacore.rs` `Via1dBackend` (`:2386`) — `store_pra` is an empty body marked "1570/1571 unreached"
  (`:2430`), `read_pra` returns the 1541 default (`:2510`), no `undump_pra`. It holds no handle on the
  rotation or on a board clock.
- `drive.rs` `Drive1541` (`:423`) — the 1541 position struct that also holds the 1581 as
  `board_1581: Option<Box<Drive1581>>` (`:552`). RAM is 2 KiB (`ram: Box<[u8;0x800]>`), the bus decode is
  the 1541's (`:313-418`).

**Not there at all:** a 1570/1571 board, a CIA/WD on the 1541 side, `rotation_init`, `drivesync_set_1571`,
`glue1571_side_set`, a runtime-variable drive clock factor, side-aware GCR track storage, `DiskKind::D71/G71`,
D71 encode/decode, the 1570/1571 ROMs' names and sizes, the `Drive%iRAM4000/6000` expansion.

## 2. Mapping table

Columns: **ID** · VICE `file:lines` · function · what it does for the 1570/1571 · TRX64 today · verdict ·
notes (state fields).

### A. Memory map (`memiec.c`, `drivemem.c`, resources)

| ID | VICE | function | what it does for the 1571 | TRX64 today | verdict | notes |
|---|---|---|---|---|---|---|
| A1 | `iec/memiec.c:132-135,178-199` | `memiec_init`, case 1570/1571 | the 1571 map: `$0000-$07FF` RAM; `$0800-$0FFF` RAM mirror (`& 0x7ff`); `$1800-$1BFF` VIA1; `$1C00-$1FFF` VIA2; `$2000-$2FFF` WD1770 (reg = `addr & 3`); `$4000-$7FFF` CIA (reg = `addr & 15`, 8× mirror), or `$4800-$5FFF` / `$6000-$7FFF` RAM when the expansion flags are set; `$8000-$FFFF` 32 KiB ROM; `$1000-$17FF` and `$3000-$3FFF` unmapped (open bus). No mirror every `$2000` as on the 1541. `drv->cpu->pageone = drive_ram + 0x100` | `DriveBus::read/write` `drive.rs:313-418` decode the **1541** map (VIAs ×4, RAM every `$2000`); `Bus1581` has the 1581's. No 1571 decode | MISSING | a `Bus1571` with this decode; the 1541's stays untouched |
| A2 | `iec/memiec.c:54-64` | `drive_read_rom`, `drive_peek_rom` | `rom[addr & 0x7fff]`, `cpu_last_data` updated; stores to ROM fall to `drive_store_free` | `drive.rs:359-362` (read), `:411-412` (write ignored, byte on the bus `:378`) | MATCH | 32 KiB image, same indexing |
| A3 | `iec/memiec.c:94-128` | `drive_read/peek/store_1541ram`, `drive_read/peek/store_zero` | 2 KiB RAM through `addr & 0x7ff` | `drive.rs:351-353` read, `:406-407` write; `ram: Box<[u8;0x800]>` | MATCH | the page-0 `& 0xff` form reaches the same bytes |
| A4 | `iec/memiec.c:76-92,187-197` | `drive_read/peek/store_ram`, `drive_ram4_enabled`, `drive_ram6_enabled` | RAM expansion at `$4800-$5FFF` (ram4) and `$6000-$7FFF` (ram6) replacing the CIA window there; backing is the 32 KiB `drive_ram[]` | none; `Drive1541.ram` is 2 KiB, the 1541 has no expansion either | MISSING | default off in VICE. Owner decision Q5 |
| A5 | `iec/iec-resources.c:285-294,371-374`; `drive-check.c:214-240` | `set_drive_ram4/6` (`Drive%iRAM4000/6000`), `drive_check_expansion4000/6000` (1570/1571 allowed; 2000/8000/A000 not) | the flags and who may set them | none | MISSING | with A4 |
| A6 | `drivemem.c:60-91,150-199` | `drive_read/store/peek_free`, `drivemem_set_func`, `drivemem_init` | an unmapped address reads `cpu_last_data`; a store puts the byte on the bus; the table is filled "free" first, then by the type | `drive.rs:356-357` (read returns `cpu_last_data`), `:378` (store sets it first) | MATCH | VICE's table → TRX64's per-board `match`; the semantics are the same |
| A7 | `drivemem.c:267-272` | `drivemem_ioreg_list_get`, 1570/1571 | the monitor's I/O regions: VIA1 `$1800`, VIA2 `$1C00`, WD1770 `$2000-$2003`, CIA `$4000-$400f` | monitor `drive`/`drive_peek` are 1541-shaped (`drive.rs:1854`, `verbs.rs:1085-1130`) | MISSING | no VICE function ported for this; TRX64's monitor views |

### B. VIA1 — `via1d1541.c`

| ID | VICE | function | what it does for the 1571 | TRX64 today | verdict | notes |
|---|---|---|---|---|---|---|
| B1 | `iec/via1d1541.c:62-82` | `via1d1541_store/read/peek/dump` | `cpu_last_data`, then viacore | `drive.rs:199-210` | MATCH | |
| B2 | `iec/via1d1541.c:84-90` | `set_ca2`, `set_cb2` | empty | `viacore.rs:2398-2410` | MATCH | |
| B3 | `iec/via1d1541.c:92-110` | `set_int`, `restore_int` | `interrupt_set_irq(int_status, int_num, …)` | `viacore.rs:2410-2425` mirror `Via1Irq` | MATCH | `int_num` 0 here; the CIA is a third source (row D3) |
| B4 | `iec/via1d1541.c:112-139` | `undump_pra`, 1570/1571 branch | on restore: `drivesync_set_1571(dc, byte & 0x20)`; `glue1571_side_set((byte >> 2) & 1, drive)` | none; `Via1dBackend` does not override `undump_pra` (trait default `viacore.rs:409`) | MISSING | needs rotation + board clock handle in the backend |
| B5 | `iec/via1d1541.c:141-179` | `store_pra`, 1570/1571 branch | only on change: PA5 → `drivesync_set_1571(dc, byte & 0x20)`; PA2 → `glue1571_side_set((byte >> 2) & 1, drive)`; PA1 → `iec_fast_drive_direction(byte & 2, number)`. The `DRIVE_PC_*` branch is for 1540/41/41II only | `viacore.rs:2430-2434` empty (comment: "1570/1571 … unreached") | MISSING | PA5 = 2 MHz, PA2 = side, PA1 = fast-serial direction |
| B6 | `iec/via1d1541.c:181-249` | `undump_prb`, `store_prb` | IEC fold into `iecbus` (`drv_data`, `drv_bus`, `cpu_port`, `drv_port`); not type dependent | `viacore.rs:2436-2470`, `:2487-2505` | MATCH | |
| B7 | `iec/via1d1541.c:251-284` | `undump_pcr`, `store_pcr`, `undump_acr`, `store_acr`, `store_sr`, `store_t2l` | empty / pass-through | `viacore.rs:2472-2484` | MATCH | |
| B8 | `iec/via1d1541.c:286-288` | `reset` | empty | `viacore.rs:2536` | MATCH | `viacore_reset` does **not** call `store_pra`: PA5/PA2 state is not cleared by a drive reset (rows F3, H9) |
| B9 | `iec/via1d1541.c:290-306` | `read_pra`, 1570/1571 branch | `rotation_rotate_disk(drive)`; `tmp = (byte_ready_level ? 0 : 0x80) \| (current_half_track == 2 ? 0 : 1)`; returns `(tmp & ~DDRA) \| (PRA & DDRA)`. PA0 = 0 at half-track 2 (the track-0 stop), PA7 low while byte-ready is set, **PA1-PA6 read 0 as inputs** (the 1541 default reads 1) | `viacore.rs:2510-2519` returns `(PRA & DDRA) \| (0xff & ~DDRA)` | MISSING | needs `Rotation` (`byte_ready_level`, `current_half_track`, `rotate_disk(clk)`) |
| B10 | `iec/via1d1541.c:337-362` | `read_prb` | `(iecbus->drv_port ^ 0x85) \| 0x1a \| driveid` masked by DDRB | `viacore.rs:2522-2530`, `drive.rs:1871-1880` | MATCH | |
| B11 | `iec/via1d1541.c:364-420` | `via1d1541_init`, `via1d1541_setup_context` | names `1541Drive%uVia1` / module `1541VIA1D%u` (also for a 1571), `irq_line = IK_IRQ`, hooks | `drive.rs:569` `new_via1_ctx` | MATCH | the 1571 snapshot module is still named `1541VIA1D0` |

### C. `glue1571.c`

| ID | VICE | function | what it does for the 1571 | TRX64 today | verdict | notes |
|---|---|---|---|---|---|---|
| C1 | `iec/glue1571.c:34-41` | `glue1571_side_set(side, drive)` | `rotation_rotate_disk(drive)`; `drive_gcr_data_writeback(drive)`; `drive_set_half_track(drive->current_half_track, side, drive)` — in that order | `rotation.rs:1152` `rotate_disk`, `:1280` write-back, `:1222` `set_half_track` — all three side-blind | PARTIAL | `drive->side`, `old_side` fields (`drive.h:256,330`) |

### D. CIA — `cia1571d.c`, `iec.c`

| ID | VICE | function | what it does for the 1571 | TRX64 today | verdict | notes |
|---|---|---|---|---|---|---|
| D1 | `iec/cia1571d.c:48-68` | `cia1571_store/read/peek/dump` | `cpu_last_data`, then `ciacore_*(cia1571, addr, …)`; `ciacore` masks `addr & 15` | `ciacore.rs` core exists; no board glue for a 1571 (`Bus1581` arm 2 is the 1581's) | PARTIAL | |
| D2 | `iec/cia1571d.c:70-159` | `mos5710_*` | the 1571CR's MOS 5710 | — | MISSING | **OUT, D9** — not ported |
| D3 | `iec/cia1571d.c:161-178` | `cia_set_int_clk`, `cia_restore_int` | CIA IRQ into the drive `int_status` (its own `int_num`) | `ciacore.rs` `irq_events` drained into the core's `IntStatus` (`drive1581.rs:438-447`, source 0 there) | PARTIAL | `DRIVE_NUM_INT_SOURCES` 2 → 3 |
| D4 | `iec/cia1571d.c:185-187` | `do_reset_cia` | empty | `CiaBackend::do_reset` default | MISSING | trivial |
| D5 | `iec/cia1571d.c:189-198,200-213,219-228` | `pulse_ciapc`, `undump_ciapb`, `store_ciapb` | only act with `parallel_cable == DRIVE_PC_STANDARD`; the default is `DRIVE_PC_NONE` → no-ops | trait defaults | MISSING | parallel cable is out of scope (not in TRX64 for the 1541 either, `viacore.rs:2426`) — list in §5 |
| D6 | `iec/cia1571d.c:200-202,215-217` | `undump_ciapa`, `store_ciapa` | empty | trait defaults | MISSING | trivial |
| D7 | `iec/cia1571d.c:230-249` | `read_ciapa`, `read_ciapb` | PA: `(0xff & ~DDRA) \| (PRA & DDRA)`; PB: `byte = 0xff` (no cable) → `(byte & ~DDRB) \| (PRB & DDRB)` | none (`NoPorts` reads `PRx \| !DDRx`, `ciacore.rs:576`, the same value, but the board needs its own backend) | MISSING | |
| D8 | `iec/cia1571d.c:251-257` | `read_ciaicr`, `read_sdr` | empty | trait defaults `ciacore.rs:556-559` | MISSING | trivial |
| D9 | `iec/cia1571d.c:259-266` | `store_sdr` | `iec_fast_drive_write(byte, number)` — a stock C64 has no burst path, so it goes nowhere (row J1) | `drive1581.rs:250` `store_sdr` counts `bytes_out` | PARTIAL | D7: the drive side in full |
| D10 | `iec/cia1571d.c:268-326` | `cia1571_init`, `cia1571_setup_context`, `cia1571_set_timing(1000000, 50)` | `calloc`, name `CIA1571D%u`, `irq_line = IK_IRQ`, TOD ticks 1 000 000/s at 50 Hz | `CiaCore::new(name)` + `set_timing(1_000_000, 50)` | PARTIAL | TOD counts drive cycles at "1 MHz" even when the drive runs at 2 MHz |
| D11 | `iec/iec.c:87-106` | `iec_drive_reset` (CIA part) | `ciacore_reset(cia1571)` for 1570/1571 | `CiaCore::reset(backend)` `ciacore.rs:993` | PARTIAL | |

### E. WD1770 — `wd1770.c`, `fdd.c`

| ID | VICE | function | what it does for the 1571 | TRX64 today | verdict | notes |
|---|---|---|---|---|---|---|
| E1 | `iec/wd1770.c:175-194` | `wd1770d_init` | `calloc`; **`is1772 = 0`**; **`clock_frequency = 2` for every drive type, 1571 included**; `fdd_init(4*number, drives[0])` | `wd177x.rs:135-160` `Wd1770::new`: `is1772 = true` (the 1581 board's choice, Spec 872 §10.1) | PARTIAL | a constructor for the 1770; step-rate table row 0 |
| E2 | `iec/wd1770.c:204-229,811-817` | `wd1770_execute`, idle/type -1/0, type IV, command tail | microcode | `wd177x.rs:187-250` | MATCH | read head, idle, type IV |
| E3 | `iec/wd1770.c:230-372` | `wd1770_execute` type I | step/seek/restore with verify | `wd177x.rs:257-340` | MATCH | read steps 0-7 |
| E4 | `iec/wd1770.c:373-595,596-798` | `wd1770_execute` type II, III | read/write sector, read address/track, write track | `wd177x.rs:402` `type2`, `:642` `type3` | MATCH | VICE read in full; the TRX64 bodies not re-read in this phase — the 1581 gates (`drive1581_gate`, `fdc_controller_gate`) run them; step 4 re-runs |
| E5 | `iec/wd1770.c:821-887` | `wd1770_store` | command decode via `wd_commands[]`, `clk += fdd_rotate(...)`, `step = 0`, execute | `wd177x.rs:851-883` | MATCH | |
| E6 | `iec/wd1770.c:889-922` | `wd1770_read`, `wd1770_peek` | status read clears `irq` | `wd177x.rs:885-910` | MATCH | |
| E7 | `iec/wd1770.c:931-941` | `wd1770_reset` | zero registers, `step = -1`, `clk = *cpu_clk_ptr` | `wd177x.rs:912` | MATCH | **not called for a 1570/1571** (`iec.c:100-113` resets the WD for the 1581 only) |
| E8 | `iec/wd1770.c:945-981` | `wd1770_attach_image`, `wd1770_detach_image` | accept **D81/D1M only** (`-1` for D71/G71) | 1581 attach path | MATCH | the 1571's WD never gets an image: no D71 reaches the MFM side |
| E9 | `iec/wd1770.c:983-996` | `wd1770_set_side`, `wd1770_set_motor`, `wd1770_disk_change` | only `cia1581d.c:136-137,196` call them; nothing calls them on a 1571 | — | MATCH | `fdd.motor` stays 0 on a 1571 |
| E10 | `iec/wd1770.c:998-1012` | `wd1770d_store/read/peek` | `addr & 3`, `cpu_last_data` | `Bus1581` arm 3 (`drive1581.rs:306-330`) | MATCH | map position differs (`$2000-$2FFF`, row A1) |
| E11 | `iec/wd1770.c:1014-1128` | `wd1770_snapshot_write/read_module` | module `WD1770<n>` + FDD module | `wd177x.rs:925-960` | MATCH | **`iec_drive_snapshot_write` writes no WD module for a 1570/1571** (`iec.c:265-274`): its state is not in a 1571 snapshot (row H21) |
| E12 | `iec/fdd.c:92-115,559-577,578-624` | `fdd_init`, `fdd_rotate`, `fdd_index*`, `fdd_track0`, `fdd_write_protect`, `fdd_disk_change` | no motor / no image → `fdd_rotate` returns `bytes_in` unchanged | `fdd.rs` `Fdd::new`, `:475-505` | MATCH | |
| E13 | `iec/fdd.c:689-723` | `fdd_seek_pulse` | `track` moves only with the motor, **but `drive->current_half_track = (track + 1) * 2` is assigned unconditionally** (`:708`) — a WD seek/step/restore on a 1571 drags the GCR head to half-track 2 | `fdd.rs:557-565` drops the `current_half_track` write ("the UI's `current_half_track` is `head()`") | PARTIAL | `Fdd` has no link to the drive. Q8 |

### F. Drive sync / clock — `drivesync.c`, `drive.c`

| ID | VICE | function | what it does for the 1571 | TRX64 today | verdict | notes |
|---|---|---|---|---|---|---|
| F1 | `drivesync.c:39-51` | `drive_sync_cpu_set_factor`, `drivesync_factor` | `cpud->sync_factor = clock_frequency * sync_factor` | `Drive1581::run_cycles(.., sync_factor_1mhz * CLOCK_FREQUENCY_1581)` (constant 2, `drive1581.rs:38,604`); 1541 `drive.rs:1267` (×1) | PARTIAL | the 1571 needs a **runtime** `clock_frequency` field |
| F2 | `drivesync.c:53-62` | `drive_set_machine_parameter` | `sync_factor = floor(65536 * 1e6 / cycles_per_sec)` | `drive.rs:608`, `Timing::drive_sync_factor` (Spec 863) | MATCH | |
| F3 | `drivesync.c:64-76` | `drivesync_set_1571(drv, new_sync)` | if `rom_loaded`: `rotation_rotate_disk(drives[0])` (at the old rate), `rotation_init(new_sync ? 1 : 0, dnr)`, `clock_frequency = new_sync ? 2 : 1`, `drivesync_factor` | none | MISSING | `clock_frequency` is **not** reset by a drive reset (`viacore_reset` calls no hook, `drivecpu_reset` neither); the DOS writes PA5 itself at init |
| F4 | `drivesync.c:86-117` | `drivesync_clock_frequency(unit, type)` | 1540/41/41II/**1570/1571** → 1; 1581 → 2 | 1541: constant 1; 1581: constant 2 | PARTIAL | |
| F5 | `drive.c:272-287`, `:421-434` | `drive_init`, `drive_set_disk_drive_type` | `rotation_init((clock_frequency == 2) ? 1 : 0)` at init; `rotation_init(0)` at a type switch; `drive0->side = drive1->side = 0`; `drivesync_factor` | `Drive1541::new`, `set_board_type`/`force_board_type` (`drive.rs:689-750`) | PARTIAL | |
| F6 | `drivecpu.c:353-399` | `drivecpu_execute` | `cycle_accum += sync_factor * tcycles` in ≤10 000-cycle chunks, `stop_clk += cycle_accum >> 16`; **the factor is read at the start of the call** — a PA5 store inside a slice changes the factor for the next slice only | `drive.rs:1267-1280` `advance_stop_clk`, `drive1581.rs:580` | MATCH | the same slicing makes the change take effect at the same place |

### G. Rotation — `rotation.c`

| ID | VICE | function | what it does for the 1571 | TRX64 today | verdict | notes |
|---|---|---|---|---|---|---|
| G1 | `rotation.c:93-109` | `rotation_init(freq, dnr)` | `frequency = freq`; `accum, ue7_counter, uf4_counter, fr_randcount, filter_*, write_flux, PulseHeadPosition, so_delay, cycle_index, ref_advance = 0`, `xorShift32 = 0x1234abcd`; **not** `last_read_data`, `bit_counter`, `seed`, `speed_zone`, `rotation_last_clk` | field `frequency` `rotation.rs:109`; no function | MISSING | |
| G2 | `rotation.c:111-137` | `rotation_reset` | zero the engine state at the current drive clock | `rotation.rs:390` `reset(clk)` | MATCH | |
| G3 | `rotation.c:139-143` | `rotation_speed_zone_set` | zone, `ue7_dcba` | `rotation.rs:414` | MATCH | |
| G4 | `rotation.c:145-220` | `rotation_table_get/set` | the snapshot copy of the engine; **`frequency` is not in it** — it comes back via `unit->clock_frequency` | `drive_snapshot.rs:279` writes `clock_frequency = 1`; the reader leaves `frequency` alone (`:427-440` comment) | PARTIAL | the DRIVE module's byte must carry the real value and restore `frequency` |
| G5 | `rotation.c:572-613` | `rotation_1541_gcr_cycle` | `one_rotation = frequency ? 400000 : 200000`; `ref_cycles = cpu_cycles << (frequency ? 3 : 4)` | `rotation.rs:979-1010` has both arms | MATCH | never run with `frequency = 1`; step 3 adds the test |
| G6 | `rotation.c:339-570` | `rotation_1541_gcr` (circuit) | the read/write channel; `frequency` enters only through G5 | `rotation.rs:779-977` | MATCH | 1541-gated; not re-diffed here |
| G7 | `rotation.c:989-1100` | `rotation_1541_simple` | dxx images: `accum += rot_speed_bps[frequency][zone] * tdelta` | `rotation.rs:1034-1150`, `ROT_SPEED_BPS[self.frequency]` | MATCH | used for D64 **and D71** (`complicated_image_loaded` false) |
| G8 | `rotation.c:1106-1125` | `rotation_rotate_disk` | motor check, wobble, complicated vs simple | `rotation.rs:1152-1170` | MATCH | |
| G9 | `rotation.c:1134-1160` | `rotation_sync_found`, `rotation_byte_read` | | `rotation.rs:1176`, `:1190` | MATCH | |
| G10 | `rotation.c:944-987`, `:621,643` | `rotation_1541_p64_cycle`, `PulseStreams[side][half_track]` | P64 | `rotation.rs:1021-1035` stub (panics) | MISSING | **OUT** (P64 is out for every drive) |
| G11 | `rotation.c` (GCR path) | the GCR track the head sits on is `GCR_track_start_ptr` / `GCR_current_track_size`, set by `drive_set_half_track` (H1) — the engine itself does not know `side` | TRX64 recomputes `tracks[current_half_track - 2]` at nine sites (`rotation.rs:443,458-462,492,550,569,623,703,1239`) | PARTIAL | one `track_idx()` = `current_half_track - 2 + side * tmp` replaces all nine (identical for side 0) |

### H. `drive.c`, `driveimage.c`, `drive-check.c`, ROMs, `iec.c`

| ID | VICE | function | what it does for the 1571 | TRX64 today | verdict | notes |
|---|---|---|---|---|---|---|
| H1 | `drive.c:689-733` | `drive_set_half_track(num, side, drive)` | clamp: 1540/41/41II/1551/**1570**/2031 > `DRIVE_HALFTRACKS_1541` (84), **1571** > `DRIVE_HALFTRACKS_1571` (84), min 2; side stored; `tmp = (image && type == G71) ? 84 : 70` ("FIXME: why would the offset be different?"); `GCR_track_start_ptr = tracks[ht - 2 + side*tmp]`, head offset rescaled by the new size | `rotation.rs:1222-1257` side-0 only (`self.side = 0`) | PARTIAL | `side`, `old_side`; D71 side 1 starts at slot 70, G71 at slot 84 |
| H2 | `drive.c:739-747` | `drive_move_head` | write-back, then `drive_set_half_track(ht + step, drive->side)` — the side is kept | `rotation.rs:1264-1269` calls `set_half_track(new)` which zeroes the side | PARTIAL | |
| H3 | `drive.c:749-847` | `drive_gcr_data_writeback` | `half_track = ht + side*tmp`; G64/G71: `disk_image_write_half_track(.., half_track, &tracks[half_track-2])`; dxx: skip beyond `max_half_tracks`; **D71 can never be extended** | `rotation.rs:1280-1315`; `dirty_half_track` has no side | PARTIAL | D71 `max_half_tracks = 140`: a write on side 1 beyond half-track 70+… is dropped silently by VICE's own test (`half_track > max_half_tracks`) |
| H4 | `drive.c:849-870` | `drive_gcr_data_writeback_all` | per unit | `rotation.rs:1342` | MATCH | |
| H5 | `drive.c:162-296` | `drive_init` | head at half-track 36, `byte_ready_level = 1`, `read_write_mode = 1`, … | `Rotation::new` `rotation.rs:318` (`current_half_track: 36`) | MATCH | |
| H6 | `drive.c:405-445` | `drive_set_disk_drive_type` | see F5 | `drive.rs:689-750` (power-gated) | PARTIAL | |
| H7 | `drive.c:577-609` | `drive_cpu_trigger_reset`, `drive_reset` | `drivecpu_reset` + `machine_drive_reset`; **the mechanism, `side`, `clock_frequency`, `rotation` are not touched** | `drive.rs:1177-1262` `cold_reset` ends in `self.rotation = Rotation::new()` and re-attaches the disk | PARTIAL | for a 1571 the reset must keep `side`/`clock_frequency`/head (Q9) |
| H8 | `driveimage.c:45-74` | `drive_image_type_to_drive_type` | D71/G71 → 1571 | `DiskKind::board()` `drive.rs:40` | PARTIAL | |
| H9 | `driveimage.c:76-166` | `drive_check_image_format` | D64/G64/P64/D67 → any of 1540/41/41II/1551/**1570/1571**/…; **D71 and G71 → 1571 (and 1571CR) only — a 1570 refuses them** | `Drive1541::medium_fits` `drive.rs:782` (`kind.board() == board_type`) | PARTIAL | a many-to-many table; Q3 |
| H10 | `driveimage.c:169-227` | `drive_image_attach` | `complicated_image_loaded = P64 \|\| G64 \|\| G71`; D71 is the simple engine; `drive_set_half_track(current, side)` | `rotation.rs:1364-1430` (`WritebackKind::G64` only) | PARTIAL | |
| H11 | `driveimage.c:230-286` | `drive_image_detach` | write-back, free tracks, `detach_clk` | `rotation.rs:1462` | MATCH | |
| H12 | `drive-check.c:91-104,107-128` | `drive_get_num_heads`, `drive_get_half_tracks` | **1570 → 1 head, 1571 → 2**; 84 half-tracks | none | MISSING | |
| H13 | `drive-check.c:264-343` | `drive_check_parallel_cable`, `…_profdos`, `…_supercard`, `…_stardos` | which options a 1570/71 may carry (parallel cable, ProfDOS, SuperCard; not StarDOS) | none | MISSING | OUT — option hardware (§5) |
| H14 | `iec/iecrom.c:113-123,150-205,207-266`; `driverom.h:43-46,93-94` | `iecrom_load_1570/1571`, `iecrom_setup_image`, `iecrom_check_loaded` | ROM `dos1570-315090-01.bin` / `dos1571-310654-05.bin`, **exactly 0x8000 bytes**, `rom` = the whole image at `$8000` | 1581 analogue: `DOS1581_FILES`, `set_rom_1581`, `load_rom_1581` (`drive.rs:752-780`), `Machine::find_1581_dos`/`no_1581_dos` (`lib.rs:3657-3690`), `boot_from_dir` (`lib.rs:3700-3735`) | PARTIAL | one more name list per board, same pattern |
| H15 | `iec/iec.c:87-128` | `iec_drive_reset` | 1570/1571: `viacore_reset(via1d1541)`, `ciacore_reset(cia1571)`; **no `wd1770_reset`** (1581 only); `iecieee_drive_reset` resets VIA2 | `drive1581.rs:543-577` (1581 shape); `drive.rs:1177` (1541 shape) | MISSING | for the 1571 |
| H16 | `iec/iecieee/iecieee.c:46-67` | `iecieee_drive_reset` | VIA2 reset for 1570/1571 as for 1541 | `drive.rs:1226-1240` | MATCH | |
| H17 | `iec/iec.c:207-299` | `iec_drive_snapshot_read/write` | 1570/1571: module `1541VIA1D<n>` then `CIA1571D<n>`; **no WD module**; VIA2 follows from `iecieee` (`iecieee.c:71-110`) | `drive_snapshot.rs:647-668` writes VIA1, VIA2 | MISSING | order: DRIVE, DRIVECPU, VIA1, CIA, VIA2 |
| H18 | `drive/drivecpu.c:590-640,695-740` | `drivecpu_snapshot_write/read_module` | 1570/1571 save 0x800 bytes of RAM | `drive_snapshot.rs:480-640` (1541) | MATCH | |
| H19 | `drive/drive-snapshot.c:162-354,356-639` | `drive_snapshot_write_module`, `…read_module` | DRIVE module: `clock_frequency` byte, `current_half_track + side*84` word, `type` dword; read: `half_track > 85` → side 1, `-84` (`:602-613`) | `drive_snapshot.rs:263-336,335-478`: constant 1 / 1541; the reader notes "side handling is 1571 only" | PARTIAL | |
| H20 | `drive/drive-snapshot.c:857-987` | `drive_snapshot_write/read_gcrimage_module` | writes `MAX_TRACKS_1571 * 2 = 140` slots; reads ≤ 168; read side forces `complicated_image_loaded = 1` | `drive_snapshot.rs:680-840` (140 written, ≤168 read; minor 3.2 adds `complicated_image_loaded`) | PARTIAL | a **D71** (side 1 = slots 70-139) fits in 140; a **G71** (side 1 = slots 84-167) loses slots 140-167 in VICE and would in TRX64 — Q7 |
| H21 | `drivecpu.c:480-492` | `dname` | log name | — | MATCH | not machine state |
| H22 | `driverom.c:254-262` | `driverom_initialize_traps` | idle trap `$EC9B`/`$EBFF` for 1570/1571 | — | MATCH | N/A: TRX64 runs every drive cycle, no trap-idle (§5) |

### I. Disk images — `diskimage/`

| ID | VICE | function | what it does for the 1571 | TRX64 today | verdict | notes |
|---|---|---|---|---|---|---|
| I1 | `diskimage.c:80-128` | `disk_image_speed_map` D71/G71 | D71: `track > 35 → track -= 35`; **G71: `track > 42 → track -= 42`** ("is this correct?") | `gcr.rs:131` `d64_speed_zone` (D64) | MISSING | G71's `42` matters only for empty-track sizes |
| I2 | `diskimage.c:130-285` | `disk_image_sector_per_track`, `raw_track_size`, `gap_size`, `header_gap_size`, `sync_size` | D71/G71 = the D64 tables through I1 | `gcr.rs` D64 tables | PARTIAL | |
| I3 | `fsimage-check.c:50-102` | `fsimage_check_sector` D71 | `track > 35`: `track -= 35`, `sectors = NUM_BLOCKS_1541 (683)`; max track 70 | `gcr.rs:155` `d64_linear_sector` | MISSING | |
| I4 | `fsimage-check.c:140-153` | `fsimage_check_sector` G71 | shares G64's branch, "does this handle the second side?" — it does not (max 42) | — | MATCH | only the virtual-drive path uses it (§5) |
| I5 | `fsimage-probe.c:195-241` | `disk_image_check_for_d71` | size 349 696 or 351 062 (1366 error bytes); `tracks = 70`, `max_half_tracks = 140`; error map = the trailing 1366 bytes | `gcr.rs:103` `d64_tracks_for_len` (D64 only); `detect_media_kind` `main.rs:13795` | MISSING | |
| I6 | `fsimage-probe.c:495-505` | `disk_image_check_for_gcr` G71 | header `GCR-1571` → G71; `tracks = header[9]/2`, `max_half_tracks = header[9]` | `detect_media_kind` tests `GCR-1541` only (`main.rs:13803`); the seek helper accepts both magics | PARTIAL | |
| I7 | `fsimage-dxx.c:149-334` | `fsimage_read_dxx_image` | D71: tracks 1…70 at slots `track*2-2`; two-single-sides case (BAM byte `$03` bit 7 clear → side 2 gets its own ID from the BAM at 53/0 and restarts track numbers); **a D64 into a 1571 gets side 2 filled "unformatted"** at slot `(36+track)*2-2`; the inter-track skew accumulator runs across all tracks | `gcr.rs:287-400` `from_d64` (D64 only; D71 and the 1571 cases missing) | PARTIAL | see surprise S1, S2 |
| I8 | `fsimage-dxx.c:47-147` | `fsimage_dxx_write_half_track` | `track = half_track / 2`; D71 side 1 arrives as `ht + 70` | `gcr.rs:842` `write_dxx_half_track` (D64) — keeps the old bytes of an undecodable sector; no error-info map | PARTIAL | the deviation (recorded there) applies to D71 too — Q6 |
| I9 | `fsimage-dxx.c:336-482` | `fsimage_dxx_read/write_sector` | the virtual drive's sector access | — | MISSING | N/A, §5 |
| I10 | `fsimage-gcr.c:53-75` | `fsimage_read_gcr_image` | all `MAX_GCR_TRACKS` (168) slots; beyond `max_half_tracks` an empty track of `disk_image_raw_track_size(type, slot/2)` zero bytes | `gcr.rs:409-460` `from_g64`: 84 slots | PARTIAL | |
| I11 | `fsimage-gcr.c:79-120,125-174` | `fsimage_gcr_seek_half_track`, `fsimage_gcr_read_half_track` | accept `GCR-1541` and `GCR-1571`, `num_half_tracks ≤ 168`; offset 0 → 0x55-filled empty track | `gcr.rs:1065-1160` | MATCH | |
| I12 | `fsimage-gcr.c:185-277` | `fsimage_gcr_write_half_track` | in place; extends the file for a never-written track (offset table + speed table) | `gcr.rs` `write_gcr_half_track` | PARTIAL | G71 `half_track` up to 168; the extend path writes the speed byte at `12 + (half_track-2+num_half_tracks)*4`; not re-read on the TRX64 side |
| I13 | `fsimage-create.c:94-96,430-499` | `fsimage_create` D71, G71 | blank D71 size; G71 header, 84 "tracks" × 2, side-2 headers numbered from 36 | none (TRX64 creates no images; tests use `c1541`) | MISSING | not needed: the spec's test images come from `c1541 format … d71` |

### J. Fast serial, drive side (D7)

| ID | VICE | function | what it does for the 1571 | TRX64 today | verdict | notes |
|---|---|---|---|---|---|---|
| J1 | `c64/c64fastiec.c:43,61-68,100-118` | `fast_drive_direction[]`, `c64fastiec_init`, `iec_fast_drive_write`, `iec_fast_drive_direction` | direction stored (init 1 = output); the write reaches CIA1/CIA2 only with `burst_mod != NONE` — so by default nowhere | `drive1581.rs:43` `FastSerialLog` (`pb5_changes`, `bytes_out`), `fast_dir` (init false) | PARTIAL | same pattern for PA1 + SDR. The initial direction differs (VICE 1, TRX64 1581 false): a log nobody reads at reset |
| J2 | `c64/c64fastiec.c:70-98` | `c64fastiec_fast_cpu_write` | C64 → `ciacore_set_sdr(unit->cia1571, data)` | `ciacore.rs:1715` `set_sdr` exists | MISSING | **OUT, D7** (C64 side / `BURST_MOD_*`) |
| J3 | `c64/c64fastiec.c:46-59` | `set_burst_mod` | CIA1/CIA2 burst mod | — | MISSING | **OUT, D7** |

**Row counts** (98 rows): MATCH 40 · PARTIAL 31 · MISSING 27. Of the 27 MISSING, 8 are outside the port by
decision or because TRX64 has no such layer (D2 1571CR, D5 parallel cable, G10 P64, H13 option hardware,
I9 virtual-drive sector access, I13 image creation, J2/J3 C64-side burst): **19 to build**, two of them
(A4 and A5, the RAM expansion) only if the owner says yes (Q5).

## 3. Every place TRX64 decides by board type today — and what it needs

| # | Place | Today | Needs for 1570/1571 |
|---|---|---|---|
| 1 | `iec.rs:50-65` `DriveType` (+ `:300` `unit_type`, `:424` `iec_drive_write_typed`, `:621-650` `recompute_drv_bus_unit`, `:659-685` `atn_signal_for`) | `Drive1541` is documented as the default branch (1540/41/**70/71**/…) | 1570/1571 must take the **`Drive1541` arms** at every one of these. Whether they get variants of their own is Q1 |
| 2 | `drive.rs:32-65` `DiskKind` {D64,G64,D81}, `board()`, `name()`, `board_name()` | one board per kind, equality test in `medium_fits` (`:782`) | add D71, G71; `board()` becomes a *fits* relation (D64/G64 → 1541/1570/1571; D71/G71 → 1571) |
| 3 | `drive.rs:423-` `Drive1541` fields `board_1581`, `rom_1581` (`:552,556`); `board_type()` (`:660`), `cpu()` (`:677`), `set_board_type`/`force_board_type` (`:689-750`) | 2 boards | a third arm, or an enum (§6) |
| 4 | `drive.rs:752-780` `DOS1581_FILES`, `set_rom_1581`, `load_rom_1581`, `has_rom_1581`; `:887-923` `load_rom`, `set_rom`, `set_rom_1541` | a ROM per board; 32 KiB exact for the 1581 | `dos1571-310654-05.bin`, `dos1570-315090-01.bin`, exactly 32 KiB; the 1541's 16 KiB form stays 1541-only |
| 5 | `drive.rs:837` `mount`, `:1513-1560` `attach_disk_with_unreported_write`, `:1564` `detach_disk`, `:1583-1640` flush/sync, `:1621` `disk_as_written` | the 1581 arm vs the GCR arm (`DiskKind::D81 => None`) | D71/G71 → GCR image with sides; D64 in a 1571 → image + unformatted side 2 |
| 6 | `drive.rs:1399-1450` `run_cycles`; `:1267` `advance_stop_clk`; `:1348` `atn_edge_to_via1_ca1`; `:1380` `reset_pc`; `:1177` `cold_reset`; `:960` `reset_keeping_disk`; `:978` `latch_rom`; `:991` `power_on_reset` | `if let Some(b) = self.board_1581` early-outs | a third dispatch |
| 7 | `drive.rs:1139` `half_track()`, `:1150` `ports()`, `:1840` `led_on()`, `:1854` `drive_peek()`, `:1937` `sample_pc_change`, `:1659-1690` snapshot accessors, `:1693-1735` `part()`/`restore_part()` (`board_type: u32` 1541/1581) | | 1571 variants; `part().board_type` 1570/1571 |
| 8 | `drive.rs:2042-2140` `pair_*` (slot types, catch-up, fold, ATN) | `board_type()` into the IEC core | report the IEC class (`Drive1541`) |
| 9 | `lib.rs:3531-3556` `Machine::set_drive_type` (accepts exactly 1541/1581); `:3657-3690` `find_1581_dos`/`no_1581_dos`; `:3700-3735` `boot_from_dir` (loads each DOS per position); `:3175` `sync_drive_slots`; field `rom_1581_searched` (`:604`) | | 1570/1571; one DOS search per board |
| 10 | `lib.rs:3886,4279` block-read lane: `drive8.rotation.current_half_track as u8` | track = half-track only | side → physical track `ht/2 + 35*side` for the read-set lane (Spec 784/907 records) |
| 11 | `drive_snapshot.rs:126-170` `capture_drive1541` / `:172-` `restore_drive1541` (`blob_drive_type`), `:263-336` DRIVE module, `:647-668` VIA modules, `:680-840` GCRIMAGE, `:849-1050` 1581 variants | 1541 / 1581 | 1571 variants: type dword, clock_frequency, side word, CIA module, 168/140 slots |
| 12 | `c64re_snapshot.rs:1719` (`drivePart` write), `:2046-2160` (`restore_drive_b`, `node_board_type`, `prepare_drive_types`: `1581 → Drive1581, _ → Drive1541`), `:2106` (`kind`: g64/d81/else d64), `:1801,1946` (1581 host controller) | | `boardType` 1570/1571; kinds `d71`/`g71` |
| 13 | `c64re_v2.rs:511-570` `drive_blob_from_section` (format 2, drive A section: 2 KiB RAM + 2 VIAs → a `drive1541` blob) | 1541 only | out of scope unless the board's own format carries a 1571 (not in the spec) — Q10 |
| 14 | `vsf_export.rs:393` | "the export stays a 1541 thing" — skips a 1581 | 1571 written (D10): DRIVE8, DRIVECPU0, `1541VIA1D0`, `CIA1571D0`, `VIA2D0` |
| 15 | `trx64-session/src/lib.rs:271-277,352` | the board type survives a C64 power cycle: only `a_1581` special-cased | generalise to the third type |
| 16 | `trx64-daemon/src/main.rs:8113-8150` `session/drive_type` ("1541"/"1581" only; error text names both); `:8005` `session/drive_power` (`refuse_1581_without_dos`, `:1172`) | | "1570"/"1571"; the same DOS-missing refusal |
| 17 | daemon media: `:9454-9490`, `:9845-9860`, `:10139-10311`, `:10453-10458`, `:14416` (mount paths), `:13725-13830` `MediaKind` + `detect_media_kind` (GCR-1541 magic, D64 length walk, D81 size), `:14536-14570` `disk_kind_from_format`/`disk_format_of`/`medium_fits_at`, `:15535,16861,17595` (reference media) | | D71 length (349 696/351 062), `GCR-1571` magic, `.d71`/`.g71` names; refusals name the drive |
| 18 | daemon status: `:14186-14290` `drive_status_json_at` — the 1581 branch, and a 1541 branch with **`"type": "1541"` literal**, `halfTrack`/`track` from `current_half_track` only | | board name; `side`, physical track, `clockFrequency` (and WD/CIA panel facts) |
| 19 | daemon `drives_json` `:14570-14600`, `media_identity.rs:140-151` (`format: kind.name()`) | `board_name()` | follows 2/3 |
| 20 | `trx64-ffi/src/lib.rs:497` `set_drive_type` (string forwarded to `session/drive_type`), `records.rs:431`, `API.md`, `tests/drives.rs` | no board parsing in the FFI | docs + test only |
| 21 | `trx64-cli/src/lib.rs:90-120` (ROM dir candidates, help names the 1581 DOS), `ftcolor.rs:54` (extension bucket d64/g64/d81/p64), `sandbox_cmd.rs:606,640` (`DiskKind` from the reference format) | | the two DOS names; `d71`/`g71` extensions; sandbox kinds |
| 22 | `trx64-monitor/src/verbs.rs:1085-1130` (`drive` view: a 1581 branch, else half-track view), `:2254-2262` (`iec` view: `$4001`/`$1800` by board — a 1571 is `$1800` like the 1541), help `:410,433,464` | | side, clock (1/2 MHz), WD/CIA registers; `identify` kinds |
| 23 | docs: `README.md`, `docs/FEATURES.md`, `MONITOR.md`, `trx64-ffi/API.md`, `specs/README.md` row (C64RE repo) | 1541/1581 | mention 1570/1571 |

## 4. What VICE does that surprised me (each is a port-exactly question, §7)

- **S1 — "a D64 in a 1571" asks for unit 8.** `fsimage_read_dxx_image` (`fsimage-dxx.c:187`) decides
  `double_sided_drive` with `drive_get_disk_drive_type(image->device)`. `device` is `DISK_IMAGE_DEVICE_FS`
  = **0** (`diskimage.h:60`), and `drive_get_disk_drive_type(int dnr)` takes a *drive number*. So the test
  is "is unit 8 a 1571?", whichever unit the image goes into. Only a **1571** triggers it, never a 1570.
- **S2 — the unformatted side 2 does not sit where the head reads it.** The fill is at slot
  `(36 + track) * 2 - 2` (`fsimage-dxx.c:194`, i.e. from slot 72); `drive_set_half_track` reads side 1 from
  slot `ht - 2 + 70` (from slot 70). Track 1 of side 1 is therefore the D64's own track 36 (slot 70), not
  the fill.
- **S3 — a 1570 can mount neither D71 nor G71** (`driveimage.c:101-106,123-128`: 1571/1571CR only). The
  spec's test "a 1570 reads side 0" is not a D71 test then; and a 1570 whose DOS sets PA2 reads the D64's
  tracks 36+ (S2) — D2's "does what VICE does".
- **S4 — the 1571's WD1770 is a stub in VICE.** `wd1770_reset` is not called (`iec.c:100-113`), no image is
  ever attached (`wd1770_attach_image` takes D81/D1M only), motor and side are never set, **`is1772 = 0`**
  and **`clock_frequency = 2` regardless of the drive's 1 MHz** (`wd1770d_init`, with the programming note
  "all drives with a wd177x have this clock frequency"), and no WD module is written to a snapshot
  (`iec.c:265-274`). A D71 therefore never reaches the MFM side; `U0>M1` selects GCR 1571 mode, not MFM.
- **S5 — `fdd_seek_pulse` moves the GCR head** (`fdd.c:708`) unconditionally, motor or not (row E13).
- **S6 — D71 and G71 are laid out differently in `gcr->tracks[]`**: side 1 starts at slot **70** for a D71
  and **84** for a G71 (`drive.c:719`, `:759`; the source says "FIXME: why would the offset be
  different"). The `GCRIMAGE` snapshot module writes only slots 0-139 (`MAX_TRACKS_1571*2`), which covers a
  whole D71 and cuts a G71 at slot 139.
- **S7 — PA1-PA6 of VIA1 read 0** on a 1570/1571 as inputs (`via1d1541.c:302-305`), where the 1541 reads 1.
- **S8 — a drive reset does not reset `clock_frequency` or `side`** (`viacore_reset` calls no
  `store_pra`; `drivecpu_reset` and `drive_cpu_trigger_reset` touch neither). Only the DOS's own PA writes do.
- **S9 — D71 uses the simple rotation engine** (`complicated_image_loaded` is true for G64/G71/P64 only,
  `driveimage.c:222-224`); G71 the circuit one. The `.c64re` GCRIMAGE reader forces 1 on restore
  (`drive-snapshot.c:975`), TRX64 saves the flag (3.2).
- **S10 — the VIA1 module keeps the name `1541VIA1D<n>`** in a 1571 snapshot; the CIA is `CIA1571D<n>`.
- **S11 — D71 with error bytes**: VICE feeds `error_info.map[sectors]` into `gcr_convert_sector_to_GCR`
  (`fsimage-dxx.c:272-279`). TRX64 accepts the 351 062-byte length for a D64 but **applies no errors**
  (`gcr.rs:830-835`).
- **S12 — `drivesync_set_1571` has an `if (rom_loaded)` guard** and runs `rotation_rotate_disk` *before*
  `rotation_init`: the engine is caught up at the old rate, then its counters are zeroed.

## 5. Not part of the port (listed so the owner sees what is left out and why)

- **Out by decision:** MOS 5710 / 1571CR (D9: `memiec.c:200-247`, `cia1571d.c:70-159`); the C64-side burst
  (`c64fastiec_fast_cpu_write`, `set_burst_mod`, D7); P64.
- **Option hardware around the CIA/VIA, not in TRX64 for the 1541 either:** parallel cable
  (`DRIVE_PC_*`; the CIA's PB hooks, `pulse_ciapc`, `c64parallel.c:312` flagging `cia1571`), ProfDOS,
  SuperCard, DolphinDOS, StarDOS (`drive-check.c:264-370`). Default `DRIVE_PC_NONE`. Not in the spec:
  would be a separate spec.
- **No equivalent in TRX64 by design (true drive only):** `drive_set_disk_memory`, `drive_set_last_read`
  (`drive.c:107-156`, the virtual-drive sync), `fsimage_dxx_read/write_sector` and the vdrive layer,
  `drive_enable/disable` (Spec 870's power replaces it), trap-idle (`driverom_initialize_traps`), ROM
  snapshot modules (`driverom_snapshot_*`; a TRX64 checkpoint holds no ROM, Spec 870 §9), drive sound,
  LED colours, UI, resources/cmdline.

## 6. Architecture proposal

The question is where a second board with its own parts lives. Everything the 1571 needs from existing code
(`DriveCore6510`, `viacore`, `ciacore`, `wd177x`/`fdd`, `Rotation`, `gcr`) is already a free-standing
module; what differs is the **bus** (memory map), the **board glue** (PA hooks, CIA hooks) and the
**position plumbing**.

### 6.1 Where the board lives

**Option A — a separate board `Drive1571`, beside `Drive1581`** (`board_1571: Option<Box<Drive1571>>` in
`Drive1541`, one struct for 1570 and 1571 with a `is_1570` flag: same ROM size, one head, the same board).
- It owns: `DriveCore6510`, `IntStatus`, 2 KiB RAM, 32 KiB ROM, VIA1+VIA2 `ViaContext`, CIA `CiaCore`,
  `Wd1770`, `IecbusT`, its own `Rotation`, `clock_frequency`, `fast_dir`/`FastSerialLog`, `Bus1571`.
- 1541 risk: **none in the 1541 hot path** — `DriveBus` and `Drive1541::run_cycles` are not edited. The
  shared edits (`Rotation` side index, `GcrImage` slot count, `Via1dBackend` branches) are additive and
  identical for side 0 / 1541 — proven by the existing gates (§8 step 3). Same shape the owner accepted for the 1581.
- Cost: a copy of the VIA1/VIA2/rotation bus plumbing (≈230 lines of `DriveBus`, `drive.rs:83-311`: `via*_with_backend`,
  alarm replay, IRQ mirrors) in `Bus1571` — shared underneath (`viacore`, `Rotation`), duplicated on top; a
  third arm at the 41 `board_1581` references in `drive.rs` (59 across core, daemon, session, monitor) and the doors in §3.

**Option B — `Drive1541` gains the 1571's parts behind a type field** (VICE: one `diskunit_context_t`, a
`switch (type)`).
- 1541 risk: the 1541's `DriveBus::read/write` gets a type test on every drive-bus access (the hottest
  path of the emulator), or the bus becomes generic over the map (`DriveBus<M>`) and `Drive1541` is
  refactored; `Drive1541` gains a CIA and a WD that every 1541 clone/snapshot would carry (`Clone` is
  required, `drive.rs:420`); `DrivePart`/checkpoint layout touches the 1541's. Every 1541 gate is in the blast
  radius.
- Gain: one `run_cycles`, one `cold_reset`, no copy of the bus plumbing.

**Option C — A, then fold the three boards into `enum Board {1541, 1571, 1581}`** later, as its own
refactor. Not in this spec (it touches those 59 working 1581 references).

**Recommendation: A.** The 1541 path stays bit-identical *by construction* (the rule that matters most), it
is the pattern the 1581 already proved (Spec 872) including snapshots, checkpoints, hosts and gates, and the
duplicated plumbing is a thin layer over modules that are shared. B buys less code at the price of the
single thing that must not move. The third arm is mechanical.

### 6.2 How the CIA and the WD1770 are owned

Both by the board (`Drive1571.cia: CiaCore`, `Drive1571.wd: Wd1770`), like the 1581's. `CiaCore::new`
(6526, BCD TOD) + `set_timing(1_000_000, 50)`; its hooks are a `Ports1571` implementing `CiaBackend`
(`cia1571d.c`: PA/PB reads as D7, `store_sdr` → the fast-serial log). The WD is `Wd1770` with `is1772 =
false`, never reset, never given an image, motor 0 — i.e. VICE's calloc'd stub (S4). Its `Fdd` gets one
hook so `seek_pulse` can report the half-track (row E13), without a back-pointer to the board.
- Risk to the 1541: none (parts not present on its side). Risk to the 1581: the `Wd1770` constructor gains
  a parameter; the 1581 passes `true` — its gates run unchanged.
- The CIA IRQ is a third interrupt source: `DRIVE_NUM_INT_SOURCES` 2 → 3 (a size of `pending_int`;
  `drive_int_snapshot_gate` must stay green).

### 6.3 How 2 MHz enters

`clock_frequency: u32` (1 or 2) is a field of the board, initial 1 (1570/1571, `drivesync.c:92-96`), written
**only** by `drivesync_set_1571`. `run_cycles` computes the slice's `stop_clk` from `sync_factor *
clock_frequency` **once at the top** (`drivecpu.c:383-390`), so a PA5 store inside the slice acts from the
next slice — exactly VICE. `drivesync_set_1571` ports as written: rotate at the old rate,
`Rotation::init(freq)`, set the field. The `Via1dBackend` needs a way to reach the board's
`clock_frequency`, `Rotation`, `fast_dir` — it gets a small `Board1571Link<'a>` (borrowed fields) in a new
`Via1dBackend`-variant field, the same way `Via2dBackend` borrows `drive: &mut Rotation`.
- 1541 risk: none. `Rotation.frequency` exists and is 0 on the 1541 forever.
- The checkpoint carries the byte (`drive_snapshot.rs`), so a snapshot in the middle of a LOAD restores the
  rate (D10 test).

### 6.4 How sides map onto GCR storage

**Faithful: one array of 168 slots, side 1 at `ht - 2 + side * tmp`** (`tmp` = 70 for D71, 84 for G71, as
VICE). `GcrImage.tracks` stays a `Vec`; its length is 84 for a 1541 board (unchanged) and 168 for a 1570/71
board; one `Rotation::track_idx()` replaces the nine `current_half_track - 2` sites; `Rotation.side` (exists,
`:147`) is set by `set_half_track(num, side)`; `dirty_half_track` becomes the folded `ht + side*tmp`.
- Alternative **`[side][84]`**: cleaner, but it diverges from VICE's snapshot layout (`GCRIMAGE` is slot
  indexed), from `drive_gcr_data_writeback`'s `half_track` and from the D71/G71 `tmp` asymmetry. Cost: a
  translation at three boundaries and a place to be wrong. Not recommended.
- 1541 risk: the index for side 0 is the same expression; a unit test compares the 84-slot output of
  `from_d64`/`from_g64` before/after byte for byte, and the gates run.

### 6.5 Decision points that are the owner's (VICE does not settle them)

Q1 the board type in `iec::DriveType` (variants `Drive1570/1571` with `Drive1541`'s IEC arms, vs a second
enum `Board` in `drive.rs` and `DriveType` stays the IEC class); Q2 Option A vs B; Q3-Q10 in §7.

## 7. Questions for the owner (VICE's behaviour vs the spec; none is decided here)

- **Q1** — `iec::DriveType`: add 1570/1571 variants, or a separate board enum (§6.1, §3 row 1).
- **Q2** — Option A (separate `Drive1571`) vs B.
- **Q3** — **1570 + D71.** VICE refuses (S3). The spec's test "a 1570 reads side 0" cannot be a D71 test. Port
  exactly (1570 takes D64/G64 only), or is a D71 in a 1570 wanted?
- **Q4** — **D64 in a 1571 asks unit 8's type** (S1) and fills side 2 at slot 72 (S2). Port that
  (position A's type decides — with two positions, a 1571 at unit 9 gets no fill if unit 8 is a 1541), or the
  intent (the drive the image goes into)?
- **Q5** — RAM expansion `Drive%iRAM4000/6000` for 1570/1571 (A4/A5): in this spec, or out (the 1541 has none)?
- **Q6** — D71 error bytes (S11) and the undecodable-sector rule of `write_dxx_half_track` (I8): VICE applies
  the error map; TRX64's D64 path ignores it and keeps old bytes on a failed decode. D71: follow D64 (ignore),
  or follow VICE for both?
- **Q7** — the `GCRIMAGE` module's 140 slots cut a G71 (S6). `.c64re` could carry all 168 for a G71 (the
  reader already accepts 168); VICE-format `.vsf` export cannot.
- **Q8** — `fdd_seek_pulse` writing the head (E13, S5): port exactly (a WD command on a 1571 moves the GCR
  head to half-track 2) — it is reachable only if the 1571 DOS issues WD commands.
- **Q9** — a drive **reset** on a 1571 (H7, S8): VICE leaves side, clock and head; TRX64's `cold_reset`
  rebuilds `Rotation` (1541 behaviour, the disk is re-attached). Keep the 1571's mechanism across the reset?
- **Q10** — format-2 board files (`c64re_v2.rs`): a drive A section describes a 1541 only; not in D10. Leave
  1541-only?

## 8. Step plan for phase 2

Each step ends in a commit with its tests green; the 1541 and 1581 suites (`cargo test -p trx64-core`:
`drive1581_gate`, `fdc_controller_gate`, `drive_part_gate`, `drive_int_snapshot_gate`,
`drive_disk_checkpoint_gate`, `gcr_d64_parity`, `g64_mount_behavioral`, `d64_writeback_roundtrip`,
`drive_write_readback_gate`; `seven_game_gate --ignored` by hand) run unchanged after every step.
Test D71s come from `c1541 -format "name,id" d71` (`/Applications/vice-arm64-gtk3-3.10/bin/c1541`).
ROMs: copy `dos1571-310654-05.bin` and `dos1570-315090-01.bin` from `vice/data/DRIVES` into the gitignored
ROM dirs (`C64ReverseEngineeringMCP/resources/roms`, `docker/roms/`); the test kit looks in
`TRX64_1571_ROM_DIR`, the ROM dir, then `vice/data/DRIVES` (the `d81_kit.rs` pattern) and skips by name when
absent.

1. **Kinds and images.** `DiskKind::D71/G71`; the board/kind *fits* relation (H8, H9); D71 length probe
   (349 696 / 351 062) and `GCR-1571` magic in `detect_media_kind`/`disk_format_of`; `disk_image_speed_map`
   D71/G71 (I1), D71 `fsimage_check_sector` (I3). *Tests:* detection of c1541-made D71/G71, refusals name the
   drive, 1541/1581 mounts unchanged.
2. **GCR storage with sides.** `GcrImage` 168 slots for 1570/71 boards; `from_d71` (I7, incl. the
   two-single-sides case and the error map per Q6), `from_d64_in_1571` (S1/S2 per Q4), `from_g71` (I10);
   `write_dxx_half_track` D71 (`ht + 70`), G71 write-back. *Tests:* encode a c1541 D71 and decode every
   sector back byte-exact (both sides, error-info image); `from_d64`/`from_g64` output unchanged byte for byte
   (hash) — the 1541 identity test.
3. **Rotation: side, init, index.** `Rotation::track_idx()`, `set_half_track(num, side)`, `move_head` keeps the
   side, `dirty_half_track` with side, `rotation_init(freq)`, `complicated_image_loaded` for G71; the
   `frequency = 1` paths get their first run. *Tests:* unit tests for the index (D71 slot 70, G71 slot 84),
   `init` field set, 2 MHz `gcr_cycle`/`simple` numbers; all 1541 gates + `seven_game_gate --ignored`
   unchanged.
4. **WD1770 and the 1570 constructor.** `Wd1770::new_1770`, `Fdd` seek-pulse report (E13 per Q8).
   *Tests:* `drive1581_gate`, `fdc_controller_gate` unchanged; a WD gate for the 1770 step-rate row.
5. **CIA 1571.** `Ports1571: CiaBackend` (D4-D9), `CiaCore::new` + `set_timing(1_000_000, 50)`,
   `DRIVE_NUM_INT_SOURCES = 3`. *Tests:* timer/TOD/ICR/SDR on the new backend, CIA IRQ reaches the core,
   `drive_int_snapshot_gate` unchanged.
6. **VIA1 1570/71 branches.** `Via1dBackend` with the board link: `store_pra`/`undump_pra`/`read_pra` (B4,
   B5, B9), `drivesync_set_1571` (F3), `glue1571_side_set` (C1), `iec_fast_drive_direction`. *Tests:* PA0
   follows half-track 2, PA7 follows byte-ready, PA5 flips `clock_frequency` and `Rotation.frequency` and
   the next slice's `stop_clk`, PA2 flips the side in the order rotate → write-back → set_half_track, PA1
   fills the fast-serial log; the 1541 backend path unchanged.
7. **The board.** `Drive1571` + `Bus1571` (A1), `run_cycles` with `clock_frequency`, `reset`
   (`iec_drive_reset`: VIA1+CIA, VIA2, no WD, H15/H16), `power_on`, the 32 KiB ROM + names (H14), attach
   /detach per kind, `peek`, `ports()`. *Tests (ROMs):* the 1571 ROM boots and `73,CBM DOS V3.0 1571`; the
   1570 ROM its own string; the map (open bus at `$1000`/`$3000`, mirrors); `drive_peek`.
8. **Position and machine.** `board_1571` in `Drive1541` + accessors, `set_board_type`/`force_board_type`,
   `medium_fits`/`mount`, `cold_reset`/`reset_keeping_disk`/`latch_rom`, `part()`/`restore_part()`,
   `pair_*`, `Machine::set_drive_type`, DOS search (`find_1571_dos`…), `boot_from_dir`, session power-cycle
   persistence. *Tests:* `drive_part_gate`-style gate for the 1571 (power, reset, unit jumpers, type switch
   ejects a non-fitting medium), the board identity survives a C64 power cycle.
9. **Doors.** daemon (`session/drive_type` 1570/1571, mount paths, `drive_status_json_at` with board name,
   `side`, physical track, `clockFrequency`), FFI docs + test, CLI ROM search/help/extensions, monitor
   `drive`/`iec`/`mount`/`identify`. *Tests:* daemon RPC tests (`drive_type` accepted, refusal text),
   `trx64-ffi/tests/drives.rs`, monitor views.
10. **Snapshots.** `.c64re` (`drivePart.boardType`, `prepare_drive_types`, kinds `d71`/`g71`), the DRIVE
    module (`clock_frequency`, side word, type), CIA module in the drive blob, GCRIMAGE slots (Q7), VSF export
    (D10). *Tests:* checkpoint in the middle of a LOAD restores and finishes it; bit-exact restore of
    `clock_frequency`/side; VSF export contains `DRIVE8`/`CIA1571D0`.
11. **Behaviour on real flows.** D71 native: directory of both sides; LOAD of a file on track ≥ 36 byte-exact;
    SAVE that spills onto side 2 written back to the host file; 1541 mode: a D64 in a 1571 loads; the
    6-game screenshot set on a 1571 as far as each game runs on one; the 2 MHz test; a drive-side burst
    test (a routine in drive RAM writes PA1/SDR; the log shows direction and bytes). *Tests:* a
    `drive1571_gate` mirroring `drive1581_gate`, the existing `iec_load_probe`-style LOAD drivers.
12. **Docs.** Spec status, `specs/README.md` row (C64RE repo), `FEATURES.md`, `MONITOR.md`, `README.md`,
    `trx64-ffi/API.md`; this file archived with the spec's close. (Same commit as the change each time —
    rule 9.)

The C64RE half (D8: D71 parser, `inspect_disk`/`extract_disk`/custom-LUT `format: "d71"`, artifact kind,
G71 through the G64 parser, sector allocation; D10's `runtime_media_mount`/`runtime_sandbox_*`) has no VICE
function to map; it is the Spec 921 pattern and gets its own mapping from `fsimage-check.c:87-102` /
`fsimage-dxx.c:186,241-251` (BAM at 18/0, second half at 53/0, geometry through `disk_image_speed_map`)
when the owner releases phase 2 for that repo.
