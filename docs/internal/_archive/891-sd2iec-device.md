# 891 — An SD2IEC on the bus

**Status:** BUILT (2026-12-20) — device, D64/D81 images, JiffyDOS, and every door: daemon, FFI
(TRX64 PR #29, Mike), the monitor / CLI verb `folder attach` (TRX64), and C64RE's MCP tool
`runtime_folder_device` (C64RE 896101ab). Out by owner's decision: Epyx FastLoad and the other fast
loaders. Not verified on a real SD2IEC.
**Source:** TRX64 issue #5. A loader that speaks the standard serial protocol itself
(`kernal_loader_iec.tas`, D42 Adventure System) loads from a D81 on a 1581 in TRX64 and VICE.
On a real C64 with an SD2IEC it hangs: the raster split stops, so it is stuck in an
interrupts-off wait. Nothing that can be traced reproduces it.

## What exists

- The folder device (873): a line-level serial slave without a drive CPU, with VICE's states
  (`serial-iec-device.c`), and its own DOS for channels 0-15.
- The generic device interface (874).
- `TimingProfile` holds the wire times as data. Two profiles exist: `ULTIMATE` (default) and
  `VICE`.
- The DOS reads only through `FolderSource`.
- There is no image source for this device.

## Decisions

**D1 — the reference is sd2iec's source at one pinned release.** The device's behaviour is
read from `src/iec.c` and the files it calls, at a named tag of
`github.com/rkrajnc/sd2iec`. Every time and every state carries a line reference.
Running the firmware on an emulated AVR is out of scope: 3-6 weeks for a case a re-implemented
`iec.c` already covers.

**D2 — behaviour, not code.** sd2iec's licence decides whether its code may be carried into a
GPL-3.0-or-later tree. Until that is settled, TRX64 re-implements what `iec.c` does: times,
states and order of line changes. Facts are not copyright.

**D3 — a profile if only the times differ, a module if the behaviour does.**
- If `iec.c` differs from the folder device only in its times, the result is
  `TimingProfile::SD2IEC` plus whatever fields are missing.
- If it polls ATN differently, hands over talker and listener differently, or aborts on
  timeouts, it becomes its own line-level module next to the folder device that reuses the DOS.

Step 0 decides which.

**D4 — busy times are a range, not a number.** How long the device takes to find, open and
read from an SD card depends on the card. These delays are configurable, with a range as the
default. An acceptance test holds only if it shows the hang at the slow end of that range.

**D5 — D64/D81 images through `FolderSource`.**
- An image source holds the BAM, the directory chain and the file chains.
- It mounts the way sd2iec does (`CD:image.d81`) and directly when the device is attached.
- It reuses the image code of the 1541/1581 drives.
- It is read-only first.

**D6 — JiffyDOS is in, the other fast loaders are out** until someone needs one. A C64 with a
JiffyDOS KERNAL is common and hangs on the device without it (issue #5 point 3), and its
protocol is fully written down in the JiffyDOS KERNAL and drive ROM and in sd2iec. Epyx
FastLoad (a cartridge protocol), Dreamload, ULoad M3 and Krill are each a protocol of their
own and stay out.

## Steps

0. Read sd2iec's `iec.c` and the docs, and pin a release. List every time and state with
   line references, the busy paths (find, open, sector read) and what the device does on
   the lines meanwhile. Check the licence. Outcome: D3 decided.
1. The line model, as a profile or a module (D3).
2. Busy times (D4).
3. The image source (D5).
4. Wiring:
   - `attach … sd2iec` in the daemon, CLI, FFI and MCP;
   - the monitor's `iec` column;
   - checkpoint save and restore.
5. Tests in the style of `folder_device_gate`:
   - a KERNAL `LOAD` from a D81 through the device;
   - the times against `iec.c`.

## Acceptance

*Changed 2026-10-03:* the reporter found the hang was theirs (a disk-layout collision), not the
SD2IEC; with their 0.10 build the loader works on the real device. The acceptance became the
positive case: the loader loads on the SD2IEC device the way it does on hardware. Met by PR #29
(Space Rat D81, eight files, six on channel 2 by its own loader; The Methodist by hand). Not
compared with a bus trace of a real SD2IEC.

*Original:*

The reporter's `kernal_loader_iec.tas` with its test D81 hangs in TRX64 on the SD2IEC device
the way it hangs on real hardware, and loads on the 1581. A trace then shows where it hangs.

## Step 0 — what sd2iec's code says (2026-10-03)

Read at github.com/rkrajnc/sd2iec. Tags: `v0.10.3` (a90cc2e, 2012-02-26) and `v1.0.0alpha0`
(0932455, 2012-02-14). master is 07b7731 (2013-02-26, "1.0.0" unreleased). The two release
lines differ in the talker's bit timing: master and alpha0 send 22 µs DATA valid and 75 µs CLK
high; v0.10.3 sends 70 µs and 75 µs. The firmware the reporter's device runs decides which line
is the reference. That mirror stops in 2013, while devices ship later builds, so the firmware
version is asked of the reporter before D1 is pinned.

- **D2, settled:** `iec.c` and nearly every source file say "version 2 of the License only",
  so the code is GPL-2.0-only. It may not be copied into this tree; the device re-implements
  behaviour.
- **D3, settled — its own line module.** A `TimingProfile` cannot express what sd2iec does
  differently from VICE's device. Line numbers below are `src/iec.c` at master.
  - Blocking routines with ATN polled in every wait, and an ATN pin-change ISR that only pulls
    DATA low.
  - No timeouts on the ready, ack or EOI waits: a talker waits forever for the frame ack
    (285-287), where VICE has a frame-error handshake.
  - A fixed turnaround (50 + 70 + 60 µs) that does not watch CLK (737-739, 235).
  - EOI detection under ATN too (138).
  - DATA low at a bit start aborts the TALK and releases the bus (265-268).
  - A JiffyDOS probe when the gap before bit 7 of a LISTEN/TALK byte exceeds 218 µs (156-172).
  - OPEN and DOS commands run after the ATN rise with the bus released (751-785).
  - Refills every 254 bytes with CLK held low and no busy signal.

  The DOS and `FolderSource` are reused.
- **Wire times at 8 MHz:**
  - the EOI timeout is 256 µs, the EOI acknowledge 73 µs;
  - the frame acknowledge comes ≈5 µs after the last CLK fall (data bytes and under ATN alike),
    then a 50 µs deaf hold;
  - a bit is ≈105 µs CLK low and 75 µs CLK high, so a byte takes ≈1.8 ms with its gap;
  - the full table with line references is in the step-0 report.
- **D4:** neither the code nor the docs give an SD busy time. An SD command waits up to 500 ms
  (`sdcard.c`), with up to 10 retries.
- **Hang candidates, for the trace to decide, not findings:**
  - an unbounded `while(!IEC_DATA)` with interrupts off (127);
  - a raster IRQ stretching the gap before bit 7 past 218 µs, which switches the device to
    JiffyDOS;
  - an IRQ holding the sender more than 256 µs after DATA high, which is read as EOI and can
    lose bit 0;
  - a missing EOI ack on the last byte (252-254);
  - the DATA-at-entry EOI quirk (247);
  - the bus released after a failed refill (491-494).


## As built (2026-12-20)

- **Line module** `crates/trx64-core/src/sd2iec.rs`, re-implemented from `iec.c` at master
  07b7731 (the 1.0.0 line, which the reporter's `V1.0.0ATENTDEAD0-22` belongs to): no timeouts on
  the ready/EOI-ack/frame-ack waits, EOI at 256 µs also under ATN, TALK aborted by DATA low at a
  bit start, a name carried out only after UNLISTEN with EOI, DATA pulled by the ATN interrupt
  while busy. Reports `73,SD2IEC TRX64 V1.0`. Built on the folder device's DOS.
- **Images** `cbm_image.rs`: D64 (35/40/42 tracks) and D81, read-only (26 WRITE PROTECT ON);
  `CD:name` / `CD:←` on a card folder, or one image mounted at the root.
- **Busy times (D4)** are two numbers, not a range: `open_us` 10 ms, `sector_us` 1 ms per 254
  bytes, both settable. Assumed, not measured.
- **Doors:** C64RE `runtime_folder_device` (attach / detach / list); `Machine::attach_sd2iec`; daemon `device/folder_attach` `profile: "sd2iec"` (+
  `open_us`/`sector_us`); FFI `attachFolder` profile `"sd2iec"`; monitor / `trx64cli`
  `folder attach <unit> <path> sd2iec …` and `folder detach <unit>`; checkpoints, reset and the
  `iec`/`folder` views through the folder device.
- **JiffyDOS** (`sd2iec.rs`, header and constants carry the references): after the probe is
  answered, the data bytes of that LISTEN/TALK go over JiffyDOS's byte protocol. The device
  receives (SAVE, commands, names) and sends (directory, files on any channel, the error
  channel) with EOI as JiffyDOS signals it, and does the JiffyDOS LOAD (TALK secondary $61:
  block protocol, block ends, end of file, file not found). Probing is per LISTEN/TALK; a
  standard KERNAL is not touched. Read from the JiffyDOS C64 KERNAL (host side: the times the
  device must meet), the JiffyDOS 1541-II ROM (the drive's side on the wire) and sd2iec's
  `iec.c` / `fastloader-ll.S` (`jiffy_receive`, `jiffy_send`, the 360 µs, the 50/100/120 µs
  waits), all re-implemented. The probe now reports `device/folder_event` "JiffyDOS: probe
  answered ..." instead of "not emulated". TALK $61 is a LOAD only when channel 0 holds an open
  file; otherwise it is a plain channel 1. Epyx FastLoad (plugged in during the reporter's tests)
  is not spoken.
- **Tests:** `sd2iec_gate` (11); `sd2iec_jiffydos_gate` (8, needs the JiffyDOS ROMs from
  `TRX64_JIFFYDOS_DIR`, else `[skip]`): an oracle (JiffyDOS KERNAL + JiffyDOS 1541-II loads
  byte-exact), LOAD from D64 and D81 at the block edges, directory, missing file, SAVE, commands,
  the speed against the standard KERNAL, a checkpoint mid-load; the daemon's folder/SD2IEC tests
  including the `folder` verb.

## Left open — verification, not building

- Card times measured on a real device (`open_us` / `sector_us` are assumed).
- A bus trace of a real SD2IEC to compare the wire times against, plain and JiffyDOS.
- Epyx FastLoad and the other fast loaders stay out (owner, 2026-12-20: Epyx FastLoad is a
  cartridge; TRX64 issue #5 point 3).
