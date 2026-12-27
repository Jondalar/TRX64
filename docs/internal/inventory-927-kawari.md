# Kawari VIC-II: inventory for spec 927 ("Kawari in TRX64, full support")

Read-only research, 2026-12-27. Nothing was built or run.

## Sources and path abbreviations

| short | path | version |
|---|---|---|
| **F/** | `src/viciisc/` of github.com/randyrossi/vicii-kawari-vice | the Kawari VICE fork, commit `3a77c9f` (2026-12-24, merge of PR #17 "kawari-scanline-palettes") |
| **H/** | `cores/icepi/vicii-kawari/hdl/` of TRX64-Ultimate-Kawari (= github.com/randyrossi/vicii-kawari `hdl/` at `b1ee5d7` plus its `PORT.md` patches) | upstream main `b1ee5d7` plus 29 port patches (`../PORT.md`) |
| **D/** | `doc/` of github.com/randyrossi/vicii-kawari | upstream docs |
| **T/** | `crates/` of this repo | TRX64 |
| `vicii_kawari.vh` | `cores/icepi/vicii_kawari.vh` of TRX64-Ultimate-Kawari | the port's build switches |

Notes on the sources:

- **Upstream main is now `914f725`.** The two newer commits are `9fa83fd` (`efinix_trion/dvi/serializer.v` timing) and `914f725` (`doc/FIRMWARE.md`). Neither changes behaviour a program can see, so H/ is current for this purpose.
- **The fork diff includes VICE version drift.** `viciisc-kawari.diff` was made against the local stock VICE, which is newer than the fork's base (VICE 3.7.1). Some hunks are therefore not Kawari:
  - the `log_verbose`/`log_error` signatures (`F/vicii.c`);
  - the VSP loop bound `<=0xff` → `<0xff` (`F/vicii-cycle.c`);
  - the whole snapshot hunk (see §7).
  
  A port onto TRX64 must apply only the Kawari hunks.
- **Two TRX64 findings come from a delegated read** and are spot-checked: `FB_W=520` (`T/trx64-core/src/render.rs:46`), the warm reset rebuilding the VIC (`T/trx64-core/src/lib.rs:1636`), `u64_extra_read` (`vic.rs:3106`), `FB_BYTES`/ring budget (`checkpoint_ring.rs:55,66`) and `build_vic_frame` (`streaming.rs:78`). The rest of §10 is cited from that read and was not re-read line by line.

---

## 1. Feature list, variant dependencies, recommended "full Kawari"

### 1.1 Features a program can see

| # | Feature | Build switch (H/common.vh, vicii_kawari.vh) | Firmware | CAP bit (overlay $87/$88) | Fork |
|---|---|---|---|---|---|
| 1 | Unlock "VIC2" and the $D02F-$D03F register window | WITH_EXTENSIONS | all | - | yes |
| 2 | Math: 16x16 mul, 16/16 div, signed/unsigned ($D02F-$D033) | WITH_MATH | ≥1.4 | none | yes, wrong semantics (§6) |
| 3 | 64 KiB video RAM and 2 ports with idx/auto inc/dec ($D035,$D036,$D039-$D03E) | WITH_RAM + WITH_64K (else 4K: VIDEO_RAM_WIDTH 12, or 32K: 15; common.vh:26-57) | | CAP_LO b7 HIRES implies RAM | yes, 64K |
| 4 | 256-byte register overlay (port access with $D03F bit 5) | WITH_EXTENSIONS | | - | yes, as RAM (§6) |
| 5 | VRAM copy up/down, fill (8 resp. 32 B per 6510 cycle) | WITH_RAM | ≥1.16 | - | yes, fill 31 B (§5) |
| 6 | DRAM↔VRAM DMA in VIC idle phi1 slots | WITH_RAM | ≥1.16 | - | yes, wrong slots (§5) |
| 7 | DMA-done IRQ ($D019/$D01A bit 4) | WITH_RAM | ≥1.16 | - | yes |
| 8 | Blitter (raster ops, transparency) | WITH_BLITTER | ≥1.16 | - | yes |
| 9 | Hires modes 0-4 ($D037/$D038), 80 cols, cursor ($85/$86), blink | HIRES_MODES (implies WITH_RAM) | | CAP_LO b7 | yes |
| 10 | Badline suppression in hires ($D037 bit 3) | HIRES_MODES | | - | yes, deviates (§3.3) |
| 11 | Hires sprite-to-background collisions | HIRES_MODES | ≥1.20 | - | yes |
| 12 | Enhanced multicolour char mode (8 palettes of 4, $D0-$DF) | HIRES_MODES + WITH_EXTENSIONS | ≥1.20 | none | yes |
| 13 | Enhanced sprites (3 bitplanes, planes 1-2 from VRAM, $E0,$E1,$E8-$EF) | HIRES_MODES + WITH_64K → ENHANCED_SPRITES (common.vh, end) | ≥1.20 (main after v1.20, e4bd4f2) | CAP_HI b1 | yes |
| 14 | Programmable RGB palette, 16 × RGB666 ($40-$7F) | CONFIGURABLE_RGB | ≥1.4 | CAP_LO b3 | yes (RGB **or** YUV) |
| 15 | Luma/phase/amplitude per colour ($A0-$CF), black level/burst ($80/$81) | CONFIGURABLE_LUMAS (+ LUMA_CHROMA_REGS for $80/$81) | | CAP_LO b4, b2 | yes, approximated (§6) |
| 16 | Persist settings to EEPROM ($D03F bit 6, busy bit 4), banks per chip | HAVE_EEPROM | | CAP_LO b6 | yes, one bank, never busy |
| 17 | Config: display flags $04/$06, EEPROM bank $05, cfg version $07, magic $00-$03, chip model $1F | WITH_EXTENSIONS (+HAVE_EEPROM) | | - | partly |
| 18 | SPI register $D034: "SPI" unlock, bit-bang flash/EEPROM, bulk flash ↔ VRAM | HAVE_FLASH / WITH_SPI | | - | yes, plus W25Q16 and M95160 emulation |
| 19 | Version $83/$84, variant name $90-$9F, CAP $87/$88 | always | | - | yes, as writable RAM (§6) |
| 20 | 6502 co-processor in VRAM ($20-$2B) | WITH_CPU_COPROC (needs WITH_RAM+WITH_EXTENSIONS+WITH_64K, common.vh:336-345) | 1.20 | CAP_HI b0 | yes, approximated (§4) |
| 21 | Hires/sprite-enh reset on C64 RESET | HIRES_RESET (boards with "Detect Reset": Large yes, Mini no, D/MODELS.md) | | - | no (§6) |
| 22 | Old chip models 6567R56A/6569R1, NTSC-50, LumaCode | board / GEN_LUMA_CHROMA | | - | n/a for emulation except the model |

Board dependencies (D/MODELS.md):
- **Large Spartan/Trion:** 64K RAM, new modes, reset detect, analog RGB, DVI.
- **Mini Trion:** 64K RAM and new modes, but no reset detect, no RGB and no DVI.
- **POV:** no RAM and no new modes.

### 1.2 Recommendation: emulate the "main 1.20, Large board, full build"

That is the feature set of `vicii_kawari.vh` (the FPGA port):

- **Build switches:** WITH_EXTENSIONS, WITH_RAM, WITH_64K, CONFIGURABLE_RGB, CONFIGURABLE_LUMAS, HIRES_MODES, HIRES_RESET, WITH_MATH, WITH_BLITTER, WITH_CPU_COPROC (and from it ENHANCED_SPRITES) and HAVE_EEPROM.
- **Version:** VERSION 1.20 (`$83=1`, `$84=20`).

Why this set:
1. It is the only build that has every feature at once: coprocessor and enhanced sprites need 64K plus hires.
2. HIRES_RESET is the Large-board behaviour and the documented intent ("Detect Reset", D/MODELS.md).
3. It equals the configuration the FPGA core of the same owner runs, so TRX64 and the TRX64-Ultimate-Kawari core can be compared one to one.

Reported values:
- **CAP_LO = $DF** (RGB, DVI, COMP, CONFIG_RGB, CONFIG_LUMA, PERSIST, HIRES). The port also reports $DF, via HOST_*.
- **CAP_HI = $03.**
- **Not the fork's values.** The fork reports `$CB` in RGB mode and `$D4` in YUV mode (F/vicii.c:506-520), which matches no real board.
- **Variant name:** an owner decision. D/REGISTERS.md "Variant Name" says forks must not report "main". The fork reports "SIM" and the port "MAINLG".

**Open for the owner:**
- whether HAVE_FLASH (bulk flash, the SPI flash chip) is in scope. It is a bitstream updater, and the fork emulates it;
- the composite-output question (§1.3).

### 1.3 Two colour sets, one output

The hardware keeps both colour sets at once:
- the RGB666 palette for DVI and VGA;
- luma/phase/amplitude for composite.

The fork shows one of them, chosen by the `VICIIKawariYUV` resource (F/vicii-resources.c:215), and ignores writes to the other (F/vicii-mem.c:2603-2631).

TRX64 shows one picture, so it needs a decision:
- the RGB path, which is the digital truth;
- the composite path, which needs an encoder model. The fork's composite mapping is "trial and error" (F/vicii-color.c:703-724).

---

## 2. Register map

Bit numbers here are 0-based. D/REGISTERS.md counts from 1 (its "Notation" table), so its "BIT 6" is value $20.

### 2.1 Unlock and lock

| item | hardware (H/registers_common.vi) | fork (F/vicii-mem.c) |
|---|---|---|
| sequence | writes of 86,73,67,50 to $3F in any $40 mirror. "V" sets ctr=1 from any state; any wrong byte sets ctr=0; "2" needs ctr==3 **and** `~extensions_lock` (jumper) (:1404-1432) | same, without the lock jumper (:1795-1808) |
| what lock hides | reads of $2F-$3F return $FF (`default: if (~extra_regs_activated) dbo<=8'hFF`, :1283-1290); writes other than to $3F are ignored (the write case only decodes $3F while locked, :1400-1433) | reads $FF (:2068-2190). **Writes to $2F-$34 are taken while locked** (:1597-1705): math runs, SPI unlock counts. Writes to $35-$3E are gated |
| lock | write to $3F with bit 7 set; the other bits of the same write are stored (:1544-1552) | same; also clears `sprite_enh_en` (:1786-1793, matches H/vicii.v:363,377) |
| what survives a lock | all registers, VRAM, hires mode (hires stays on: D/REGISTERS.md "Deactivating" step 1) | same |
| reset | `extra_regs_activated` is cleared by nothing but bit 7 or a new bitstream: no assignment in the `rst` block (:839-1000), PORT.md open point 5 | never cleared (static) |

### 2.2 Registers $D02F-$D03F (live only while unlocked)

| addr | write | read | reset/notes |
|---|---|---|---|
| $D02F | OP_1 hi (also blitter width hi / blit flags) | RESULT[31:24] | |
| $D030 | OP_1 lo (blitter width lo) | RESULT[23:16] | collides with TRX64's U64 and C128 $D030 (§2.9) |
| $D031 | OP_2 hi (blitter height hi) | RESULT[15:8] | collides with TRX64's U64 $D031 |
| $D032 | OP_2 lo (blitter height lo) | RESULT[7:0] | |
| $D033 | OPERATOR (0 UMUL, 1 UDIV, 2 SMUL, 3 SDIV; other values: no change) | {7'b0, divzero} | see §2.4 |
| $D034 | SPI_REG; needs "S","P","I" first (:1455-1515) | {0,0,persistence_lock,extensions_lock,spi_lock,flash_verify_error,flash_busy,spi_q} (:1305-1322) | fork reads only bits 0-2; bits 3-5 (locks) read 0 (F:2105) |
| $D035 | port 1 idx (also DMA count lo, blitter ptr **hi**) | idx1 | |
| $D036 | port 2 idx (also DMA count hi, blitter ptr **lo**) | idx2 | doc and both implementations agree: $D035 = hi, $D036 = lo for the blitter (:1597-1600, F:1414) |
| $D037 | VIDEO_MODE1: b7:5 mode, b4 hires enable, b3 allow badlines, b2:0 char pixel base (:1529-1535; common.vh:282-283) | same | cleared by HIRES_RESET |
| $D038 | VIDEO_MODE2: b3:0 matrix base, b7:4 colour base | same | cleared by HIRES_RESET |
| $D039/$D03A | port 1 lo/hi (DMA dest, fill start, blitter x) | | |
| $D03B | port 1 value, or engine start when both port functions = 3 | port 1 value | §2.3, §2.5 |
| $D03C/$D03D | port 2 lo/hi (DMA src, fill byte, blitter y / stride) | | $D03D=0 when the blitter is done |
| $D03E | port 2 value (with functions 3/3 still a plain port write: `!is_port_2` gates the engines, :1560-1562) | port 2 value | |
| $D03F | b1:0 port 1 function, b3:2 port 2 function (0 none, 1 inc, 2 dec, 3 DMA), b5 overlay, b6 persist, b7 lock | {0, persist, overlay, eeprom_busy, f2, f1} (:1393-1404); bit 4 read-only, bit 7 reads 0 | fork masks the write to `& 0x6f`; busy is always 0 (F:1784) |

$D019/$D01A bit 4 (IDMA/EDMA):
- **Reads:** IDMA/EDMA show only while unlocked, else 1 (:1225-1240).
- **Writes:** `idma_clr <= wd[4]` and `edma <= wd[4]` happen **whether locked or not** (:1743, :1752).
- **The fork** masks writes with 0x0f while locked (F:1158, F:1167). The effect is only visible if IDMA was left set by an earlier unlocked session.

### 2.3 VRAM ports

- **Address:** `{hi, lo} + {0, idx}`, 16-bit wrap. Port 1 uses $D035 and port 2 uses $D036 (H/registers_ram.vi:244-249; F:1761, F:1777).
- **With overlay on (b5):** *every* port access goes to the overlay. Only `lo` is used; `hi` and `idx` are ignored (registers_ram.vi:61, `read_ram` uses `ram_lo` only). D/REGISTERS.md says only "the first 256 bytes" are mapped and "HI must stay 0". That is a usage rule; the code ignores `hi`.
- **Auto inc/dec:**
  - The pointer moves *after* the access, at the phi1 check `~clk_phi && phi_phase_start[DATA_DAV_PLUS_2]` (:1897-1980). A write steps the pointer in the next cycle's phi1; a read steps it in the phi1 one cycle later (the r → r2 delay). Several flags give one step. The check uses the function bits of $D03F at the time of the check, and `port_selector` (the last port accessed).
  - RMW `INC $D03B`: the read is at A, the dummy write goes to A, the final write goes to A+1, and the pointer ends at A+2.
  - The fork reproduces this with clock-stamped lazy steps (F:1263-1376).
- **Which overlay addresses move the pointer:** only block-RAM-backed ones, i.e. RGB $40-$7F and luma $A0-$CF (color/luma `_r`/`_aw` flags, registers_ram.vi:63-79,283-330). Since #45 (3f8381b) a CPU write there moves the pointer. Port patch 27 keeps it to CPU writes (PORT.md open point 7).
- **Idle/persist:**
  - The pointers persist across lock/unlock and across a CPU reset.
  - Function 3 means no auto step.
  - **The co-processor stalls on 6510 VRAM port accesses only:** `legacy_lock = l_busy | l_we | l_read` (H/videoram_cpu.v:126); `l_read` is `video_ram_r|r2`. Overlay and register accesses do not stall it. D/REGISTERS.md says "whenever the 6510 touches $d02f-$d03f"; the code is narrower.

### 2.4 Math unit

The hardware (H/registers_common.vi:801-835, divide.v):
- **Result storage:** the result is a separate `result32`. It is recomputed every dot4x clock from the current operands and operator, so after setting the operator once, writing new operands is enough.
- **Divider timing:** the divider is free-running at 17 clocks, so a result is ready ≤34 dot4x (about 1.06 6510 cycles) after an operand write. That is effectively instant for any instruction sequence.
- **Division by zero:** `divzero=1`, and `result32` keeps its old value.
- **Signed divide:** the remainder is negated whenever the quotient is negative (divide.v `negative_output`). For a negative divisor this differs from C: hardware 7 / -2 gives r = -1, C gives +1; -7 / -2 gives hardware r = 1 and C r = -1.

The fork (F:1597-1647) deviates in several ways:
- The result is computed only on a write to $D033.
- The result **overwrites the operand registers**: `u_op_*` serve as both operand and result. So:
  - reading $D02F after an operand write returns the operand, not a result;
  - reusing OP_1 across two operations fails;
  - div-by-zero "keeps" the just-written operands, not the old result.
- It uses C `/` and `%` for SDIV.
- It accepts operands while locked.

### 2.5 Engines: copy, fill, DMA, blitter

The engines start on a write to $D03B with both port functions = 3. Bits are tested in priority order (H/registers_common.vi:1568-1615):

| bit | op | registers | hardware rate | fork |
|---|---|---|---|---|
| 0 | VRAM copy up | dst port1, src port2, n = {idx2,idx1} | 1 B / 4 dot4x = 8 B per 6510 cycle (:1982-2019) | 8/cycle (4 per half, F/vicii-cycle.c:503,780) |
| 1 | VRAM copy down | from base+n-1 downward | 8/cycle | 8/cycle |
| 2 | fill | dst port1, n, byte = port2 lo | 1 B/clock = 32 per cycle (:2021-2033) | **31/cycle** (15 + 16 calls, F/vicii-cycle.c:509,786) |
| 3 | DRAM→VRAM | vram dst port1, DRAM src port2 | 1 B per VIC phi1 slot of type LI, or LG while idle (:2035-2073) | **2 B per cycle in every cycle of a VIC idle_state line, 0 otherwise** (F/vicii-cycle.c:529-532,803-805) |
| 4 | VRAM→DRAM | DRAM dst port1, vram src port2 | same slots; the VIC drives the data bus and R/W (`rw_ctl`, H/vicii.v:900-912) | same as above |
| 5 | blitter source | w = OP_1[9:0], h = OP_2[9:0], ptr = {idx1,idx2} + {hi1,lo1}/ppb + lo2*hi2, x = lo1[1:0], stride = hi2 | - | same arithmetic (F:1405-1414) |
| 6 | blitter dest + go | flags = OP_1[15:8] (b7:4 transparent index, b3 transparency, b2:0 rop) | 1 state per dot4x, 8-state loop (:2082-2310), about 4 px per 6510 cycle (doc) | 32 `do_blit` ticks per cycle |

The fork decodes `value == 1/2/4/8/16/32/64` exactly (F:1378-1432). A write with several bits set differs from the hardware.

**Completion:**
- copy, fill and DMA set idx1 = idx2 = 0 and IDMA;
- the blitter sets **$D03D = 0** (`port_hi_2 <= 0`, :2300-2303) and IDMA (fork F:2588-2590).

**n = 0:**
- the hardware is done immediately and writes nothing;
- fork fill writes 65536 bytes (`fill_idx == start+num` is first true after the wrap, F:2346-2363);
- fork copy-up and DMA run until int overflow (F:2255-2273, 2366-2398).

**DMA into the overlay** (copy with b5 set, since 1.16):
- the hardware passes `do_persist=0` (:1987-1995);
- the fork goes through `overlay_write` → `handle_eeprom_save` and **does persist** when b6 is set, and calls `handle_color_change` twice (F:2259-2262).

**DRAM side of DMA:**
- **Address:** only `dma_addr[13:0]` is put on the VIC address bus (H/addressgen.v:195-203, 248-252). CIA2 supplies the bank, and the **C64's PLA** decodes it as any VIC phi1 access. So reads in banks 0/2 at $1000-$1FFF return **character ROM**, and Ultimax carts map ROMH.
- **Fork:** reads and writes `mem_ram[(bank<<14)|addr]` directly (F:2366-2398). Its comment says "DMA always hits RAM (see addressgen.v)", but addressgen.v does not decide that. The PLA does.
- **Writes:** the VIC drives R/W low itself in phi1 (`rw_ctl`), so writes hit DRAM only where the PLA selects RAM.

### 2.6 Overlay map (256 bytes, reached through the ports with $D03F b5)

| addr | name | R/W | width/semantics (hardware) | persist | fork |
|---|---|---|---|---|---|
| $00-$03 | MAGIC | R/W | 8 | yes | RAM |
| $04 | DISPLAY_FLAGS | R/W | b0 raster lines, b1 native y, b2 native x, b3 csync, b4 vpol, b5 hpol, b6 = ~standard_sw (read), b7 white line (registers_ram.vi:83-104) | yes | RAM |
| $05 | EEPROM_BANK | R/W | 2 bits; **palette and luma writes reach the live registers only if bank == chip** (registers_ram.vi:285-298) | no | RAM, ignored |
| $06 | DISPLAY_FLAGS2 | R/W | b0 NTSC-50, b2 LumaCode | yes | RAM |
| $07 | CFG_VERSION | R/W | 8 | yes | RAM |
| $1F | CHIP_MODEL | R/W | 0 6567R8, 1 6569R3, 2 6567R56A, 3 6569R1. A write **only persists**; the live chip changes at the next boot (registers_ram.vi `EXT_REG_CHIP_MODEL` arm; registers_eeprom.vi:338-344); exempt from the persistence lock | yes | RAM, no effect |
| $20-$2B | co-processor | see §4 | | no | routed (F:212-275) |
| $40-$7F | RGB palette, 16 × {R,G,B,x}, 6 bits each, read {2'b0,v6}; 4th byte also stored as 6 bits | R/W, auto-inc | yes (per chip) | RAM, 8 bits |
| $80 | BLACK_LEVEL (6 bits, reset 12) | R/W | | yes | RAM |
| $81 | BURST_AMPLITUDE (4 bits, reset 12) | R/W | | yes | RAM |
| $83/$84 | VERSION major/minor | **RO** | | - | **RAM, writable** |
| $85/$86 | CURSOR lo/hi; compared as `{matrix_base,vc} == {hi[6:0],lo}` (H/vicii.v:1411-1412) | R/W | | no; cleared by HIRES_RESET | RAM |
| $87/$88 | CAP_LO/CAP_HI | **RO** | | - | **RAM, writable** |
| $90-$9B | VARIANT_NAME (12 defined bytes; $9C-$9F undefined) | RO | | - | RAM |
| $A0-$AF | LUMA (6 bits) | R/W, auto-inc | | yes | RAM, 8 bits |
| $B0-$BF | PHASE (8 bits) | R/W, auto-inc | | yes | RAM |
| $C0-$CF | AMPLITUDE (4 bits) | R/W, auto-inc | | yes | RAM, 8 bits |
| $D0-$DF | extended palettes (128 bits) | R/W | | no, reset 0 | register |
| $E0 | SPRITE_ENH enables | R/W (writes only while unlocked) | | no | register |
| $E1 | SPRITE_ENH_BASE_MSB | R/W | | no | register |
| $E8-$EF | SPRITE_ENH_BASE0-7 | R/W | | no | register |
| all others | undefined | read returns **stale `dbo`** (the `default: ;` arm, registers_ram.vi:251; the outer read leaves `dbo` unchanged while unlocked, registers_common.vi:1283-1290); writes ignored | | | RAM: reads back the last write |

Rule (D/REGISTERS.md "General Notes", registers_ram.vi:1-18):
- registers above $20 are persisted per chip bank, at EEPROM address `{bank, reg}`; the code tests `> 8'h20`;
- registers ≤ $1F are shared across banks.

### 2.7 Persistence and EEPROM

- **Hardware (HAVE_EEPROM, M95160 over SPI):**
  - At boot, `handle_persist` reads magic, chip, flags and the active chip's palette/luma bank.
  - A register write with $D03F b6 set queues one EEPROM write and raises busy ($D03F b4) until it is done.
  - Software must poll busy between writes (D/REGISTERS.md "Video Memory").
  - The persistence-lock jumper blocks all writes except CHIP_MODEL.
- **Fork:**
  - It writes the byte to file offset `reg` at once: one bank, no busy (F:2633-2655). At start it loads 256 bytes of a cfg file into `overlayMem` (F/vicii.c:440-503, "TODO Pick bank here").
  - It also emulates bit-banged M95160 and W25Q16 behind $D034 (F:296-975), with busy ticks.
  - Bulk flash uses 4 KiB pages "assume efinix" (F:2297-2344). The doc and H/common.vh:71 ("Write and verify 16k block") say 16 KiB, but `FLASH_PAGE_RANGE` is 3:0 in every build (H/common.vh:35/47/59), so the RTL moves 16 × 256 B = 4 KiB too; TRX64 follows the code.

### 2.8 Model switch, version, CAP, ID

- **Chip model:**
  - It is set at cold boot from the EEPROM ($1F, inverted by `standard_sw`); there is no live switch.
  - In TRX64 terms this means "select the model at power-on". It fits `models.toml` plus power cycle, not `switch_model`.
- **Version:** $83/$84 = 1/20.
- **CAP:**
  - The bit order in main follows `CAP_*_BIT`: b0 RGB … b7 HIRES (registers_ram.vi:200-213).
  - The **v1.20 release had the reverse order**. It was fixed by 014f9d2 after v1.20 (PORT.md patch 28 and the K8 table).
  - A program testing CAP_LO sees different values on released 1.20 firmware than on main.

### 2.9 Collisions with what TRX64 already decodes

From the delegated read; the line numbers are approximate (`~`):

| TRX64 | condition | conflict |
|---|---|---|
| $D02F/$D030 C128 regs (`vic.rs:~2918, ~3059`) | `SpeedProfile::C128` | Kawari OP_1 / RESULT |
| $D030 U64 turbo (`vic.rs:~2930, ~3064`) | `SpeedProfile::U64` + `u64_regs_en & 4` | Kawari OP_1 lo / RESULT[23:16] |
| $D031 U64 turbo | `U64` + `u64_regs_en & 1` | OP_2 hi / RESULT[15:8] |
| $D03C (+ mirrors) SCPU detect read → $01 (`vic.rs:3106-3112`, before the VIC) | `U64` + `u64_regs_en & 2` | **VIDEO_MEM_2_LO**. PORT.md open point 2: Kawari's `ball.prg` `inc $D03C` broke on this in the FPGA core |
| $D07A/$D07B (+$D0FA/B) SCPU writes swallowed (`vic.rs:3119-3138`) | `U64` + `u64_regs_en & 1` | mirrors of Kawari $3A/$3B (port 1 hi, port 1 value) |

The FPGA core's resolution (PORT.md patch 29 and open point 2): the turbo registers answer reads and take writes **only while Kawari is locked**, and the unlock write to $3F always reaches Kawari. TRX64 needs the same precedence rule, or must make Kawari exclusive with the U64/C128 profiles. That is an owner decision.

---

## 3. Video modes

### 3.1 Modes

$D037 b7:5 selects the mode while b4 = 1 (D/REGISTERS.md "Hires Mode"; fetch in H/hires_addressgen.v; draw in H/hires_pixel_sequencer.v:221-262 and F/vicii-draw-cycle.c:285-417):

| mode | picture | pixel clock | fetch per half cycle (port B, VRAM only) | address | colour |
|---|---|---|---|---|---|
| 000 | 80×25 text, 8×8 chars | 16 px per 6510 cycle (2× dot) | colour {cb,vc}, then char {mb,vc}, then pixels {cpb, case\|altc, char, rc} | 4K charset, 2K matrix, 2K colour, lower 32K | attr b3:0 fg, b4 blink (every 32 frames, `blink_ctr[5]`), b5 underline (rc==7), b6 reverse, b7 alt charset; cursor XOR; bg = $D021 |
| 001 | 640×200, 8×8 colour cells | 16 px/cycle | colour {cb,vc}, pixels {mb[1:0], fvc[14:1]} | 16K bitmap | 1 → cell low nibble, 0 → **$D021** (D/REGISTERS.md table says "d020 background"; code: `b0c_d2` / `COL_D021`) |
| 010 | 320×200×16 (2 px/byte) | 8 px/cycle, shown half a sprite pixel to the right (D/REGISTERS.md collisions) | {mb[0], fvc} and {mb[0], fvc\|1} (2 bytes) | 32K | index = nibble |
| 011 | 640×200×4 (4 px/byte) | 16 px/cycle | same as 010 | 32K | {cb[1:0], 2 bits} |
| 100 | 160×200×16 | 4 px/cycle | {mb[1:0], fvc[14:1]} | 16K | index = nibble |

**Fetch timing:**
- The hardware fetches in cycles 14 (phi2) … 54 (phi1), on both phases. That is 80 fetches per line, from VRAM port B (dual port, so no CPU interference) (H/hires_addressgen.v, the `cycle_num` window).
- The fork fetches in phi1 for VICE cycles (15,55] and in phi2 for [15,55) (F/vicii-cycle.c:151-157, 189-197). The comment notes the Verilog counts from 0.

**Counters:**
- `hires_vc` (11-bit) +1 per half cycle while not idle.
- `hires_fvc` (15-bit) +2 per half cycle while `badline_hist != 0`.
- `hires_rc` is reset on a hires badline at cycle 13; `hires_vcbase` is updated at cycle 57 (H/hires_matrix.v; F/vicii-cycle.c:683-690, 710-719).

**Border:**
- Hires pixels show only inside the main border; with the main border open they are drawn while `!vborder && visible` (H/hires_pixel_sequencer.v:115-148).
- The border colour comes from the normal pipeline.
- **Open vertical border:** the hardware keeps fetching at the stopped counters, which gives vertical stripes. The fork has `vicii_fetch_kawari_graphics_idle` (F/vicii-fetch.c:385-388).

**Sprites:**
- Sprites stay in lores coordinates (1 sprite px = 2 hires px).
- **Collision rules:**
  - Any foreground hires pixel under the sprite pixel counts.
  - In 010/011/100, foreground means `!= $D021`.
  - In 000, reverse video inverts the test, underline counts, blink and the cursor are ignored, and the border is never foreground (D/REGISTERS.md "Sprite Collisions"; fork F/vicii-draw-cycle.c:372-417, 682-686).

### 3.2 Enhanced multicolour chars and enhanced sprites

- **Enhanced MC chars:**
  - Active when: unlocked, hires off, mode bits 111, and the MCM text mode.
  - The cell nibble b2:0 selects one of 8 palettes of 4 entries. b3 selects 2-bit pixels or 1-bit pixels (entries 0/1).
  - $D021-$D023 are not used (D/REGISTERS.md "Extended Palette Indices"; F:155-170; F/vicii-draw-cycle.c:265-280).
- **Enhanced sprites:**
  - Plane 0 is the normal DRAM sprite fetch.
  - Planes 1 and 2 come from VRAM block `((base + pointer) & 511) * 128`: plane 1 at +0, plane 2 at +64.
  - They are fetched on VRAM port B during the sprite s-access cycles HS1/LS2/HS3 (H/hires_addressgen.v, the `sprite_plane_fetch` arm).
  - The 3-bit value selects an entry of the sprite's extended palette (sprite colour register → palette). Multicolour wins, so an enhanced sprite with MC set stays legacy.
  - The enables are masked by unlock (H/vicii.v:363).
  - Fork: F:173-210, F/vicii-fetch.c (`sprite_plane_fetch`), F/vicii-draw-cycle.c:64-67,127-140.
- **Missing upstream:**
  - `doc/ENHANCED_SPRITES.md` is referenced but does not exist upstream (404 on main).
  - `tests/enhanced-mc` (`enhmc.s`), which D/REGISTERS.md cites, does not exist either.

### 3.3 Badline suppression

- **Hardware** (H/vicii.v:538-574):
  - `badline` needs `allow_bad_lines && (!hires_enabled || hires_allow_bad)`. With hires on and b3 = 0, the legacy VIC sees no badline, stays **idle**, steals no cycles, and its g-accesses are idle fetches. That is also what makes DRAM DMA run on every line.
  - `hires_badline` needs only `raster[2:0]==yscroll && 48 ≤ raster < 248`. It is **independent of DEN**.
- **Fork** (F/vicii-cycle.c:57-77, 659-665): two deviations.
  1. `check_badline()` is only called while `allow_bad_lines` (the DEN latch on line $30). With DEN = 0, the fork never raises `hires_badline`, so hires shows idle data. The hardware shows the picture.
  2. With hires on and b3 = 0, the fork still sets `idle_state = 0` on the badline condition. Its comment says "This is effectively what kawari does. It allows idle to change." H/matrix.v:86 clears idle only `if (badline)`, so the comment does not match the RTL.

### 3.4 Output resolution

- **Hardware:** 2 hires pixels per dot, so 16 per 6510 cycle. The DVI/VGA path doubles x (D/REGISTERS.md DISPLAY_FLAGS: "Double x resolution is required for 80 column mode or any hires mode").
- **Fork** (F/viciitypes.h; F/vicii-draw.c:71; F/vicii.c:191-217):
  - `VICII_SCREEN_XPIX = 640`, `VICII_DRAW_BUFFER_SIZE = 65*8*2 = 1040`. It always writes 16 dbuf pixels per cycle (`dbuf_offset += 16`, F/vicii-draw-cycle.c:1018). Legacy pixels are duplicated (F:887-910); with hires on, the hires buffer overwrites them (F:913-941).
  - The canvas is `leftborder + 640 + rightborder`, but the border widths are **not doubled**. PAL "normal" is 32 + 640 + 32 = **704×272**, so only 16 lores pixels of border show on each side, against 32 in stock. NTSC normal is 704×247. "Full" PAL is 0x30 + 640 + 0x28 = 728.
  - The pixel aspect ratio is halved.
- **What TRX64 needs:**
  - `FB_W = 1040` (65 × 16); FB_H stays 312.
  - Canvas: with the current window, border [32,32] lores becomes **768×272** (PAL) / 768×247 (NTSC), a true 2× of today's 384.
  - **Owner decision:** 768 (2× of today, consistent) or the fork's 704 (border cropped).
  - No vertical doubling is needed (200 lines).

---

## 4. Co-processor

### 4.1 What it is

The core is **Arlet Ottens' verilog-6502** (`cpu.v` + `ALU.v` merged into H/cpu6502.v). The Kawari changes are listed in its header: renamed modules, observability ports, and A/X/Y/S reset to 0.

| item | hardware | evidence |
|---|---|---|
| **clock** | `clk_dot4x` (H/registers_common.vi:556) | |
| bus cycle | 1 + 2^speed clocks; speed 0 = 2 clocks, about 15.76 MHz PAL / 16.36 MHz NTSC, 16× the 6510 | `acc_target`, H/videoram_cpu.v:187 |
| CPU_SPEED $2B | 1 → 3 clocks, 2 → 5, 3 → 9 | |
| **memory** | the whole 16-bit space **is** VRAM (`cpu_addr_r[addr_width-1:0]`): ZP and stack in VRAM $0000-$01FF; no DRAM, no overlay, no Kawari registers. It cannot start DMA or a blit | H/videoram_cpu.v:208-215 |
| reset vector | reads of $FFFC/$FFFD (any read, not only the reset sequence) return CPU_START_LO/HI; writes reach RAM | `cpu_di` shadow, H/videoram_cpu.v:225 |
| NMI / IRQ vectors | $FFFA/B and $FFFE/F in VRAM | |
| **control** $22 | b0 RESET (power-on 1 = held), b1 IRQ (level), b2 NMI (edge, `NMI_edge`, cpu6502.v:1268-1272), b3 HOLD (RDY low) | registers_common.vi:455-459, registers_ram.vi:520-530 |
| readback $23-$29 | A, X, Y, SP, P, PC (live) | |
| CPU_STATUS $2A | {stalled = legacy_lock, hold, ~reset} | registers_ram.vi:247 |
| **arbitration** | port A is shared; legacy always wins (`legacy_lock = l_busy\|l_we\|l_read`) | videoram_cpu.v:126 |
| stall | any non-owned clock resets the access counter, giving a fresh 2-clock access | |
| scanout | port B is never touched, so the picture is unaffected | |
| **reset sequence** | Arlet's reset runs BRK0-BRK2 with **WE = 1** (cpu6502.v:490-498). Leaving reset therefore writes three bytes to VRAM $0100, $01FF, $01FE (S starts at 0 → $FD) | cpu6502.v:577-584 |
| undocumented opcodes | not NMOS-illegal semantics and not NOPs: `casex` decode aliases them onto documented state paths (e.g. `xxx0_01xx` → ZP0 consumes an operand) | cpu6502.v:920-944 |
| decimal mode | supported (`adj_bcd`, cpu6502.v:533-567). The flag behaviour in D mode was not checked here | |
| interrupt to the 6510 | **none**: no IRQ line from the co-processor; synchronisation is polling or a VRAM mailbox | D/REGISTERS.md |
| reset by C64 RESET | **no**: the co-processor registers reset only on the chip's `rst` (registers_common.vi:858-871). HIRES_RESET does not touch them, so a C64 reset leaves it running | |

**Loading and starting** (upstream `disks/util/tests/coproc/menu.c`, per the delegated read):
1. Set RESET = 1.
2. DMA the code DRAM → VRAM (e.g. $0200).
3. Overlay on; START_LO/HI; SPEED.
4. CTRL = 0.
5. Poll $2A.

### 4.2 What the fork implements and what it leaves out (F/vicii-coproc.c)

- **Implemented:**
  - the register file (:144-182);
  - the reset-vector shadow on reads (:95-104);
  - raw VRAM, no overlay;
  - speed (`per_cycle = 1 + (1<<speed)`, budget 32 dot4x per VIC cycle, :626-675);
  - stall on engines (`vicii_legacy_busy`, matches `l_busy`);
  - NMI edge and IRQ level;
  - NMOS BCD.
- **Left out or approximated** compared with the RTL:
  1. **Granularity:** whole instructions with NMOS cycle counts. The budget overshoot is **discarded** each VIC cycle (`while (budget > 0)`), so the co-processor runs slightly fast. The Arlet state machine's own per-instruction cycle counts are not modelled.
  2. **No stall on 6510 port accesses** (`l_we`/`l_read`). Only engines stall it.
  3. **Reset:** the PC is loaded directly from the start vector (:124-138). The three stack writes of the BRK0-2 sequence are **not** done.
  4. **Undocumented opcodes:** "treats them all as a two cycle NOP and does not consume operand bytes" (:607-611). That diverges from Arlet's aliasing.
  5. **Reset scope:** the fork resets the co-processor on every `vicii_reset()` (F/vicii.c:308), i.e. on a C64 soft reset. The hardware keeps it running.
  6. It runs once per VIC cycle in phi1 after the engines (F/vicii-cycle.c:537). It is not interleaved with the 6510 at dot4x resolution.
  7. **Write races:** a 6510 port write and a co-processor write to the same byte in one cycle resolve in the order "6510 handler, then co-processor step". In the hardware, legacy wins the port and the CPU retries.

### 4.3 As a separate 6502 in TRX64

Yes, as its own core instance, analogous to the drive rule.

- **Reuse:** `DriveCore6510` is generic over a bus trait with its own `clk` and no VIC coupling (delegated read: `T/trx64-core/src/drive_6510core.rs:316-418, 2027`), so it could be reused. But it is a verbatim **NMOS** VICE core: it has undocumented opcodes and no off switch, and it does not match Arlet.
- **Clocking:** the drive is caught up lazily at sync points (`Machine::catch_up_drives`, `lib.rs:3190`). A co-processor would need sync points at every Kawari register, port or engine access, plus a fixed 16:1 (or 1+2^speed) scaler.
- **Three options:**
  - (a) port the fork's `vicii-coproc.c` verbatim (the porting rule);
  - (b) port Arlet's state machine (the hardware truth: reset pushes, aliasing, cycle counts, RDY stalls);
  - (c) reuse `DriveCore6510`. That fits neither the fork nor the hardware.
- **Recommendation: (b).** cpu6502.v is about 1250 lines of a small state machine, it is the RTL the fork claims to mirror, and it alone gives exact behaviour.
  - **Licence:** cpu6502.v is under Arlet's permissive notice, compatible.
  - **Owner decision:** this deviates from the "port the fork" rule.

---

## 5. Timing and cycle interactions

| operation | 6510 stall / BA | hardware timing | fork |
|---|---|---|---|
| register read/write $2F-$3F | none | the access completes in phi2; the pointer step is delayed (§2.3) | same, with the lazy clock model (F:1263-1376) |
| math | none | continuous; div ≤34 dot4x | instant at the $D033 write |
| copy / fill / blitter | **none** (internal port A, no BA/AEC) | 8 B / 32 B / about 4 px per cycle, asynchronous | 8 / 31 / 32 ticks per cycle |
| DRAM↔VRAM DMA | **none**: it uses VIC phi1 slots the VIC does not need (LI, LG while idle), the CPU never sees BA | PAL: 2 LI slots per line, plus 40 LG slots on idle lines. About 42 B per idle line and 2 per display line (D/REGISTERS.md table) | 2 B per cycle on idle-state lines (126 B per line), 0 on display lines; ignores refresh and sprite slots |
| hires fetch | none (port B) | 80 per line | same |
| hires badline suppression | gives the CPU back the 40+3 stolen cycles per badline | §3.3 | §3.3 |
| co-processor | none for the 6510 | stalls itself on engines and port accesses | engines only |
| EEPROM persist | none | busy flag while the SPI write runs | instant, busy never set |
| flash bulk | none | SPI state machine, busy | 2 ticks per cycle, 42(+18+42) ticks per byte, 4K pages |

The **only** Kawari effect on 6510 timing is fewer badlines in hires. Everything else is asynchronous and polled or IRQ-signalled. TRX64's BA/steal path (`steal_cycles_g`, `vic.rs:2751-2780`, per the delegated read) only needs the badline gate.

The REU's `DmaBus` trait is **not** the right model for Kawari DMA. Kawari DMA does not steal CPU cycles; it rides the VIC's own phi1 fetch.

---

## 6. Deviations of the fork

### 6.1 From the hardware (Verilog wins)

The behavioural ones, ordered by impact:

1. **Math:** results overwrite operands; computed only on a $D033 write; div-by-zero keeps the operands instead of the old result; SDIV remainder sign follows C; operands accepted while locked (§2.4).
2. **DRAM DMA:** wrong slots and rate (2 per cycle on idle lines, 0 on display lines); ignores the PLA (character ROM, Ultimax) (§2.5).
3. **Fill rate:** 31 B per cycle instead of 32 (one `do_fill()` call missing in phi1, F/vicii-cycle.c:509).
4. **n = 0** for copy, fill or DMA runs away; the hardware does nothing (§2.5).
5. **Engine start:** exact-value compare instead of bit priority (§2.5).
6. **Overlay as RAM:**
   - the read-only version, CAP and variant registers are writable;
   - undefined addresses read back writes (the hardware returns stale `dbo`);
   - RGB/luma/amplitude are not masked to 6/6/4 bits;
   - DMA overlay copies persist when b6 is set (§2.6, §2.5).
7. **EEPROM bank:** ignored; palette writes always go live (the hardware only if bank == chip); one EEPROM bank; persist busy never set; CHIP_MODEL has no boot-time effect (§2.7, §2.8).
8. **$D034:**
   - writes taken while locked;
   - "S" always restarts the SPI unlock (hardware: only from ctr==0);
   - lock bits read 0;
   - locks ignored;
   - bulk page 4K instead of 16K.
9. **Badlines with hires:** `hires_badline` depends on DEN; legacy idle is cleared without a badline (§3.3).
10. **Co-processor:** §4.2, items 1-7.
11. **C64 reset:**
    - it resets the co-processor (the hardware does not);
    - it does **not** clear hires, bases, cursor and sprite enh, and does not reload the palette from the EEPROM (the hardware does with HIRES_RESET, registers_common.vi:1057-1080). The fork resets `sprite_enh` unconditionally.
12. **$D019/$D01A bit 4 writes** are masked while locked (the hardware takes them).
13. **Colour:**
    - one colour set at a time;
    - composite luma/phase/amplitude are a hand-tuned mapping, not the analog output (F/vicii-color.c:703-724);
    - the palette is latched once per line (end of line, with the RGB source row L-1, F/vicii-cycle.c:263-299). The hardware looks the palette up per pixel at output, so a mid-line palette write takes effect mid-line.
14. **CAP** values depend on the colour mode ($CB or $D4), not on a board.

**Stale fork README claims** (`vice-fork/README.md`):
- "writing `$80` then 0/1 to `$D03F` loads a file into VRAM; bit 7 used as escape": `vicii_custom()` (F:1434-1465) is **never called**. Current code deactivates on bit 7 like the hardware (F:1782-1795).
- "`$FF` is a safe value: it does not change any Kawari register": `vicii_poke()` dumps and then calls `vicii_store($3F,$FF)` (F:1816-1843). While unlocked, that stores $6F into the flags and **locks** the chip.

### 6.2 From stock VICE for a program that never unlocks

The register behaviour is unchanged:
- reads of $2F-$3F return $FF;
- $D019/$D01A read as stock;
- hires and engine paths are idle;
- the co-processor is held in reset.

But the fork does **not** guarantee an unchanged result overall:

| difference | effect |
|---|---|
| the palette is always the Kawari palette from the cfg file (`cp = &kawari_palette`, F/vicii-color.c:687) | colours differ from the selected VICE model palette |
| canvas 704 wide, border shown at half width (§3.4) | screenshots differ from stock |
| writes to $D02F-$D034 while locked are executed (math, SPI unlock and bit-bang) | invisible in reads. A program writing "SPI" to $D034 and then bit patterns would bit-bang the emulated EEPROM/flash files. The hardware ignores both |
| `.vsf` VIC module carries a 1040-byte dbuf (F/vicii-snapshot.c:98,217) | snapshots are incompatible with stock VICE |
| the "VIC2" unlock is reachable in every $40 mirror ($D07F, ...) | same as the hardware, so this is not a deviation, but a legacy program writing those bytes there unlocks the chip |

**For TRX64:** a locked Kawari must be bit-identical to today's VIC. The lores pixels just appear doubled in the 2× frame buffer. Gate this with the 6-game screenshot set, compared after 2× downsampling, and with the VIC test corpus.

---

## 7. State that must be saved

| block | size | notes |
|---|---|---|
| VRAM | 64 KiB | survives a C64 reset |
| unlock state | `extra_regs_activated`, activation ctr (2 bits), SPI activation (bit + 2-bit ctr) | |
| $2F-$3F file | OP_1, OP_2, operator, result32, divzero, divider state (bt, copies), idx1/2, lo/hi 1/2, flags (f1, f2, overlay, persist), `port_selector`, pending auto-inc flags (r, r2, aw for VRAM/colour/luma) | the fork's `autoinc_due[]` is clock-stamped and must be rebased on restore |
| hires | mode, enable, allow_bad, cpb, mb, cb, cursor, `hires_vc`/`vcbase`/`fvc`/`rc`/`idle`/`badline_hist`, `blink_ctr`, fetch latches and the pixel pipe (`hires_*_pipe*`, `hires_ff`) | |
| palettes | RGB 16×4×6 bit, luma/phase/amp 16×(6+8+4), black level, burst, extended palettes 128 bit, per-line palette history if latched per line | |
| enhanced sprites | enables, 8 × 9-bit bases, plane0-2 per sprite | |
| IRQ | idma, edma | |
| engines | copy (src, dst, num, dir, state, done), fill (dst, num, val, done), DMA (addr, dst/src, num, dir, done, rw phase), blitter (about 25 fields, registers_common.vi:404-440) | |
| co-processor | A, X, Y, S, P, PC, IR and state (Arlet), RDY/acc_cnt, `cpu_addr_r`/`we_r`/`do_r`, NMI_1/edge, start vector, ctrl, speed | |
| EEPROM | 2 KiB image plus busy state; bank; magic; cfg version; display flags | **persistent across sessions**: belongs with the machine config, like a cartridge EEPROM, not only in snapshots |
| flash (if in scope) | 2 MiB | persistent |

**The fork's snapshot "−50 lines" removes nothing Kawari.** It is base drift: the local stock VICE renamed the module "VIC-II" → "VIC-IISC" (minor 3 → 4) and grew a format comment. The fork (VICE 3.7.1 base) never had Kawari snapshot fields. Its README says ".vsf files do not save Kawari VRAM, registers or unlock state", and the code confirms it (F/vicii-snapshot.c has no Kawari fields).

**TRX64** (delegated read):
- The checkpoint JSON has an additive optional-node pattern (`c64re_snapshot.rs`, e.g. `turbo_node`). A `"kawari"` node needs no schema bump and rides in the v2 section 128 (`c64re_v2.rs`).
- **Ring budget:** `ANCHOR_BYTES_ESTIMATE = 100 KiB` (`checkpoint_ring.rs:66`) needs to grow by about 64 KiB, or VRAM should become a raw slot like RAM.
- **Delta ring** (`delta_ring.rs:984`): it records `addr u16, old, new` for C64 space only. VRAM writes by ports, engines and the co-processor need a record variant, or reverse-step becomes wrong under Kawari.
- **VSF export** must drop or flag Kawari state.
- **Warm reset:** `lib.rs:1636` rebuilds `VicII`. Kawari state must live outside it, or be carried across.

---

## 8. Test material

### 8.1 Inventory (upstream `randyrossi/vicii-kawari`, `disks/util/tests/`, per the delegated read; sources only, PRGs built by Makefiles)

| test | language | covers | oracle |
|---|---|---|---|
| `regtest` | cc65 | ports, idx, inc/dec/wrap, overlay luma/phase/amp/RGB auto-inc | **PASS/FAIL per case** |
| `mathtest` | cc65 | UMUL, SMUL, UDIV, SDIV, DIVZ; 6 fixed + random cases against C arithmetic | PASS/FAIL. Caveat: C `%` semantics against the hardware SDIV remainder (§2.4); check which cases it draws |
| `copyfill` | cc65 | copy, fill, overlap, copy into overlay, IRQ variants | PASS/FAIL (byte readback) |
| `dma` | cc65 | DRAM↔VRAM 1K, IRQ variant | PASS/FAIL. Not timing |
| `reactivate` | cc65 | unlock, lock, relock, aborted sequences | ok/fail per case |
| `sprcoll` | cc65 | hires sprite collisions incl. IRQ, split, legacy | **PASS/FAIL**, the richest |
| `newdev` | cc65 | menu of regtest + copyfill + dma + mathtest | PASS/FAIL |
| `hires`, `blitter`, `enhspr`, `coproc`, `caps` | cc65 (+ACME `cpu2.a`) | modes, blitter rops, enhanced sprites, co-processor fill pattern, CAP print | visual only. `enhspr/README.md` describes the expected picture exactly; `coproc` leaves VRAM $8000-$BEFF = pattern, which can be checked as bytes |
| `flashtest`, `rgbtest`, `lumatest` | | hardware only | none |
| demos `disks/demo/{ball,hires,split,racer80,features,krps}` | asm, BASIC, cc65 | colour cycling, 320/640 pictures, raster split, 80-col BASIC, feature demo, per-line palettes | visual |
| utils `disks/util/80col` (`80col-51200.asm`, `SYS 51200`), `config/*`, `novaterm`, `ansii`, `flash` | asm, cc65 | 80-column wedge; config editors | functional |
| top-level `tests/VICII/*` (about 280 files), `tests/run_tests.sh`, `compare_screenshots.py` | | **legacy** VIC behaviour, HDL against patched VICE 3.4 | screenshot similarity, no committed references; provenance unclear |

Fork `tests/kawari-raster-palette` (SPDX GPL-2.0-or-later):
- `palette-{rgb,yuv,static}` PRGs: per-line palette writes.
- `check-rgb.py`: samples a 704×272 or 1408×544 capture, tolerance 2/255, prints PASS.
- `render-test.c`: host-side converter test.
- `krps-*.png`: evidence figures.
- `krps-validation.md`:
  - **measured** emulator-to-emulator: max error 2.0 against the program-derived reference;
  - **no capture from a real Kawari**; the hardware mapping "RGB row L-1, composite row L" is from code reading (`hires_dvi_sync.v`, `vicii.v`).

### 8.2 Usable as an oracle

1. **Exact byte oracles:** regtest, mathtest (with the SDIV caveat), copyfill, dma, reactivate, newdev, sprcoll. They need cc65 builds. The pass/fail text can be scraped from screen RAM: cheap, deterministic, good for TRX64 gates.
2. **Pixel oracles you build yourself:**
   - from `enhspr/README.md`'s table;
   - from coproc VRAM contents;
   - from the fork running the same PRG. That is fork-equal, not hardware-equal: only where §6.1 lists no deviation.
3. **Real-hardware references:** the owner's TRX64-Ultimate-Kawari core runs the same RTL. Captures from it (pixel stream `pix_color`, `pal_w`) are the only hardware-true images available. This is an owner decision and outside TRX64.

### 8.3 Licences of the test material

- **Upstream `disks/**`:** no headers, so the repo GPL-3.0 applies.
- **`disks/util/flash/third_party/covert`:** MIT-style (Lasse Öörni).
- **`novaterm/asm`:** no licence.
- **`tests/VICII`:** no licence, provenance unverified.
- **Fork tests:** GPL-2.0-or-later.

---

## 9. Licences

| item | licence | evidence |
|---|---|---|
| Kawari VICE fork | VICE code **GPL-2.0-or-later** (`COPYING`, the VICE README; F/vicii-coproc.c:7-10 "either version 2 … or (at your option) any later version"). The repo also has an Apache-2.0 `LICENSE` from the 2023 "Initial commit"; its scope is unclear | delegated read; F/vicii-coproc.c header |
| Kawari Verilog, docs, disks | **GPL-3.0-only** ("version 3", no "or later": H/videoram_cpu.v:5-8, all `hdl/*.v`) | |
| Arlet verilog-6502 | permissive notice ("Feel free to use this code in any project … as long as you keep this message, and the copyright notice", H/cpu6502.v:33-39); upstream has no LICENSE file | |
| TRX64 | **GPL-3.0-or-later** (`LICENSE`, `Cargo.toml` `license = "GPL-3.0-or-later"`) | delegated read |

Compatibility:
- **Porting the fork's C:** fine. Take it under GPL-3.0 via "or later"; keep the headers.
- **Translating the Verilog:** fine for distribution, but the derived files and the combined binary are effectively **GPL-3.0-only**. Mark those files "GPL-3.0-only (derived from vicii-kawari)".
- **Arlet:** keep the notice in a port of cpu6502.v.

---

## 10. Attach points in TRX64

All of §10 is from the delegated read; selected lines were spot-checked as listed at the top. `core` = `T/trx64-core/src`.

| part | attach point |
|---|---|
| register decode | `VicII::read_reg`/`write_reg` (`core/vic.rs:3023`, `:2811`; `addr & 0x3f`); $2F-$3F currently `_ => 0xff` / `_ => {}`. Side-effect reads go through `read_reg_mut` (`:3140`, only $1E/$1F today). Port reads with auto-inc are side-effect reads, so `FullBus::io_read` (`core/full.rs:484-500`) must route $3B/$3E to a mut path, and the monitor/peek path must not step. The U64 intercepts `u64_extra_read/write` (`vic.rs:3106-3138`) sit before the VIC and need the lock-precedence rule (§2.9) |
| state location | not inside `VicII`: `warm_reset_by` rebuilds it (`lib.rs:1636`). Put a `Kawari` struct (VRAM, regs, engines, palettes, co-processor) on `Machine`, or carry it across explicitly |
| VRAM access by the VIC | add a `vram: &[u8; 65536]` to `VicMemView` (`vic.rs:134-148`; built at `full.rs:794,1278,1652`, `lib.rs:414,428,2387`) |
| per-cycle fetch | `VicII::tick_g` (`vic.rs:2083`); hires fetch in `cycle_phi1_fetch` (`:2573`) and next to `vicii_fetch_matrix` (`:2699`) for phi2. Badline gate in the badline logic step of `tick_g`. Hires counters at cycles 14/58. The fork's `vicii_fetch_kawari_graphics` maps 1:1 |
| engines | per-cycle steps inside `tick_g`, mirroring F/vicii-cycle.c:481-537, 759-805. DRAM DMA must use the VIC's phi1 slot type and `VicMemView::vic_phi1` (`vic.rs:166-183`, which already applies vbank, char ROM and ROMH) plus a new VIC write path to RAM. Not `reu::DmaBus` (no CPU steal) |
| pixel path | `vic_draw::vicii_draw_cycle` (`vic_draw.rs:561`), `draw_graphics` (`:63`), `draw_colors8` (`:502-536`). Today 8 px per cycle into `dbuf` (`dbuf_offset += 8`, `:535`). Kawari needs 16 per cycle with doubled legacy pixels, as the fork's `draw_colors_*_kawari`. The colour tokens (`COL_*`, `vic_draw.rs:29-42`) and `cregs[0x2f]` with identity 0..15 need the enhanced-sprite token class (fork `COL_ENH_SPRITE 0x40`) |
| frame buffer | `FB_W = 520` (`render.rs:46`) → 1040; `dbuf`/`displayed` `Box<[u8; FB_W*FB_H]>` (`vic.rs:1410,1413`); `DisplayWindow.width()` hard-wired as `border_left + 320 + border_right` (`model.rs:134`) with validation against `FB_W` (`model.rs:370-391`) |
| palette | `render::COLODORE: [[u8;3];16]` (`render.rs:25`) is the only palette, a compile-time constant. Needs a runtime palette, per line (store next to `provenance`, `vic.rs:1202`, captured at `raster_cycle == 0`) or per pixel |
| co-processor | new core instance with its own bus over the VRAM, stepped from the VIC cycle or by catch-up at Kawari access points (pattern: `Machine::catch_up_drives`, `lib.rs:3190`) |
| snapshots | `"kawari"` node in `capture_runtime_checkpoint_with` (`c64re_snapshot.rs:1675-1827`); ring budget (`checkpoint_ring.rs:66`); `FB_BYTES` (`:49`); `delta_ring.rs` record variant; VSF export |
| model config | `models.toml` + `RowToml` (`deny_unknown_fields`), `vicii_id()` (`model.rs:319-330`) for a new id; or a machine-level `kawari` switch orthogonal to the chip row (Kawari emulates all 4 chips) |
| daemon | stream fmt 1 (`streaming.rs:78-97`): w/h header, a fixed 48-byte `COLODORE` palette, indices `& 0x0f`. Needs a new fmt (per-line palettes or RGB). Screenshot `rgba_to_png` (`main.rs:~18560`); thumbnails `make_thumb_from_canvas` (`main.rs:18629-18710`, `& 0x0f`, `FB_W*FB_H` check); `session/frame_indices` (`main.rs:8315`) |
| FFI | `FrameBuffer { width, height, palette (48 B), indices }` (`trx64-ffi/src/records.rs:~570-585`); smoke asserts 384×272 (`trx64-ffi/tests/smoke.rs:149-150`) |
| monitor | lenses `["cpu","ram","rom","io","cart"]` (`trx64-monitor/src/verbs.rs:1055`): add `"vram"`; devices `c64`/`drive8-11` (`session.rs:112`, `host.rs:32-39`): add a co-processor device; `io` verb blocks (`verbs.rs:2156-2203`): add an overlay block |
| frontends | `trx64-cli/src/window.rs:~258-280` (16-entry LUT, `CANVAS_W/H = 384/272`); `web/trx64-player.js:27,257-269` (`VW=384`, `palOff`, `& 0x0f`); `tools/av_file_recorder.mjs:28-39` |

**Code that assumes a fixed 520/384-pixel line or a 16-colour palette** (delegated read):
- `render.rs` (`COLODORE`, `FB_W`, `index_buffer_to_canvas_*` `& 0x0f` at `:717`);
- `vic.rs` (`cregs` init, `& 0x0f` in colour stores, `dbuf` sizes);
- `vic_draw.rs` (`:104-110`, `:479`, `:504-509`);
- `vic_inspect.rs` (`:45,52,302-303,408,417,584,593`; `DISPLAY_ORIGIN_X` `:520`; 319/320 clamps `:658,679`);
- `vic_line_trace.rs:103-105,374,436`;
- `checkpoint_ring.rs:48-49`;
- `c64re_snapshot.rs:295-338, 1093-1150`;
- `vsf_export.rs:175-178`;
- daemon `streaming.rs:91`, `main.rs:8316,16040,18655,18682,18705,19046`;
- FFI records and smoke;
- CLI window;
- web player;
- av recorder;
- tests `scramble_av_record.rs:176`, `trx64-cli/tests/av_pull.rs:32-33`, `ntsc_gate.rs`, `turbo_as_measured_gate.rs:757`.

Not examined (delegated read): `trx64-session`, `trx64-static`, `trx64-trace`/`traceindex` (whether they record VIC fetch addresses), scenario player.

---

## 11. Effort and build order

### 11.1 Per part

| part | size | why |
|---|---|---|
| A. Kawari switch, state outside `VicII`, unlock, $2F-$3F file, math (hardware semantics), ports and auto-inc timing, overlay map (non-RAM semantics), IRQ bit 4, U64/C128 precedence | M | mostly F/vicii-mem.c with the §6.1 corrections |
| B. VRAM engines: copy, fill, blitter | M | blitter about 230 lines RTL / 200 C |
| C. DRAM↔VRAM DMA in VIC slots through the PLA view, VIC RAM write | M | needs the VIC slot types and a write path |
| D. Hires fetch, counters, badline gate (hardware rule) | M | |
| E. 16 px per cycle pixel path, legacy doubling, hires modes 0-4, cursor/blink, hires collisions | L | heart of the fork diff (+370 lines draw) |
| F. 2× frame buffer through every consumer (stream fmt, FFI, CLI, web, thumbnails, ring, snapshots, VSF, inspect, line trace, tests) | L | about 20 sites, cross-crate |
| G. Runtime palette (RGB666), per-line or per-pixel, stream/FFI palette transport; luma/phase/amp stored (+ optional composite model) | M (L with composite) | |
| H. Enhanced MC chars and enhanced sprites | M | |
| I. Co-processor (Arlet port or fork port), arbitration, speed, reset pushes, registers, monitor device | L | |
| J. EEPROM/persist (banks, busy, boot load, chip model at power-on), $D034 SPI (+ flash if in scope) | M (L with flash) | |
| K. Snapshots: checkpoint node, ring budget, delta-ring VRAM records, VSF drop | M | |
| L. Doors: monitor vram lens, overlay `io` block, co-processor device, daemon/MCP/FFI calls (API first) | M | |
| M. Reset semantics: warm reset keeps VRAM, unlock and co-processor; HIRES_RESET clears hires/enh/cursor and reloads the palette | S | |
| N. Oracle harness: build the cc65 tests and scrape PASS/FAIL (regtest, mathtest, copyfill, dma, reactivate, sprcoll, newdev) | M | the heavy runs at the very end, as the owner asked |

### 11.2 Proposed order

1. **Owner decisions first:**
   - the variant (§1.2);
   - the canvas width, 768 or 704 (§3.4);
   - the palette pipeline (per-line or per-pixel; RGB or composite) (§1.3, §6.1.13);
   - the co-processor core (§4.3);
   - flash in or out (§1.2);
   - the turbo precedence (§2.9).
2. **A + M + L (lens and `io` block)** together: the state outside `VicII` and the monitor door come first, so everything after can be inspected (CLAUDE.md rule 6, API first).
3. **K, the checkpoint node:** without it, rewind and checkpoints silently lose VRAM from step 2 on.
4. **B, C:** engines.
5. **F with legacy doubling only:** prove that a locked Kawari is unchanged (6-game screenshot set and VIC corpus) before any hires pixel exists.
6. **D, E:** hires modes and collisions.
7. **G:** palettes (krps, the raster-palette PRGs).
8. **H:** enhanced MC and enhanced sprites.
9. **I:** co-processor.
10. **J:** EEPROM, persist and SPI.
11. **N:** the oracle runs, last (the heavy CPU work the owner wants at the end).

---

## 12. Verdicts on the claims from the FPGA-core session

| # | claim | verdict |
|---|---|---|
| 1 | unlock "VIC2", "V" restarts, wrong byte resets, bit 7 locks, locked $2F-$3F read $FF | **true** (registers_common.vi:1404-1432, 1283-1290). Addition: "2" also needs `~extensions_lock` (the jumper); the bits of the locking write are stored |
| 2 | $D03F bits 1:0, 3:2, 4 busy, 5 overlay (doc "bit 6" = $20), 6 persist, 7 lock | **true** (common.vh:261-266; read :1393-1404). Bit 4 is read-only and bit 7 reads 0 |
| 3 | engines bits 0-6; VICE `==`; RTL priority from bit 0; done → idx = 0 + IDMA; DRAM DMA only in idle low phases | **true** (registers_common.vi:1568-1615, 2010-2073; F:1378-1432). Precision: the blitter's done mark is $D03D = 0, not idx = 0 (:2300-2303); the DMA slots are `VIC_LI` or `VIC_LG && idle`; DMA is gated by `!is_port_2` |
| 4 | $D037 layout and modes 0-4 | **true** (:1529-1535; D/REGISTERS.md). Note: mode 1's 0-pixel colour is $D021 in code, not "$D020" as the doc table says |
| 5 | overlay map | **mostly true.** Missing: $00-$03 magic and $05 EEPROM bank. $80/$81 exist only with LUMA_CHROMA_REGS + CONFIGURABLE_LUMAS. Variant name is 12 defined bytes ($90-$9B). Undefined addresses read stale `dbo` |
| 6 | co-processor facts | **true with corrections:** (a) "without undocumented opcodes" is imprecise: Arlet aliases them via `casex` (cpu6502.v:920-944); they are neither NMOS illegals nor NOPs. (b) The stall is on 6510 **VRAM port** accesses only (`l_we\|l_read`), not on every $2F-$3F touch. (c) New: leaving reset writes 3 bytes to VRAM $0100/$01FF/$01FE (cpu6502.v:490-498, 577-584). (d) A C64 reset does not reset it |
| 7 | the pointer moves after the access; VICE timing near vicii-mem.c:1270 | **true** (registers_common.vi:1897-1980; F:1263-1376). Write: next cycle; read: one cycle later; RMW `INC $D03B` writes the new value to A+1 in both |
| 8 | resets don't clear the unlock; a CPU reset while unlocked clears hires mode, bases and cursor | **true, only with HIRES_RESET** (boards with reset detect; Mini has none). It also clears the sprite-enh regs and the SPI activation, and reloads the EEPROM settings (palette) (:1057-1080) |
| 9 | div by zero sets the flag and keeps the old result | **true for the RTL** (:801-835). The fork returns the just-written operands (§2.4) |
| 10 | visible changes after v1.20: #45, #49, #36 CAP_LO bit order, enhanced sprites | **mostly true.** #36 (f2fabf5) is the CAP_LO **luma bit**; the bit **order** is 014f9d2. Also visible: 407ea64 (a lone "2" after a deactivate no longer unlocks) |
| 11 | palettes change per raster line, so no single palette per frame | **true, and stronger:** the RTL looks the palette up per pixel at output, so a mid-line write takes effect mid-line. The fork latches per line (row L-1 for RGB) |
| 12 | $D030/$D031 are math results when unlocked; they collide with turbo; the FPGA core answers turbo only while locked | **true** (PORT.md patch 29, open point 2). TRX64's U64 profile also intercepts **$D03C** (SCPU detect) and **$D07A/$D07B**, which collide with port 2 lo and port 1 hi/value (§2.9) |
| 13 | fork: no Kawari snapshot; $D03F=$80 developer hook; Randy's AGENTS.md says the VICE code is a C re-implementation and the RTL wins | **snapshot: true.** **$80 hook: stale.** `vicii_custom()` is never called; the current fork locks on bit 7 like the hardware (F:1434-1465, 1782-1795). **AGENTS.md: true, but it is in upstream `vicii-kawari/AGENTS.md`, not in the fork:** "The new Kawari features are re-implemented in C and should thus not be taken to represent actual RTL logic. If a discrepency between actual RTL logic and the Kawari-VICE fork is found, it should be addressed (most likely making the C match the RTL unless the RTS is incorrect)." |

## 13. Not settled

- Arlet core: per-instruction cycle counts and the flag behaviour in decimal mode. Count the states in cpu6502.v when porting.
- Whether the fork's hires pixel pipeline latency (pipe0/pipe1, the half-pixel shift in mode 010) matches `hires_pixel_sequencer.v` cycle for cycle. Not traced. `sprcoll` is the test for it.
- The blitter's pixel-level equivalence between fork and RTL. Read only to the start logic. The fork's comments claim a match.
- `mathtest`'s random SDIV cases against the RTL remainder rule. If the test passes on hardware, it does not draw negative divisors, or I misread divide.v.
- Which official upstream board builds include WITH_CPU_COPROC (the board build scripts were not read).
- The exact default palette (RTL `colors.bin`/`luma_rev4.bin` against the fork's `defaultFlash`).
- The trace crates' handling of VIC fetch addresses (not examined).
