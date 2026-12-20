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
//!     JiffyDOS probe, and it is answered. JiffyDOS itself is not modelled: from there the
//!     device says so once and stays silent until ATN moves.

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
    /// JiffyDOS was agreed on; not modelled.
    Jiffy,
}

impl At {
    /// A byte is received with interrupts off: ATN does not pull DATA by itself there.
    fn interrupts_off(self) -> bool {
        use At::*;
        matches!(
            self,
            RxReady | RxDataFree | RxStart | RxEoiAck | RxEoiEnd | RxBit | RxJiffyAck | RxBitEnd | RxAck | RxHold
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
    jiffy: bool,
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
        self.start_timeout(T_ATN_CLK, env);
        self.go(At::AtnClkLow)
    }

    fn atn_rose(&mut self, env: &mut Env) -> bool {
        self.in_atn = false;
        self.atn_irq = true;
        match self.role {
            Role::Idle => self.cleanup(env),
            Role::Listen if !self.takes_commands() && !env.dos.is_writing(self.channel()) => self.cleanup(env),
            Role::Listen if self.jiffy => self.jiffy_starts(env),
            Role::Listen => self.go(At::RxReady),
            Role::Talk => {
                self.set(DATA, true);
                self.after(T_TURN_DATA, At::TurnData, env)
            }
        }
    }

    fn jiffy_starts(&mut self, env: &mut Env) -> bool {
        env.events
            .push("switched to JiffyDOS, which is not emulated (a gap before bit 7 of LISTEN/TALK, or TALK with $61)".into());
        self.set(CLK, true);
        self.set(DATA, true);
        self.go(At::Jiffy)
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
                if b == 0x61 && self.role == Role::Talk {
                    // JiffyDOS's LOAD, with or without a probe before it.
                    self.jiffy = true;
                }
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
            return self.go(At::RxReady);
        }
        let ch = self.channel();
        if env.dos.write(env.src, ch, b).is_err() {
            return self.cleanup(env);
        }
        if env.dos.position(ch).is_some_and(|p| p % BUFFER == 0) {
            return self.after(self.times.sector_us, At::RxFlush, env);
        }
        self.go(At::RxReady)
    }

    fn step(&mut self, env: &mut Env) -> bool {
        use At::*;
        // The loops that look at ATN on every pass.
        let watches_atn =
            matches!(self.at, RxReady | RxStart | RxEoiEnd | RxBitEnd | TxBegin | TxReady | TxEoi | TxListener | TxAck | Jiffy);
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
            RxFlush if waited => self.go(RxReady),

            TurnData if waited => {
                self.set(CLK, false);
                self.after(T_TURN_CLK, TurnClk, env)
            }
            TurnClk if waited => {
                if self.jiffy {
                    self.jiffy_starts(env)
                } else {
                    self.go(TxBegin)
                }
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
