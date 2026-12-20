//! sd2iec.rs — the SD2IEC's side of the serial bus.
//!
//! An SD2IEC is not a 1541 with other times: it polls the lines from one main loop, and
//! what it does when a line does NOT move differs from VICE's IEC device. This module is
//! that loop as a timed state machine: standard serial protocol only, behaviour and times
//! written down from sd2iec's `iec.c` (git mirror `rkrajnc/sd2iec` at `07b7731`,
//! 2013-02-26), no code taken from it. The DOS behind it is the folder device's.
//!
//! What sets it apart on the wire:
//!
//!   * **No timeout** on the listener's ready-for-data, EOI acknowledge and frame
//!     acknowledge. The device waits until the line moves or ATN does.
//!   * **EOI is detected under ATN too** (256 µs), and answered there.
//!   * **DATA low at the start of a bit it sends** aborts the TALK: lines released.
//!   * **A command or name runs after UNLISTEN**, with the lines released, and only when
//!     its last byte carried EOI. An ATN in that time gets DATA low from an interrupt, and
//!     nothing more until the file is found ([`Sd2iecTimes::open_us`]).
//!   * **CLK low for 218 µs before bit 7** of a LISTEN/TALK byte that names it is a
//!     JiffyDOS probe, and it is answered. From there to the next ATN the data bytes of
//!     that LISTEN/TALK go over the JiffyDOS byte protocol (below).
//!
//! # JiffyDOS
//!
//! Where each time and state comes from. "iec.c" and "fastloader-ll.S" are sd2iec's
//! (`src/iec.c`, `src/avr/fastloader-ll.S`, master 07b7731), re-implemented as behaviour.
//! "host $xxxx" is the JiffyDOS C64 KERNAL (`JiffyDOS_C64.bin`), "drive $xxxx" the JiffyDOS
//! 1541-II ROM (`JiffyDOS_1541-II.bin`); a time written as `W+n` is n cycles after the
//! host's `STA $DD00` that the device sees (the last cycle of that store), counted from
//! the host's instructions.
//!
//! * **Probe**: host $F8EA (called from the bit loop at bit 6 of every byte under ATN,
//!   `LDX #$1E` of `BIT $DD00` loops = 330 µs) waits for DATA to go low, and for it to go
//!   high again; iec.c `_iec_getc` (`start_timeout(218)` at bit 7, `delay_us(101)` low).
//!   `$A3` bit 6 of the host is the answer.
//! * **Device receives** (host CIOUT, host $FC27-$FC87; fastloader-ll.S `jiffy_receive`):
//!   the host waits for DATA high, then (after a raster check that keeps it out of a
//!   badline) releases CLK (W) and writes four bit pairs on CLK/DATA (CLK = bit 4, DATA =
//!   bit 5 of the written byte, both inverted by the 7406): W+11, W+24, W+35, W+48; at
//!   W+60/61 it writes the EOI mark (CLK and DATA released = EOI, CLK low = not), at W+76
//!   it pulls CLK low and at W+80 it expects DATA low. `jiffy_receive` takes CLK high as
//!   W, reads the pairs 17, 30, 41, 54 µs later (13+4, +13, +11, +13 µs: `delay_cycles
//!   104+JIFFY_OFFSET_READ`, 99, 83, 99 at 8 MHz), the mark at 67 µs, pulls DATA low at
//!   73 µs, holds it 10 µs. A pair is `bit = !level`; the pairs are bits (5,4), (7,6),
//!   (1,3), (0,2) of (DATA, CLK). Between the bytes it releases CLK and DATA = ready.
//! * **Device sends** (host ACPTR, host $FBAA-$FBF5; fastloader-ll.S `jiffy_send`; drive
//!   $FFA3-$FFE5): the device releases CLK and DATA (ready), the host answers by
//!   releasing DATA at W (DATA is low until then), `jiffy_send` sees it and writes
//!   the pairs 10, 20, 31, 41 µs later (drive $FFBD, $FFC4, $FFCC, $FFD3: 6 µs after the
//!   loop that saw W, then 10, 11, 10; JIFFY_OFFSET_WRITE adds the sampling loop), CLK
//!   bit 2n and DATA bit 2n+1 of pair n, level = bit. The host reads at W+16, +26, +37, +48.
//!   11 µs after the last pair the EOI mark (DATA low and CLK high = EOI; CLK low and DATA
//!   high = not), the host reads it at W+59 and pulls DATA low at W+63. After an EOI
//!   byte iec.c waits 50 µs, then DATA high and CLK low ("Jiffy resets the EOI condition
//!   on the bus after 30-40us").
//! * **Turnaround**: after TALK the first byte is sent 360 µs after CLK went low
//!   (iec.c `iec_talk_handler`: `delay_us(360)`, "J1541 E781": the host must be in its
//!   ACPTR, host $FBB4).
//! * **LOAD** (TALK secondary $61 after a probe; host $FAC4-$FB8C, drive $FF2D-$FFE5;
//!   iec.c `iec_mainloop` `cmd == 0x61`, `iec_talk_handler` `JIFFY_LOAD`): the KERNAL
//!   reads the two address bytes as ordinary Jiffy bytes on a first `TALK $60`, then
//!   does `TALK $61`. The device waits for DATA high (the host is at host $FB09), then
//!   DATA low + CLK high for 50 µs ("block ready", host $FB0C-$FB11), then per byte:
//!   release CLK and DATA, wait for the host to pull DATA low (W; host $FB51), pairs as
//!   above (the host reads at W+16 … W+48, host $FB5D-$FB71). A byte that is not the last
//!   of its 254-byte block leaves the lines after the last pair (the host samples CLK at
//!   W+4 of the next byte: high = go on); the last leaves CLK low + DATA high, which makes
//!   the host start a new block (host $FB57: CLK low). After the end of the file iec.c
//!   puts CLK high 100 µs, low 100 µs, high 100 µs: the host (host $FB13-$FB20) reads
//!   CLK high with DATA high as "end", and CLK going low within about a millisecond as
//!   EOI ($40, otherwise $42). A file that is not there ends the talk at once and the host
//!   reads released lines: $42.

use serde::{Deserialize, Serialize};

use crate::folder_device::{Dos, FolderSource};

/// `drv_bus` bits: set = released.
const CLK: u8 = 0x40;
const DATA: u8 = 0x80;

// ── the times of iec.c, in µs ───────────────────────────────────────────────────────

/// `iec_debounced`: two equal reads this far apart.
const T_DEBOUNCE: u32 = 2;
/// After ATN falls: wait this long for CLK to fall.
const T_ATN_CLK: u32 = 250;
/// Listener: CLK high this long after ready-for-data is EOI.
const T_EOI: u32 = 256;
const T_EOI_ACK: u32 = 73;
/// Under ATN, CLK low this long before bit 7 is a JiffyDOS probe.
const T_JIFFY_PROBE: u32 = 218;
const T_JIFFY_ACK: u32 = 101;
/// Listener: last CLK fall → frame acknowledge, then before the next byte.
const T_RX_ACK: u32 = 5;
const T_RX_HOLD: u32 = 50;
/// Turnaround: DATA released → CLK low → the talker starts.
const T_TURN_DATA: u32 = 50;
const T_TURN_CLK: u32 = 70;
/// Talker, around a byte.
const T_TX_READY: u32 = 60;
const T_TX_HOLD: u32 = 40;
const T_TX_LEAD: u32 = 21;
/// Talker, a bit: DATA sampled → DATA set → CLK high → CLK low → DATA released → next.
const T_BIT_SETUP: u32 = 45;
const T_BIT_DATA: u32 = 22;
const T_BIT_CLK: u32 = 75;
const T_BIT_HOLD: u32 = 22;
const T_BIT_SETTLE: u32 = 14;
/// Talker: longest wait for the acknowledge to end.
const T_TX_AFTER: u32 = 250;

/// JiffyDOS, from the first byte of a TALK: iec.c `iec_talk_handler` waits this long.
const T_JIFFY_TALK: u32 = 360;
/// `jiffy_receive` (fastloader-ll.S), from CLK high: the four bit pairs, the EOI mark.
const T_JR_READ: [u32; 5] = [17, 30, 41, 54, 67];
/// … DATA low, and how long it stays so before the byte is dealt with.
const T_JR_ACK: u32 = 73;
const T_JR_HOLD: u32 = 10;
/// `jiffy_send`: one settling microsecond, the four bit pairs from the start condition,
/// the EOI mark after the last pair (drive $FFBD-$FFD3; fastloader-ll.S).
const T_JS_SETTLE: u32 = 1;
const T_JS_PAIR: [u32; 4] = [10, 20, 31, 41];
const T_JS_MARK: u32 = 11;
/// LOAD, a byte that does not end a block: the lines are released this long after the
/// last pair. The host reads the last pair at W+48 and looks at CLK again at the next
/// byte's W+4 (host $FB54, about W+87+4); the drive ROM releases them 38 µs after the
/// last pair, iec.c about 5 µs.
const T_JS_NEXT: u32 = 19;
/// After an EOI byte (non-LOAD): iec.c `delay_us(50)` before DATA high and CLK low.
const T_JIFFY_EOI_CLEAR: u32 = 50;
/// LOAD: "block ready" is held 50 µs (iec.c, "so the C64 can see data low even if it hits
/// a badline"); the wait for the host after a block is at most 120 µs; the end of the
/// file is CLK high, low, high at 100 µs each.
const T_JL_READY: u32 = 50;
const T_JL_WAIT: u32 = 120;
const T_JL_EOI: u32 = 100;

/// `CONFIG_COMMAND_BUFFER_SIZE` of the SD2IEC hardware builds.
const CMD_MAX: usize = 120;
/// A file buffer holds one sector's data.
const BUFFER: u64 = 254;

/// How long the card keeps the main loop busy. These are not in `iec.c`: they depend on
/// the card and the file system. The defaults are plausible values, NOT measurements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sd2iecTimes {
    /// A name or command received → carried out (the file found, its first buffer read).
    pub open_us: u32,
    /// Between two buffers of 254 bytes.
    pub sector_us: u32,
}

impl Default for Sd2iecTimes {
    fn default() -> Self {
        Sd2iecTimes { open_us: 10_000, sector_us: 1_000 }
    }
}

/// Options for [`crate::Machine::attach_sd2iec`].
#[derive(Clone, Debug, Default)]
pub struct Sd2iecOpts {
    pub read_only: bool,
    /// Path below the root of the file `LOAD"*"` loads.
    pub boot: Option<String>,
    pub times: Sd2iecTimes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Role {
    Idle,
    Listen,
    Talk,
}

/// Where the main loop stands. `Rx*` receives a byte, `Tx*` sends one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum At {
    Idle,
    /// A name or command is being carried out.
    Busy,
    AtnClkLow,
    AtnClkHigh,
    /// Nothing more under this ATN: wait for it to rise.
    AtnEnd,
    RxReady,
    RxDataFree,
    RxStart,
    RxEoiAck,
    RxEoiEnd,
    RxBit,
    RxJiffyAck,
    RxBitEnd,
    RxAck,
    RxHold,
    RxFlush,
    TurnData,
    TurnClk,
    TxBegin,
    TxRelease,
    TxReady,
    TxEoi,
    TxHold,
    TxListener,
    TxLead,
    TxSample,
    TxData,
    TxClkHigh,
    TxClkLow,
    TxDataFree,
    TxNext,
    TxAck,
    TxAfter,
    TxRefill,
    /// `jiffy_receive`: lines released, waiting for the host's CLK high.
    JrBegin,
    JrWait,
    /// A bit pair (`self.bit`) is read, then the EOI mark, then DATA low, then the hold.
    JrRead,
    JrMark,
    JrAck,
    JrHold,
    /// The first byte of a JiffyDOS TALK, 360 µs after CLK went low.
    JtFirst,
    JtStart,
    /// LOAD: waiting for the host to be ready for a block.
    JlData,
    /// `jiffy_send`: release CLK and DATA, wait for the start condition, write pairs.
    JtReady,
    JtSpin,
    JtPair,
    JtMark,
    JtEnd,
    JtAfter,
    JtEoiEnd,
    JtRefill,
    /// LOAD: a byte that is not the last of its block was sent.
    JtLoadNext,
    /// LOAD: a block was sent; the next is sent when the host is ready.
    JlBlock,
    JlBlockWait,
    /// LOAD: the end of the file, CLK high / low / high.
    JlEoi1,
    JlEoi2,
    JlEoi3,
}

impl At {
    /// A byte is received with interrupts off: ATN does not pull DATA by itself there.
    fn interrupts_off(self) -> bool {
        use At::*;
        matches!(
            self,
            RxReady
                | RxDataFree
                | RxStart
                | RxEoiAck
                | RxEoiEnd
                | RxBit
                | RxJiffyAck
                | RxBitEnd
                | RxAck
                | RxHold
                | JrBegin
                | JrWait
                | JrRead
                | JrMark
                | JrAck
                | JrHold
                | JtReady
                | JtSpin
                | JtPair
                | JtMark
                | JtEnd
                | JtLoadNext
        )
    }
}

/// What the line machine works with, lent by the device for one call.
pub(crate) struct Env<'a> {
    pub dos: &'a mut Dos,
    pub src: &'a dyn FolderSource,
    pub unit: u8,
    pub cpu_hz: u32,
    pub events: &'a mut Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sd2iecLine {
    pub times: Sd2iecTimes,
    at: At,
    role: Role,
    /// The main loop believes ATN is active; a line that disagrees is an edge to follow.
    in_atn: bool,
    /// ATN rose before the first byte under it.
    atn_lost: bool,
    atn_irq: bool,
    /// The last byte taken under ATN; `None` when ATN rose instead of one.
    cmd: Option<u8>,
    secondary: u8,
    eoi: bool,
    cmd_complete: bool,
    cmd_buf: Vec<u8>,
    byte: u8,
    bit: u8,
    last: bool,
    /// The listener must pulse DATA before the byte (EOI, or DATA was up already).
    handshake: bool,
    /// JiffyDOS was agreed on for this LISTEN/TALK (the probe was answered).
    jiffy: bool,
    /// TALK $61 under a probe: the LOAD variant of the byte protocol.
    jiffy_load: bool,
    /// The byte being sent is the last of its block, or of the file (LOAD).
    block_end: bool,
    /// A delay ends here, and nothing is looked at before.
    wait: u64,
    /// A running timeout.
    timeout: u64,
    /// The wire last changed here.
    changed: u64,
    pull: u8,
    others: u8,
    atn_low: bool,
    now: u64,
}

impl Sd2iecLine {
    pub(crate) fn new(times: Sd2iecTimes) -> Sd2iecLine {
        Sd2iecLine {
            times,
            at: At::Idle,
            role: Role::Idle,
            in_atn: false,
            atn_lost: false,
            atn_irq: true,
            cmd: None,
            secondary: 0,
            eoi: false,
            cmd_complete: false,
            cmd_buf: Vec::new(),
            byte: 0,
            bit: 0,
            last: false,
            handshake: false,
            jiffy: false,
            jiffy_load: false,
            block_end: false,
            wait: 0,
            timeout: 0,
            changed: 0,
            pull: CLK | DATA,
            others: 0xff,
            atn_low: false,
            now: 0,
        }
    }

    /// The device's RESET: the main loop starts over, the clock and the bus stay.
    pub(crate) fn reset(&mut self) {
        *self = Sd2iecLine { others: self.others, atn_low: self.atn_low, now: self.now, ..Sd2iecLine::new(self.times) };
    }

    pub(crate) fn pull(&self) -> u8 {
        self.pull
    }

    /// The clock is `clk` now; what was pending is still as far away as it was.
    pub(crate) fn rebase(&mut self, clk: u64, atn_low: bool) {
        for t in [&mut self.wait, &mut self.timeout, &mut self.changed] {
            *t = clk.saturating_add_signed(t.wrapping_sub(self.now) as i64);
        }
        self.now = clk;
        self.atn_low = atn_low;
    }

    pub(crate) fn describe(&self) -> String {
        format!("{:?}, {:?}{}", self.role, self.at, if self.in_atn { " under ATN" } else { "" })
    }

    /// Run to C64 cycle `t` under the lines seen last, then take the new ones.
    pub(crate) fn advance(&mut self, t: u64, others: u8, atn_low: bool, env: &mut Env) {
        let t = t.max(self.now);
        while let Some(due) = self.due(env).filter(|&d| d < t) {
            self.now = due;
            self.settle(env);
        }
        self.now = t;
        if (self.others ^ others) & (CLK | DATA) != 0 || self.atn_low != atn_low {
            self.changed = t;
        }
        self.others = others;
        let fell = atn_low && !self.atn_low;
        self.atn_low = atn_low;
        if fell && self.atn_irq && !self.at.interrupts_off() {
            self.set(DATA, false);
        }
        self.settle(env);
    }

    fn settle(&mut self, env: &mut Env) {
        // Every pass moves on one state, and no chain of states without a wait is as
        // long as this.
        for _ in 0..64 {
            if !self.step(env) {
                break;
            }
        }
    }

    /// The next moment something can happen without a line moving.
    fn due(&self, env: &Env) -> Option<u64> {
        [self.wait, self.timeout, self.changed + cycles(T_DEBOUNCE, env.cpu_hz)].into_iter().filter(|&t| t > self.now).min()
    }

    // ── the lines ───────────────────────────────────────────────────────────────

    fn high(&self, line: u8) -> bool {
        self.others & self.pull & line != 0
    }

    fn set(&mut self, line: u8, high: bool) {
        let before = self.others & self.pull;
        self.pull = if high { self.pull | line } else { self.pull & !line };
        if self.others & self.pull != before {
            self.changed = self.now;
        }
    }

    /// The debounced line is `high`.
    fn steady(&self, line: u8, high: bool, env: &Env) -> bool {
        self.high(line) == high && self.now >= self.changed + cycles(T_DEBOUNCE, env.cpu_hz)
    }

    // ── moving on ───────────────────────────────────────────────────────────────

    fn go(&mut self, at: At) -> bool {
        self.at = at;
        true
    }

    /// On to `at` after `us`.
    fn after(&mut self, us: u32, at: At, env: &Env) -> bool {
        self.wait = self.now + cycles(us, env.cpu_hz);
        self.go(at)
    }

    fn start_timeout(&mut self, us: u32, env: &Env) {
        self.timeout = self.now + cycles(us, env.cpu_hz);
    }

    fn next_bit(&mut self, env: &Env) -> bool {
        if self.in_atn && self.bit == 7 {
            self.start_timeout(T_JIFFY_PROBE, env);
        }
        self.go(At::RxBit)
    }

    /// ATN moved against what the main loop believes.
    fn atn_moved(&self) -> bool {
        self.in_atn != self.atn_low
    }

    fn follow_atn(&mut self, env: &mut Env) -> bool {
        if self.in_atn {
            // ATN rose where a byte was due.
            self.cmd = None;
            self.atn_rose(env)
        } else {
            self.atn_fell(env)
        }
    }

    fn atn_fell(&mut self, env: &Env) -> bool {
        self.set(CLK, true);
        self.set(DATA, false);
        self.atn_irq = false;
        self.in_atn = true;
        self.atn_lost = false;
        self.role = Role::Idle;
        self.eoi = false;
        self.jiffy = false;
        self.jiffy_load = false;
        self.start_timeout(T_ATN_CLK, env);
        self.go(At::AtnClkLow)
    }

    fn atn_rose(&mut self, env: &mut Env) -> bool {
        self.in_atn = false;
        self.atn_irq = true;
        match self.role {
            Role::Idle => self.cleanup(env),
            Role::Listen if !self.takes_commands() && !env.dos.is_writing(self.channel()) => self.cleanup(env),
            Role::Listen => self.rx_ready(),
            Role::Talk => {
                self.set(DATA, true);
                self.after(T_TURN_DATA, At::TurnData, env)
            }
        }
    }

    /// Ready for the next data byte of a LISTEN, in the protocol that was agreed on.
    fn rx_ready(&mut self) -> bool {
        self.go(if self.jiffy { At::JrBegin } else { At::RxReady })
    }

    /// After the data byte of a JiffyDOS TALK that was just acknowledged: the next one.
    fn jiffy_next(&mut self, env: &mut Env) -> bool {
        let ch = self.channel();
        if self.last && ch != 15 {
            return self.cleanup(env);
        }
        if env.dos.position(ch).is_some_and(|p| p % BUFFER == 0) {
            return self.after(self.times.sector_us, At::JtRefill, env);
        }
        self.go(At::JtReady)
    }

    /// Lines released; a complete name or command is carried out now.
    fn cleanup(&mut self, env: &Env) -> bool {
        self.in_atn = false;
        self.atn_irq = true;
        self.set(CLK, true);
        self.set(DATA, true);
        if self.cmd_complete {
            self.after(self.times.open_us, At::Busy, env)
        } else {
            self.go(At::Idle)
        }
    }

    /// The channel of the last command. Without one (LISTEN and no secondary) it is 15:
    /// sd2iec masks its "no byte" value, -1.
    fn channel(&self) -> u8 {
        self.cmd.unwrap_or(0xff) & 0x0f
    }

    /// What is received goes to the command buffer: channel 15, or a name after `$Fn`.
    fn takes_commands(&self) -> bool {
        let c = self.cmd.unwrap_or(0xff);
        c & 0x0f == 0x0f || c & 0xf0 == 0xf0
    }

    // ── bytes ───────────────────────────────────────────────────────────────────

    fn atn_byte(&mut self, b: u8, env: &mut Env) -> bool {
        self.cmd = Some(b);
        match b {
            0x3f | 0x5f => {
                if self.role == (if b == 0x3f { Role::Listen } else { Role::Talk }) {
                    self.role = Role::Idle;
                }
                return self.go(At::AtnEnd);
            }
            _ if b == 0x40 + env.unit => self.role = Role::Talk,
            _ if b == 0x20 + env.unit => self.role = Role::Listen,
            _ if b & 0x60 == 0x60 => {
                let mut b = b;
                if b == 0x61 && self.role == Role::Talk && self.jiffy && !env.dos.is_writing(0) && env.dos.position(0).is_some() {
                    // JiffyDOS's LOAD reads what was opened on channel 0 (iec.c turns $61
                    // into $60); with nothing open there it is a plain TALK on channel 1.
                    b = 0x60;
                    self.jiffy_load = true;
                }
                self.cmd = Some(b);
                self.secondary = b & 0x0f;
                if b & 0xf0 != 0xe0 {
                    return self.go(At::AtnEnd);
                }
                if env.dos.close(env.src, self.secondary) != 0 {
                    return self.cleanup(env);
                }
            }
            _ => {
                // For somebody else.
                self.atn_irq = false;
                self.set(CLK, true);
                self.set(DATA, true);
                return self.go(At::AtnEnd);
            }
        }
        if self.atn_low {
            self.go(At::RxReady)
        } else {
            self.atn_rose(env)
        }
    }

    fn data_byte(&mut self, b: u8, env: &mut Env) -> bool {
        if self.takes_commands() {
            if self.cmd_buf.len() < CMD_MAX {
                self.cmd_buf.push(b);
            }
            self.cmd_complete |= self.eoi;
            return self.rx_ready();
        }
        let ch = self.channel();
        if env.dos.write(env.src, ch, b).is_err() {
            return self.cleanup(env);
        }
        if env.dos.position(ch).is_some_and(|p| p % BUFFER == 0) {
            return self.after(self.times.sector_us, At::RxFlush, env);
        }
        self.rx_ready()
    }

    fn step(&mut self, env: &mut Env) -> bool {
        use At::*;
        // The loops that look at ATN on every pass.
        let watches_atn =
            matches!(
                self.at,
                RxReady
                    | RxStart
                    | RxEoiEnd
                    | RxBitEnd
                    | TxBegin
                    | TxReady
                    | TxEoi
                    | TxListener
                    | TxAck
                    | JrWait
                    | JtStart
                    | JlData
                    | JtReady
                    | JtSpin
                    | JtEnd
                    | JlBlockWait
            );
        if watches_atn && self.atn_moved() {
            return self.follow_atn(env);
        }
        let waited = self.now >= self.wait;
        match self.at {
            Idle => self.atn_low && self.atn_fell(env),
            Busy if waited => {
                let cmd = std::mem::take(&mut self.cmd_buf);
                self.cmd_complete = false;
                if self.secondary == 15 {
                    env.dos.command(env.src, &cmd, env.events);
                } else {
                    env.dos.open(env.src, self.secondary, &cmd, env.events);
                }
                self.go(Idle)
            }

            AtnClkLow => {
                self.atn_lost |= !self.atn_low;
                (!self.high(CLK) || self.now >= self.timeout) && self.go(AtnClkHigh)
            }
            AtnClkHigh => {
                self.atn_lost |= !self.atn_low;
                if !self.high(CLK) {
                    false
                } else if self.atn_lost {
                    self.atn_rose(env)
                } else {
                    self.go(RxReady)
                }
            }
            AtnEnd => !self.atn_low && self.atn_rose(env),

            RxReady if self.steady(CLK, true, env) => {
                self.set(DATA, true);
                self.go(RxDataFree)
            }
            // Another listener may still hold DATA; there is no way out of this wait.
            RxDataFree if self.high(DATA) => {
                self.start_timeout(T_EOI, env);
                self.go(RxStart)
            }
            RxStart if self.now >= self.timeout => {
                self.set(DATA, false);
                self.after(T_EOI_ACK, RxEoiAck, env)
            }
            RxEoiAck if waited => {
                self.set(DATA, true);
                self.go(RxEoiEnd)
            }
            RxStart | RxEoiEnd if self.steady(CLK, false, env) => {
                self.eoi |= self.at == RxEoiEnd;
                self.byte = 0;
                self.bit = 0;
                self.next_bit(env)
            }
            RxBit if self.high(CLK) => {
                self.byte = self.byte >> 1 | if self.high(DATA) { 0x80 } else { 0 };
                self.go(RxBitEnd)
            }
            RxBit if self.in_atn && self.bit == 7 && !self.jiffy && self.now >= self.timeout => {
                let b = self.byte >> 1;
                if b >= 0x60 || b & 0x1f != env.unit {
                    return false;
                }
                self.jiffy = true;
                env.events.push("JiffyDOS: probe answered, the data bytes of this LISTEN/TALK go over its byte protocol".into());
                self.set(DATA, false);
                self.after(T_JIFFY_ACK, RxJiffyAck, env)
            }
            RxJiffyAck if waited => {
                self.set(DATA, true);
                self.go(RxBit)
            }
            RxBitEnd if self.steady(CLK, false, env) => {
                self.bit += 1;
                if self.bit < 8 {
                    self.next_bit(env)
                } else {
                    self.after(T_RX_ACK, RxAck, env)
                }
            }
            RxAck if waited => {
                self.set(DATA, false);
                self.after(T_RX_HOLD, RxHold, env)
            }
            RxHold if waited => {
                if self.in_atn {
                    self.atn_byte(self.byte, env)
                } else {
                    self.data_byte(self.byte, env)
                }
            }
            RxFlush if waited => self.rx_ready(),

            // ── JiffyDOS, device receives (iec.c `iec_listen_handler`, `jiffy_receive`) ──
            JrBegin => {
                self.set(CLK, true);
                self.set(DATA, true);
                self.go(JrWait)
            }
            // The host's CLK high is the start. No debounce: the loop reads the pin.
            JrWait if self.high(CLK) => {
                self.byte = 0;
                self.bit = 0;
                self.after(T_JR_READ[0], JrRead, env)
            }
            JrRead if waited => {
                // Bit pairs (DATA, CLK) of the byte: (5,4), (7,6), (1,3), (0,2); a line
                // that is low is a one.
                const BITS: [(u8, u8); 4] = [(5, 4), (7, 6), (1, 3), (0, 2)];
                let (d, c) = BITS[self.bit as usize];
                self.byte |= (!self.high(DATA) as u8) << d | (!self.high(CLK) as u8) << c;
                self.bit += 1;
                let (from, to) = (T_JR_READ[self.bit as usize - 1], T_JR_READ[self.bit as usize]);
                let next = if self.bit < 4 { JrRead } else { JrMark };
                self.after(to - from, next, env)
            }
            JrMark if waited => {
                self.eoi = self.high(CLK);
                self.after(T_JR_ACK - T_JR_READ[4], JrAck, env)
            }
            JrAck if waited => {
                self.set(DATA, false);
                self.after(T_JR_HOLD, JrHold, env)
            }
            JrHold if waited => self.data_byte(self.byte, env),

            // ── JiffyDOS, device sends (iec.c `iec_talk_handler`, `jiffy_send`) ─────────
            JtFirst => {
                if env.dos.peek(env.src, self.channel()).is_none() {
                    return self.cleanup(env);
                }
                self.after(T_JIFFY_TALK, JtStart, env)
            }
            JtStart if waited => self.go(if self.jiffy_load { JlData } else { JtReady }),
            // The host has passed host $FB09 (CLK and DATA released): block ready.
            JlData if self.high(DATA) => {
                self.set(DATA, false);
                self.set(CLK, true);
                self.after(T_JL_READY, JtReady, env)
            }
            JtReady if waited => {
                let ch = self.channel();
                let Some((b, last)) = env.dos.peek(env.src, ch) else {
                    return self.cleanup(env);
                };
                self.byte = b;
                self.last = last;
                self.block_end = self.jiffy_load
                    && (last || env.dos.position(ch).is_some_and(|p| (p + 1) % BUFFER == 0));
                self.set(CLK, true);
                self.set(DATA, true);
                self.after(T_JS_SETTLE, JtSpin, env)
            }
            // Spins while CLK and ATN are high and DATA is low (LOAD: high): the host's
            // W is the change.
            JtSpin if waited && !(self.high(CLK) && !self.atn_low && self.high(DATA) == self.jiffy_load) => {
                self.bit = 0;
                self.after(T_JS_PAIR[0], JtPair, env)
            }
            JtPair if waited => {
                let n = self.bit;
                self.set(CLK, self.byte >> (2 * n) & 1 != 0);
                self.set(DATA, self.byte >> (2 * n + 1) & 1 != 0);
                self.bit += 1;
                if self.bit < 4 {
                    let step = T_JS_PAIR[self.bit as usize] - T_JS_PAIR[self.bit as usize - 1];
                    self.after(step, JtPair, env)
                } else if self.jiffy_load && !self.block_end {
                    self.after(T_JS_NEXT, JtLoadNext, env)
                } else {
                    self.after(T_JS_MARK, JtMark, env)
                }
            }
            JtLoadNext if waited => {
                env.dos.commit(self.channel());
                self.go(JtReady)
            }
            // EOI: DATA low and CLK high. Not EOI (and every LOAD): CLK low, DATA high.
            JtMark if waited => {
                let eoi = self.last && !self.jiffy_load;
                self.set(DATA, !eoi);
                self.set(CLK, eoi);
                self.after(T_JS_SETTLE, JtEnd, env)
            }
            // Until DATA is low: the host's acknowledge, or the device's own EOI mark.
            JtEnd if waited && !self.high(DATA) => self.go(JtAfter),
            JtAfter => {
                let ch = self.channel();
                env.dos.commit(ch);
                if self.jiffy_load {
                    if self.last {
                        return self.after(T_JL_EOI, JlEoi1, env);
                    }
                    return self.after(self.times.sector_us, JlBlock, env);
                }
                if self.last {
                    return self.after(T_JIFFY_EOI_CLEAR, JtEoiEnd, env);
                }
                self.jiffy_next(env)
            }
            JtEoiEnd if waited => {
                self.set(DATA, true);
                self.set(CLK, false);
                self.jiffy_next(env)
            }
            JtRefill if waited => self.go(JtReady),
            JlBlock if waited => {
                self.start_timeout(T_JL_WAIT, env);
                self.go(JlBlockWait)
            }
            JlBlockWait if self.high(DATA) || self.now >= self.timeout => {
                self.set(DATA, false);
                self.set(CLK, true);
                self.after(T_JL_READY, JtReady, env)
            }
            JlEoi1 if waited => {
                self.set(CLK, true);
                self.after(T_JL_EOI, JlEoi2, env)
            }
            JlEoi2 if waited => {
                self.set(CLK, false);
                self.after(T_JL_EOI, JlEoi3, env)
            }
            JlEoi3 if waited => {
                self.set(CLK, true);
                self.cleanup(env)
            }

            TurnData if waited => {
                self.set(CLK, false);
                self.after(T_TURN_CLK, TurnClk, env)
            }
            TurnClk if waited => {
                self.go(if self.jiffy { JtFirst } else { TxBegin })
            }
            TxBegin => {
                let Some((b, last)) = env.dos.peek(env.src, self.channel()) else {
                    // Nothing open, or all of it sent: both lines go up.
                    return self.cleanup(env);
                };
                if self.now < self.changed + cycles(T_DEBOUNCE, env.cpu_hz) {
                    return false;
                }
                self.byte = b;
                self.last = last;
                self.handshake = last || self.high(DATA);
                self.after(T_TX_READY, TxRelease, env)
            }
            TxRelease if waited => {
                self.set(CLK, true);
                self.go(TxReady)
            }
            TxReady if self.steady(DATA, true, env) => {
                let next = if self.handshake { TxEoi } else { TxHold };
                self.go(next)
            }
            TxEoi if self.steady(DATA, false, env) => self.go(TxHold),
            TxHold => {
                self.set(CLK, false);
                self.after(T_TX_HOLD, TxListener, env)
            }
            TxListener if waited && self.steady(DATA, true, env) => {
                self.bit = 0;
                self.after(T_TX_LEAD, TxLead, env)
            }
            TxLead if waited => self.after(T_DEBOUNCE, TxSample, env),
            TxSample if waited && self.steady(DATA, false, env) => self.cleanup(env),
            TxSample if waited && self.steady(DATA, true, env) => self.after(T_BIT_SETUP, TxData, env),
            TxData if waited => {
                self.set(DATA, self.byte >> self.bit & 1 != 0);
                self.after(T_BIT_DATA, TxClkHigh, env)
            }
            TxClkHigh if waited => {
                self.set(CLK, true);
                self.after(T_BIT_CLK, TxClkLow, env)
            }
            TxClkLow if waited => {
                self.set(CLK, false);
                self.after(T_BIT_HOLD, TxDataFree, env)
            }
            TxDataFree if waited => {
                self.set(DATA, true);
                self.after(T_BIT_SETTLE, TxNext, env)
            }
            TxNext if waited => {
                self.bit += 1;
                let next = if self.bit < 8 { TxLead } else { TxAck };
                self.go(next)
            }
            TxAck if self.steady(DATA, false, env) => {
                self.start_timeout(T_TX_AFTER, env);
                self.go(TxAfter)
            }
            TxAfter if self.high(DATA) || self.atn_low || self.now >= self.timeout => {
                let ch = self.channel();
                env.dos.commit(ch);
                if self.last && ch != 15 {
                    return self.cleanup(env);
                }
                if env.dos.position(ch).is_some_and(|p| p % BUFFER == 0) {
                    return self.after(self.times.sector_us, TxRefill, env);
                }
                self.go(TxBegin)
            }
            TxRefill if waited => self.go(TxBegin),
            _ => false,
        }
    }
}

/// µs → C64 cycles, rounded.
fn cycles(us: u32, cpu_hz: u32) -> u64 {
    (us as u64 * cpu_hz as u64 + 500_000) / 1_000_000
}
