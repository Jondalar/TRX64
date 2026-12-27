//! c64re_snapshot.rs — the structured `.c64re` RuntimeCheckpoint (ADR-077).
//!
//! 1:1 PORT of the c64re TS
//!   C64ReverseEngineeringMCP/src/runtime/headless/kernel/runtime-checkpoint.ts
//! + the kernel `capture()`/`restore()` field mapping
//!   (headless-machine-kernel.ts:946-1084).
//!
//! Every serde struct here serializes to the JSON shape (field names, nesting,
//! types) the c64re kernel wrote. That is the shape of the checkpoint; the file
//! around it is `native_snapshot.rs` (format 1, the c64re kernel's own) and
//! `c64re_v2.rs` (format 2, Spec 919, which TRX64 writes). The serializers are
//! ADDITIVE READS of the existing TRX64 chip state (the VSF/ADR-076 state) —
//! they never touch the cycle/opcode logic.
//!
//! Parity notes vs the c64re shapes (where a TRX64 chip lacks a VICE-internal field,
//! a derived placeholder is emitted):
//!   - cpu:           1:1 (pc/a/x/y/sp/flags/cycles + maincpu_ba_low_flags).
//!   - ram/cpuPort*:  1:1.
//!   - cia1/cia2:     the whole ciacore context (`CiaSnapshot` v3): registers, both
//!                    timers, the IFR delay line, the SDR shifter, the BCD TOD and its
//!                    mains counters, and the chip's alarm clocks — a restore is exact.
//!                    A v2 record (the distilled CIA before Spec 888) is converted:
//!                    registers + timers + TOD, with a note in `restore_notes`.
//!   - sid:           regs[32] + voice state 1:1 (gateflip=0 at a boundary).
//!   - iec:           1:1.
//!   - cpuIntStatus:  TRX64's [u32;4] per-source model mapped to the c64re
//!                    pendingInt/intNames arrays (canonical source names).
//!   - alarmsMaincpu: [] — there is no shared VICE alarm CONTEXT here: each CIA keeps
//!                    its own and stores its alarm clocks in its own node (`alarms`).
//!                    The drive's VIA alarms ride the drive blob, exactly as
//!                    runtime-checkpoint.ts documents.
//!   - cpu.turboPhase: the CPU cycles counted below the current PHI2 cycle at turbo
//!                    (Spec 851's divider). Written only when non-zero, so a 1 MHz
//!                    checkpoint is unchanged and an older one restores as 0.
//!   - turbo:         a `u64` machine's turbo state (enable word, menu index + stalls,
//!                    `$D031`, `$D030`, the post-reset hold). Only on that profile; an
//!                    older `u64` checkpoint restores as a reset leaves "U64 Turbo
//!                    Registers" mode, with a note in `restore_notes`.

use serde::{Deserialize, Serialize};

use crate::ciacore::{CiaAlarms, CiaCore, CIA_DDRA, CIA_DDRB, CIA_ICR, CIA_PRA, CIA_PRB, CLOCK_NEVER};
use crate::native_snapshot::{ta_u8, ta_u8_decode};
use crate::Machine;

/// runtime-checkpoint.ts:27 — `RUNTIME_CHECKPOINT_SCHEMA_VERSION = 1`.
pub const RUNTIME_CHECKPOINT_SCHEMA_VERSION: i64 = 1;

/// `CiaSnapshot.v` of the whole ciacore context (Spec 888). 2 = the distilled CIA before.
const CIA_SNAPSHOT_V: i64 = 3;

// ── cpu (runtime-checkpoint.ts:29-36) ──────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CpuSnapshot {
    pub pc: i64,
    pub a: i64,
    pub x: i64,
    pub y: i64,
    pub sp: i64,
    pub flags: i64,
    pub cycles: i64,
    #[serde(rename = "maincpu_ba_low_flags", skip_serializing_if = "Option::is_none")]
    pub maincpu_ba_low_flags: Option<i64>,
    #[serde(rename = "soLine", skip_serializing_if = "Option::is_none")]
    pub so_line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jammed: Option<bool>,
    /// Spec 851's turbo divider counts CPU cycles below each PHI2 cycle, and a restore that
    /// drops the count starts the next PHI2 edge after a different number of CPU cycles — so
    /// the restored machine runs a different instruction sequence from the one captured.
    /// Written only when non-zero, so a 1 MHz checkpoint is byte-identical to before; an
    /// older checkpoint reads as 0, which is what every restore used until now.
    #[serde(rename = "turboPhase", default, skip_serializing_if = "Option::is_none")]
    pub turbo_phase: Option<i64>,
    /// The machine stopped right after an IRQ/NMI entry, before the handler's first opcode
    /// (a debugger break on the vector target). A restore that drops it would run the
    /// interrupt dispatch a second time before that opcode. Written only when true, so every
    /// other checkpoint is byte-identical to before; an older one reads as false.
    #[serde(rename = "entryPaused", default, skip_serializing_if = "Option::is_none")]
    pub entry_paused: Option<bool>,
}

// ── iec (runtime-checkpoint.ts:53-61) ──────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IecSnapshot {
    pub cpu_bus: i64,
    pub cpu_port: i64,
    pub drv_port: i64,
    pub iec_old_atn: i64,
    pub drv_bus: Vec<i64>,  // [16]
    pub drv_data: Vec<i64>, // [16]
}

// ── cpuIntStatus (runtime-checkpoint.ts:39-51) ─────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntStatusSnapshot {
    #[serde(rename = "pendingInt")]
    pub pending_int: Vec<i64>,
    #[serde(rename = "intNames")]
    pub int_names: Vec<String>,
    pub nirq: i64,
    pub nnmi: i64,
    #[serde(rename = "irqClk")]
    pub irq_clk: i64,
    #[serde(rename = "nmiClk")]
    pub nmi_clk: i64,
    #[serde(rename = "irqDelayCycles")]
    pub irq_delay_cycles: i64,
    #[serde(rename = "nmiDelayCycles")]
    pub nmi_delay_cycles: i64,
    #[serde(rename = "irqPendingClk")]
    pub irq_pending_clk: i64,
    #[serde(rename = "globalPendingInt")]
    pub global_pending_int: i64,
    #[serde(rename = "lastStolenCyclesClk")]
    pub last_stolen_cycles_clk: i64,
}

// ── cia (cia6526-vice.ts:243-290 — Cia6526ViceSnapshot) ────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiaSnapshot {
    pub v: i64, // = 2
    pub c_cia: Vec<i64>, // [16]
    pub irqflags: i64,
    pub ack_irqflags: i64,
    pub new_irqflags: i64,
    pub irq_enabled: i64,
    pub rdi: i64,
    pub ifr_clock: i64,
    pub ifr_delay: i64,
    pub tat: i64,
    pub tbt: i64,
    pub ta_state: i64,
    pub ta_latch: i64,
    pub ta_cnt: i64,
    pub ta_clk: i64,
    pub tb_state: i64,
    pub tb_latch: i64,
    pub tb_cnt: i64,
    pub tb_clk: i64,
    pub sr_bits: i64,
    pub sdr_valid: i64,
    pub sdr_force_finish: i64,
    pub shifter: i64,
    pub sdr_delay: i64,
    pub sp_in_state: i64,
    pub cnt_in_state: i64,
    pub cnt_out_state: i64,
    pub todalarm: Vec<i64>, // [4]
    pub todlatch: Vec<i64>, // [4]
    pub todlatched: i64,
    pub todstopped: i64,
    pub todticks: i64,
    pub todclk: i64,
    pub todtickcounter: i64,
    pub power_tickcounter: i64,
    pub power_ticks: i64,
    pub old_pa: i64,
    pub old_pb: i64,
    pub read_clk: i64,
    pub read_offset: i64,
    pub last_read: i64,
    pub model: i64,
    // ── v3: the rest of the ciacore context ──
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_offset: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_freq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticks_per_sec: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ta_alarmclk: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tb_alarmclk: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alarms: Option<CiaAlarms>,
}

// ── sid (sid.ts:167-177 — SidSnapshot) ─────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidVoiceSnapshot {
    pub f: i64,
    pub fs: i64,
    pub pw: i64,
    pub noise: i64,
    pub wt_select: i64,
    pub attack: i64,
    pub decay: i64,
    pub sustain: i64,
    pub release: i64,
    pub sync: i64,
    pub adsrm: i64,
    pub adsr_value: i64,
    pub cycle_accum: i64,
    pub gateflip: i64,
    pub prev_gate: i64,
    pub rv: i64,
}

/// Spec 855 D8 — one of the EXTRA chips (1..n). Chip 0 stays the flat `regs` +
/// `voices` above, which is what c64re and every dump written before 855 expect.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidChipSnapshot {
    pub regs: Vec<i64>,                // [32]
    pub voices: Vec<SidVoiceSnapshot>, // [3]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidSnapshot {
    pub v: i64, // = 2
    pub regs: Vec<i64>, // [32]
    pub voices: Vec<SidVoiceSnapshot>, // [3]
    /// Spec 855 D8 — chips 1.., absent on a machine that has only one SID.
    ///
    /// `default` so a dump written before 855 still deserialises, and
    /// `skip_serializing_if` so a stock machine writes no new key at all: the
    /// node stays byte-identical for everyone who has one SID, which is still
    /// every c64re session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chips: Vec<SidChipSnapshot>,
}

// ── vic (vicii-snapshot.ts:32-83 — LiteralVicSnapshot) ─────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VicSpriteSnapshot {
    pub data: i64,
    pub mc: i64,
    pub mcbase: i64,
    pub pointer: i64,
    pub exp_flop: i64,
    pub x: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VicLightPenSnapshot {
    pub state: i64,
    pub triggered: i64,
    pub x: i64,
    pub y: i64,
    pub x_extra_bits: i64,
    pub trigger_cycle: i64,
}

/// vicii-draw-cycle.ts:100-121 — `DrawCycleSnapshot`. Plain-number arrays stay as
/// JSON arrays; the `Uint8Array`/`Uint32Array` fields ride as `{ $ta }` nodes
/// (matching how c64re's `encodeValue` tags them in the container).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DrawCycleSnapshot {
    pub gbuf_pipe0_reg: i64,
    pub cbuf_pipe0_reg: i64,
    pub vbuf_pipe0_reg: i64,
    pub gbuf_pipe1_reg: i64,
    pub cbuf_pipe1_reg: i64,
    pub vbuf_pipe1_reg: i64,
    pub xscroll_pipe: i64,
    pub vmode11_pipe: i64,
    pub vmode16_pipe: i64,
    pub vmode16_pipe2: i64,
    pub gbuf_reg: i64,
    pub gbuf_mc_flop: i64,
    pub gbuf_pixel_reg: i64,
    pub cbuf_reg: i64,
    pub vbuf_reg: i64,
    pub dmli: i64,
    pub sprite_x_pipe: Vec<i64>, // [8] plain
    pub sprite_pri_bits: i64,
    pub sprite_mc_bits: i64,
    pub sprite_expx_bits: i64,
    pub sprite_pending_bits: i64,
    pub sprite_active_bits: i64,
    pub sprite_halt_bits: i64,
    pub sbuf_reg: serde_json::Value,       // $ta Uint32Array[8]
    pub sbuf_pixel_reg: serde_json::Value, // $ta Uint8Array[8]
    pub sbuf_expx_flops: i64,
    pub sbuf_mc_flops: i64,
    pub border_state: i64,
    pub render_buffer: serde_json::Value, // $ta Uint8Array[8]
    pub pri_buffer: serde_json::Value,    // $ta Uint8Array[8]
    pub pixel_buffer: serde_json::Value,  // $ta Uint8Array[8]
    pub cregs: serde_json::Value,         // $ta Uint8Array[0x2f]
    pub last_color_reg: i64,
    pub last_color_value: i64,
    pub cycle_flags_pipe: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VicSnapshot {
    pub model: i64,
    pub regs: Vec<i64>, // [0x40]
    pub raster_cycle: i64,
    pub cycle_flags: i64,
    pub raster_line: i64,
    pub start_of_frame: i64,
    pub irq_status: i64,
    pub raster_irq_line: i64,
    pub raster_irq_triggered: i64,
    pub vbuf: Vec<i64>, // [40]
    pub cbuf: Vec<i64>, // [40]
    pub gbuf: i64,
    pub dbuf_offset: i64,
    pub dbuf: Vec<i64>, // [520]
    pub ysmooth: i64,
    pub allow_bad_lines: i64,
    pub sprite_sprite_collisions: i64,
    pub sprite_background_collisions: i64,
    pub clear_collisions: i64,
    pub idle_state: i64,
    pub vcbase: i64,
    pub vc: i64,
    pub rc: i64,
    pub vmli: i64,
    pub bad_line: i64,
    pub light_pen: VicLightPenSnapshot,
    pub reg11_delay: i64,
    pub prefetch_cycles: i64,
    pub sprite_display_bits: i64,
    pub sprite_dma: i64,
    pub last_color_reg: i64,
    pub last_color_value: i64,
    pub last_read_phi1: i64,
    pub last_bus_phi2: i64,
    pub vborder: i64,
    pub set_vborder: i64,
    pub main_border: i64,
    pub refresh_counter: i64,
    pub color_ram: Vec<i64>, // [0x400]
    pub sprite: Vec<VicSpriteSnapshot>, // [8]
    #[serde(rename = "drawCycle")]
    pub draw_cycle: DrawCycleSnapshot,
}

// ── vicPresentation (runtime-checkpoint.ts:79-85) ──────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VicPresentationSnapshot {
    /// `{ $ta }` Uint8Array | null — the mid-frame accumulator framebuffer.
    #[serde(rename = "literalPortFb")]
    pub literal_port_fb: serde_json::Value,
    /// `{ $ta }` Uint8Array | null — the immediately-visible freeze image.
    #[serde(rename = "literalPortFbStable")]
    pub literal_port_fb_stable: serde_json::Value,
    #[serde(rename = "litLastRasterLine")]
    pub lit_last_raster_line: i64,
    #[serde(rename = "lastLitBaLow")]
    pub last_lit_ba_low: i64,
    #[serde(rename = "litStableFrameCount")]
    pub lit_stable_frame_count: i64,
}

// ── helpers ────────────────────────────────────────────────────────────────────

/// 32-bit alarm-clk widening, identical to vsf.rs `widen_alarmclk`: a stopped
/// timer's cached clk is CLOCK_NEVER (u64::MAX). c64re stores the FULL monotonic
/// value (no u32 wrap, Spec 743). We pass through CLOCK_NEVER → JS number-safe
/// sentinel (Number.MAX_SAFE_INTEGER) so the c64re side reads it as "never".
const JS_MAX_SAFE_INT: i64 = 9_007_199_254_740_991; // Number.MAX_SAFE_INTEGER

fn alarmclk_to_json(v: u64) -> i64 {
    if v == CLOCK_NEVER {
        JS_MAX_SAFE_INT
    } else {
        // Master clocks stay well below 2^53 within a session; cast is exact.
        v as i64
    }
}

fn alarmclk_from_json(v: i64) -> u64 {
    if v == JS_MAX_SAFE_INT || v < 0 {
        CLOCK_NEVER
    } else {
        v as u64
    }
}

// ── per-chip capture ───────────────────────────────────────────────────────────

/// A CIA's whole ciacore context, as it stands (v3). Nothing is caught up first: the
/// chip's clocks and alarm clocks are stored as they are, so a restore continues
/// exactly where this one would have.
pub fn capture_cia(cia: &CiaCore) -> CiaSnapshot {
    let i = |v: u64| v as i64;
    let b = |v: bool| v as i64;
    let ta = &cia.ta;
    let tb = &cia.tb;
    CiaSnapshot {
        v: CIA_SNAPSHOT_V,
        c_cia: cia.c_cia.iter().map(|&x| x as i64).collect(),
        irqflags: cia.irqflags as i64,
        ack_irqflags: cia.ack_irqflags as i64,
        new_irqflags: cia.new_irqflags as i64,
        irq_enabled: b(cia.irq_enabled),
        rdi: i(cia.rdi),
        ifr_clock: i(cia.ifr_clock),
        ifr_delay: cia.ifr_delay as i64,
        tat: cia.tat as i64,
        tbt: cia.tbt as i64,
        ta_state: ta.state as i64,
        ta_latch: ta.latch as i64,
        ta_cnt: ta.cnt as i64,
        ta_clk: i(ta.clk),
        tb_state: tb.state as i64,
        tb_latch: tb.latch as i64,
        tb_cnt: tb.cnt as i64,
        tb_clk: i(tb.clk),
        sr_bits: cia.sr_bits as i64,
        sdr_valid: b(cia.sdr_valid),
        sdr_force_finish: b(cia.sdr_force_finish),
        shifter: cia.shifter as i64,
        sdr_delay: cia.sdr_delay as i64,
        sp_in_state: b(cia.sp_in_state),
        cnt_in_state: b(cia.cnt_in_state),
        cnt_out_state: b(cia.cnt_out_state),
        todalarm: cia.todalarm.iter().map(|&x| x as i64).collect(),
        todlatch: cia.todlatch.iter().map(|&x| x as i64).collect(),
        todlatched: b(cia.todlatched),
        todstopped: b(cia.todstopped),
        todticks: i(cia.todticks),
        todclk: i(cia.todclk),
        todtickcounter: cia.todtickcounter as i64,
        power_tickcounter: cia.power_tickcounter as i64,
        power_ticks: i(cia.power_ticks),
        old_pa: cia.old_pa as i64,
        old_pb: cia.old_pb as i64,
        read_clk: i(cia.clk),
        read_offset: i(cia.read_offset),
        last_read: cia.last_read as i64,
        model: cia.model as i64,
        write_offset: Some(i(cia.write_offset)),
        power_freq: Some(cia.power_freq as i64),
        ticks_per_sec: Some(cia.ticks_per_sec as i64),
        ta_alarmclk: Some(alarmclk_to_json(cia.ta_alarmclk)),
        tb_alarmclk: Some(alarmclk_to_json(cia.tb_alarmclk)),
        enabled: Some(b(cia.enabled)),
        alarms: Some(cia.alarm_clocks()),
    }
}

/// Restore a CIA from its node. A v3 node is the whole context and comes back exactly.
/// A v2 node — the distilled CIA before Spec 888 — had no IFR line, no SDR, no alarm
/// context and stored the ICR mask where `irq_enabled` belongs; it is converted
/// (registers, timers, interrupt flags and mask, TOD) onto a freshly reset chip of the
/// machine's model, and `Some(note)` says so.
pub fn restore_cia(cia: &mut CiaCore, s: &CiaSnapshot, name: &str) -> Option<String> {
    let reg = |i: usize| s.c_cia.get(i).copied().unwrap_or(0) as u8;
    let arr4 = |v: &Vec<i64>| {
        let mut a = [0u8; 4];
        for (k, x) in a.iter_mut().enumerate() {
            *x = v.get(k).copied().unwrap_or(0) as u8;
        }
        a
    };
    if s.v < CIA_SNAPSHOT_V {
        // The old record: rebuild on a reset chip (model, timing, write_offset stay).
        let clk = s.read_clk.max(0) as u64;
        cia.clk = clk;
        cia.reset(&mut crate::ciacore::NoPorts);
        cia.irq_events.clear();
        for k in 0..16 {
            cia.c_cia[k] = reg(k);
        }
        cia.old_pa = cia.c_cia[CIA_PRA] | !cia.c_cia[CIA_DDRA];
        cia.old_pb = cia.c_cia[CIA_PRB] | !cia.c_cia[CIA_DDRB];
        for (t, st, la, cn, ck) in [
            (&mut cia.ta, s.ta_state, s.ta_latch, s.ta_cnt, s.ta_clk),
            (&mut cia.tb, s.tb_state, s.tb_latch, s.tb_cnt, s.tb_clk),
        ] {
            t.state = st as u16;
            t.latch = la as u16;
            t.cnt = cn as u16;
            t.clk = ck.max(0) as u64;
        }
        cia.tat = s.tat as u32 & 1;
        cia.tbt = s.tbt as u32 & 1;
        // The old chip's line was the level `irqflags & mask`; IR (bit 7) is that level.
        let flags = (s.irqflags as u32) & 0x1f;
        let up = flags & cia.c_cia[CIA_ICR] as u32 != 0;
        cia.irqflags = flags | if up { crate::ciacore::CIA_IM_SET } else { 0 };
        cia.irq_enabled = up;
        cia.todalarm = arr4(&s.todalarm);
        cia.todlatch = arr4(&s.todlatch);
        cia.todlatched = s.todlatched != 0;
        cia.todstopped = s.todstopped != 0;
        cia.todtickcounter = s.todtickcounter as u8;
        // v2 kept the next mains tick as a target clock in `todticks`, measured at `todclk`.
        let period = cia.todticks.max(1);
        let left = (s.todticks - s.todclk).clamp(1, period as i64) as u64;
        cia.todclk = clk + left;
        let mut alarms = cia.alarm_clocks();
        alarms.tod = Some(cia.todclk);
        let ta = cia.ta.predict_alarm();
        let tb = cia.tb.predict_alarm();
        cia.ta_alarmclk = ta;
        cia.tb_alarmclk = tb;
        alarms.ta = (ta != CLOCK_NEVER).then_some(ta);
        alarms.tb = (tb != CLOCK_NEVER).then_some(tb);
        cia.set_alarm_clocks(&alarms);
        return Some(format!(
            "{name}: converted from the pre-ciacore CIA record (v{}): registers, timers, interrupt \
             flags and TOD restored; the IFR delay line and the serial register start empty",
            s.v
        ));
    }
    let u = |v: i64| v.max(0) as u64;
    for k in 0..16 {
        cia.c_cia[k] = reg(k);
    }
    cia.irqflags = s.irqflags as u32;
    cia.ack_irqflags = s.ack_irqflags as u32;
    cia.new_irqflags = s.new_irqflags as u32;
    cia.irq_enabled = s.irq_enabled != 0;
    cia.rdi = u(s.rdi);
    cia.ifr_clock = u(s.ifr_clock);
    cia.ifr_delay = s.ifr_delay as u32;
    cia.tat = s.tat as u32;
    cia.tbt = s.tbt as u32;
    cia.ta.state = s.ta_state as u16;
    cia.ta.latch = s.ta_latch as u16;
    cia.ta.cnt = s.ta_cnt as u16;
    cia.ta.clk = u(s.ta_clk);
    cia.tb.state = s.tb_state as u16;
    cia.tb.latch = s.tb_latch as u16;
    cia.tb.cnt = s.tb_cnt as u16;
    cia.tb.clk = u(s.tb_clk);
    cia.sr_bits = s.sr_bits as u32;
    cia.sdr_valid = s.sdr_valid != 0;
    cia.sdr_force_finish = s.sdr_force_finish != 0;
    cia.shifter = s.shifter as u16;
    cia.sdr_delay = s.sdr_delay as u32;
    cia.sp_in_state = s.sp_in_state != 0;
    cia.cnt_in_state = s.cnt_in_state != 0;
    cia.cnt_out_state = s.cnt_out_state != 0;
    cia.todalarm = arr4(&s.todalarm);
    cia.todlatch = arr4(&s.todlatch);
    cia.todlatched = s.todlatched != 0;
    cia.todstopped = s.todstopped != 0;
    cia.todticks = u(s.todticks);
    cia.todclk = u(s.todclk);
    cia.todtickcounter = s.todtickcounter as u8;
    cia.power_tickcounter = s.power_tickcounter as u32;
    cia.power_ticks = u(s.power_ticks);
    cia.old_pa = s.old_pa as u8;
    cia.old_pb = s.old_pb as u8;
    cia.clk = u(s.read_clk);
    cia.read_clk = u(s.read_clk);
    cia.read_offset = u(s.read_offset);
    cia.last_read = s.last_read as u8;
    cia.model = s.model as u32;
    if let Some(v) = s.write_offset {
        cia.write_offset = u(v);
    }
    if let Some(v) = s.power_freq {
        cia.power_freq = v as u32;
    }
    if let Some(v) = s.ticks_per_sec {
        cia.ticks_per_sec = v as u32;
    }
    cia.ta_alarmclk = s.ta_alarmclk.map(alarmclk_from_json).unwrap_or(CLOCK_NEVER);
    cia.tb_alarmclk = s.tb_alarmclk.map(alarmclk_from_json).unwrap_or(CLOCK_NEVER);
    cia.enabled = s.enabled.map(|v| v != 0).unwrap_or(true);
    cia.set_alarm_clocks(&s.alarms.unwrap_or_default());
    cia.irq_events.clear();
    None
}

/// Read TRX64's SID (`sid` voice state + `sid_regs`) into the c64re `SidSnapshot`.
pub fn capture_sid(m: &Machine) -> SidSnapshot {
    let regs: Vec<i64> = m.sid_regs.iter().map(|&b| b as i64).collect();
    let mut voices = Vec::with_capacity(3);
    for i in 0..3 {
        let (f, fs, pw, noise, wt, a, d, su, r, sy, am, av, ca, gf, pg, rv) = m.sid.c64re_voice(i);
        voices.push(SidVoiceSnapshot {
            f: f as i64, fs: fs as i64, pw: pw as i64, noise: noise as i64,
            wt_select: wt as i64, attack: a as i64, decay: d as i64,
            sustain: su as i64, release: r as i64, sync: sy as i64,
            adsrm: am as i64, adsr_value: av as i64, cycle_accum: ca as i64,
            gateflip: gf as i64, prev_gate: pg as i64, rv: rv as i64,
        });
    }
    // Spec 855 D8 — chips 1.. ride along; empty on a one-SID machine, so the
    // serialised node is unchanged for every existing session.
    let chips = m
        .sid_extra
        .iter()
        .map(|c| SidChipSnapshot {
            regs: c.regs.iter().map(|&b| b as i64).collect(),
            voices: (0..3)
                .map(|i| {
                    let (f, fs, pw, noise, wt, a, d, su, r, sy, am, av, ca, gf, pg, rv) =
                        c.engine.c64re_voice(i);
                    SidVoiceSnapshot {
                        f: f as i64, fs: fs as i64, pw: pw as i64, noise: noise as i64,
                        wt_select: wt as i64, attack: a as i64, decay: d as i64,
                        sustain: su as i64, release: r as i64, sync: sy as i64,
                        adsrm: am as i64, adsr_value: av as i64, cycle_accum: ca as i64,
                        gateflip: gf as i64, prev_gate: pg as i64, rv: rv as i64,
                    }
                })
                .collect(),
        })
        .collect();
    SidSnapshot { v: 2, regs, voices, chips }
}

/// Restore TRX64's SID from the c64re `SidSnapshot`.
pub fn restore_sid(m: &mut Machine, s: &SidSnapshot) {
    // Spec 855 D8 — extra chips first, growing the machine to fit what the dump
    // carries. A dump from before 855 has none and this is a no-op, so a restore
    // onto a one-SID machine is exactly what it always was.
    while m.sid_extra.len() < s.chips.len() {
        m.sid_extra.push(crate::sid::SidChip::new());
    }
    for (c, snap) in m.sid_extra.iter_mut().zip(s.chips.iter()) {
        for i in 0..32 {
            c.regs[i] = snap.regs.get(i).copied().unwrap_or(0) as u8;
        }
        for (i, vc) in snap.voices.iter().enumerate().take(3) {
            c.engine.c64re_set_voice(
                i,
                vc.f as u32, vc.fs as u32, vc.pw as u32, vc.noise as u8, vc.wt_select as u8,
                vc.attack as u8, vc.decay as u8, vc.sustain as u8, vc.release as u8,
                vc.sync as u8, vc.adsrm as u8, vc.adsr_value as u8, vc.cycle_accum as u32,
                vc.gateflip as u8, vc.prev_gate as u8, vc.rv as u32,
            );
        }
    }
    for i in 0..32 {
        m.sid_regs[i] = s.regs.get(i).copied().unwrap_or(0) as u8;
    }
    for (i, vc) in s.voices.iter().enumerate().take(3) {
        m.sid.c64re_set_voice(
            i,
            vc.f as u32, vc.fs as u32, vc.pw as u32, vc.noise as u8, vc.wt_select as u8,
            vc.attack as u8, vc.decay as u8, vc.sustain as u8, vc.release as u8, vc.sync as u8,
            vc.adsrm as u8, vc.adsr_value as u8, vc.cycle_accum as u32,
            vc.gateflip as u8, vc.prev_gate as u8, vc.rv as u32,
        );
    }
}

/// Read TRX64's CPU (the PRODUCTION verbatim `c64_core`) into the c64re `cpu`
/// shape. `maincpu_ba_low_flags` mirrors VICE's continuation field (the VIC
/// BA-low state); TRX64 holds it on `vic.ba_low_flag`.
pub fn capture_cpu(m: &Machine) -> CpuSnapshot {
    let c = &m.c64_core;
    CpuSnapshot {
        pc: c.reg_pc as i64,
        a: c.reg_a as i64,
        x: c.reg_x as i64,
        y: c.reg_y as i64,
        sp: c.reg_sp as i64,
        flags: c.status() as i64,
        cycles: c.clk as i64,
        maincpu_ba_low_flags: Some(m.vic.ba_low_flag as i64),
        so_line: None,
        // A machine captured jammed restores jammed; written only then, so every other
        // checkpoint is byte-identical to before (and an older one reads as not jammed).
        jammed: (c.is_jammed || m.cpu6510.is_jammed()).then_some(true),
        turbo_phase: (c.turbo_phase != 0).then_some(i64::from(c.turbo_phase)),
        entry_paused: c.entry_paused.then_some(true),
    }
}

/// Restore TRX64's CPU from the c64re `cpu` shape. Seeds BOTH the production
/// `c64_core` and the legacy `cpu6510` mirror (matching vsf.rs `load_maincpu`).
pub fn restore_cpu(m: &mut Machine, s: &CpuSnapshot) {
    let pc = s.pc as u16;
    let a = s.a as u8;
    let x = s.x as u8;
    let y = s.y as u8;
    let sp = s.sp as u8;
    let flags = s.flags as u8;
    let clk = s.cycles as u64;

    let core = &mut m.c64_core;
    core.reg_pc = pc;
    core.reg_a = a;
    core.reg_x = x;
    core.reg_y = y;
    core.reg_sp = sp;
    core.set_status_composite(flags);
    core.clk = clk;
    core.turbo_phase = s.turbo_phase.unwrap_or(0) as u32;
    core.entry_paused = s.entry_paused.unwrap_or(false);
    // The jam is CPU state like the registers: a restore from a jammed machine onto a
    // checkpoint taken before the JAM must run again, not keep reporting the old jam.
    let jammed = s.jammed.unwrap_or(false);
    core.is_jammed = jammed;

    let cpu = &mut m.cpu6510;
    cpu.reg_pc = pc;
    cpu.reg_a = a;
    cpu.reg_x = x;
    cpu.reg_y = y;
    cpu.reg_sp = sp;
    cpu.reg_p = flags & !0xa2;
    cpu.flag_n = flags & 0x80;
    cpu.flag_z = if flags & 0x02 != 0 { 0 } else { 1 };
    cpu.clk = clk;
    cpu.set_jammed(jammed);

    if let Some(ba) = s.maincpu_ba_low_flags {
        m.vic.ba_low_flag = ba != 0;
    }
}

/// Read TRX64's IEC bus core into the c64re `iec` shape (1:1).
pub fn capture_iec(m: &Machine) -> IecSnapshot {
    let b = &m.iec.iecbus;
    IecSnapshot {
        cpu_bus: b.cpu_bus as i64,
        cpu_port: b.cpu_port as i64,
        drv_port: b.drv_port as i64,
        iec_old_atn: m.iec.iec_old_atn as i64,
        drv_bus: b.drv_bus.iter().map(|&x| x as i64).collect(),
        drv_data: b.drv_data.iter().map(|&x| x as i64).collect(),
    }
}

/// Restore TRX64's IEC bus core from the c64re `iec` shape.
pub fn restore_iec(m: &mut Machine, s: &IecSnapshot) {
    let b = &mut m.iec.iecbus;
    b.cpu_bus = s.cpu_bus as u8;
    b.cpu_port = s.cpu_port as u8;
    b.drv_port = s.drv_port as u8;
    m.iec.iec_old_atn = s.iec_old_atn as u8;
    for (i, &v) in s.drv_bus.iter().enumerate().take(b.drv_bus.len()) {
        b.drv_bus[i] = v as u8;
    }
    for (i, &v) in s.drv_data.iter().enumerate().take(b.drv_data.len()) {
        b.drv_data[i] = v as u8;
    }
}

/// Canonical c64re maincpu interrupt-source names, in TRX64's `pending_int[]`
/// index order (c64_6510core.rs INT_SRC_*: VIC=0, CIA1=1, CIA2=2, RESTORE=3,
/// EXPANSION=4). The c64re side restores `intNames`/`pendingInt` wholesale (kernel
/// restore line 1037-1038), so emitting a fixed-order array round-trips both ways.
/// Spec 850 added "expansion"; a dump written before it has no such name, and the
/// restore by name below leaves that slot clear.
const INT_SOURCE_NAMES: [&str; crate::c64_6510core::C64_NUM_INT_SOURCES] =
    ["vic-irq", "CIA1", "CIA2", "restore-nmi", "expansion"];

/// Read TRX64's `c64_int` (distilled IntStatus) into the c64re `cpuIntStatus`
/// shape. The c64re model is a name-indexed list; TRX64 is a fixed [u32;4] per
/// source — we emit the four canonical-named entries in source order.
pub fn capture_int_status(m: &Machine) -> IntStatusSnapshot {
    let cs = &m.c64_int;
    IntStatusSnapshot {
        pending_int: cs.pending_int.iter().map(|&p| p as i64).collect(),
        int_names: INT_SOURCE_NAMES.iter().map(|s| s.to_string()).collect(),
        nirq: cs.nirq as i64,
        nnmi: cs.nnmi as i64,
        irq_clk: alarmclk_to_json(cs.irq_clk),
        nmi_clk: alarmclk_to_json(cs.nmi_clk),
        irq_delay_cycles: cs.irq_delay_cycles as i64,
        nmi_delay_cycles: cs.nmi_delay_cycles as i64,
        irq_pending_clk: alarmclk_to_json(cs.irq_pending_clk),
        global_pending_int: cs.global_pending_int as i64,
        last_stolen_cycles_clk: cs.last_stolen_cycles_clk as i64,
    }
}

/// Restore TRX64's `c64_int` from the c64re `cpuIntStatus`. Maps the c64re
/// name-indexed `pendingInt` back into TRX64's fixed [u32;4] by NAME (so a
/// c64re dump whose source order differs still lands in the right slot).
pub fn restore_int_status(m: &mut Machine, s: &IntStatusSnapshot) {
    let cs = &mut m.c64_int;
    // Map by name when names are present (cross-runtime); else positional.
    let mut pend = [0u32; crate::c64_6510core::C64_NUM_INT_SOURCES];
    if s.int_names.len() == s.pending_int.len() && !s.int_names.is_empty() {
        for (name, &p) in s.int_names.iter().zip(s.pending_int.iter()) {
            if let Some(idx) = INT_SOURCE_NAMES.iter().position(|n| n == name) {
                pend[idx] = p as u32;
            }
        }
    } else {
        for (i, &p) in s.pending_int.iter().enumerate().take(crate::c64_6510core::C64_NUM_INT_SOURCES) {
            pend[i] = p as u32;
        }
    }
    cs.pending_int = pend;
    cs.nirq = s.nirq as i32;
    cs.nnmi = s.nnmi as i32;
    cs.irq_clk = alarmclk_from_json(s.irq_clk);
    cs.nmi_clk = alarmclk_from_json(s.nmi_clk);
    cs.irq_delay_cycles = s.irq_delay_cycles as u64;
    cs.nmi_delay_cycles = s.nmi_delay_cycles as u64;
    cs.irq_pending_clk = alarmclk_from_json(s.irq_pending_clk);
    cs.global_pending_int = s.global_pending_int as u32;
    cs.last_stolen_cycles_clk = s.last_stolen_cycles_clk as u64;
}

// ── VIC capture/restore (vicii-snapshot.ts:93-216) ─────────────────────────────
//
// TRX64's `VicII` carries the FULL literal-port field set (it is a verbatim
// viciisc port): the public chip fields + the `pub(crate)` draw-cycle pipeline
// statics. The one structural difference: TRX64's `dbuf` is a FULL-FRAME 520×312
// accumulator (the rendered color-index frame), while c64re's `LiteralVicSnapshot.
// dbuf` is the single 520-byte CURRENT draw line. We map the current line
// (`dbuf[dbuf_line*520 .. +520]`) to c64re's `dbuf[520]`, and the full frames ride
// the `vicPresentation` framebuffers (literalPortFb = dbuf, literalPortFbStable =
// displayed) — exactly the c64re split (the draw-line vs the presentation FB).

use crate::native_snapshot::{ta_u32, ta_u32_decode};
use crate::render::FB_W;

/// Read TRX64's `m.vic` + color RAM into the c64re `LiteralVicSnapshot` shape.
/// Spec 843 D1 — the per-raster-line register record, in the shape
/// `vic_inspect::parse_provenance` already reads (`{ lines: [{ line, d011, d016,
/// d018, bank, sprites }] }`).
///
/// Only lines the beam actually passed this frame are emitted. A line still holding
/// the previous frame's record is LEFT OUT rather than sent as though it were
/// current — the resolver falls back to the frozen registers for it, which is the
/// same answer it always gave, and an absent line is an honest gap where a stale one
/// would be a plausible lie.
///
/// `sprites` is empty: per-line sprite position/pointer capture is not built, and an
/// empty array is what the parser expects for "none recorded".
pub fn capture_vic_provenance(m: &Machine) -> serde_json::Value {
    // Emit only the lines where the register state CHANGED.
    //
    // A frame is 312 lines and a screen has two or three raster splits, so writing
    // every line costs ~19 KiB of JSON per checkpoint — 20% on top of a ~98 KiB
    // anchor, which the ring pays for in a shorter rewind window. The record is
    // properly a list of CHANGES: the resolver takes the last entry at or before the
    // line it wants, so two entries describe a bitmap-over-text screen exactly as
    // well as 312 did.
    let mut prev: Option<crate::vic::ProvenanceRegs> = None;
    let lines: Vec<serde_json::Value> = m
        .vic
        .provenance
        .iter()
        .enumerate()
        .filter(|(_, p)| p.captured)
        .filter(|(_, p)| {
            let changed = prev.as_ref().map(|q| {
                q.d011 != p.d011 || q.d016 != p.d016 || q.d018 != p.d018 || q.vbank != p.vbank
            }).unwrap_or(true);
            if changed {
                prev = Some(**p);
            }
            changed
        })
        .map(|(line, p)| {
            serde_json::json!({
                "line": line as i64,
                "d011": p.d011 as i64,
                "d016": p.d016 as i64,
                "d018": p.d018 as i64,
                // The resolver's `derive_bases` takes the bank BASE, not the index.
                "bank": p.vbank as i64,
                "sprites": serde_json::Value::Array(Vec::new()),
            })
        })
        .collect();
    if lines.is_empty() {
        return serde_json::Value::Null;
    }
    serde_json::json!({ "lines": lines })
}

/// The inverse of [`capture_vic_provenance`]. The record is a list of CHANGES, so line `L`
/// takes the last entry at or before it; lines before the first entry were not captured.
/// Capturing again after this yields the same list — the checkpoint round-trips.
///
/// Without it a restored machine started with an empty record and re-captured only the
/// lines the beam passed after the restore, so the same machine state produced a different
/// checkpoint depending on whether it had been restored (found by the Spec 857 gate, which
/// compares a restored machine with one that ran through).
pub fn restore_vic_provenance(m: &mut Machine, p: Option<&serde_json::Value>) {
    let mut entries: Vec<(usize, crate::vic::ProvenanceRegs)> = p
        .and_then(|v| v.get("lines"))
        .and_then(|l| l.as_array())
        .map(|lines| {
            lines
                .iter()
                .filter_map(|e| {
                    let g = |k: &str| e.get(k).and_then(|v| v.as_i64());
                    Some((
                        g("line")? as usize,
                        crate::vic::ProvenanceRegs {
                            d011: g("d011")? as u8,
                            d016: g("d016")? as u8,
                            d018: g("d018")? as u8,
                            vbank: g("bank")? as u16,
                            captured: true,
                        },
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    entries.sort_by_key(|(l, _)| *l);
    let mut cur: Option<crate::vic::ProvenanceRegs> = None;
    let mut next = entries.iter().peekable();
    for (line, slot) in m.vic.provenance.iter_mut().enumerate() {
        while let Some((l, regs)) = next.peek() {
            if *l > line {
                break;
            }
            cur = Some(*regs);
            next.next();
        }
        *slot = cur.unwrap_or_default();
    }
}

pub fn capture_vic(m: &Machine) -> VicSnapshot {
    let v = &m.vic;
    let color_ram = read_color_ram(m);

    // Current draw line out of the full-frame accumulator (c64re's 520-byte dbuf).
    let line = v.dbuf_line.min(crate::render::FB_H - 1);
    let dbuf_line: Vec<i64> = v.dbuf[line * FB_W..line * FB_W + FB_W]
        .iter()
        .map(|&b| b as i64)
        .collect();

    let sprite = v
        .sprite
        .iter()
        .map(|s| VicSpriteSnapshot {
            data: s.data as i64,
            mc: s.mc as i64,
            mcbase: s.mcbase as i64,
            pointer: s.pointer as i64,
            exp_flop: s.exp_flop as i64,
            x: s.x as i64,
        })
        .collect();

    VicSnapshot {
        // VICE's VIC-II model number (`vicii-snapshot.c:125-126`, `vicii.h` VICII_MODEL_*):
        // 0 = 6569 (c64-pal), 3 = 6567R8 (c64-ntsc), 6 = 6572 (c64-paln). Spec 863 D6 — one
        // row per chip, so this names the row the state was captured on.
        model: m.model().vicii_id as i64,
        regs: v.regs.iter().map(|&b| b as i64).collect(),
        raster_cycle: v.raster_cycle as i64,
        cycle_flags: v.cycle_flags as i64,
        raster_line: v.raster_line as i64,
        start_of_frame: v.start_of_frame as i64,
        irq_status: v.irq_status as i64,
        raster_irq_line: v.raster_irq_line as i64,
        raster_irq_triggered: v.raster_irq_triggered as i64,
        vbuf: v.vbuf.iter().map(|&b| b as i64).collect(),
        cbuf: v.cbuf.iter().map(|&b| b as i64).collect(),
        gbuf: v.gbuf as i64,
        dbuf_offset: v.dbuf_offset as i64,
        dbuf: dbuf_line,
        ysmooth: v.ysmooth as i64,
        allow_bad_lines: v.allow_bad_lines as i64,
        sprite_sprite_collisions: v.sprite_sprite_collisions as i64,
        sprite_background_collisions: v.sprite_background_collisions as i64,
        clear_collisions: v.clear_collisions as i64,
        idle_state: v.idle_state as i64,
        vcbase: v.vcbase as i64,
        vc: v.vc as i64,
        rc: v.rc as i64,
        vmli: v.vmli as i64,
        bad_line: v.bad_line as i64,
        light_pen: VicLightPenSnapshot {
            // TRX64 has no light-pen state (inert in headless) — emit zeros.
            state: 0, triggered: 0, x: 0, y: 0, x_extra_bits: 0, trigger_cycle: 0,
        },
        reg11_delay: v.reg11_delay as i64,
        prefetch_cycles: v.prefetch_cycles as i64,
        sprite_display_bits: v.sprite_display_bits as i64,
        sprite_dma: v.sprite_dma as i64,
        last_color_reg: v.last_color_reg as i64,
        last_color_value: v.last_color_value as i64,
        last_read_phi1: v.last_read_phi1 as i64,
        last_bus_phi2: v.last_bus_phi2 as i64,
        vborder: v.vborder as i64,
        set_vborder: v.set_vborder as i64,
        main_border: v.main_border as i64,
        refresh_counter: v.refresh_counter as i64,
        color_ram: color_ram.iter().map(|&b| b as i64).collect(),
        sprite,
        draw_cycle: m.vic.c64re_draw_cycle_capture(),
    }
}

/// Restore TRX64's `m.vic` + color RAM from a c64re `LiteralVicSnapshot`.
/// The full-frame `dbuf` accumulator + `displayed` come from `vicPresentation`;
/// here the 520-byte draw line writes into the current `dbuf_line` row.
///
/// Spec 863 — the machine must already stand on the snapshot's row
/// ([`restore_runtime_checkpoint`] puts it there). A raster position that row does not
/// have is refused: it would index past the cycle table.
pub fn restore_vic(m: &mut Machine, s: &VicSnapshot) -> Result<(), String> {
    if s.raster_line < 0 || s.raster_cycle < 0 || !m.vic.fits(s.raster_line as u16, s.raster_cycle as u16) {
        return Err(format!(
            "restore vic: line {} cycle {} is not a position on the {} ({} × {})",
            s.raster_line,
            s.raster_cycle + 1,
            m.model().name,
            m.vic.cycles_per_line(),
            m.vic.screen_height()
        ));
    }
    {
        let v = &mut m.vic;
        for (i, &b) in s.regs.iter().enumerate().take(0x40) {
            v.regs[i] = b as u8;
        }
        v.raster_cycle = s.raster_cycle as u16;
        v.cycle_flags = s.cycle_flags as u32;
        v.raster_line = s.raster_line as u16;
        v.start_of_frame = s.start_of_frame != 0;
        v.irq_status = s.irq_status as u8;
        v.raster_irq_line = s.raster_irq_line as u16;
        v.raster_irq_triggered = s.raster_irq_triggered != 0;
        for (i, &b) in s.vbuf.iter().enumerate().take(40) {
            v.vbuf[i] = b as u8;
        }
        for (i, &b) in s.cbuf.iter().enumerate().take(40) {
            v.cbuf[i] = b as u8;
        }
        v.gbuf = s.gbuf as u8;
        v.dbuf_offset = s.dbuf_offset as usize;
        v.ysmooth = s.ysmooth as u8;
        v.allow_bad_lines = s.allow_bad_lines != 0;
        v.sprite_sprite_collisions = s.sprite_sprite_collisions as u8;
        v.sprite_background_collisions = s.sprite_background_collisions as u8;
        v.clear_collisions = s.clear_collisions as u8;
        v.idle_state = s.idle_state != 0;
        v.vcbase = s.vcbase as u16;
        v.vc = s.vc as u16;
        v.rc = s.rc as u8;
        v.vmli = s.vmli as u16;
        v.bad_line = s.bad_line != 0;
        v.reg11_delay = s.reg11_delay as u8;
        v.prefetch_cycles = s.prefetch_cycles as u8;
        v.sprite_display_bits = s.sprite_display_bits as u8;
        v.sprite_dma = s.sprite_dma as u8;
        v.last_color_reg = s.last_color_reg as u8;
        v.last_color_value = s.last_color_value as u8;
        v.last_read_phi1 = s.last_read_phi1 as u8;
        v.last_bus_phi2 = s.last_bus_phi2 as u8;
        v.vborder = s.vborder != 0;
        v.set_vborder = s.set_vborder != 0;
        v.main_border = s.main_border != 0;
        v.refresh_counter = s.refresh_counter as u8;
        for (i, sp) in s.sprite.iter().enumerate().take(crate::vic::NUM_SPRITES) {
            v.sprite[i].data = sp.data as u32;
            v.sprite[i].mc = sp.mc as u8;
            v.sprite[i].mcbase = sp.mcbase as u8;
            v.sprite[i].pointer = sp.pointer as u8;
            v.sprite[i].exp_flop = sp.exp_flop as u8;
            v.sprite[i].x = sp.x as u16;
        }
        // 520-byte current draw line into the full-frame accumulator.
        let line = v.dbuf_line.min(crate::render::FB_H - 1);
        for (i, &b) in s.dbuf.iter().enumerate().take(FB_W) {
            v.dbuf[line * FB_W + i] = b as u8;
        }
        // Re-assert the VIC IRQ line from the restored irq_status ∧ enable mask
        // (vicii-snapshot.ts:215 vicii_irq_set_line()). Bit 4 is Kawari's IDMA/EDMA
        // (spec 927); a stock VIC never sets it.
        v.irq_line = (v.irq_status & v.regs[0x1a] & 0x1f) != 0;
    }
    m.vic.c64re_draw_cycle_restore(&s.draw_cycle);
    // `.c64re`/ring restore: the full 64K RAM blob already restored `mem[$D800]` (the
    // literal-port VIC's colour). Only sync the io_shadow oracle mirror; do NOT overwrite
    // `mem[$D800]` with this field (also_ram=false) — that corrupted Highpool's colours.
    write_color_ram(m, &s.color_ram.iter().map(|&b| b as u8).collect::<Vec<u8>>(), false);
    Ok(())
}

/// Spec 863 D6 — the row a checkpoint was captured on, from its VIC snapshot's model byte.
/// `Ok(None)` for a checkpoint without a VIC node (nothing to say). An unknown chip, or a
/// row that cannot run here, is refused by name.
pub fn checkpoint_model(cp: &serde_json::Value) -> Result<Option<&'static crate::model::C64Model>, String> {
    let Some(v) = cp.get("vic") else { return Ok(None) };
    let id = v.get("model").and_then(|x| x.as_i64()).unwrap_or(0);
    if !(0..=255).contains(&id) {
        return Err(format!("the snapshot's VIC-II model {id} is not a known C64 model"));
    }
    crate::model::for_snapshot(id as u8).map(Some)
}

/// Read the `vicPresentation` seam: the two 520×312 color-index framebuffers
/// (literalPortFb = the live `dbuf` accumulator, literalPortFbStable = the last
/// complete `displayed` frame) + the continuation scalars.
pub fn capture_vic_presentation(m: &Machine) -> VicPresentationSnapshot {
    capture_vic_presentation_opts(m, false)
}

/// Spec 807 §4.1 — `capture_vic_presentation` with the framebuffer encode made
/// optional.
///
/// The two framebuffers are 162 240 bytes each and cost **114 µs of the 167 µs** a
/// whole checkpoint capture takes (`perf_bench.rs bench_checkpoint_framebuffer_waste`,
/// release, K=7) — 68 % of the total, and 81.6 % of the rendered tree. Both per-frame
/// producers (the ring's auto-capture and the recorder feed) discard them: they are a
/// DERIVABLE shadow, regenerated by re-sim on scrub/dump (Spec 765 §8, BUG-049 — the
/// anchor is RAM + chip state, not framebuffers).
///
/// Until now that discard happened AFTER the encode, in the daemon
/// (`capture_recorder_anchor_payload`), so the hot path paid for bytes it dropped five
/// lines later. `omit_framebuffer = true` skips the encode instead of undoing it.
///
/// `null` is already a documented value for both fields (see the struct), and
/// `restore_vic_presentation` tolerates it — `ta_u8_decode` returns `None` and the
/// framebuffer is simply not overwritten. Dump/undump/vsf pass `false` and are
/// unaffected.
pub fn capture_vic_presentation_opts(
    m: &Machine,
    omit_framebuffer: bool,
) -> VicPresentationSnapshot {
    VicPresentationSnapshot {
        literal_port_fb: if omit_framebuffer {
            serde_json::Value::Null
        } else {
            ta_u8(m.vic.dbuf.as_ref())
        },
        literal_port_fb_stable: if omit_framebuffer {
            serde_json::Value::Null
        } else {
            ta_u8(m.vic.displayed.as_ref())
        },
        lit_last_raster_line: m.vic.dbuf_line as i64,
        last_lit_ba_low: m.vic.ba_low_flag as i64,
        lit_stable_frame_count: m.vic.frame as i64,
    }
}

/// Restore the `vicPresentation` framebuffers + scalars.
pub fn restore_vic_presentation(m: &mut Machine, p: &VicPresentationSnapshot) {
    if let Some(fb) = ta_u8_decode(&p.literal_port_fb) {
        let n = fb.len().min(m.vic.dbuf.len());
        m.vic.dbuf[0..n].copy_from_slice(&fb[0..n]);
    }
    if let Some(fb) = ta_u8_decode(&p.literal_port_fb_stable) {
        let n = fb.len().min(m.vic.displayed.len());
        m.vic.displayed[0..n].copy_from_slice(&fb[0..n]);
    }
    m.vic.dbuf_line = p.lit_last_raster_line.max(0) as usize;
    m.vic.ba_low_flag = p.last_lit_ba_low != 0;
    m.vic.frame = p.lit_stable_frame_count.max(0) as u64;
    let _ = (ta_u32, ta_u32_decode); // used by the draw-cycle codec in vic.rs
}

// ── color-RAM helper ────────────────────────────────────────────────────────────

/// TRX64 keeps color RAM in the 64K image at $D800-$DBFF (low nibble per cell).
/// The c64re VIC snapshot carries the 0x400-byte color RAM as a SEPARATE field
/// (it is not in the c64re 64K RAM image). Read it for the VIC capture (part 3).
pub fn read_color_ram(m: &Machine) -> [u8; 0x400] {
    let mut out = [0u8; 0x400];
    for (i, c) in out.iter_mut().enumerate() {
        // Colour RAM lives in `io_shadow[$0800..]` — that is where the CPU writes
        // $D800-$DBFF land AND where the FULL-machine VIC reads colour from (full.rs
        // render input + per-cycle c-access). `ram[$D800..]` is the SEPARATE
        // RAM-under-I/O, which the game never writes for colour — capturing it there
        // snapshotted a stale/blank colour RAM, so every undump restored the wrong
        // per-cell colour + MC-vs-hires flag → the room re-rendered as garbage
        // (IM3). Read the authoritative store. (write_color_ram already writes BOTH.)
        *c = m.io_shadow[0x0800 + i] & 0x0f;
    }
    out
}

/// Restore color RAM (low nibble) into the two stores the two VIC paths read from:
/// - `io_shadow[$0800..]` — the FULL-machine (oracle) VIC's colour source (`full.rs`).
///   ALWAYS synced.
/// - `ram[$D800..]` — the LITERAL-PORT (product) VIC's colour source (`lib.rs` VicMemView
///   reads `mem[$D800..]`). Written only when `also_ram` is set.
///
/// `also_ram` MUST be false when the caller separately restores a full 64K RAM image that
/// was captured from THIS machine's `mem[$D800]` (the `.c64re`/ring path): that blob already
/// holds the exact colours the literal-port VIC rendered at capture, so overwriting them with
/// this `color_ram` field CORRUPTS them for engines whose colours live in `mem[$D800]`
/// (KERNAL-free Highpool: `io_shadow` held `init_io_video`'s uniform fill while the real
/// per-cell colours were in `mem[$D800]` — restoring the field over the blob turned the map a
/// uniform colour = the "red bars"). It MUST be true for VSF import, where the 64K `C64MEM`
/// module's `$D800` is RAM-under-I/O (not colour) and the colour RAM is a separate VICE
/// module — there `mem[$D800]` is the only place to land it.
pub fn write_color_ram(m: &mut Machine, color_ram: &[u8], also_ram: bool) {
    for (i, &c) in color_ram.iter().enumerate().take(0x400) {
        m.io_shadow[0x0800 + i] = (m.io_shadow[0x0800 + i] & 0xf0) | (c & 0x0f);
        if also_ram {
            m.ram[0xd800 + i] = (m.ram[0xd800 + i] & 0xf0) | (c & 0x0f);
        }
    }
}

// ── cartState (Spec 792.1 — cartridge continuation) ─────────────────────────────
//
// The confirmed gap (Spec 792 §Problem): the checkpoint re-created the cart mapper
// from `cartBytes` + overlaid `cartFlash` (the flash DATA array) but NEVER captured
// the mapper's live continuation — `current_bank`, `control_register`
// (EF register_02 / MegaCart mode), the EasyFlash jumper, the IO2 RAM, and the
// flash command-FSM. A banked cart therefore resumed at bank 0 / register 0.
//
// The mapper already exposes `get_state()`/`set_state()` (`CartState` in cart.rs).
// This node serializes that state (the SAME shape c64re's `HeadlessCartridgeState`
// carries — types.ts:54-94, camelCase field names) so both `.c64re` and the ring
// round-trip the full cart continuation. Additive + `Option`-gated: a `.c64re`
// without `cartState` (707 back-compat) still loads (restore skips a null/absent
// node), and a read-only cart emits only `currentBank`/`controlRegister`.

use crate::cart::{CartMapper, CartState, FlashCartState};
use crate::flash040::Flash040SnapState;
use crate::m93c86::M93c86SnapState;

/// Flash040 command-FSM continuation (= c64re `Flash040SnapState`, types.ts:86-94).
/// The flash DATA array is NOT here — it rides in the separate `cartFlash` writable
/// image; only the command state + pending erase-alarm clock.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Flash040StateSnapshot {
    pub state: i64,
    #[serde(rename = "baseState")]
    pub base_state: i64,
    #[serde(rename = "programByte")]
    pub program_byte: i64,
    #[serde(rename = "lastRead")]
    pub last_read: i64,
    pub dirty: bool,
    #[serde(rename = "eraseMask")]
    pub erase_mask: Vec<i64>, // 8 bytes
    #[serde(rename = "eraseAlarmClk")]
    pub erase_alarm_clk: i64,
    /// Sectors 64.. of the erase mask — only a part with more than 64 sectors (the
    /// EasyFlash 3's MX29LV640EB) has any, so the field is absent for every other chip.
    #[serde(rename = "eraseMaskHi", default, skip_serializing_if = "Vec::is_empty")]
    pub erase_mask_hi: Vec<i64>,
    /// DQ6 toggle phase of a program in flight (absent when idle).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dq6: bool,
}

/// M93C86 serial-EEPROM continuation (= c64re `M93c86SnapState`, m93c86.ts:19-26) —
/// the full 2KB array + the serial command shift state. GMOD2 / C64MegaCart carry
/// this alongside `flashLoState`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct M93c86StateSnapshot {
    pub data: Vec<i64>,
    pub cs: i64,
    pub clock: i64,
    #[serde(rename = "dataIn")]
    pub data_in: i64,
    #[serde(rename = "dataOut")]
    pub data_out: i64,
    #[serde(rename = "inputShiftreg")]
    pub input_shiftreg: i64,
    #[serde(rename = "inputCount")]
    pub input_count: i64,
    #[serde(rename = "outputShiftreg")]
    pub output_shiftreg: i64,
    #[serde(rename = "outputCount")]
    pub output_count: i64,
    pub command: i64,
    pub addr: i64,
    #[serde(rename = "writeEnable")]
    pub write_enable: i64,
    #[serde(rename = "readyBusy")]
    pub ready_busy: i64,
}

/// The mapper continuation (= c64re `HeadlessCartridgeState`, types.ts:54-94, the
/// checkpoint-relevant subset). `currentBank`/`controlRegister` for every family;
/// the EasyFlash jumper + IO2 RAM + per-flash command state only for the writable
/// tier (`skip_serializing_if` keeps the read-only node minimal).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CartStateSnapshot {
    #[serde(rename = "currentBank")]
    pub current_bank: i64,
    #[serde(rename = "controlRegister", skip_serializing_if = "Option::is_none")]
    pub control_register: Option<i64>,
    #[serde(rename = "easyflashJumper", skip_serializing_if = "Option::is_none")]
    pub easyflash_jumper: Option<i64>,
    #[serde(rename = "easyflashRam", skip_serializing_if = "Option::is_none")]
    pub easyflash_ram: Option<Vec<i64>>, // 256 bytes IO2 RAM
    #[serde(rename = "flashLoState", skip_serializing_if = "Option::is_none")]
    pub flash_lo_state: Option<Flash040StateSnapshot>,
    #[serde(rename = "flashHiState", skip_serializing_if = "Option::is_none")]
    pub flash_hi_state: Option<Flash040StateSnapshot>,
    #[serde(rename = "eepromState", skip_serializing_if = "Option::is_none")]
    pub eeprom_state: Option<M93c86StateSnapshot>,
    /// EasyFlash 3: what the CPLD holds beside the chip (`flashLoState` is the chip's
    /// command state, `easyflashRam` the IO2 RAM). Absent for every other cartridge.
    #[serde(rename = "ef3State", default, skip_serializing_if = "Option::is_none")]
    pub ef3_state: Option<Ef3StateSnapshot>,
    /// GMod4: the banks of both contexts, the serial lines and the serial flash's command
    /// state. Absent for every other cartridge, and in a checkpoint that predates it.
    #[serde(rename = "gmod4State", default, skip_serializing_if = "Option::is_none")]
    pub gmod4_state: Option<Gmod4StateSnapshot>,
    /// A freezer cartridge (Action Replay): registers, lines, /NMI, the pending freeze and
    /// the cartridge RAM. Absent for every other cartridge, and in a checkpoint that
    /// predates it — which then restores the bank and register only.
    #[serde(rename = "freezerState", default, skip_serializing_if = "Option::is_none")]
    pub freezer_state: Option<FreezerStateSnapshot>,
}

/// A GMod4's continuation (`cart::Gmod4CartState` + `spi_flash::SpiFlashSnapState`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Gmod4StateSnapshot {
    pub context: u8,
    pub rom8000_bank_a: u8,
    pub roma000_bank_a: u8,
    pub rom8000_bank_b: u8,
    pub roma000_bank_b: u8,
    pub spi_cs: u8,
    pub spi_data_in: u8,
    pub spi_clock: u8,
    pub flash: SpiFlashStateSnapshot,
}

/// The serial flash's command state. The contents ride in `cartFlash`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpiFlashStateSnapshot {
    pub cs: u8,
    pub clock: u8,
    pub data_in: u8,
    pub data_out: u8,
    pub input_shiftreg: u32,
    pub input_count: u32,
    pub output_shiftreg: u32,
    pub output_count: u32,
    pub command: u32,
    pub addr: u32,
    pub write_enable: u8,
    pub ready_busy: u8,
    pub dirty: bool,
}

fn gmod4_to_json(f: &FlashCartState) -> Option<Gmod4StateSnapshot> {
    let (g, s) = (f.gmod4?, f.spi?);
    Some(Gmod4StateSnapshot {
        context: g.context,
        rom8000_bank_a: g.rom8000_bank_a,
        roma000_bank_a: g.roma000_bank_a,
        rom8000_bank_b: g.rom8000_bank_b,
        roma000_bank_b: g.roma000_bank_b,
        spi_cs: g.spi_cs,
        spi_data_in: g.spi_data_in,
        spi_clock: g.spi_clock,
        flash: SpiFlashStateSnapshot {
            cs: s.cs,
            clock: s.clock,
            data_in: s.data_in,
            data_out: s.data_out,
            input_shiftreg: s.input_shiftreg,
            input_count: s.input_count,
            output_shiftreg: s.output_shiftreg,
            output_count: s.output_count,
            command: s.command,
            addr: s.addr,
            write_enable: s.write_enable_status,
            ready_busy: s.ready_busy_status,
            dirty: s.dirty,
        },
    })
}

fn gmod4_from_json(g: &Gmod4StateSnapshot) -> (crate::cart::Gmod4CartState, crate::spi_flash::SpiFlashSnapState) {
    let s = &g.flash;
    (
        crate::cart::Gmod4CartState {
            context: g.context,
            rom8000_bank_a: g.rom8000_bank_a,
            roma000_bank_a: g.roma000_bank_a,
            rom8000_bank_b: g.rom8000_bank_b,
            roma000_bank_b: g.roma000_bank_b,
            spi_cs: g.spi_cs,
            spi_data_in: g.spi_data_in,
            spi_clock: g.spi_clock,
        },
        crate::spi_flash::SpiFlashSnapState {
            cs: s.cs,
            clock: s.clock,
            data_in: s.data_in,
            data_out: s.data_out,
            input_shiftreg: s.input_shiftreg,
            input_count: s.input_count,
            output_shiftreg: s.output_shiftreg,
            output_count: s.output_count,
            command: s.command,
            addr: s.addr,
            write_enable_status: s.write_enable,
            ready_busy_status: s.ready_busy,
            dirty: s.dirty,
        },
    )
}

/// A freezer cartridge's continuation (`cart::FreezerCartState`). The RAM is a `$ta`
/// byte node, not a list of numbers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FreezerStateSnapshot {
    pub active: bool,
    pub regvalue: i64,
    pub mode: i64,
    pub bank: i64,
    #[serde(rename = "exportRam")]
    pub export_ram: bool,
    pub nmi: bool,
    #[serde(rename = "freezeAt", default, skip_serializing_if = "Option::is_none")]
    pub freeze_at: Option<u64>,
    #[serde(rename = "nmiAt", default, skip_serializing_if = "Option::is_none")]
    pub nmi_at: Option<u64>,
    pub ram: serde_json::Value,
}

fn freezer_to_json(f: &crate::cart::FreezerCartState) -> FreezerStateSnapshot {
    FreezerStateSnapshot {
        active: f.active,
        regvalue: f.regvalue as i64,
        mode: f.mode as i64,
        bank: f.bank as i64,
        export_ram: f.export_ram,
        nmi: f.nmi,
        freeze_at: f.freeze_at,
        nmi_at: f.nmi_at,
        ram: ta_u8(&f.ram),
    }
}

fn freezer_from_json(f: &FreezerStateSnapshot) -> crate::cart::FreezerCartState {
    crate::cart::FreezerCartState {
        active: f.active,
        regvalue: f.regvalue as u8,
        mode: f.mode as u8,
        bank: f.bank as u8,
        export_ram: f.export_ram,
        nmi: f.nmi,
        freeze_at: f.freeze_at,
        nmi_at: f.nmi_at,
        ram: ta_u8_decode(&f.ram).unwrap_or_default(),
    }
}

/// EasyFlash 3 CPLD state (`ef3::Ef3State`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ef3StateSnapshot {
    pub slot: i64,
    pub bank: i64,
    pub reg02: i64,
    #[serde(rename = "ctrlGame")]
    pub ctrl_game: bool,
    #[serde(rename = "ctrlExrom")]
    pub ctrl_exrom: bool,
    #[serde(rename = "noVicii")]
    pub no_vicii: bool,
    pub led: bool,
    pub boot: bool,
    #[serde(rename = "enableEf")]
    pub enable_ef: bool,
    #[serde(rename = "enableMenu")]
    pub enable_menu: bool,
    #[serde(rename = "buttonsEnabled")]
    pub buttons_enabled: bool,
    #[serde(rename = "go64Pull")]
    pub go64_pull: bool,
    #[serde(rename = "resetRequest")]
    pub reset_request: bool,
    #[serde(rename = "lastMode")]
    pub last_mode: i64,
    #[serde(rename = "notEmulated")]
    pub not_emulated: bool,
}

fn ef3_to_json(e: &crate::ef3::Ef3State) -> Ef3StateSnapshot {
    Ef3StateSnapshot {
        slot: e.slot as i64,
        bank: e.bank as i64,
        reg02: e.reg02 as i64,
        ctrl_game: e.ctrl_game,
        ctrl_exrom: e.ctrl_exrom,
        no_vicii: e.no_vicii,
        led: e.led,
        boot: e.boot,
        enable_ef: e.enable_ef,
        enable_menu: e.enable_menu,
        buttons_enabled: e.buttons_enabled,
        go64_pull: e.go64_pull,
        reset_request: e.reset_request,
        last_mode: e.last_mode as i64,
        not_emulated: e.not_emulated,
    }
}

fn ef3_from_json(e: &Ef3StateSnapshot) -> crate::ef3::Ef3State {
    crate::ef3::Ef3State {
        slot: e.slot as u8,
        bank: e.bank as u8,
        reg02: e.reg02 as u8,
        ctrl_game: e.ctrl_game,
        ctrl_exrom: e.ctrl_exrom,
        no_vicii: e.no_vicii,
        led: e.led,
        boot: e.boot,
        enable_ef: e.enable_ef,
        enable_menu: e.enable_menu,
        buttons_enabled: e.buttons_enabled,
        go64_pull: e.go64_pull,
        reset_request: e.reset_request,
        last_mode: e.last_mode as u8,
        not_emulated: e.not_emulated,
    }
}

fn flash_state_to_json(s: &Flash040SnapState) -> Flash040StateSnapshot {
    Flash040StateSnapshot {
        state: s.state as i64,
        base_state: s.base_state as i64,
        program_byte: s.program_byte as i64,
        last_read: s.last_read as i64,
        dirty: s.dirty,
        erase_mask: s.erase_mask.iter().map(|&b| b as i64).collect(),
        erase_alarm_clk: s.erase_alarm_clk,
        erase_mask_hi: if s.erase_mask_hi.iter().any(|&b| b != 0) {
            s.erase_mask_hi.iter().map(|&b| b as i64).collect()
        } else {
            Vec::new()
        },
        dq6: s.dq6,
    }
}

fn flash_state_from_json(s: &Flash040StateSnapshot) -> Flash040SnapState {
    // erase_mask is a fixed 8-byte array (flash040 FLASH040_ERASE_MASK_SIZE).
    let mut mask = [0u8; 8];
    for (i, &b) in s.erase_mask.iter().enumerate().take(8) {
        mask[i] = b as u8;
    }
    let mut mask_hi = [0u8; 16];
    for (i, &b) in s.erase_mask_hi.iter().enumerate().take(16) {
        mask_hi[i] = b as u8;
    }
    Flash040SnapState {
        state: s.state as u8,
        base_state: s.base_state as u8,
        program_byte: s.program_byte as u8,
        last_read: s.last_read as u8,
        dirty: s.dirty,
        erase_mask: mask,
        erase_alarm_clk: s.erase_alarm_clk,
        erase_mask_hi: mask_hi,
        dq6: s.dq6,
    }
}

fn eeprom_state_to_json(s: &M93c86SnapState) -> M93c86StateSnapshot {
    M93c86StateSnapshot {
        data: s.data.iter().map(|&b| b as i64).collect(),
        cs: s.cs as i64,
        clock: s.clock as i64,
        data_in: s.data_in as i64,
        data_out: s.data_out as i64,
        input_shiftreg: s.input_shiftreg as i64,
        input_count: s.input_count as i64,
        output_shiftreg: s.output_shiftreg as i64,
        output_count: s.output_count as i64,
        command: s.command as i64,
        addr: s.addr as i64,
        write_enable: s.write_enable as i64,
        ready_busy: s.ready_busy as i64,
    }
}

fn eeprom_state_from_json(s: &M93c86StateSnapshot) -> M93c86SnapState {
    M93c86SnapState {
        data: s.data.iter().map(|&b| b as u8).collect(),
        cs: s.cs as u8,
        clock: s.clock as u8,
        data_in: s.data_in as u8,
        data_out: s.data_out as u8,
        input_shiftreg: s.input_shiftreg as u32,
        input_count: s.input_count as u32,
        output_shiftreg: s.output_shiftreg as u32,
        output_count: s.output_count as u32,
        command: s.command as u8,
        addr: s.addr as u32,
        write_enable: s.write_enable as u8,
        ready_busy: s.ready_busy as u8,
    }
}

/// Read a live cartridge mapper's continuation (`get_state()`) into the `cartState`
/// snapshot shape. `get_state()` is `&self` (it clones the flash + snapshots the FSM
/// at clk 0, exactly like the VSF cart-state capture), so this is a pure read.
pub fn capture_cart_state(cart: &dyn CartMapper) -> CartStateSnapshot {
    let st = cart.get_state();
    let ef3 = st.flash.as_ref().and_then(|f| f.ef3.as_ref()).map(ef3_to_json);
    let (jumper, ram, lo, hi, eeprom) = match &st.flash {
        Some(f) => (
            Some(f.easyflash_jumper as i64),
            if f.easyflash_ram.is_empty() {
                None
            } else {
                Some(f.easyflash_ram.iter().map(|&b| b as i64).collect())
            },
            f.flash_lo.as_ref().map(flash_state_to_json),
            f.flash_hi.as_ref().map(flash_state_to_json),
            f.eeprom.as_ref().map(eeprom_state_to_json),
        ),
        None => (None, None, None, None, None),
    };
    CartStateSnapshot {
        current_bank: st.current_bank as i64,
        control_register: st.control_register.map(|v| v as i64),
        easyflash_jumper: jumper,
        easyflash_ram: ram,
        flash_lo_state: lo,
        flash_hi_state: hi,
        eeprom_state: eeprom,
        ef3_state: ef3,
        gmod4_state: st.flash.as_ref().and_then(gmod4_to_json),
        freezer_state: st.freezer.as_ref().map(freezer_to_json),
    }
}

/// Restore a live cartridge mapper's continuation from the `cartState` snapshot
/// (`set_state()`), AFTER the mapper has been re-created from `cartBytes` + the flash
/// DATA overlaid from `cartFlash`. The read-only mappers consume only
/// `currentBank`/`controlRegister`; the writable tier also re-arms the flash FSM +
/// jumper + IO2 RAM + EEPROM.
pub fn restore_cart_state(cart: &mut Box<dyn CartMapper>, s: &CartStateSnapshot) {
    let has_flash = s.flash_lo_state.is_some()
        || s.flash_hi_state.is_some()
        || s.eeprom_state.is_some()
        || s.easyflash_ram.is_some()
        || s.easyflash_jumper.is_some()
        || s.ef3_state.is_some()
        || s.gmod4_state.is_some();
    let (gmod4, spi) = s.gmod4_state.as_ref().map(gmod4_from_json).unzip();
    let flash = if has_flash {
        Some(FlashCartState {
            flash_lo: s.flash_lo_state.as_ref().map(flash_state_from_json),
            flash_hi: s.flash_hi_state.as_ref().map(flash_state_from_json),
            eeprom: s.eeprom_state.as_ref().map(eeprom_state_from_json),
            spi,
            gmod4,
            ef3: s.ef3_state.as_ref().map(ef3_from_json),
            easyflash_jumper: s.easyflash_jumper.unwrap_or(0) as u8,
            easyflash_ram: s
                .easyflash_ram
                .as_ref()
                .map(|v| v.iter().map(|&b| b as u8).collect())
                .unwrap_or_default(),
        })
    } else {
        None
    };
    cart.set_state(CartState {
        freezer: s.freezer_state.as_ref().map(freezer_from_json),
        current_bank: s.current_bank as u16,
        control_register: s.control_register.map(|v| v as u8),
        flash,
    });
}

// ── RAM as a `$ta` node ─────────────────────────────────────────────────────────

/// Encode the 64K RAM as the c64re `{ $ta: "Uint8Array", b64 }` node.
pub fn ram_ta(m: &Machine) -> serde_json::Value {
    ta_u8(m.ram.as_ref())
}

/// Decode a `{ $ta }` RAM node into the 64K image. Returns false on a bad node.
pub fn restore_ram_ta(m: &mut Machine, node: &serde_json::Value) -> bool {
    if let Some(bytes) = ta_u8_decode(node) {
        let n = bytes.len().min(0x10000);
        m.ram[0..n].copy_from_slice(&bytes[0..n]);
        // Recompute memconfig from the restored port latches (set separately).
        true
    } else {
        false
    }
}

// ── Top-level RuntimeCheckpoint orchestrator ───────────────────────────────────
//
// Assembles the COMPLETE c64re RuntimeCheckpoint JSON tree (headless-machine-
// kernel.ts:946-997 capture()), in the exact field order/names, from the live
// TRX64 `Machine`. The result is the `checkpoint` payload handed to
// `native_snapshot::write_native_snapshot`. Typed-array fields (ram, framebuffers,
// drive blob, draw-cycle Uint8/32Arrays) are already `{ $ta }`-tagged so the
// container round-trips them byte-for-byte.
//
// Field coverage vs runtime-checkpoint.ts:
//   DONE (this batch): schemaVersion, atInstructionBoundary, cpu, ram,
//     cpuPortDirection, cpuPortValue, cia1, cia2, sid, iec, cpuIntStatus,
//     keyboard, joystick1/2, paddles, vic, vicPresentation, vicProvenance(null),
//     media, alarmsMaincpu([]), audio(null).
//   PENDING (part 4): drive1541 (+ driveDiskImage) — emitted null until the VICE
//     drive snapshot-module blob lands; c64re restore tolerates null (drive kept).

/// Build the full RuntimeCheckpoint payload tree from the live machine.
/// `disk_path`/`image_format` feed the `media` metadata (the daemon supplies them
/// from the attached disk). `drive1541` is the optional VICE drive blob.
///
/// `cart_bytes`/`cart_flash` (Spec 714.5, formats-state-2) are the attached
/// cartridge's original `.crt` bytes + mutable writable image (flash low+high), which
/// the daemon captures from the live mapper BEFORE this immutable-borrow call (the
/// writable image read needs `&mut` to catch the flash erase alarm up). They mirror
/// c64re's headless-machine-kernel.ts:988-989 `captureCartBytes()`/`captureCartFlash()`
/// — non-null whenever a cartridge is attached (cart_bytes) / has a writable port
/// (cart_flash); None ⇒ no cartridge / read-only mapper. Lost-on-dump before this fix
/// (both were hardcoded null).
/// Spec 853 D6 — what a capture may leave out. Two different questions, and they are
/// asked by different callers: the per-frame ring wants both omissions, a `.c64re` dump
/// wants neither. `omit_framebuffer` is Spec 807's; `omit_expansion_ram` is the owner's
/// ruling that 16 MB of REU RAM belongs in a dump and never in a 32 MiB ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureOpts {
    pub omit_framebuffer: bool,
    pub omit_expansion_ram: bool,
    /// Spec 927 — leave `kawariFlash` null: the caller hands the 2 MiB image to the ring
    /// raw (`capture_with_blobs`) instead of through base64.
    pub kawari_flash_raw: bool,
}

pub fn capture_runtime_checkpoint(
    m: &Machine,
    disk_path: &str,
    image_format: &str,
    drive1541: Option<&[u8]>,
    drive_disk_image: Option<&[u8]>,
    cart_bytes: Option<&[u8]>,
    cart_flash: Option<&[u8]>,
) -> serde_json::Value {
    capture_runtime_checkpoint_with(
        m,
        disk_path,
        image_format,
        drive1541,
        drive_disk_image,
        cart_bytes,
        cart_flash,
        CaptureOpts::default(),
    )
}

/// Spec 807 §4.1 — `capture_runtime_checkpoint` with the framebuffer encode made
/// optional. See [`capture_vic_presentation_opts`] for why: with
/// `omit_framebuffer = true` a capture costs ~53 µs instead of 167 µs, because the
/// 114 µs spent encoding two framebuffers the caller then nulls is never spent.
///
/// Callers that PERSIST (snapshot/dump, vsf, undump round-trips) pass `false` and get
/// exactly the tree they always got. The two per-frame producers — the checkpoint
/// ring's auto-capture and the recorder feed — pass `true`.
#[allow(clippy::too_many_arguments)]
pub fn capture_runtime_checkpoint_opts(
    m: &Machine,
    disk_path: &str,
    image_format: &str,
    drive1541: Option<&[u8]>,
    drive_disk_image: Option<&[u8]>,
    cart_bytes: Option<&[u8]>,
    cart_flash: Option<&[u8]>,
    omit_framebuffer: bool,
) -> serde_json::Value {
    capture_runtime_checkpoint_with(
        m,
        disk_path,
        image_format,
        drive1541,
        drive_disk_image,
        cart_bytes,
        cart_flash,
        CaptureOpts { omit_framebuffer, ..CaptureOpts::default() },
    )
}

/// The capture, with every omission named. See [`CaptureOpts`].
#[allow(clippy::too_many_arguments)]
pub fn capture_runtime_checkpoint_with(
    m: &Machine,
    disk_path: &str,
    image_format: &str,
    drive1541: Option<&[u8]>,
    drive_disk_image: Option<&[u8]>,
    cart_bytes: Option<&[u8]>,
    cart_flash: Option<&[u8]>,
    opts: CaptureOpts,
) -> serde_json::Value {
    let omit_framebuffer = opts.omit_framebuffer;
    use serde_json::json;
    let keys = m.keyboard.pressed_keys();
    let mut tree = json!({
        "schemaVersion": RUNTIME_CHECKPOINT_SCHEMA_VERSION,
        "atInstructionBoundary": true,
        "cpu": serde_json::to_value(capture_cpu(m)).unwrap(),
        "ram": ram_ta(m),
        "cpuPortDirection": m.port_dir as i64,
        "cpuPortValue": m.port_data as i64,
        "cia1": serde_json::to_value(capture_cia(&m.cia1)).unwrap(),
        "cia2": serde_json::to_value(capture_cia(&m.cia2)).unwrap(),
        "sid": serde_json::to_value(capture_sid(m)).unwrap(),
        "iec": serde_json::to_value(capture_iec(m)).unwrap(),
        "cpuIntStatus": serde_json::to_value(capture_int_status(m)).unwrap(),
        // maincpu alarm schedule: TRX64's maincpu is NOT alarm-driven (distilled
        // IntStatus) — the drive's VIA alarms ride the drive blob (part 4), exactly
        // as runtime-checkpoint.ts:137-144 documents. Empty schedule.
        "alarmsMaincpu": [],
        "keyboard": { "livePressed": keys },
        "joystick1": { "up": false, "down": false, "left": false, "right": false, "fire": false },
        "joystick2": { "up": false, "down": false, "left": false, "right": false, "fire": false },
        "paddles": [0, 0, 0, 0],
        "vic": serde_json::to_value(capture_vic(m)).unwrap(),
        "vicPresentation": serde_json::to_value(capture_vic_presentation_opts(m, omit_framebuffer)).unwrap(),
        // Spec 843 D1 — what drove each raster line of this frame. Was hardcoded
        // `Null` here, which made `vic_inspect`'s per-line override dead code: the
        // type existed, the parser existed, the resolver branch existed, and nothing
        // ever wrote the record — so every pixel on a raster-split screen resolved
        // against whichever split happened to be last when the frame ended.
        "vicProvenance": capture_vic_provenance(m),
        "drive1541": drive1541.map(ta_u8).unwrap_or(serde_json::Value::Null),
        // Spec 870 — power / held / stopped / reset line / unit. Additive: a
        // checkpoint without it restores the stock drive (on, connected, unit 8).
        "drivePart": serde_json::to_value(m.drive8.part()).unwrap(),
        "driveDiskImage": drive_disk_image.map(ta_u8).unwrap_or(serde_json::Value::Null),
        // Spec 714.5 (formats-state-2): the attached cartridge's original .crt bytes +
        // mutable flash image, as `{ $ta }` typed-array nodes (null = no cart / no
        // writable port), so dump/undump round-trips a written EasyFlash's flash.
        "cartBytes": cart_bytes.map(ta_u8).unwrap_or(serde_json::Value::Null),
        "cartFlash": cart_flash.map(ta_u8).unwrap_or(serde_json::Value::Null),
        // Spec 792.1 — the cart mapper's live continuation (bank/register/jumper/IO2
        // RAM/flash-FSM), read from the live mapper via `get_state()` (`&self`). Null
        // when no cartridge is attached. Additive: a `.c64re` without this node still
        // loads (707 back-compat). Rides the ring too (checkpoint_ring stores the same
        // tree + restores via `restore_runtime_checkpoint`).
        "cartState": m
            .cartridge
            .as_ref()
            .map(|c| serde_json::to_value(capture_cart_state(c.as_ref())).unwrap())
            .unwrap_or(serde_json::Value::Null),
        // Spec 853 D6 — the expansion device's continuation. The REGISTERS always ride
        // (sixteen bytes are nobody's problem); the RAM is what the owner ruled out of the
        // ring, because 16 MB in a 32 MiB / 64 KiB ring does not shrink it, it destroys it.
        // A node with `ram: null` therefore means "this was a ring entry", NOT "no device".
        "expansion": expansion_node(m, opts.omit_expansion_ram),
        "media": { "diskPath": disk_path, "imageFormat": image_format },
        "audio": serde_json::Value::Null,
    });
    // The type of a cartridge that was attached from a raw `.bin`: the bytes do not say it.
    // Only for a `.bin`, so every checkpoint of a `.crt` is the one it was.
    if let (Some(bytes), Some(c)) = (cart_bytes, m.cartridge.as_ref()) {
        if !crate::cart::is_crt(bytes) {
            if let Some(name) = crate::cart::cart_type_name(c.mapper_type()) {
                tree["cartType"] = json!(name);
            }
        }
    }
    // Spec 876 D6 — the POT lines: what is set on each port, the latch and the boundary
    // it reflects. Omitted while nothing is set and the latch reads open, so every
    // checkpoint of a machine without POT input is the one it was. The `paddles` node
    // above is the TS shape's constant and stays one.
    if let Some(node) = m.pot.checkpoint() {
        tree["pot"] = node;
    }
    // The custom-IC glue's pending alarm (c64gluelogic.c): the requested bank, the clock
    // the alarm runs at and the bank the VIC has until then. Only while an alarm is
    // pending, so every checkpoint without one is the one it was.
    if let Some(node) = glue_node(m) {
        tree["glue"] = node;
    }
    // The Ultimate's turbo state: the firmware's enable word and menu speed, the turbo
    // state `$D031` holds, `$D030`, and what is left of the post-reset hold. Only on the
    // `u64` profile, so every checkpoint of any other machine is the one it was.
    if let Some(node) = turbo_node(m) {
        tree["turbo"] = node;
    }
    // Spec 927 — Kawari, only when it is on: its registers, engines and the 64 KiB VRAM
    // (a raw slot of the checkpoint ring), and the 2 MiB flash image as `kawariFlash`, a
    // pooled blob like `cartFlash` (the ring stores each distinct image once).
    if let Some(k) = m.kawari.as_deref() {
        let mut node = crate::kawari::capture_node(k);
        // B2 — the picture state, and the RGB frames unless the capture leaves frames out.
        crate::kawari::capture_video(&mut node, &m.vic, omit_framebuffer);
        tree["kawari"] = node;
        if !opts.kawari_flash_raw {
            tree["kawariFlash"] = ta_u8(k.flash_image());
        }
    }
    // Spec 871 — drive position B. Omitted while B is as a machine is built (off, no
    // disk, stock part), so every checkpoint of a one-drive machine is the one it was.
    if let Some(node) = drive_b_node(m) {
        tree["driveB"] = node;
    }
    // Spec 873 §9 — the folder devices: the device, never the disk. Unit, root path,
    // profile, line state, channels (host path + position + the unwritten chunk), the
    // command buffer, status, current directory, an open listing, boot file, read-only.
    // No file contents, whatever the folder's size. Omitted when none is attached.
    let folders = m.folders();
    if !folders.is_empty() {
        tree["folders"] = serde_json::to_value(&folders).unwrap();
    }
    // Spec 874 §8 — every other IEC device: slot, name, claimed units and its own state,
    // `null` for one that opted out. Omitted without one, so every checkpoint of a
    // machine without a host device is the one it was.
    let others: Vec<serde_json::Value> = m
        .iec_devices
        .iter()
        .filter(|s| !is_folder(s))
        .map(|s| {
            serde_json::json!({
                "slot": s.slot,
                "name": s.dev.name(),
                "units": s.dev.units(),
                "state": s.dev.checkpoint(),
            })
        })
        .collect();
    if !others.is_empty() {
        tree["iecDevices"] = serde_json::Value::Array(others);
    }
    // Spec 875 §8 — a host's controller in a 1581: position, name and its own state,
    // `null` for one that opted out. The position's blob then ends after its CIA and
    // carries no disk. Omitted without one, so every other checkpoint is the one it was.
    let fdcs: Vec<serde_json::Value> = [crate::drive::DrivePosition::A, crate::drive::DrivePosition::B]
        .into_iter()
        .filter_map(|p| {
            let h = m.drive(p).board_1581()?.host_fdc()?;
            Some(serde_json::json!({
                "position": p.name(),
                "name": h.name(),
                "state": h.dev.checkpoint(),
            }))
        })
        .collect();
    if !fdcs.is_empty() {
        tree["hostFdc"] = serde_json::Value::Array(fdcs);
    }
    tree
}

/// The `glue` node: `Some` only while the glue's alarm is pending (`glue.rs`).
fn glue_node(m: &Machine) -> Option<serde_json::Value> {
    let g = &m.vic.glue;
    let alarm = g.alarm?;
    Some(serde_json::json!({
        "oldVbank": g.old_vbank,
        "alarmClk": alarm,
        "vbank": g.override_bank().unwrap_or(g.old_vbank),
    }))
}

/// Put the glue back. Without a node (every checkpoint without a pending alarm, and every
/// one written before the glue existed) nothing is pending and the requested bank is the
/// one CIA2's port A names. The type is the row's, put on by `put_on_model`.
fn restore_glue(m: &mut Machine, node: Option<&serde_json::Value>) {
    let from_port = (!m.cia2.pa_out()) & 3;
    let g = &mut m.vic.glue;
    g.reset();
    g.old_vbank = from_port;
    let Some(n) = node.filter(|n| !n.is_null()) else { return };
    let get = |k: &str| n.get(k).and_then(|v| v.as_u64());
    if let Some(clk) = get("alarmClk") {
        let vbank = get("vbank").unwrap_or(from_port as u64) as u8 & 3;
        g.old_vbank = get("oldVbank").map(|b| b as u8 & 3).unwrap_or(from_port);
        g.set_pending(clk, vbank);
    }
}

/// The `turbo` node of a `u64` machine, `None` on any other profile.
fn turbo_node(m: &Machine) -> Option<serde_json::Value> {
    if m.vic.speed_profile != crate::vic::SpeedProfile::U64 {
        return None;
    }
    let v = &m.vic;
    Some(serde_json::json!({
        "enable": v.u64_regs_en,
        "menuIndex": v.u64_speed_prefer & 0x7f,
        "menuStalls": v.u64_speed_prefer & 0x80 != 0,
        "d031": v.regs[0x31],
        "d030": v.regs[0x30],
        "resetHold": v.u64_reset_hold,
    }))
}

/// Put the turbo state back. A `u64` checkpoint without a `turbo` node (written before
/// the node existed) gets what a reset leaves in "U64 Turbo Registers" mode — enable `$01`,
/// menu 1 MHz with Badline Timing Enabled, `$D031 = $00` (1 MHz with badline stalls),
/// `$D030 = $00`, no hold — and says so in `restore_notes`: its `$D031` byte meant
/// something else then (bit 7 = badline timing ON), so it is not carried over.
fn restore_turbo(m: &mut Machine, node: Option<&serde_json::Value>) -> Result<(), String> {
    let byte = |n: &serde_json::Value, k: &str| -> Result<u8, String> {
        n.get(k)
            .and_then(|x| x.as_u64())
            .filter(|&x| x <= 0xff)
            .map(|x| x as u8)
            .ok_or_else(|| format!("restore turbo: `{k}` must be a byte"))
    };
    match node {
        Some(n) if !n.is_null() => {
            let stalls = n.get("menuStalls").and_then(|x| x.as_bool()).unwrap_or(true);
            m.vic.u64_regs_en = byte(n, "enable")?;
            m.vic.u64_speed_prefer = (byte(n, "menuIndex")? & 0x7f) | if stalls { 0x80 } else { 0 };
            m.vic.regs[0x31] = byte(n, "d031")? & 0x8f;
            m.vic.regs[0x30] = byte(n, "d030")?;
            m.vic.u64_reset_hold = n.get("resetHold").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        }
        _ if m.vic.speed_profile == crate::vic::SpeedProfile::U64 => {
            m.vic.u64_regs_en = 0x01;
            m.vic.u64_speed_prefer = 0x80;
            m.vic.regs[0x31] = 0x00;
            m.vic.regs[0x30] = 0x00;
            m.vic.u64_reset_hold = 0;
            m.restore_notes.push(
                "turbo: no turbo state in this snapshot — restored as a reset leaves a C64 \
                 Ultimate in U64 Turbo Registers mode: $D031 = $00 (1 MHz with badline \
                 stalls), menu 1 MHz with Badline Timing Enabled"
                    .to_string(),
            );
        }
        _ => {}
    }
    Ok(())
}

/// Spec 875 §8 — the `hostFdc` entry for `pos`, if the checkpoint has one.
fn host_fdc_entry(cp: &serde_json::Value, pos: crate::drive::DrivePosition) -> Option<&serde_json::Value> {
    cp.get("hostFdc")?
        .as_array()?
        .iter()
        .find(|e| e.get("position").and_then(|v| v.as_str()) == Some(pos.name()))
}

/// Spec 875 §8 — the strict rule, checked before anything is overwritten: a restore
/// never creates or removes a host's controller, and a position's checkpoint and the
/// live machine must agree on it — the restored drive CPU is mid-conversation with the
/// chip it was captured with.
fn check_host_fdc(m: &Machine, cp: &serde_json::Value) -> Result<(), String> {
    for pos in [crate::drive::DrivePosition::A, crate::drive::DrivePosition::B] {
        let live = m.drive(pos).host_fdc_name();
        match (host_fdc_entry(cp, pos), live) {
            (Some(e), live) => {
                let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                if live != Some(name) {
                    return Err(format!(
                        "restore: checkpoint has {name} in drive position {}; the machine has {}",
                        pos.name(),
                        live.unwrap_or("none")
                    ));
                }
            }
            (None, Some(live)) => {
                return Err(format!(
                    "restore: the machine has {live} in drive position {}; the checkpoint has TRX64's own WD1772 there",
                    pos.name()
                ));
            }
            (None, None) => {}
        }
    }
    Ok(())
}

/// Spec 875 §8 — each fitted controller after the drives are back: `restore(state)`, or
/// for one that opted out (and a clone's vacancy) a `rebase` to the restored drive clock
/// and its name among the uncovered. The port-A pins the board restored are what it
/// last told the controller; an uncovered one hears them if they moved.
fn restore_host_fdc(m: &mut Machine, cp: &serde_json::Value) -> Result<(), String> {
    for pos in [crate::drive::DrivePosition::A, crate::drive::DrivePosition::B] {
        let state = host_fdc_entry(cp, pos).and_then(|e| e.get("state")).filter(|s| !s.is_null()).cloned();
        let d = m.drive_mut(pos);
        let powered = d.powered();
        let Some(b) = d.board_1581_mut() else { continue };
        let clk = b.core.clk;
        let pa = b.cia.pa_out();
        let Some(h) = b.host_fdc.as_mut() else { continue };
        let mut pins = crate::fdc_controller::FdcBoardOut::from_pa(pa);
        pins.motor_on &= powered;
        match state {
            Some(st) if !h.vacant => {
                h.dev.restore(&st).map_err(|e| format!("restore hostFdc: drive position {}: {e}", pos.name()))?;
                h.uncovered = false;
            }
            _ => {
                h.dev.rebase(clk);
                h.uncovered = true;
                if pins != h.last_out {
                    h.dev.board_out(clk, pins);
                }
            }
        }
        h.last_out = pins;
    }
    Ok(())
}

fn is_folder(s: &crate::iec_device::SlottedDevice) -> bool {
    s.dev.as_ref().as_any().is::<crate::folder_device::FolderDevice>()
}

/// Spec 873 §9 — put the folder devices back. Absent → none attached. Each device
/// gets its host again — the live machine's source when it serves the same folder at
/// the same unit, else the plain host folder at the root path — and re-opens its
/// channels there: the host is whatever it is now. A host's device (Spec 874) is never
/// removed for a folder: a restored folder whose unit such a device holds is refused.
fn restore_folders(m: &mut Machine, node: Option<&serde_json::Value>) -> Result<(), String> {
    use crate::folder_device::{FolderDevice, FolderSource};
    let restored: Vec<FolderDevice> = match node {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone()).map_err(|e| format!("restore folders: {e}"))?,
        _ => Vec::new(),
    };
    for f in &restored {
        if let Some(s) = m.iec_devices.iter().find(|s| s.slot == f.unit && !is_folder(s)) {
            return Err(format!("restore folders: unit {}: slot {} is held by {}", f.unit, s.slot, s.dev.name()));
        }
    }
    let live: Vec<FolderDevice> = m
        .iec_devices
        .take_where(is_folder)
        .into_iter()
        .map(|s| *s.dev.into_any_box().downcast::<FolderDevice>().expect("a folder"))
        .collect();
    let cpu_hz = m.timing().cpu_hz;
    for mut f in restored {
        let src: std::sync::Arc<dyn FolderSource> = match live.iter().find(|l| l.unit == f.unit && l.root == f.root && l.sd2iec.is_some() == f.sd2iec.is_some()).and_then(|l| l.source().cloned()) {
            Some(s) => s,
            None => f.open_source().map_err(|e| format!("restore folders: unit {}: {}: {e}", f.unit, f.root.display()))?,
        };
        f.reattach(src);
        f.cpu_hz = cpu_hz;
        let unit = f.unit;
        m.iec_devices.insert(unit, Box::new(f));
    }
    Ok(())
}

/// Spec 874 §8 — the host's devices. A restore never creates or removes one. A device
/// the node lists at its slot under its name, with state, gets `restore(state)` (an
/// `Err` fails the restore). Every other one — opted out (`state: null`), not in the
/// node, a clone's vacancy — stays as it is live and is returned as uncovered, to be
/// `rebase`d once the bus is back; a node entry with no live device is named too.
fn restore_host_devices(m: &mut Machine, node: Option<&serde_json::Value>) -> Result<(Vec<u8>, Vec<String>), String> {
    let entries: Vec<serde_json::Value> = node.and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let entry_at = |slot: u8| entries.iter().find(|e| e.get("slot").and_then(|v| v.as_u64()) == Some(slot as u64));
    let mut rebase = Vec::new();
    let mut names = Vec::new();
    for s in m.iec_devices.iter_mut().filter(|s| !is_folder(s)) {
        let name = s.dev.name();
        let state = entry_at(s.slot)
            .filter(|e| e.get("name").and_then(|v| v.as_str()) == Some(name.as_str()))
            .and_then(|e| e.get("state"))
            .filter(|st| !st.is_null());
        match state {
            Some(st) if !s.is_vacant() => s.dev.restore(st).map_err(|e| format!("restore iecDevices: slot {}: {e}", s.slot))?,
            _ => {
                rebase.push(s.slot);
                names.push(name);
            }
        }
    }
    for e in &entries {
        let slot = e.get("slot").and_then(|v| v.as_u64()).unwrap_or(0) as u8;
        if m.iec_devices.get(slot).is_none() {
            let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("?").to_string();
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    Ok((rebase, names))
}

/// Spec 871 — position B's whole state: its part (`drivePart` shape), the drive core
/// blob, its disk as written (the host keeps no record of B's medium, so the image
/// itself rides) and the GCR overlay. `None` when B is off with no disk and its
/// stock part — the node a one-drive machine does not carry.
fn drive_b_node(m: &Machine) -> Option<serde_json::Value> {
    use crate::drive::{DrivePart, DrivePosition};
    use serde_json::json;
    let b = &m.drive_b;
    let part = b.part();
    if part == DrivePart::default_for(DrivePosition::B) && b.disk.is_none() {
        return None;
    }
    // `capture_drive1541` re-syncs the VIA clocks before it reads them; do that on a
    // copy so a capture never touches the machine it describes.
    let mut copy = b.clone();
    let blob = crate::drive_snapshot::capture_drive1541(&mut copy);
    // From the copy: the capture caught its rotation up, which in write mode puts
    // bits on the track — the image and the overlay must be that disk. The image is
    // the one a persist would write now (every written track folded in), so a
    // restore mounts it whole and nothing depends on what was dirty at the capture.
    let disk = copy.disk_as_written().map(|d| {
        json!({
            "kind": d.kind.name(),
            "bytes": ta_u8(&d.bytes),
            "backingPath": d.backing_path,
            "readOnly": d.read_only,
        })
    });
    let overlay = crate::drive_snapshot::capture_drive_disk_image(&copy);
    Some(json!({
        "drivePart": serde_json::to_value(part).unwrap(),
        "drive1541": ta_u8(&blob),
        "disk": disk.unwrap_or(serde_json::Value::Null),
        "driveDiskImage": overlay.map(|o| ta_u8(&o)).unwrap_or(serde_json::Value::Null),
    }))
}

/// Spec 871 — restore position B from its node, or put B back as a machine is built
/// when the checkpoint has none (a checkpoint from before 871, or of a one-drive
/// machine): off, no disk, jumpers at 9. B's ROM and sync factor are the machine's
/// and stay.
fn restore_drive_b(m: &mut Machine, node: Option<&serde_json::Value>) -> Result<(), String> {
    use crate::drive::{DiskImage, DiskKind, DrivePart, DrivePosition};
    let node = node.filter(|v| !v.is_null());
    let b = &mut m.drive_b;
    let Some(node) = node else {
        if b.part() != DrivePart::default_for(DrivePosition::B) || b.disk.is_some() {
            b.detach_disk();
            b.restore_part(&DrivePart::default_for(DrivePosition::B))?;
        }
        return Ok(());
    };
    let was_powered = b.powered();
    b.detach_disk();
    // Spec 872 — the board first: the medium must fit it.
    b.force_board(node_board_type(node.get("drivePart")));
    if let Some(d) = node.get("disk").filter(|v| !v.is_null()) {
        let bytes = d.get("bytes").and_then(ta_u8_decode).ok_or("restore driveB: disk without bytes")?;
        let kind = d.get("kind").and_then(|k| k.as_str()).and_then(DiskKind::from_name).unwrap_or(DiskKind::D64);
        b.attach_disk(DiskImage {
            kind,
            bytes,
            backing_path: d.get("backingPath").and_then(|p| p.as_str()).map(str::to_string),
            read_only: d.get("readOnly").and_then(|r| r.as_bool()).unwrap_or(false),
        });
    }
    if let Some(blob) = node.get("drive1541").and_then(ta_u8_decode) {
        crate::drive_snapshot::restore_drive1541(b, &blob)?;
    }
    if let Some(overlay) = node.get("driveDiskImage").and_then(ta_u8_decode) {
        crate::drive_snapshot::restore_drive_disk_image(b, &overlay)?;
    }
    let part = match node.get("drivePart") {
        Some(v) if !v.is_null() => serde_json::from_value::<DrivePart>(v.clone())
            .map_err(|e| format!("restore driveB.drivePart: {e}"))?,
        _ => DrivePart::default_for(DrivePosition::B),
    };
    b.restore_part(&part)?;
    // The ROM is not in a checkpoint (Spec 870 §9): the host gives it. A B that the
    // restore switches on had no power here, so the ROM it was given has not come into
    // force yet — the restore is its power-on for that purpose.
    if !was_powered && b.powered() {
        b.latch_rom();
    }
    Ok(())
}

/// Spec 872 / 924 — the board a `drivePart` node names (absent: a 1541).
fn node_board_type(part: Option<&serde_json::Value>) -> crate::drive::Board {
    use crate::drive::Board;
    match part.and_then(|p| p.get("boardType")).and_then(|t| t.as_u64()) {
        Some(1581) => Board::B1581,
        Some(1570) => Board::B1570,
        Some(1571) => Board::B1571,
        _ => Board::B1541,
    }
}

/// Spec 872 §6 — put each position's board type to what checkpoint `cp` holds, before
/// the host re-attaches the media it carries (a D81 fits only a 1581, a D71 only a 1571). A position whose
/// type changes is built fresh; a medium that does not fit is ejected. Idempotent;
/// `restore_runtime_checkpoint` runs it too.
pub fn prepare_drive_types(m: &mut Machine, cp: &serde_json::Value) {
    let a = node_board_type(cp.get("drivePart"));
    if m.drive8.board() != a {
        m.drive8.force_board(a);
    }
    let b = node_board_type(cp.get("driveB").and_then(|n| n.get("drivePart")));
    if m.drive_b.board() != b {
        m.drive_b.force_board(b);
    }
}

/// Spec 853 D6 — `{ kind, sizeKb, regs, ram }`, or Null with no device on the port.
fn expansion_node(m: &Machine, omit_ram: bool) -> serde_json::Value {
    use serde_json::json;
    if let Some(reu) = m.reu() {
        json!({
            "kind": "reu",
            "sizeKb": reu.size_kb(),
            "regs": reu.snapshot_registers().to_vec(),
            // Spec 854 D7 — a BORROWED store is in no snapshot either: those bytes are the
            // host's memory image, which persists them itself.
            "ram": if omit_ram || !reu.ram_is_owned() {
                serde_json::Value::Null
            } else {
                ta_u8(&reu.ram_slice(0, reu.ram_len()))
            },
        })
    } else if let Some(g) = m.georam() {
        json!({
            "kind": "georam",
            "sizeKb": g.size_kb(),
            "regs": [g.window(), g.bank()],
            "ram": if omit_ram || !g.ram_is_owned() {
                serde_json::Value::Null
            } else {
                ta_u8(&g.ram_slice(0, g.ram_len()))
            },
        })
    } else {
        serde_json::Value::Null
    }
}

/// Restore the full machine from a RuntimeCheckpoint payload tree. Order mirrors
/// the kernel restore (headless-machine-kernel.ts:1005-1084): RAM → CPU-port
/// (re-runs PLA banking) → CPU regs → CIA → SID → IEC → IRQ status → input →
/// literal VIC → VIC presentation. Returns the decoded drive1541 blob (if any) so
/// the caller (daemon, part 5) can hand it to the drive restore.
///
/// Returns Err on a malformed/incompatible payload (no partial restore).
pub fn restore_runtime_checkpoint(
    m: &mut Machine,
    cp: &serde_json::Value,
) -> Result<Option<Vec<u8>>, String> {
    let schema = cp.get("schemaVersion").and_then(|v| v.as_i64()).unwrap_or(-1);
    if schema != RUNTIME_CHECKPOINT_SCHEMA_VERSION {
        return Err(format!(
            "restore: unexpected checkpoint schemaVersion {schema} (want {RUNTIME_CHECKPOINT_SCHEMA_VERSION})"
        ));
    }

    // Spec 875 §8 — a host's controller: the checkpoint and the machine agree, or
    // nothing is touched.
    check_host_fdc(m, cp)?;

    // Spec 863 D6 — the checkpoint says which C64 it was. Put the machine back on that row
    // BEFORE any state is loaded (the D5 transplant run backwards: rewinding across a model
    // switch makes the machine what it was). A row that cannot run here, or a raster
    // position the row does not have, is refused here — before anything is overwritten.
    if let Some(model) = checkpoint_model(cp).map_err(|e| format!("restore: {e}"))? {
        let v = &cp["vic"];
        let line = v.get("raster_line").and_then(|x| x.as_i64()).unwrap_or(0);
        let cycle = v.get("raster_cycle").and_then(|x| x.as_i64()).unwrap_or(0);
        let t = model.timing;
        if line < 0 || cycle < 0 || line >= t.lines_per_frame as i64 || cycle >= t.cycles_per_line as i64 {
            return Err(format!(
                "restore: the VIC stands at line {line} cycle {} — {} has {} lines of {} cycles",
                cycle + 1,
                model.name,
                t.lines_per_frame,
                t.cycles_per_line
            ));
        }
        m.put_on_model(model).map_err(|e| format!("restore: {e}"))?;
    }

    // RAM + CPU port (recompute PLA memconfig).
    if let Some(node) = cp.get("ram") {
        restore_ram_ta(m, node);
    }
    if let Some(d) = cp.get("cpuPortDirection").and_then(|v| v.as_i64()) {
        m.port_dir = d as u8;
    }
    if let Some(d) = cp.get("cpuPortValue").and_then(|v| v.as_i64()) {
        m.port_data = d as u8;
    }
    let port = ((!m.port_dir | m.port_data) & 0x07) as usize;
    m.memconfig = m.memconfig_table[(port | 0x18) & 0x1f];

    // CPU.
    if let Some(c) = cp.get("cpu") {
        let cpu: CpuSnapshot =
            serde_json::from_value(c.clone()).map_err(|e| format!("restore cpu: {e}"))?;
        restore_cpu(m, &cpu);
    }

    // CIA1 / CIA2 — the whole ciacore context, or a converted v2 record (with a note).
    m.restore_notes.clear();
    if let Some(c) = cp.get("cia1") {
        let s: CiaSnapshot =
            serde_json::from_value(c.clone()).map_err(|e| format!("restore cia1: {e}"))?;
        if let Some(note) = restore_cia(&mut m.cia1, &s, "cia1") {
            m.restore_notes.push(note);
        }
    }
    if let Some(c) = cp.get("cia2") {
        let s: CiaSnapshot =
            serde_json::from_value(c.clone()).map_err(|e| format!("restore cia2: {e}"))?;
        if let Some(note) = restore_cia(&mut m.cia2, &s, "cia2") {
            m.restore_notes.push(note);
        }
    }

    // SID.
    if let Some(c) = cp.get("sid") {
        let s: SidSnapshot =
            serde_json::from_value(c.clone()).map_err(|e| format!("restore sid: {e}"))?;
        restore_sid(m, &s);
    }

    // IEC + IRQ status.
    if let Some(c) = cp.get("iec") {
        let s: IecSnapshot =
            serde_json::from_value(c.clone()).map_err(|e| format!("restore iec: {e}"))?;
        restore_iec(m, &s);
    }
    if let Some(c) = cp.get("cpuIntStatus") {
        let s: IntStatusSnapshot =
            serde_json::from_value(c.clone()).map_err(|e| format!("restore cpuIntStatus: {e}"))?;
        restore_int_status(m, &s);
    }

    // Keyboard (input).
    m.keyboard.release_keys();
    // Spec 901 — scheduled input is not part of a checkpoint: a restore drops the queue.
    m.keyboard.clear_schedule();
    if let Some(keys) = cp
        .get("keyboard")
        .and_then(|k| k.get("livePressed"))
        .and_then(|v| v.as_array())
    {
        for k in keys.iter().filter_map(|v| v.as_str()) {
            m.keyboard.key_down(k);
        }
    }
    // A RESTORE held at capture is not a fresh press now.
    m.keyboard.sync_restore_level(0);

    // Literal VIC + presentation.
    if let Some(c) = cp.get("vic") {
        let s: VicSnapshot =
            serde_json::from_value(c.clone()).map_err(|e| format!("restore vic: {e}"))?;
        restore_vic(m, &s)?;
    }
    if let Some(c) = cp.get("vicPresentation") {
        let s: VicPresentationSnapshot =
            serde_json::from_value(c.clone()).map_err(|e| format!("restore vicPresentation: {e}"))?;
        restore_vic_presentation(m, &s);
    }
    restore_vic_provenance(m, cp.get("vicProvenance"));
    restore_turbo(m, cp.get("turbo"))?;
    restore_glue(m, cp.get("glue"));
    // Spec 927 — a checkpoint without the node is a machine with Kawari off. The flash
    // image rides beside the node (`kawariFlash`); a checkpoint written before it did
    // keeps the machine's own (kawari/checkpoint.rs).
    m.kawari = match cp.get("kawari") {
        Some(n) if !n.is_null() => {
            let mut k = crate::kawari::restore_node(n)?;
            match cp.get("kawariFlash").and_then(ta_u8_decode).filter(|f| !f.is_empty()) {
                Some(img) => crate::kawari::restore_flash(&mut k, &img, m.kawari.as_deref()),
                None => crate::kawari::carry_flash(&mut k, m.kawari.as_deref()),
            }
            crate::kawari::restore_video(n, &mut m.vic)?;
            crate::kawari::carry_debug(&mut k, m.kawari.as_deref_mut());
            Some(Box::new(k))
        }
        _ => None,
    };
    m.kawari_attach();

    // Spec 868 §9 — the turbo divider is adopted at a PHI2 EDGE now, not at the next
    // instruction boundary, so a restored machine that only learns its speed from
    // `sync_turbo_from_vic` would run one PHI2 cycle at the wrong divider: that call sets
    // the PENDING value and `clk_inc` adopts it an edge later. The checkpoint carries
    // `$D031`, so put the CPU back at the speed that register names, in force
    // immediately — which is what the old model did implicitly by recomputing the divider
    // at every boundary. `cia_alarm_check_gate` is what catches this: a restored turbo
    // machine has to continue identically to one that ran straight through, and it is the
    // second time that gate has found the turbo state missing from a restore (the first
    // was `turbo_phase`, a defect since 851).
    if m.vic.speed_profile == crate::vic::SpeedProfile::U64 {
        let (index, stalls) = m.vic.u64_speed();
        let div = m.vic.u64_speed_table.cycles_per_phi2(index);
        m.c64_core.turbo_div = div;
        m.c64_core.pending_turbo_div = div;
        m.c64_core.turbo_badline = stalls;
    }

    // Sync the legacy shadow + machine clk (matches vsf load tail).
    m.sync_after_monitor();
    m.clk = m.c64_core.clk;

    // Spec 876 D6 — the POT lines, exactly; without a node (an older checkpoint, or the
    // default) nothing is set and the latch reads open from the restored clock on.
    match cp.get("pot") {
        Some(node) if !node.is_null() => m.pot.restore(node)?,
        _ => m.pot.reset_to_default(m.c64_core.clk),
    }

    // Drive restore (part 4): the `drive1541` core blob (DRIVE8/DRIVECPU0/VIA1/VIA2)
    // then the `driveDiskImage` GCRIMAGE0 overlay. The caller (daemon) has already
    // re-attached the embedded disk before this point — the image as written
    // (`Drive1541::disk_as_written` at the capture), so it is also the write-back
    // image a later persist writes — and the drive's GCR baseline is present;
    // `restore_drive_disk_image` overlays the head/rotation-exact GCR (§6.1
    // mutable-wins). A null/absent drive blob leaves the drive at its baseline.
    prepare_drive_types(m, cp);
    let drive_blob = cp.get("drive1541").and_then(ta_u8_decode);
    if let Some(ref blob) = drive_blob {
        crate::drive_snapshot::restore_drive1541(&mut m.drive8, blob)?;
    }
    if let Some(disk_blob) = cp.get("driveDiskImage").and_then(ta_u8_decode) {
        crate::drive_snapshot::restore_drive_disk_image(&mut m.drive8, &disk_blob)?;
    }
    // Spec 870 — the drive as a part. Absent (a checkpoint from before 870) means the
    // stock drive, NOT "keep whatever the live machine had": a restore is the state it
    // names. The IEC core's device map follows, without touching the lines the `iec`
    // node just restored — they were captured with that map in force.
    let part = match cp.get("drivePart") {
        Some(v) if !v.is_null() => serde_json::from_value::<crate::drive::DrivePart>(v.clone())
            .map_err(|e| format!("restore drivePart: {e}"))?,
        _ => crate::drive::DrivePart::default(),
    };
    m.drive8.restore_part(&part)?;
    // Spec 871 — position B, then the device map for both.
    restore_drive_b(m, cp.get("driveB"))?;
    // Spec 875 — the host's controllers in the 1581s.
    restore_host_fdc(m, cp)?;
    // Spec 873 — the folder devices; Spec 874 — the host's devices; then the device
    // map for drives and devices.
    restore_folders(m, cp.get("folders"))?;
    let host_node = cp.get("iecDevices");
    let (rebase, uncovered) = restore_host_devices(m, host_node)?;
    let units = m.iec_devices.slots();
    let (slot, slot_b) = crate::drive::pair_bus_slots(&m.drive8, &m.drive_b);
    // A node that lists a device, or a live host device, can leave the `iec` node's
    // pull in a slot nobody stands in now: re-adopt then, which releases it.
    let hosts = host_node.is_some_and(|v| !v.is_null()) || m.iec_devices.iter().any(|s| !is_folder(s));
    if hosts || m.iec.drive_slot != slot || m.iec.drive_slot_b != slot_b || m.iec.device_slots != units {
        m.iec.device_slots = units;
        m.iec.adopt_drive_slots(slot, slot_b);
        if slot.is_none() && slot_b.is_none() && units == 0 {
            // Conf0 reads the C64's own lines from `iec_fast_1541`, which no checkpoint
            // carries: seed it from the restored CIA2 port A, as a `$DD00` write would.
            let pa = m.cia2.pa_out();
            m.iec.iecbus_cpu_write_conf0(!pa, 0);
        }
    }
    // Spec 874 §8 — an uncovered device keeps its live state: it is told the restored
    // clock and lines, and its live pull (not the one the checkpoint's `iec` node wrote)
    // goes into its slot. One fold.
    if !rebase.is_empty() {
        let clk = m.c64_core.clk;
        for &slot in &rebase {
            let lines = crate::iec_device::lines_without(&m.iec, slot as usize);
            if let Some(d) = m.iec_devices.get_mut(slot) {
                d.rebase(clk, lines);
                m.iec.iecbus.drv_bus[slot as usize] = d.outputs().slot_byte();
            }
        }
        m.iec.iec_update_ports();
    }
    m.iec_devices.set_uncovered(uncovered);

    // Re-anchor the drive's C64-clock catch-up reference to the restored anchor
    // instant (= the restored C64 clk). `drive_c64_ref` is the monotonic C64 clock
    // the drive was last advanced up to; the next push-flush catch-up advances the
    // drive by `clk - drive_c64_ref`. It is a Machine-level field (NOT part of the
    // drive blob — the blob carries the drive CPU's own `stop_clk`/`cycle_accum`),
    // so a restore that left it at its STALE pre-restore value made the first
    // post-restore catch-up feed the drive the wrong number of cycles — a
    // non-deterministic drive replay (restore A + run N twice landed the drive 6502
    // at a different PC each time, ±a few cycles from the fixed-point sync_accum
    // phase). VICE/TS keep this reference inside the drive CPU (`cpu->last_clk` in
    // the DRIVECPU CLOCK chunk) so it re-anchors implicitly; TRX64's split needs
    // this explicit re-anchor. Set it to the restored C64 clk so the drive resumes
    // exactly where it was captured. (Spec 761 §5.3 deterministic-replay.)
    m.drive_c64_ref = m.c64_core.clk;

    // Cartridge restore (Spec 714.5 / formats-state-2): recreate the mapper from the
    // captured original `.crt` bytes, then overlay the mutable flash image — mirroring
    // c64re's restoreMediaCheckpoint(cp.media, cp.cartBytes, cp.cartFlash)
    // (headless-machine-kernel.ts:1071/1126-1134). `cartBytes` null ⇒ no cartridge was
    // attached → detach (matches the TS `attachCartridge(undefined)` branch). The
    // parsed cart name comes from the `.crt` header; the placeholder path is only the
    // empty-name fallback (parse_crt name handling).
    match cp.get("cartBytes").and_then(ta_u8_decode) {
        Some(cart_bytes) if !cart_bytes.is_empty() => {
            // A raw `.bin` carries no type in-band: `cartType` names it. A checkpoint from
            // before that field has a name only for a freezer cartridge, by its continuation:
            // the bytes are an Action Replay's and only that reads them right.
            let freezer_bin = !crate::cart::is_crt(&cart_bytes)
                && cp.get("cartState").is_some_and(|cs| cs.get("freezerState").is_some_and(|f| !f.is_null()));
            let named = cp.get("cartType").and_then(|v| v.as_str());
            let ty = if let Some(name) = named {
                crate::cart::resolve_cart_type(name).map_err(|e| format!("restore cart: {e}"))?
            } else if freezer_bin {
                crate::cart::CartType::Forced(crate::cart::MapperType::ActionReplay)
            } else {
                crate::cart::CartType::Auto
            };
            m.attach_cart_typed(&cart_bytes, "snapshot.crt", ty)
                .map_err(|e| format!("restore cart: {e:?}"))?;
            // Overlay the mutable writable image (flash low+high) when captured. This
            // restores the flash DATA array (Spec 714.5); the flash COMMAND-FSM +
            // bank/register/jumper/IO2-RAM come from `cartState` below.
            if let Some(flash) = cp.get("cartFlash").and_then(ta_u8_decode) {
                if !flash.is_empty() {
                    if let Some(cart) = m.cartridge.as_mut() {
                        cart.set_writable_image(&flash);
                    }
                }
            }
            // Spec 792.1 — re-arm the mapper continuation (bank/control-register/
            // jumper/IO2-RAM/flash-FSM) so a banked cart resumes at its captured bank,
            // not bank 0. AFTER attach + the flash-DATA overlay (mirrors the VSF EF
            // restore, vsf.rs:944-955). Null/absent ⇒ a pre-792 `.c64re`: leave the
            // freshly-attached mapper at its boot state (707 back-compat).
            match cp.get("cartState") {
                Some(cs) if !cs.is_null() => {
                    let snap: CartStateSnapshot = serde_json::from_value(cs.clone())
                        .map_err(|e| format!("restore cartState: {e}"))?;
                    if let Some(cart) = m.cartridge.as_mut() {
                        restore_cart_state(cart, &snap);
                    }
                    // The restored register/jumper change EXROM/GAME (the attach ran
                    // with register_02 = 0) → recompute the live memconfig from the
                    // restored cart lines (mirrors vsf.rs:959).
                    m.memconfig = m.memconfig_table[m.pla_index()];
                }
                _ => {}
            }
        }
        _ => {
            // No cartridge in the checkpoint → ensure none is attached.
            m.detach_cart();
        }
    }

    // Spec 853 D6/D7 — the expansion device.
    //
    // NOTE what this deliberately does NOT do: copy the cartridge's `_ => detach` above.
    // An absent node means the checkpoint knows nothing about the port, not that the port
    // is empty — a pre-853 `.c64re`, or a ring entry. Ejecting a device because a
    // checkpoint predates it is the bug that comment warns about, one device along.
    match cp.get("expansion") {
        Some(node) if !node.is_null() => {
            let kind = node.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            let size_kb = node.get("sizeKb").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let regs: Vec<u8> = node
                .get("regs")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_u64()).map(|x| x as u8).collect())
                .unwrap_or_default();
            // Bring the right device back if it is not already there.
            match kind {
                "reu" => {
                    if m.reu().map(|r| r.size_kb()) != Some(size_kb) {
                        m.attach_reu(size_kb);
                    }
                    if let Some(reu) = m.reu_mut() {
                        reu.restore_registers(&regs);
                    }
                }
                "georam" => {
                    if m.georam().map(|g| g.size_kb()) != Some(size_kb) {
                        m.attach_georam(size_kb);
                    }
                    if let Some(g) = m.georam_mut() {
                        g.restore_registers(*regs.first().unwrap_or(&0), *regs.get(1).unwrap_or(&0));
                    }
                }
                _ => {}
            }
            // The RAM rides a dump and never the ring. `ram: null` is a ring entry: the
            // registers came back and the RAM did not, so the machine is half restored
            // and says so rather than looking clean (bug 792's lesson).
            match node.get("ram").and_then(ta_u8_decode) {
                Some(bytes) if !bytes.is_empty() => {
                    if let Some(reu) = m.reu_mut() {
                        reu.write_ram(0, &bytes);
                    } else if let Some(g) = m.georam_mut() {
                        g.write_ram(0, &bytes);
                    }
                    m.set_expansion_ram_uncovered(false);
                }
                _ => m.set_expansion_ram_uncovered(true),
            }
        }
        // No node at all: leave whatever is on the port exactly as it is. If something is
        // there, this restore did not cover its RAM either.
        _ => {
            let has = m.expansion_has_ram();
            m.set_expansion_ram_uncovered(has);
        }
    }

    // Spec 852 D7 — the UCI block is in no checkpoint: its other half is the firmware's
    // state in the host, and restoring one half gives a handshake neither side
    // remembers. Every restore puts it back to power-on (disabled).
    m.reset_uci_to_power_on();

    // Hand back the decoded `drive1541` blob for the caller's logging/diagnostics.
    Ok(drive_blob)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_checkpoint_roundtrip() {
        let mut m = Machine::new();
        // Seed a recognizable state across every chip.
        m.c64_core.reg_pc = 0xc000;
        m.c64_core.reg_a = 0x42;
        m.c64_core.clk = 1_234_567;
        m.ram[0x0400] = 0x08;
        m.io_shadow[0x0800] = 0x0e; // colour RAM ($D800, I/O in) — captured via read_color_ram
        m.ram[0xd800] = 0x03; // RAM under I/O ($D800, I/O out) — a DISTINCT store, captured by the 64K RAM blob
        m.port_dir = 0x2f;
        m.port_data = 0x17;
        m.cia1.c_cia[crate::ciacore::CIA_SDR] = 0x11;
        m.cia1.irqflags = 0x81;
        m.cia2.c_cia[0] = 0x3f;
        m.sid_regs[0x18] = 0x0f;
        m.iec.iecbus.cpu_bus = 0x55;
        m.vic.regs[0x11] = 0x1b;
        m.vic.raster_line = 100;
        m.c64_int.nirq = 1;
        m.c64_int.pending_int = [0, 0x02, 0, 0, 0];
        m.keyboard.key_down("A");

        let cp = capture_runtime_checkpoint(&m, "/tmp/x.g64", "g64", None, None, None, None);
        // Spot-check the tree shape (field names match c64re).
        assert_eq!(cp["schemaVersion"], 1);
        assert_eq!(cp["atInstructionBoundary"], true);
        assert_eq!(cp["cpu"]["pc"], 0xc000);
        assert_eq!(cp["cpuPortValue"], 0x17);
        assert_eq!(cp["cia1"]["v"], 3);
        assert_eq!(cp["sid"]["v"], 2);
        assert_eq!(cp["iec"]["cpu_bus"], 0x55);
        assert_eq!(cp["vic"]["raster_line"], 100);
        assert_eq!(cp["media"]["diskPath"], "/tmp/x.g64");
        assert_eq!(cp["drive1541"], serde_json::Value::Null);
        assert!(cp["alarmsMaincpu"].as_array().unwrap().is_empty());
        assert_eq!(cp["keyboard"]["livePressed"][0], "A");

        // Round-trip through a fresh machine.
        let mut m2 = Machine::new();
        let blob = restore_runtime_checkpoint(&mut m2, &cp).expect("restore");
        assert!(blob.is_none());
        assert_eq!(m2.c64_core.reg_pc, 0xc000);
        assert_eq!(m2.c64_core.reg_a, 0x42);
        assert_eq!(m2.c64_core.clk, 1_234_567);
        assert_eq!(m2.ram[0x0400], 0x08);
        // The two $D800 stores restore INDEPENDENTLY to their OWN captured value — $01 selects
        // which the CPU sees at read time. RAM-under-I/O comes from the 64K blob; colour RAM
        // from the color_ram field. Restore must NOT clobber one with the other.
        assert_eq!(m2.ram[0xd800] & 0x0f, 0x03); // RAM under I/O (blob), unclobbered
        assert_eq!(m2.io_shadow[0x0800] & 0x0f, 0x0e); // colour RAM (field)
        assert_eq!(m2.port_dir, 0x2f);
        assert_eq!(m2.port_data, 0x17);
        assert_eq!(m2.cia1.c_cia[crate::ciacore::CIA_SDR], 0x11);
        assert_eq!(m2.cia1.irqflags, 0x81);
        assert_eq!(m2.cia2.c_cia[0], 0x3f);
        assert_eq!(m2.sid_regs[0x18], 0x0f);
        assert_eq!(m2.iec.iecbus.cpu_bus, 0x55);
        assert_eq!(m2.vic.regs[0x11], 0x1b);
        assert_eq!(m2.vic.raster_line, 100);
        assert_eq!(m2.c64_int.pending_int[1], 0x02);
        assert_eq!(m2.keyboard.pressed_keys(), vec!["A".to_string()]);
    }

    #[test]
    fn full_checkpoint_through_container() {
        // The full path: capture → write_native_snapshot → read_native_snapshot →
        // restore. This proves the structured checkpoint survives the .c64re
        // binary container (gzip + sha + `$ta` codec) intact.
        use crate::native_snapshot::{
            read_native_snapshot, write_native_snapshot, WriteNativeSnapshotArgs,
        };
        let mut m = Machine::new();
        m.c64_core.reg_pc = 0xabcd;
        m.ram[0x2000] = 0x99;
        m.vic.raster_line = 55;

        let cp = capture_runtime_checkpoint(&m, "", "", None, None, None, None);
        let bytes = write_native_snapshot(WriteNativeSnapshotArgs {
            checkpoint: cp,
            schema_version: 1,
            media: vec![],
            runtime_version: "trx64/1".into(),
            machine_model: "c64-pal".into(),
            provenance: None,
            pc: 0xabcd,
            cycle: m.c64_core.clk as i64,
        });
        let r = read_native_snapshot(&bytes).expect("read");
        let mut m2 = Machine::new();
        restore_runtime_checkpoint(&mut m2, &r.checkpoint).expect("restore");
        assert_eq!(m2.c64_core.reg_pc, 0xabcd);
        assert_eq!(m2.ram[0x2000], 0x99);
        assert_eq!(m2.vic.raster_line, 55);
    }

    #[test]
    fn drive_blob_through_container_roundtrip() {
        // Part 4 — the `drive1541` + `driveDiskImage` blobs survive the full
        // `.c64re` container. Seed recognizable drive state (CPU regs, RAM, rotation
        // head, a GCR track byte), capture both blobs, run through the container,
        // restore, and assert the drive resumed (no drive_snapshot_read corruption).
        use crate::drive::{DiskImage, DiskKind};
        use crate::gcr::{GcrImage, GcrTrack};
        use crate::native_snapshot::{
            read_native_snapshot, write_native_snapshot, WriteNativeSnapshotArgs,
        };

        let mut m = Machine::new();
        // Seed drive CPU + RAM.
        m.drive8.core.reg_pc = 0xf2b0;
        m.drive8.core.reg_a = 0x37;
        m.drive8.core.reg_sp = 0xf8;
        m.drive8.core.clk = 9_876_543;
        m.drive8.drive_ram_write(0x0050, 0x5a);
        m.drive8.drive_ram_write(0x07ff, 0xa5);

        // Attach a GCR image directly (no boot needed) + seed a head + track byte.
        let mut tracks: Vec<GcrTrack> = (0..84)
            .map(|_| GcrTrack { data: vec![0u8; 7000], size: 7000 })
            .collect();
        // Track 18 (half-track 36 → slot 34) gets a marker byte.
        tracks[34].data[100] = 0xc9;
        m.drive8.rotation.image = Some(GcrImage { tracks });
        m.drive8.rotation.gcr_image_loaded = 1;
        m.drive8.rotation.complicated_image_loaded = 1;
        m.drive8.rotation.current_half_track = 36;
        m.drive8.rotation.gcr_current_track_size = 7000;
        m.drive8.rotation.gcr_head_offset = 1234;
        // At an instruction boundary the rotation clock tracks the drive clock, so
        // the VIA undump's rotate_disk advances 0 bits (no head drift on restore).
        m.drive8.rotation.rotation_last_clk = m.drive8.core.clk;
        m.drive8.disk = Some(DiskImage {
            kind: DiskKind::D64,
            bytes: vec![0u8; 174848],
            backing_path: None,
            read_only: false,
        });

        // Capture both drive blobs + the full checkpoint.
        let drive1541 = crate::drive_snapshot::capture_drive1541(&mut m.drive8);
        let disk_blob = crate::drive_snapshot::capture_drive_disk_image(&m.drive8);
        assert!(disk_blob.is_some(), "GCRIMAGE0 blob present");
        let cp = capture_runtime_checkpoint(
            &m,
            "/tmp/d.d64",
            "d64",
            Some(&drive1541),
            disk_blob.as_deref(),
            None,
            None,
        );
        assert_ne!(cp["drive1541"], serde_json::Value::Null);
        assert_ne!(cp["driveDiskImage"], serde_json::Value::Null);

        let bytes = write_native_snapshot(WriteNativeSnapshotArgs {
            checkpoint: cp,
            schema_version: 1,
            media: vec![],
            runtime_version: "trx64/1".into(),
            machine_model: "c64-pal".into(),
            provenance: None,
            pc: 0,
            cycle: 0,
        });
        let r = read_native_snapshot(&bytes).expect("read container");

        // Restore into a fresh machine WITH a baseline disk attached (daemon order:
        // the embedded media is re-attached before restore_runtime_checkpoint).
        let mut m2 = Machine::new();
        m2.drive8.attach_disk(DiskImage {
            kind: DiskKind::D64,
            bytes: vec![0u8; 174848],
            backing_path: None,
            read_only: false,
        });
        restore_runtime_checkpoint(&mut m2, &r.checkpoint).expect("restore");

        // The drive resumed: CPU + RAM + head + the mutable GCR byte survived.
        assert_eq!(m2.drive8.core.reg_pc, 0xf2b0, "drive PC");
        assert_eq!(m2.drive8.core.reg_a, 0x37, "drive A");
        assert_eq!(m2.drive8.core.reg_sp, 0xf8, "drive SP");
        assert_eq!(m2.drive8.core.clk, 9_876_543, "drive CLK");
        assert_eq!(m2.drive8.drive_ram_read(0x0050), 0x5a, "drive RAM $50");
        assert_eq!(m2.drive8.drive_ram_read(0x07ff), 0xa5, "drive RAM $7ff");
        assert_eq!(m2.drive8.rotation.current_half_track, 36, "head half-track");
        assert_eq!(m2.drive8.rotation.gcr_head_offset, 1234, "GCR head offset");
        assert_eq!(
            m2.drive8.rotation.image.as_ref().unwrap().tracks[34].data[100],
            0xc9,
            "mutable GCR track byte survived the round-trip"
        );
    }

    #[test]
    fn cia_roundtrip_is_the_whole_context() {
        let mut m = Machine::new();
        // Run a timer with its interrupt enabled, and stop mid-way through the IFR line.
        m.write_full(0x0001, 0x35);
        for (a, v) in [(0xdc0d, 0x7f), (0xdc0d, 0x81), (0xdc04, 0x40), (0xdc05, 0x00), (0xdc0e, 0x11)] {
            m.write_full(a, v);
        }
        m.cia1.ifr_delay = 0x0110;
        m.cia1.shifter = 0x1a5;
        let snap = capture_cia(&m.cia1);
        assert_eq!(snap.v, 3);
        let mut m2 = Machine::new();
        assert_eq!(restore_cia(&mut m2.cia1, &snap, "cia1"), None);
        assert_eq!(serde_json::to_value(capture_cia(&m2.cia1)).unwrap(), serde_json::to_value(&snap).unwrap());
        assert_eq!(m2.cia1.alarm_clocks(), m.cia1.alarm_clocks());
        assert_eq!(m2.cia1.next_alarm_clk(), m.cia1.next_alarm_clk());
    }

    /// A v2 node (the distilled CIA) converts: registers, timers, the mask, the flags
    /// and the line level, with a note.
    #[test]
    fn a_v2_cia_record_converts_with_a_note() {
        let mut v2 = serde_json::to_value(capture_cia(&Machine::new().cia1)).unwrap();
        let o = v2.as_object_mut().unwrap();
        for k in ["write_offset", "power_freq", "ticks_per_sec", "ta_alarmclk", "tb_alarmclk", "enabled", "alarms"] {
            o.remove(k);
        }
        o.insert("v".into(), 2.into());
        let mut c = vec![0i64; 16];
        c[CIA_ICR] = 0x01; // the mask, where v2 kept it
        c[14] = 0x11;
        o.insert("c_cia".into(), serde_json::json!(c));
        o.insert("irqflags".into(), 1.into());
        o.insert("irq_enabled".into(), 1.into());
        o.insert("ta_state".into(), 0x0863.into());
        o.insert("ta_latch".into(), 0x4000.into());
        o.insert("ta_cnt".into(), 0x2000.into());
        o.insert("ta_clk".into(), 500.into());
        o.insert("read_clk".into(), 500.into());
        let s: CiaSnapshot = serde_json::from_value(v2).unwrap();
        let mut m = Machine::new();
        let note = restore_cia(&mut m.cia1, &s, "cia1").expect("a note");
        assert!(note.contains("converted"), "{note}");
        assert_eq!(m.cia1.c_cia[CIA_ICR], 0x01);
        assert_eq!(m.cia1.irqflags, 0x81, "TA and IR: the old level was up");
        assert!(m.cia1.irq_enabled);
        assert_eq!((m.cia1.ta.latch, m.cia1.ta.cnt, m.cia1.ta.clk), (0x4000, 0x2000, 500));
        assert_eq!(m.cia1.ta_alarmclk, m.cia1.ta.predict_alarm());
        assert!(m.cia1.alarm_clocks().ta.is_some(), "the running timer has its alarm back");
    }

    /// A whole checkpoint written before Spec 888 (both CIA nodes v2) restores, converted,
    /// and says so in `restore_notes`; a current one leaves the notes empty.
    #[test]
    fn an_old_checkpoint_says_its_cias_were_converted() {
        let m = Machine::new();
        let mut cp = capture_runtime_checkpoint(&m, "", "", None, None, None, None);
        let mut m2 = Machine::new();
        restore_runtime_checkpoint(&mut m2, &cp).expect("restore");
        assert!(m2.restore_notes.is_empty(), "{:?}", m2.restore_notes);
        for k in ["cia1", "cia2"] {
            let o = cp[k].as_object_mut().unwrap();
            for f in ["write_offset", "power_freq", "ticks_per_sec", "ta_alarmclk", "tb_alarmclk", "enabled", "alarms"] {
                o.remove(f);
            }
            o.insert("v".into(), 2.into());
        }
        restore_runtime_checkpoint(&mut m2, &cp).expect("restore v2");
        assert_eq!(m2.restore_notes.len(), 2, "{:?}", m2.restore_notes);
        assert!(m2.restore_notes[0].starts_with("cia1: converted"), "{:?}", m2.restore_notes);
        assert!(m2.restore_notes[1].starts_with("cia2: converted"), "{:?}", m2.restore_notes);
    }

    #[test]
    fn sid_roundtrip_regs_and_voices() {
        let mut m = Machine::new();
        m.sid_regs[0] = 0xaa;
        m.sid_regs[31] = 0x55;
        // Write a voice control byte through the engine so voice state changes.
        m.sid.write(0x04, 0x21, &m.sid_regs.clone()); // gate + sawtooth on V1
        let snap = capture_sid(&m);
        assert_eq!(snap.v, 2);
        assert_eq!(snap.regs.len(), 32);
        assert_eq!(snap.regs[0], 0xaa);
        assert_eq!(snap.voices.len(), 3);

        let mut m2 = Machine::new();
        restore_sid(&mut m2, &snap);
        assert_eq!(m2.sid_regs[0], 0xaa);
        assert_eq!(m2.sid_regs[31], 0x55);
        // voice fields round-trip
        let v0_orig = capture_sid(&m).voices[0].clone_via_serde();
        let v0_rest = capture_sid(&m2).voices[0].clone_via_serde();
        assert_eq!(v0_orig, v0_rest);
    }

    #[test]
    fn cpu_roundtrip() {
        let mut m = Machine::new();
        m.c64_core.reg_pc = 0xc123;
        m.c64_core.reg_a = 0x42;
        m.c64_core.reg_x = 0x10;
        m.c64_core.reg_y = 0x20;
        m.c64_core.reg_sp = 0xf0;
        m.c64_core.clk = 555_000;
        let flags = m.c64_core.status();

        let snap = capture_cpu(&m);
        assert_eq!(snap.pc, 0xc123);
        assert_eq!(snap.a, 0x42);
        assert_eq!(snap.flags, flags as i64);
        assert_eq!(snap.cycles, 555_000);

        let mut m2 = Machine::new();
        restore_cpu(&mut m2, &snap);
        assert_eq!(m2.c64_core.reg_pc, 0xc123);
        assert_eq!(m2.c64_core.reg_a, 0x42);
        assert_eq!(m2.cpu6510.reg_pc, 0xc123, "cpu6510 mirror");
        assert_eq!(m2.c64_core.clk, 555_000);
    }

    #[test]
    fn the_jam_is_restored_as_cpu_state() {
        // Taken before the JAM: a restore from a jammed machine runs again.
        let clean = capture_cpu(&Machine::new());
        assert_eq!(clean.jammed, None, "not written for a running CPU");
        let mut m = Machine::new();
        m.c64_core.is_jammed = true;
        m.cpu6510.set_jammed(true);
        restore_cpu(&mut m, &clean);
        assert!(!m.c64_core.is_jammed && !m.cpu6510.is_jammed());

        // Taken jammed: the restore is jammed again, on both cores.
        let mut j = Machine::new();
        j.c64_core.is_jammed = true;
        let snap = capture_cpu(&j);
        assert_eq!(snap.jammed, Some(true));
        let mut m2 = Machine::new();
        restore_cpu(&mut m2, &snap);
        assert!(m2.c64_core.is_jammed && m2.cpu6510.is_jammed());
    }

    #[test]
    fn iec_roundtrip() {
        let mut m = Machine::new();
        m.iec.iecbus.cpu_bus = 0x55;
        m.iec.iecbus.cpu_port = 0xaa;
        m.iec.iecbus.drv_port = 0x85;
        m.iec.iec_old_atn = 0x10;
        m.iec.iecbus.drv_bus[8] = 0xc0;
        m.iec.iecbus.drv_data[8] = 0x10;

        let snap = capture_iec(&m);
        assert_eq!(snap.cpu_bus, 0x55);
        assert_eq!(snap.drv_bus.len(), 16);
        assert_eq!(snap.drv_bus[8], 0xc0);

        let mut m2 = Machine::new();
        restore_iec(&mut m2, &snap);
        assert_eq!(m2.iec.iecbus.cpu_bus, 0x55);
        assert_eq!(m2.iec.iecbus.cpu_port, 0xaa);
        assert_eq!(m2.iec.iec_old_atn, 0x10);
        assert_eq!(m2.iec.iecbus.drv_bus[8], 0xc0);
        assert_eq!(m2.iec.iecbus.drv_data[8], 0x10);
    }

    #[test]
    fn int_status_roundtrip_by_name() {
        let mut m = Machine::new();
        m.c64_int.pending_int = [0, 0x02, 0, 0, 0]; // CIA1 IRQ asserted
        m.c64_int.nirq = 1;
        m.c64_int.irq_delay_cycles = 3;
        m.c64_int.global_pending_int = 0x42;

        let snap = capture_int_status(&m);
        assert_eq!(snap.int_names, vec!["vic-irq", "CIA1", "CIA2", "restore-nmi", "expansion"]);
        assert_eq!(snap.pending_int, vec![0, 0x02, 0, 0, 0]);
        assert_eq!(snap.nirq, 1);

        // Simulate a c64re dump with a DIFFERENT source order.
        let mut reordered = snap.clone();
        reordered.int_names = vec!["CIA1".into(), "vic-irq".into()];
        reordered.pending_int = vec![0x02, 0x00];
        let mut m2 = Machine::new();
        restore_int_status(&mut m2, &reordered);
        assert_eq!(m2.c64_int.pending_int[1], 0x02, "CIA1 lands in slot 1 by name");
        assert_eq!(m2.c64_int.pending_int[0], 0x00, "vic slot stays 0");
    }

    #[test]
    fn vic_roundtrip() {
        let mut m = Machine::new();
        m.vic.regs[0x11] = 0x1b;
        m.vic.regs[0x18] = 0x14;
        m.vic.raster_line = 137;
        m.vic.raster_cycle = 22;
        m.vic.raster_irq_line = 200;
        m.vic.vc = 0x123;
        m.vic.sprite[3].pointer = 0xab;
        m.vic.sprite[3].x = 0x1ff;
        m.vic.cregs[0x20] = 0x0e;
        m.vic.sbuf_reg[2] = 0xdeadbeef;
        m.vic.dbuf_line = 5;
        m.vic.dbuf[5 * crate::render::FB_W + 10] = 0x07;
        m.io_shadow[0x0800] = 0x0a; // colour RAM cell 0 (io_shadow) — restore_vic restores THIS store, not RAM-under-I/O

        let snap = capture_vic(&m);
        assert_eq!(snap.regs.len(), 0x40);
        assert_eq!(snap.regs[0x11], 0x1b);
        assert_eq!(snap.raster_line, 137);
        assert_eq!(snap.vc, 0x123);
        assert_eq!(snap.sprite.len(), 8);
        assert_eq!(snap.sprite[3].pointer, 0xab);
        assert_eq!(snap.color_ram.len(), 0x400);
        assert_eq!(snap.color_ram[0], 0x0a);
        assert_eq!(snap.dbuf.len(), crate::render::FB_W as usize);
        assert_eq!(snap.dbuf[10], 0x07);

        let mut m2 = Machine::new();
        m2.vic.dbuf_line = 5; // restore writes the draw-line into the current row
        restore_vic(&mut m2, &snap).unwrap();
        assert_eq!(m2.vic.regs[0x11], 0x1b);
        assert_eq!(m2.vic.raster_line, 137);
        assert_eq!(m2.vic.raster_cycle, 22);
        assert_eq!(m2.vic.vc, 0x123);
        assert_eq!(m2.vic.sprite[3].pointer, 0xab);
        assert_eq!(m2.vic.sprite[3].x, 0x1ff);
        assert_eq!(m2.vic.cregs[0x20], 0x0e);
        assert_eq!(m2.vic.sbuf_reg[2], 0xdeadbeef);
        assert_eq!(m2.io_shadow[0x0800] & 0x0f, 0x0a); // restore_vic restores the colour RAM (io_shadow); RAM-under-I/O is the RAM-restore's job
        assert_eq!(m2.vic.dbuf[5 * crate::render::FB_W + 10], 0x07);
    }

    #[test]
    fn vic_presentation_roundtrip() {
        let mut m = Machine::new();
        m.vic.dbuf[100] = 0x05;
        m.vic.displayed[200] = 0x0b;
        m.vic.dbuf_line = 42;
        m.vic.ba_low_flag = true;
        m.vic.frame = 7;
        let snap = capture_vic_presentation(&m);

        let mut m2 = Machine::new();
        restore_vic_presentation(&mut m2, &snap);
        assert_eq!(m2.vic.dbuf[100], 0x05);
        assert_eq!(m2.vic.displayed[200], 0x0b);
        assert_eq!(m2.vic.dbuf_line, 42);
        assert!(m2.vic.ba_low_flag);
        assert_eq!(m2.vic.frame, 7);
    }

    /// Spec 807 G1 — the persist path is untouched. `omit_framebuffer = false` (which
    /// is what `capture_runtime_checkpoint` and every dump/vsf caller pass) must
    /// produce EXACTLY the tree it produced before the flag existed: same fields, same
    /// order, same framebuffer bytes. The flag may only ever subtract, and only from
    /// the two fields it names.
    #[test]
    fn omit_framebuffer_subtracts_exactly_two_fields_and_nothing_else() {
        let mut m = Machine::new();
        m.vic.dbuf[100] = 0x05;
        m.vic.displayed[200] = 0x0b;
        m.ram[0x2000] = 0x42;

        let full = capture_runtime_checkpoint(&m, "/x.d64", "d64", None, None, None, None);
        let full_opt =
            capture_runtime_checkpoint_opts(&m, "/x.d64", "d64", None, None, None, None, false);
        // The default wrapper and an explicit `false` are the same tree.
        assert_eq!(full, full_opt, "omit_framebuffer=false changed the tree");
        // And it really carries the framebuffers.
        assert!(
            !full["vicPresentation"]["literalPortFb"].is_null(),
            "the persist path must still encode literalPortFb"
        );

        let lean =
            capture_runtime_checkpoint_opts(&m, "/x.d64", "d64", None, None, None, None, true);
        // Same top-level shape — no field appeared or vanished.
        assert_eq!(
            full.as_object().unwrap().keys().collect::<Vec<_>>(),
            lean.as_object().unwrap().keys().collect::<Vec<_>>(),
            "omit_framebuffer changed the top-level field set"
        );
        // Every field EXCEPT vicPresentation is byte-identical.
        for (k, v) in full.as_object().unwrap() {
            if k == "vicPresentation" {
                continue;
            }
            assert_eq!(v, &lean[k], "omit_framebuffer altered `{k}`");
        }
        // Inside vicPresentation: exactly the two framebuffers went null, and the
        // three continuation scalars survived unchanged.
        assert!(lean["vicPresentation"]["literalPortFb"].is_null());
        assert!(lean["vicPresentation"]["literalPortFbStable"].is_null());
        for k in ["litLastRasterLine", "lastLitBaLow", "litStableFrameCount"] {
            assert_eq!(
                full["vicPresentation"][k], lean["vicPresentation"][k],
                "omit_framebuffer altered vicPresentation.{k}"
            );
        }
    }

    /// Spec 807 G1b — a framebuffer-less checkpoint still restores the machine, and
    /// the difference against a full one is CONFINED to the framebuffer.
    ///
    /// This is the pair that says what `omit_framebuffer` actually costs a restore.
    /// The full checkpoint brings the framebuffer back; the lean one does not, and
    /// the shadow ends up cleared rather than preserved. That is the documented deal
    /// (Spec 765 §8 / BUG-049: the framebuffer is a derivable shadow, regenerated by
    /// re-sim on scrub) — and it is NOT a change this spec introduced: the daemon's
    /// anchor path nulled both fields after capture long before 807, so every ring
    /// entry ever restored has been a lean one.
    #[test]
    fn lean_and_full_checkpoints_differ_only_in_the_framebuffer() {
        let mut m = Machine::new();
        m.vic.dbuf[100] = 0x05;
        m.vic.dbuf_line = 42;
        m.vic.ba_low_flag = true;
        m.vic.frame = 7;
        m.ram[0x2000] = 0x42;

        let full = capture_runtime_checkpoint(&m, "/x.d64", "d64", None, None, None, None);
        let lean =
            capture_runtime_checkpoint_opts(&m, "/x.d64", "d64", None, None, None, None, true);

        // Both restore the MACHINE identically — RAM and the presentation scalars.
        for (label, cp) in [("full", &full), ("lean", &lean)] {
            let mut m2 = Machine::new();
            restore_runtime_checkpoint(&mut m2, cp)
                .unwrap_or_else(|e| panic!("restore {label}: {e}"));
            assert_eq!(m2.ram[0x2000], 0x42, "{label}: RAM must come back");
            assert_eq!(m2.vic.dbuf_line, 42, "{label}: raster line");
            assert!(m2.vic.ba_low_flag, "{label}: ba_low");
            assert_eq!(m2.vic.frame, 7, "{label}: frame count");
        }

        // The one thing that differs: the framebuffer itself.
        let mut m_full = Machine::new();
        restore_runtime_checkpoint(&mut m_full, &full).expect("restore full");
        assert_eq!(
            m_full.vic.dbuf[100], 0x05,
            "the persist path must bring the framebuffer back"
        );

        let mut m_lean = Machine::new();
        restore_runtime_checkpoint(&mut m_lean, &lean).expect("restore lean");
        assert_ne!(
            m_lean.vic.dbuf[100], 0x05,
            "a lean checkpoint cannot carry framebuffer content — if this passes, the \
             flag is not actually omitting anything"
        );
    }

    #[test]
    fn ram_ta_roundtrip() {
        let mut m = Machine::new();
        m.ram[0x1000] = 0xde;
        m.ram[0xffff] = 0xad;
        let node = ram_ta(&m);
        let mut m2 = Machine::new();
        assert!(restore_ram_ta(&mut m2, &node));
        assert_eq!(m2.ram[0x1000], 0xde);
        assert_eq!(m2.ram[0xffff], 0xad);
    }

    /// Spec 792.1 — a banked EasyFlash cart's continuation (bank / register_02 /
    /// IO2 RAM) survives capture → restore. ROM-free (no boot): builds a synthetic
    /// EF CRT, drives the mapper into a non-zero bank, checkpoints, and restores into
    /// a fresh machine. Before the fix the restored cart resumed at bank 0.
    #[test]
    fn cart_state_roundtrip_easyflash_bank() {
        use crate::cart::BankInfo;

        // Minimal EF CRT (hw type 32) with two banks (distinct ROML fill).
        fn ef_crt() -> Vec<u8> {
            let mut v = Vec::new();
            v.extend_from_slice(b"C64 CARTRIDGE   ");
            v.extend_from_slice(&0x40u32.to_be_bytes());
            v.extend_from_slice(&0x0100u16.to_be_bytes());
            v.extend_from_slice(&32u16.to_be_bytes()); // EasyFlash
            v.push(1); // exrom
            v.push(0); // game
            v.extend_from_slice(&[0u8; 6]);
            v.extend_from_slice(&[0u8; 32]); // name
            for (bank, fill) in [(0u16, 0x11u8), (1u16, 0x22u8)] {
                v.extend_from_slice(b"CHIP");
                v.extend_from_slice(&(0x10u32 + 0x2000).to_be_bytes());
                v.extend_from_slice(&0u16.to_be_bytes());
                v.extend_from_slice(&bank.to_be_bytes());
                v.extend_from_slice(&0x8000u16.to_be_bytes());
                v.extend_from_slice(&0x2000u16.to_be_bytes());
                v.extend_from_slice(&vec![fill; 0x2000]);
            }
            v
        }
        let bi = BankInfo {
            cpu_port_direction: 0x2f,
            cpu_port_value: 0x37,
            basic_visible: true,
            kernal_visible: true,
            io_visible: true,
            char_visible: false,
            cartridge_attached: true,
            cartridge_exrom: None,
            cartridge_game: None,
            phi1: 0xff,
            ram_under: 0,
        };

        let crt = ef_crt();
        let mut m = Machine::new();
        m.attach_cart_from_bytes(&crt, "ef").expect("attach EF");
        let clk = m.c64_core.clk;
        if let Some(cart) = m.cartridge.as_mut() {
            cart.write(0xde02, 0x06, &bi, clk); // register_02 = 6 (8K mode)
            cart.write(0xde00, 0x01, &bi, clk); // bank 1
            cart.write(0xdf00, 0xa5, &bi, clk); // IO2 RAM
            cart.write(0xdf40, 0x5a, &bi, clk);
        }
        let want = m.cartridge.as_ref().unwrap().get_state();
        assert_eq!(want.current_bank, 1);
        assert_eq!(want.control_register, Some(0x06));

        // Capture the cart bytes + writable image the daemon would, then the tree.
        let cart_flash = m.cartridge.as_mut().and_then(|c| c.writable_image(clk));
        let cp = capture_runtime_checkpoint(&m, "", "", None, None, Some(&crt), cart_flash.as_deref());
        assert!(!cp["cartState"].is_null(), "cartState node emitted");
        assert_eq!(cp["cartState"]["currentBank"], 1);
        assert_eq!(cp["cartState"]["controlRegister"], 6);

        // Restore into a fresh machine (no prior cart).
        let mut m2 = Machine::new();
        restore_runtime_checkpoint(&mut m2, &cp).expect("restore");
        let got = m2.cartridge.as_ref().expect("cart re-attached").get_state();
        assert_eq!(got.current_bank, 1, "banked cart resumes at its captured bank");
        assert_eq!(got.control_register, Some(0x06), "register_02 restored");
        let f = got.flash.expect("EF flash state");
        assert_eq!(f.easyflash_ram[0x00], 0xa5, "IO2 RAM restored");
        assert_eq!(f.easyflash_ram[0x40], 0x5a, "IO2 RAM restored");
    }

    /// Spec 792.1 back-compat — a pre-792 `.c64re` (cart attached, but NO `cartState`
    /// node) still restores: the freshly-attached mapper stays at its boot state.
    #[test]
    fn cart_restore_without_cartstate_is_back_compat() {
        let mut m = Machine::new();
        // A checkpoint whose cart node exists but carries no cartState (707 shape).
        let crt = {
            let mut v = Vec::new();
            v.extend_from_slice(b"C64 CARTRIDGE   ");
            v.extend_from_slice(&0x40u32.to_be_bytes());
            v.extend_from_slice(&0x0100u16.to_be_bytes());
            v.extend_from_slice(&19u16.to_be_bytes()); // Magic Desk
            v.push(0);
            v.push(1);
            v.extend_from_slice(&[0u8; 6]);
            v.extend_from_slice(&[0u8; 32]);
            v.extend_from_slice(b"CHIP");
            v.extend_from_slice(&(0x10u32 + 0x2000).to_be_bytes());
            v.extend_from_slice(&0u16.to_be_bytes());
            v.extend_from_slice(&0u16.to_be_bytes());
            v.extend_from_slice(&0x8000u16.to_be_bytes());
            v.extend_from_slice(&0x2000u16.to_be_bytes());
            v.extend_from_slice(&vec![0x77u8; 0x2000]);
            v
        };
        let mut cp = capture_runtime_checkpoint(&m, "", "", None, None, Some(&crt), None);
        // Simulate a 707 dump: drop the additive cartState node entirely.
        cp.as_object_mut().unwrap().remove("cartState");
        assert!(cp.get("cartState").is_none());
        restore_runtime_checkpoint(&mut m, &cp).expect("restore 707-shape");
        // Cart re-attached at boot state (bank 0) — no panic, no partial restore.
        let st = m.cartridge.as_ref().expect("cart attached").get_state();
        assert_eq!(st.current_bank, 0);
    }
}

// Test-only helper: compare two voice snapshots structurally.
impl SidVoiceSnapshot {
    #[cfg(test)]
    fn clone_via_serde(&self) -> (i64, i64, i64, i64, i64) {
        (self.f, self.fs, self.adsrm, self.adsr_value, self.rv)
    }
}
