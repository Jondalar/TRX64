//! rotation.rs — 1:1 port of the c64re TS oracle's `rotation.ts`
//! (= VICE `src/drive/rotation.c`), the rotating GCR disk engine.
//!
//! PORTED 1:1, NOT DISTILLED. Every `rotation_*` function in `rotation.ts`
//! maps to one method/function here with the SAME name (snake_case), the SAME
//! field names, the SAME branch order, the SAME u32/u64 widths and accum/carry
//! math — line-for-line. The functions the previous DISTILLED version omitted
//! (`rotation_1541_gcr`, `rotation_1541_gcr_cycle`, `rotation_do_wobble`, the
//! simple-engine WRITE path, `rotation_table_get/_set`, the P64 stubs,
//! `read_next_bit`/`write_next_bit`, `RANDOM_next*`) are all present here.
//!
//! Struct bridging (the one unavoidable adaptation, documented): the TS keeps
//! two separate aggregates the engine touches — the module-level
//! `rotation[dnr]: rotation_t` (the bit-cell state) and the per-drive
//! `dptr: drive_t` (the head/disk/byte-ready state). VICE/TS pass `dptr` and
//! index `rotation[dnr]` inside each fn. In this single-drive port (NUM_DISK_UNITS
//! effectively 1) both aggregates live in ONE `Rotation` struct: the `rotation_t`
//! fields and the `drive_t` fields the engine reaches are co-located. Field NAMES
//! are kept verbatim from the TS where the engine reads them (snake_case
//! rotation_t names; `gcr_*` lower-cased `GCR_*` drive_t names). The
//! `GCR_track_start_ptr` pointer is modelled as a resolution of
//! `image.tracks[current_half_track-2]` performed where the TS reads
//! `dptr.GCR_track_start_ptr` (set by `drive_set_half_track`).
//!
//! The public method/field surface (`rotate_disk`, `byte_read`, `sync_found`,
//! `pra_pin`, `writeprotect_sense`, `move_head`, `speed_zone_set`, `begins`,
//! `attach`, `detach`; fields `byte_ready_active`, `byte_ready_edge`,
//! `byte_ready_level`, `read_write_mode`, `current_half_track`, `image`) is the
//! contract `viacore.rs` (the 1:1 VIA core) and `drive.rs` wire to — kept stable.

// The redundant `& 0xff` / `& 0xffff_ffff` masks and the `.max(2)` head clamp are
// the verbatim TS/VICE expressions; clippy's "no effect" / "clamp-like" lints
// would rewrite them away, breaking the line-for-line fidelity. Allowed per the
// viacore.rs precedent (the 1:1 VIA core uses the same module-scoped allows).
#![allow(clippy::identity_op)]
#![allow(clippy::manual_clamp)]
#![allow(clippy::doc_lazy_continuation)]

use crate::gcr::{GcrImage, GcrTrack, WritebackKind, DRIVE_HALFTRACKS_1541};

// =============================================================================
// SECTION 1 — header constants (NL-4)
// =============================================================================

// PORT OF: rotation.ts:77 (rotation.h:35) — `#define BUS_READ_DELAY 14`.
// 875 ns delay (14 × 62.5 ns) for data-bus read access.
pub const BUS_READ_DELAY: i32 = 14;

// ── byte_ready_active bits (drivetypes.ts:161-163 / drive.h) ────────────────
pub const BRA_BYTE_READY: u8 = 0x02;
pub const BRA_MOTOR_ON: u8 = 0x04;

// ── DRIVE_ATTACH_* settle delays (drivetypes.ts:128-130) ────────────────────
/// Settle delay after a fresh attach during which `rotation_byte_read` forces
/// `GCR_read = 0` (DRIVE_ATTACH_DELAY = 3*600000).
pub const DRIVE_ATTACH_DELAY: u64 = 3 * 600_000;
/// Settle delay after a re-attach following a recent detach (drive.h:197,
/// `3 * 400000`): the write-protect sensor stays lit this long before the
/// attach window darkens it again.
pub const DRIVE_ATTACH_DETACH_DELAY: u64 = 3 * 400_000;
/// drive.h:193 — `DRIVE_DETACH_DELAY`: how long the sensor is dark while the
/// disk is pulled out on a detach.
pub const DRIVE_DETACH_DELAY: u64 = 3 * 200_000;

// =============================================================================
// SECTION 2 — file-private constants (rotation.c:43,45)
// =============================================================================

// PORT OF: rotation.ts:84 (rotation.c:43 ACCUM_MAX).
#[allow(dead_code)]
const ACCUM_MAX: u32 = 0x10000;
// PORT OF: rotation.ts:86 (rotation.c:45 ROTATION_TABLE_SIZE).
#[allow(dead_code)]
const ROTATION_TABLE_SIZE: u32 = 0x1000;

// PORT OF: rotation.ts:199-203 (rotation.c:89-90 rot_speed_bps[2][4]).
// Speed (bps) of the disk in the 4 disk areas, indexed by [frequency][zone].
const ROT_SPEED_BPS: [[u32; 4]; 2] = [
    [250_000, 266_667, 285_714, 307_692],
    [125_000, 133_333, 142_857, 153_846],
];

/// 1541 half-track count for the `drive_set_half_track` clamp.
const DRIVE_HALFTRACKS_1541_U32: u32 = DRIVE_HALFTRACKS_1541 as u32;

// =============================================================================
// SECTION 3 — rotation_t + drive_t (the head/disk fields the engine touches)
// =============================================================================

/// PORT OF: rotation.ts:97-142 (rotation.c:48-83 `rotation_s`) + the subset of
/// `drive_t` (drivetypes.ts:503-619) the rotation engine reads/writes. One Rust
/// struct holds both aggregates for this single-drive port (see module doc).
#[derive(Clone)]
pub struct Rotation {
    // ── rotation_t (rotation.ts:97-142) ──────────────────────────────────────
    /// rotation.c:49 — uint32_t accum;
    pub accum: u32,
    /// rotation.c:50 — CLOCK rotation_last_clk;
    pub rotation_last_clk: u64,
    /// rotation.c:52 — unsigned int last_read_data;
    pub last_read_data: u32,
    /// rotation.c:53 — uint8_t last_write_data;
    pub last_write_data: u8,
    /// rotation.c:54 — int bit_counter;
    pub bit_counter: i32,
    /// rotation.c:55 — int zero_count;
    pub zero_count: i32,
    /// rotation.c:57 — int frequency; (1x/2x speed toggle)
    pub frequency: usize,
    /// rotation.c:58 — int speed_zone;
    pub speed_zone: usize,
    /// rotation.c:60 — int ue7_dcba; (UE7 BA counter input)
    pub ue7_dcba: i32,
    /// rotation.c:61 — int ue7_counter;
    pub ue7_counter: i32,
    /// rotation.c:62 — int uf4_counter;
    pub uf4_counter: i32,
    /// rotation.c:63 — uint32_t fr_randcount;
    pub fr_randcount: u32,
    /// rotation.c:65 — int filter_counter;
    pub filter_counter: i32,
    /// rotation.c:66 — int filter_state;
    pub filter_state: i32,
    /// rotation.c:67 — int filter_last_state;
    pub filter_last_state: i32,
    /// rotation.c:69 — int write_flux;
    pub write_flux: i32,
    /// rotation.c:71 — int so_delay;
    pub so_delay: i32,
    /// rotation.c:73 — uint32_t cycle_index;
    pub cycle_index: u32,
    /// rotation.c:75 — CLOCK ref_advance;
    pub ref_advance: u64,
    /// rotation.c:77 — uint32_t PulseHeadPosition;
    pub pulse_head_position: u32,
    /// rotation.c:79 — uint32_t seed;
    pub seed: u32,
    /// rotation.c:81 — uint32_t xorShift32;
    pub xor_shift32: u32,

    // ── drive_t head/disk fields (drivetypes.ts:503-619) ─────────────────────
    /// drivetypes.ts:531 — GCR_head_offset (head bit offset into the track).
    pub gcr_head_offset: u32,
    /// drivetypes.ts:504 — current_half_track (2..=84). Power-on 36 (T18).
    pub current_half_track: u32,
/// Spec 924 — `GCR_track_start_ptr` after a WD seek pulse (fdd.c:708): that assignment moves
/// `current_half_track` and nothing else, so the data the engine reads stays the track of the
/// last `drive_set_half_track`. TRX64 resolves the track on demand from `current_half_track`;
/// this holds the slot the pointer still points at, `None` whenever the two agree (always, on
/// a 1541). Cleared by [`Rotation::set_half_track_side`].
stale_slot: Option<usize>,
    /// drivetypes.ts:511 — side.
    pub side: i32,
    /// Spec 924 — `drive->image->type == DISK_IMAGE_TYPE_G71`: side 1 of the GCR slot
    /// array then starts at slot 84, else at 70 (drive.c:719, "FIXME: why would the offset
    /// be different for D71 and G71?"). Set at attach from the write-back kind, by a restore
    /// from the checkpoint, cleared at detach.
    pub image_g71: bool,
    /// drivetypes.ts:528 — GCR_current_track_size (bytes).
    pub gcr_current_track_size: usize,
    /// drivetypes.ts:585 — GCR_image_loaded.
    pub gcr_image_loaded: i32,
    /// drivetypes.ts:582 — complicated_image_loaded (1 ⇒ GCR engine).
    pub complicated_image_loaded: i32,
    /// drivetypes.ts:588 — P64_image_loaded.
    pub p64_image_loaded: i32,
    /// drivetypes.ts:518 — GCR_dirty_track.
    pub gcr_dirty_track: i32,
    /// drivetypes.ts:521 — GCR_write_value (byte being written; store_pra sink).
    pub gcr_write_value: u8,
    /// drivetypes.ts:534 — read_write_mode (0 = write, !=0 = read). bool: true=read.
    pub read_write_mode: bool,
    /// drivetypes.ts:537 — byte_ready_active (BRA_* bitmask).
    pub byte_ready_active: u8,
    /// drivetypes.ts:547 — GCR_read (assembled byte presented on VIA2 PRA).
    pub gcr_read: u8,
    /// drivetypes.ts:515 — byte_ready_edge (rising-edge → drive 6502 SO/V).
    pub byte_ready_edge: u8,
    /// drivetypes.ts:514 — byte_ready_level.
    pub byte_ready_level: u8,
    /// drive.c:889-922 / via2d.c:212-217 — the activity LED's DUTY CYCLE.
    ///
    /// The LED's level lives in VIA2 PB bit 3 and is read straight off the
    /// registers ([`crate::drive::Drive1541::led_on`]) so it cannot go stale.
    /// What cannot be read off a register is how much of the last period the LED
    /// was ON, and that is the whole signal: the DOS pulses it, and a fastloader
    /// pulses it fast. Sampling the level once per poll turns a working drive
    /// into a coin flip; VICE integrates instead, and so does this.
    ///
    /// Accumulated at every PB write (where the previous level is known from
    /// `poldpb`) and once more at read-out — the same two places VICE does it.
    pub led_active_ticks: u64,
    /// The clock at the last LED accounting point (VICE `led_last_change_clk`).
    pub led_last_change_clk: u64,
    /// The clock at the last read-out (VICE `led_last_uiupdate_clk`).
    pub led_last_uiupdate_clk: u64,
    /// Last computed PWM, reported again when two read-outs land on the same
    /// cycle (VICE returns early on `led_period == 0` and leaves the UI as it is).
    pub led_last_pwm: u32,
    /// drivetypes.ts:540 — attach_clk (0 = settled).
    pub attach_clk: u64,
    /// drive.h:295 — attach_detach_clk: set by an attach that follows a detach
    /// whose window was still open (driveimage.c:187).
    pub attach_detach_clk: u64,
    /// drive.h:291 — detach_clk: the clock of the last eject, cleared once the
    /// write-protect sense has seen DRIVE_DETACH_DELAY pass (0 = settled).
    pub detach_clk: u64,
    /// drivetypes.ts:574 — req_ref_cycles (IF: requested additional R cycles).
    pub req_ref_cycles: u64,
    /// drivetypes.ts:612 — rpm (300rpm = 30000).
    pub rpm: u64,
    /// drivetypes.ts:615 — wobble_sin_count.
    pub wobble_sin_count: f64,
    /// drivetypes.ts:616 — wobble_factor.
    pub wobble_factor: i32,
    /// drivetypes.ts:617 — wobble_frequency.
    pub wobble_frequency: f64,
    /// drivetypes.ts:618 — wobble_amplitude.
    pub wobble_amplitude: f64,
    /// drivetypes.ts:594 — read_only.
    pub read_only: i32,
    /// drivetypes.ts:603/606 — `image`/`gcr` (= the encoded per-track GCR data).
    /// Models `dptr.gcr` (non-null ⇒ a GCR image attached). `None` = no disk.
    pub image: Option<GcrImage>,

    // ── write-back target (the raw on-disk image bytes) ──────────────────────
    /// The raw `.g64`/`.d64` image bytes the dirty GCR track is serialized back
    /// into (= VICE `fsimage->fd`). Populated at [`attach`]; the drive's
    /// `DiskImage.bytes` is a copy that `Drive1541::flush_disk_writeback` brings up
    /// to it (see `writeback_gen`). `None` ⇒ no write-back target (the in-memory GCR is the only
    /// copy, e.g. a snapshot-restored disk before its bytes are wired).
    pub writeback_bytes: Option<Vec<u8>>,
    /// Image format for the write-back dispatch (G64/G71 byte serialization vs D64/D71
    /// sector decode). `None` when `writeback_bytes` is `None`.
    pub writeback_kind: Option<WritebackKind>,
    /// The half-track currently marked dirty by [`write_next_bit`] — the head
    /// position at the time of the write. The flush ([`drive_gcr_data_writeback`])
    /// serializes THIS half-track (= VICE `drive_gcr_data_writeback` flushing
    /// `current_half_track` at the moment the head is about to move).
    pub dirty_half_track: u32,
    /// Counts the tracks folded into `writeback_bytes`, so a holder of a copy of
    /// that image (the drive's `DiskImage`) can tell it has fallen behind — a head
    /// move folds a track in without anyone asking. Not VICE state: VICE's
    /// `fsimage->fd` is the only copy.
    pub writeback_gen: u64,

    /// Spec 784 loader-lens — NON-VICE, PASSIVE instrumentation. Monotonic count of
    /// GCR data bytes the drive has latched off the disk surface (bumped once per
    /// [`byte_read`], the via2d `read_pra`/`GCR_read` path). Read ONLY by the
    /// loader-lens block-read lane to attribute a sector as physically consumed
    /// (read-set truth) — never consulted by the emulation logic, so it causes ZERO
    /// behavioural divergence from VICE. Not a `drive_t` field; `#[derive(Clone)]`
    /// carries it (only deltas are used, so a cloned value is harmless) and the
    /// explicit snapshot serializer (`drive_snapshot.rs`) never touches it, so it has
    /// no snapshot-parity impact.
    pub gcr_read_count: u64,

    /// Spec 907 — bumped whenever the GCR bits of ANY track can have changed (a
    /// head write, an attach, a detach, a snapshot restore). Keys
    /// [`Rotation::block_region_at_head`]'s per-half-track block list, so a stale
    /// list is never consulted. Not VICE state, never snapshotted.
    track_gen: u64,
    /// Spec 907 — the block list of ONE half-track: `(data_start_bit, sector, is_data)`
    /// per sync whose block decodes as a header (0x08) or data block (0x07), in bit
    /// order. See [`Rotation::block_region_at_head`].
    region_cache: BlockRegionCache,
    /// The sync marks of the half-track under the head and the header sector each one
    /// leads to; keys [`Rotation::sector_under_head_cached`]. Not VICE state, never
    /// snapshotted.
    sector_cache: SectorCache,
}

/// Every sync mark of one half-track, and what the header scan starting at each answers.
#[derive(Clone, Default)]
struct SectorCache {
    valid: bool,
    half_track: u32,
    gen: u64,
    size: usize,
    /// Bit positions `q` where `gcr_find_sync` can stop: bit `q` is 0 and the 10 bits
    /// before it (cyclic) are 1. Ascending.
    syncs: Vec<i64>,
    /// `chain[j]` = what `sector_under_head` returns when its first sync is `syncs[j]`.
    chain: Vec<i32>,
}

/// Index of the sync `gcr_find_sync(raw, p, bits)` returns: the first one at cyclic
/// distance 10..bits-1 from `p` (the scan starts with an empty shift register, so a
/// sync needs its 10 ones inside the scanned window).
fn next_sync_index(syncs: &[i64], bits: i64, p: i64) -> Option<usize> {
    let i = syncs.partition_point(|&q| q < p + 10);
    if i < syncs.len() {
        return Some(i);
    }
    for (j, &q) in syncs.iter().enumerate() {
        if q >= p {
            return None;
        }
        if q - p + bits >= 10 {
            return Some(j);
        }
    }
    None
}

/// Cached block list of the half-track the head is on (Spec 907).
#[derive(Clone, Default)]
struct BlockRegionCache {
    valid: bool,
    half_track: u32,
    gen: u64,
    size: usize,
    /// `(bit position where the block's data begins — the bit after its sync,
    /// sector, is_data)`, ascending by bit position. A data block carries the
    /// sector of the header that precedes it on the track.
    blocks: Vec<(i64, u8, bool)>,
}

impl Default for Rotation {
    fn default() -> Self {
        Self::new()
    }
}

impl Rotation {
    /// Power-on state: rotation_init (rotation.ts:209-224) + the drive_t init
    /// subset (drive.ts:1819-1833) the engine reads. Head parks at track 18
    /// (half-track 36) per drive_set_half_track(36) in drive.ts:555.
    pub fn new() -> Self {
        Self {
            // rotation_t — rotation_init (rotation.ts:209-224).
            accum: 0,
            rotation_last_clk: 0,
            last_read_data: 0,
            last_write_data: 0,
            bit_counter: 0,
            zero_count: 0,
            frequency: 0,
            speed_zone: 0,
            ue7_dcba: 0,
            ue7_counter: 0,
            uf4_counter: 0,
            fr_randcount: 0,
            filter_counter: 0,
            filter_state: 0,
            filter_last_state: 0,
            write_flux: 0,
            so_delay: 0,
            cycle_index: 0,
            ref_advance: 0,
            pulse_head_position: 0,
            seed: 0,
            xor_shift32: 0x1234abcd,
            // drive_t — drive.ts:1819-1833 init subset.
            gcr_head_offset: 0,
            current_half_track: 36,
            stale_slot: None,
            side: 0,
            image_g71: false,
            gcr_current_track_size: 0,
            gcr_image_loaded: 0,
            complicated_image_loaded: 0,
            p64_image_loaded: 0,
            gcr_dirty_track: 0,
            gcr_write_value: 0,
            read_write_mode: true,
            byte_ready_active: BRA_BYTE_READY | BRA_MOTOR_ON,
            gcr_read: 0,
            byte_ready_edge: 0,
            byte_ready_level: 0,
            led_active_ticks: 0,
            led_last_change_clk: 0,
            led_last_uiupdate_clk: 0,
            led_last_pwm: 0,
            attach_clk: 0,
            attach_detach_clk: 0,
            detach_clk: 0,
            req_ref_cycles: 0,
            rpm: 30_000,
            wobble_sin_count: 0.0,
            wobble_factor: 0,
            wobble_frequency: 0.0,
            wobble_amplitude: 0.0,
            read_only: 0,
            image: None,
            writeback_bytes: None,
            writeback_kind: None,
            dirty_half_track: 0,
            writeback_gen: 0,
            gcr_read_count: 0,
            track_gen: 0,
            region_cache: BlockRegionCache::default(),
            sector_cache: SectorCache::default(),
        }
    }

    // =========================================================================
    // SECTION 5 — public entry points (rotation_*)
    // =========================================================================

    /// PORT OF: rotation.ts:227-250 (rotation.c:111-137 rotation_reset). Clear
    /// shifters/accumulator, re-anchor the last-clock. Keeps the image + track.
    pub fn reset(&mut self, clk: u64) {
        self.last_read_data = 0;
        self.last_write_data = 0;
        self.bit_counter = 0;
        self.accum = 0;
        self.seed = 0;
        self.xor_shift32 = 0x1234abcd;
        self.rotation_last_clk = clk;
        self.ue7_counter = 0;
        self.uf4_counter = 0;
        self.fr_randcount = 0;
        self.filter_counter = 0;
        self.filter_state = 0;
        self.filter_last_state = 0;
        self.write_flux = 0;
        self.pulse_head_position = 0;
        self.so_delay = 0;
        self.cycle_index = 0;
        self.ref_advance = 0;

        self.req_ref_cycles = 0;
    }

    /// PORT OF: rotation.ts:253-256 (rotation.c:139-143 rotation_speed_zone_set).
    pub fn speed_zone_set(&mut self, zone: usize) {
        self.speed_zone = zone;
        self.ue7_dcba = (zone & 3) as i32;
    }

    /// PORT OF: rotation.ts:353-355 (rotation.c:222-225 rotation_overflow_callback).
    pub fn overflow_callback(&mut self, sub: u64) {
        self.rotation_last_clk = self.rotation_last_clk.wrapping_sub(sub);
    }

    /// PORT OF: rotation.ts:361-389 (rotation.c:227-254 write_next_bit).
    /// C `inline static` → method here (the engine's only caller).
    pub(crate) fn write_next_bit(&mut self, value: u8) {
        let mut off = self.gcr_head_offset;
        let byte_offset = (off >> 3) as usize;
        let bit = (!off) & 7;

        // if no image is attached, writes do nothing
        if self.gcr_image_loaded == 0 {
            return;
        }

        off = off.wrapping_add(1);
        if off >= (self.gcr_current_track_size as u32) << 3 {
            off = 0;
        }
        self.gcr_head_offset = off;

        // track does not exist
        let idx = self.track_idx();
        let track_present = self
            .image
            .as_ref()
            .and_then(|img| img.tracks.get(idx))
            .is_some();
        if !track_present {
            return;
        }
        self.gcr_dirty_track = 1;
        self.track_gen = self.track_gen.wrapping_add(1);
        // Record WHICH half-track was dirtied so the flush
        // (`drive_gcr_data_writeback`) serializes the right one. VICE keeps this
        // implicit via `current_half_track`; we snapshot it here because a write
        // at the head edge can straddle a step.
        self.dirty_half_track = self.current_half_track;
        if let Some(trk) = self
            .image
            .as_mut()
            .and_then(|img| img.tracks.get_mut(idx))
        {
            if let Some(b) = trk.data.get_mut(byte_offset) {
                if value != 0 {
                    *b = (*b | (1 << bit)) & 0xff;
                } else {
                    *b = (*b & !(1 << bit)) & 0xff;
                }
            }
        }
    }

    /// PORT OF: rotation.ts:394-415 (rotation.c:256-278 read_next_bit).
    fn read_next_bit(&mut self) -> u32 {
        let mut off = self.gcr_head_offset;
        let byte_offset = (off >> 3) as usize;
        let bit = (!off) & 7;

        // if no image is attached, read 0
        if self.gcr_image_loaded == 0 {
            return 0;
        }

        off = off.wrapping_add(1);
        if off >= (self.gcr_current_track_size as u32) << 3 {
            off = 0;
        }
        self.gcr_head_offset = off;

        // track does not exist
        let idx = self.track_idx();
        match self.image.as_ref().and_then(|img| img.tracks.get(idx)) {
            None => 0,
            Some(trk) => {
                ((*trk.data.get(byte_offset).unwrap_or(&0) as u32) >> bit) & 1
            }
        }
    }

    /// PORT OF: rotation.ts:422-427 (rotation.c:280-286 RANDOM_nextInt).
    #[allow(dead_code)]
    fn random_next_int(&mut self) -> i32 {
        let bits = self.seed >> 15;
        self.seed ^= self.accum;
        self.seed = (self.seed << 17) | bits;
        self.seed as i32
    }

    /// PORT OF: rotation.ts:432-437 (rotation.c:288-293 RANDOM_nextUInt).
    fn random_next_uint(&mut self) -> u32 {
        self.xor_shift32 ^= self.xor_shift32 << 13;
        self.xor_shift32 ^= self.xor_shift32 >> 17;
        self.xor_shift32 ^= self.xor_shift32 << 5;
        self.xor_shift32
    }

    /// PORT OF: rotation.ts:440-444 (rotation.c:295-305 rotation_begins).
    pub fn begins(&mut self, clk: u64) {
        self.rotation_last_clk = clk;
        self.cycle_index = 0;
    }

    /// PORT OF: rotation.ts:458-476 (rotation.c:307-333 rotation_do_wobble).
    /// C `static`. Active #else branch only; the disabled `#if 0` lib_rand
    /// wobble path is not ported (it is `#if 0` in VICE too). For PAL D64 the
    /// wobble amplitude/frequency are 0, so `wobble_factor` stays 0.
    fn rotation_do_wobble(&mut self, clk: u64) {
        // cpu cycles since last call — rotation.ts:460-462.
        let cpu_cycles = clk.wrapping_sub(self.rotation_last_clk);

        // rotation.ts:465-470.
        let two_pi = 2.0 * std::f64::consts::PI;
        self.wobble_sin_count +=
            self.wobble_frequency * ((cpu_cycles as f64 * two_pi) / 1_000_000_000.0);
        if self.wobble_sin_count > two_pi {
            self.wobble_sin_count -= two_pi;
        }
        // rotation.ts:472-475 — `sinf()` single-precision; `(int)` truncates.
        let sin_f = (self.wobble_sin_count.sin() as f32) as f64;
        self.wobble_factor =
            (0.5 + (sin_f * (self.wobble_amplitude * 32.0)) / 3.0).trunc() as i32;
    }

    /// drive.c:719 — the slot-array offset of side 1: `DRIVE_HALFTRACKS_1571` (84) for a G71,
    /// 70 for everything else, a D71 included.
    #[inline]
    pub fn side_stride(&self) -> usize {
        if self.image_g71 {
            84
        } else {
            70
        }
    }

    /// The slot of the half-track under the head in `image.tracks`:
    /// `current_half_track - 2 + side * tmp` (drive_set_half_track, drive.c:719-723). For
    /// side 0 — every 1541 — it is `current_half_track - 2`, as it always was.
    #[inline]
    pub fn track_idx(&self) -> usize {
        if let Some(slot) = self.stale_slot {
            return slot;
        }
        (self.current_half_track as usize)
            .wrapping_sub(2)
            .wrapping_add(self.side as usize * self.side_stride())
    }

    /// The half-track as `drive_gcr_data_writeback` folds it (drive.c:763-765):
    /// `half_track + side * tmp`, the number `disk_image_write_half_track` gets.
    #[inline]
    pub fn folded_half_track(&self, half_track: u32) -> u32 {
        half_track.wrapping_add(self.side as u32 * self.side_stride() as u32)
    }

    /// PORT OF: rotation.c:93-109 `rotation_init(freq, dnr)` — what `drivesync_set_1571`
    /// and `drive_init` call: the speed switch `frequency` (0 = 1 MHz, 1 = 2 MHz) and the
    /// counters of the read/write circuit back to zero. NOT touched: `last_read_data`,
    /// `last_write_data`, `bit_counter`, `seed`, `speed_zone`, `rotation_last_clk`
    /// (`rotation_reset` owns those).
    pub fn init(&mut self, freq: usize) {
        self.frequency = freq;
        self.accum = 0;
        self.ue7_counter = 0;
        self.uf4_counter = 0;
        self.fr_randcount = 0;
        self.xor_shift32 = 0x1234abcd;
        self.filter_counter = 0;
        self.filter_state = 0;
        self.filter_last_state = 0;
        self.write_flux = 0;
        self.pulse_head_position = 0;
        self.so_delay = 0;
        self.cycle_index = 0;
        self.ref_advance = 0;
    }

    /// The key the head-position caches go by: the slot of the track under the head plus 2
    /// — `current_half_track` for side 0, so a 1541's key is what it always was, and a side
    /// change is a different key.
    #[inline]
    fn cache_key(&self) -> u32 {
        (self.track_idx().wrapping_add(2)) as u32
    }

    /// Resolve the current track (= `dptr.GCR_track_start_ptr` / its size). The
    /// TS keeps this as a pointer set by `drive_set_half_track`; here it is
    /// resolved on demand at the same point the TS reads it.
    #[inline]
    fn current_track(&self) -> Option<&GcrTrack> {
        let idx = self.track_idx();
        self.image.as_ref().and_then(|img| img.tracks.get(idx))
    }

    /// PORT OF: ws-server.ts:60-79 (`viceSectorUnderHead`). Decode the physical
    /// sector under (or next approaching) the GCR read head. Loader-independent
    /// (works for KERNAL + custom fastloaders) — reads the actual GCR track,
    /// scans from the head bit-position for the next sector header block, returns
    /// its sector number. Mirrors VICE's monitor sector indicator. Returns `-1`
    /// if no header is found (unformatted/empty track).
    ///
    /// The TS reads `d0.gcr.tracks[ht - 2]` (`ht = current_half_track`),
    /// `d0.GCR_head_offset` (a BIT position), and calls `gcr_find_sync` /
    /// `gcr_decode_block` from `gcr.ts`. Here those map to `self.image.tracks[
    /// current_half_track - 2]`, `self.gcr_head_offset`, and the crate-private
    /// `gcr_find_sync` / `gcr_decode_block` — byte-for-byte the same scan.
    pub fn sector_under_head(&self) -> i32 {
        use crate::gcr::{gcr_decode_block, gcr_find_sync};
        // ts:61-62 — ht = current_half_track; raw = gcr.tracks[ht - 2].
        let idx = self.track_idx();
        let raw = match self.image.as_ref().and_then(|img| img.tracks.get(idx)) {
            Some(t) => t,
            None => return -1,
        };
        // ts:63 — if (!raw?.data || !raw.size) return -1.
        if raw.data.is_empty() || raw.size == 0 {
            return -1;
        }
        // ts:64 — bits = raw.size * 8.
        let bits = (raw.size as i64) * 8;
        // ts:66 — p = (((GCR_head_offset % bits) + bits) % bits). GCR_head_offset
        // is a BIT position; normalize into [0, bits).
        let mut p: i64 = (((self.gcr_head_offset as i64) % bits) + bits) % bits;
        // ts:67-68 — header buffer + firstSync tracker.
        let mut header = [0u8; 4];
        let mut first_sync: i64 = -1;
        // ts:69 — for (guard = 0; guard < 64; guard++).
        for _ in 0..64 {
            // ts:70-71 — p = gcr_find_sync(raw, p, bits); if (p < 0) return -1.
            p = gcr_find_sync(raw, p, bits);
            if p < 0 {
                return -1; // no sync = no header
            }
            // ts:72 — if (firstSync === p) return -1 (full revolution, no header).
            if first_sync == p {
                return -1;
            }
            // ts:73 — if (firstSync < 0) firstSync = p.
            if first_sync < 0 {
                first_sync = p;
            }
            // ts:74 — gcr_decode_block(raw, p, header, 1).
            gcr_decode_block(raw, p, &mut header, 1);
            // ts:75 — if (header[0] === 0x08) return header[2] (sector).
            if header[0] == 0x08 {
                return header[2] as i32;
            }
            // ts:76 — not a header (e.g. 0x07 data block); the next find_sync(p)
            // advances to the following sync mark.
        }
        // ts:78 — return -1.
        -1
    }

    /// [`sector_under_head`] with the work done once per half-track: the sync marks and
    /// the header each leads to are found when the half-track, its image generation
    /// (any head write, attach, detach, restore) or its size differs from the cached
    /// one, and every call after that is a binary search. Returns exactly what
    /// [`sector_under_head`] returns at the same head position.
    ///
    /// [`sector_under_head`]: Rotation::sector_under_head
    pub fn sector_under_head_cached(&mut self) -> i32 {
        use crate::gcr::gcr_decode_block;
        let idx = self.track_idx();
        let size = match self.image.as_ref().and_then(|img| img.tracks.get(idx)) {
            Some(t) if !t.data.is_empty() && t.size != 0 => t.size,
            _ => return -1,
        };
        let c = &self.sector_cache;
        if !(c.valid && c.half_track == self.cache_key() && c.gen == self.track_gen && c.size == size) {
            let raw = &self.image.as_ref().unwrap().tracks[idx];
            let bits = (size as i64) * 8;
            let bit = |i: i64| (raw.data.get((i >> 3) as usize).copied().unwrap_or(0) >> (7 - (i & 7))) & 1;
            let mut run = 0u32;
            let mut i = bits - 1;
            while i >= 0 && run < 10 && bit(i) == 1 {
                run += 1;
                i -= 1;
            }
            let mut syncs = Vec::new();
            for i in 0..bits {
                if bit(i) == 1 {
                    run = (run + 1).min(10);
                } else {
                    if run >= 10 {
                        syncs.push(i);
                    }
                    run = 0;
                }
            }
            let chain = (0..syncs.len())
                .map(|j| {
                    let first = syncs[j];
                    let mut at = j;
                    let mut header = [0u8; 4];
                    for step in 0..64 {
                        let q = syncs[at];
                        if step > 0 && q == first {
                            return -1;
                        }
                        gcr_decode_block(raw, q, &mut header, 1);
                        if header[0] == 0x08 {
                            return header[2] as i32;
                        }
                        match next_sync_index(&syncs, bits, q) {
                            Some(n) => at = n,
                            None => return -1,
                        }
                    }
                    -1
                })
                .collect();
            self.sector_cache = SectorCache { valid: true, half_track: self.cache_key(), gen: self.track_gen, size, syncs, chain };
        }
        let c = &self.sector_cache;
        let bits = (size as i64) * 8;
        let p = ((self.gcr_head_offset as i64 % bits) + bits) % bits;
        match next_sync_index(&c.syncs, bits, p) {
            Some(j) => c.chain[j],
            None => -1,
        }
    }

    /// Spec 907 — drop the cached block list. Call after anything that rewrites
    /// `image.tracks` behind the rotation's back (a snapshot restore).
    pub fn invalidate_block_regions(&mut self) {
        self.track_gen = self.track_gen.wrapping_add(1);
    }

    /// Spec 907 — the block the head is IN (not the one it is approaching, which is
    /// what [`sector_under_head`] reports): the last header or data sync at or before
    /// the head's bit position, wrapping around the track. Returns
    /// `(sector, in_data)`: `sector` is the one whose header the head last passed,
    /// `in_data` is true once the head is past that sector's data sync (block id
    /// 0x07). `None` = no header on this half-track (unformatted, empty, no image).
    ///
    /// The block list of the half-track is built once and cached; it is rebuilt only
    /// when the half-track, the image's `track_gen` or the track size differs, so a
    /// per-drive-instruction call is a binary search.
    ///
    /// [`sector_under_head`]: Rotation::sector_under_head
    pub fn block_region_at_head(&mut self) -> Option<(u8, bool)> {
        use crate::gcr::{gcr_decode_block, gcr_find_sync};
        let idx = self.track_idx();
        let size = match self.image.as_ref().and_then(|img| img.tracks.get(idx)) {
            Some(t) if !t.data.is_empty() && t.size != 0 => t.size,
            _ => return None,
        };
        let c = &self.region_cache;
        if !(c.valid && c.half_track == self.cache_key() && c.gen == self.track_gen && c.size == size) {
            let raw = &self.image.as_ref().unwrap().tracks[idx];
            let bits = (size as i64) * 8;
            // (pos, header sector or None for a data block)
            let mut found: Vec<(i64, Option<u8>)> = Vec::new();
            let mut pos: i64 = 0;
            while pos < bits {
                // Search past the track end (the scan wraps to bit 0) so a sync that
                // straddles the index is found once, at the bit after it.
                let q = gcr_find_sync(raw, pos, bits - pos + 16);
                if q < 0 {
                    break;
                }
                if q < pos {
                    if found.first().is_some_and(|f| f.0 == q) {
                        break;
                    }
                    let mut blk = [0u8; 4];
                    gcr_decode_block(raw, q, &mut blk, 1);
                    match blk[0] {
                        0x08 => found.insert(0, (q, Some(blk[2]))),
                        0x07 => found.insert(0, (q, None)),
                        _ => {}
                    }
                    break;
                }
                let mut blk = [0u8; 4];
                gcr_decode_block(raw, q, &mut blk, 1);
                match blk[0] {
                    0x08 => found.push((q, Some(blk[2]))),
                    0x07 => found.push((q, None)),
                    _ => {}
                }
                pos = q + 1;
            }
            // A data block belongs to the header before it, cyclically.
            let mut blocks = Vec::with_capacity(found.len());
            if let Some(last_hdr) = found.iter().rev().find_map(|f| f.1) {
                let mut cur = last_hdr;
                for (q, h) in found {
                    match h {
                        Some(sec) => {
                            cur = sec;
                            blocks.push((q, sec, false));
                        }
                        None => blocks.push((q, cur, true)),
                    }
                }
            }
            self.region_cache = BlockRegionCache {
                valid: true,
                half_track: self.cache_key(),
                gen: self.track_gen,
                size,
                blocks,
            };
        }
        let blocks = &self.region_cache.blocks;
        if blocks.is_empty() {
            return None;
        }
        let bits = (size as i64) * 8;
        let h = ((self.gcr_head_offset as i64 % bits) + bits) % bits;
        let n = blocks.partition_point(|b| b.0 <= h);
        let b = if n == 0 { blocks[blocks.len() - 1] } else { blocks[n - 1] };
        Some((b.1, b.2))
    }

    /// PORT OF: rotation.ts:482-665 (rotation.c:339-570 rotation_1541_gcr).
    /// C `static`. 1541 circuit simulation for GCR-based images (.g64).
    fn rotation_1541_gcr(&mut self, ref_cycles_in: u64) {
        let mut ref_cycles = ref_cycles_in as i64;

        // rotation.ts:489 — uint64_t tmp = 30000UL;
        let mut tmp: i64 = 30000;
        // rotation.ts:491 — clk_ref_per_rev = 16000000 / (300 / 60);
        let mut clk_ref_per_rev: i64 = 16_000_000 / (300 / 60);
        // rotation.ts:493-495.
        tmp *= clk_ref_per_rev;
        tmp /= self.rpm as i64;
        clk_ref_per_rev = tmp + self.wobble_factor as i64;

        // rotation.ts:498 — cyc_act_frv = 1.
        let cyc_act_frv: i64 = 1;

        // rotation.ts:501.
        let count_new_bitcell: i64 = cyc_act_frv * clk_ref_per_rev;

        // rotation.ts:504-505.
        let mut cyc_sum_frv: i64 = 8 * self.gcr_current_track_size as i64;
        cyc_sum_frv = if cyc_sum_frv != 0 { cyc_sum_frv } else { 1 };

        if self.read_write_mode {
            // rotation.ts:509-601 — READ path.
            while ref_cycles > 0 {
                // rotation.ts:511.
                let mut todo: i64 = 1;
                let delta: i64 = count_new_bitcell - self.accum as i64;
                if (delta > 0) && ((cyc_sum_frv << 1) <= delta) {
                    todo = delta / cyc_sum_frv;
                    if ref_cycles < todo {
                        todo = ref_cycles;
                    }
                    if (self.ue7_counter < 16) && ((16 - self.ue7_counter as i64) < todo) {
                        todo = 16 - self.ue7_counter as i64;
                    }
                    if (self.filter_counter < 40) && ((40 - self.filter_counter as i64) < todo) {
                        todo = 40 - self.filter_counter as i64;
                    }
                    if (self.fr_randcount > 0) && ((self.fr_randcount as i64) < todo) {
                        todo = self.fr_randcount as i64;
                    }
                    if (self.so_delay > 0) && ((self.so_delay as i64) < todo) {
                        todo = self.so_delay as i64;
                    }
                }

                // so signal handling — rotation.ts:531-537.
                if self.so_delay != 0 {
                    self.so_delay -= todo as i32;
                    if self.so_delay == 0 {
                        self.byte_ready_edge = 1;
                        self.byte_ready_level = 1;
                    }
                }

                // 2.5µs flux filter — rotation.ts:540-553.
                self.filter_counter += todo as i32;
                if (self.filter_counter >= 40) && (self.filter_last_state != self.filter_state) {
                    self.filter_last_state = self.filter_state;
                    self.ue7_counter = self.ue7_dcba;
                    self.uf4_counter = 0;
                    self.fr_randcount = ((self.random_next_uint() >> 16) % 31) + 289;
                } else {
                    self.fr_randcount = self.fr_randcount.wrapping_sub(todo as u32);
                    if self.fr_randcount == 0 {
                        self.ue7_counter = self.ue7_dcba;
                        self.uf4_counter = 0;
                        self.fr_randcount = ((self.random_next_uint() >> 16) % 367) + 33;
                    }
                }

                // UE7 divider — rotation.ts:556-585.
                self.ue7_counter += todo as i32;
                if self.ue7_counter == 16 {
                    self.ue7_counter = self.ue7_dcba;
                    self.uf4_counter = (self.uf4_counter + 1) & 0xf;

                    if (self.uf4_counter & 0x3) == 2 {
                        self.last_read_data = ((self.last_read_data << 1) & 0x3fe)
                            | ((((self.uf4_counter + 0x1c) >> 4) & 0x01) as u32);
                        self.last_read_data &= 0x3ff;

                        self.write_flux = (self.last_write_data & 0x80) as i32;
                        self.last_write_data = (self.last_write_data << 1) & 0xff;

                        if self.last_read_data == 0x3ff {
                            self.bit_counter = 0;
                            // FIXME (VICE): latched BYTE READY unmodeled.
                        } else {
                            self.bit_counter += 1;
                            if self.bit_counter == 8 {
                                self.bit_counter = 0;
                                self.gcr_read = (self.last_read_data & 0xff) as u8;
                                self.last_write_data = self.gcr_read;

                                if (self.byte_ready_active & BRA_BYTE_READY) != 0 {
                                    self.so_delay = 16
                                        - ((self.cycle_index as i32 + (todo as i32 - 1)) & 15);
                                    if self.so_delay < 10 {
                                        self.so_delay += 16;
                                    }
                                }
                            }
                        }
                    }
                }

                // advance the count until the next bitcell — rotation.ts:588.
                self.accum = self
                    .accum
                    .wrapping_add((cyc_sum_frv * todo) as u32);

                // read the new bitcell — rotation.ts:591-597.
                if self.accum as i64 >= count_new_bitcell {
                    self.accum = (self.accum as i64 - count_new_bitcell) as u32;
                    if self.read_next_bit() != 0 {
                        self.filter_counter = 39;
                        self.filter_state ^= 1;
                    }
                }

                self.cycle_index = self.cycle_index.wrapping_add(todo as u32);
                ref_cycles -= todo;
            }
        } else {
            // rotation.ts:603-664 — WRITE path.
            while ref_cycles > 0 {
                let mut todo: i64 = 1;
                let delta: i64 = count_new_bitcell - self.accum as i64;
                if (delta > 0) && ((cyc_sum_frv << 1) <= delta) {
                    todo = delta / cyc_sum_frv;
                    if ref_cycles < todo {
                        todo = ref_cycles;
                    }
                    if (self.ue7_counter < 16) && ((16 - self.ue7_counter as i64) < todo) {
                        todo = 16 - self.ue7_counter as i64;
                    }
                    if (self.so_delay > 0) && ((self.so_delay as i64) < todo) {
                        todo = self.so_delay as i64;
                    }
                }

                if self.so_delay != 0 {
                    self.so_delay -= todo as i32;
                    if self.so_delay == 0 {
                        self.byte_ready_edge = 1;
                        self.byte_ready_level = 1;
                    }
                }

                // rotation.ts:627-630.
                self.accum = self
                    .accum
                    .wrapping_add((cyc_sum_frv * todo) as u32);
                if self.accum as i64 >= count_new_bitcell {
                    self.accum = (self.accum as i64 - count_new_bitcell) as u32;
                }

                // rotation.ts:633-659.
                self.ue7_counter += todo as i32;
                if self.ue7_counter == 16 {
                    self.ue7_counter = self.ue7_dcba;
                    self.uf4_counter = (self.uf4_counter + 1) & 0xf;

                    if (self.uf4_counter & 0x3) == 2 {
                        self.last_read_data = ((self.last_read_data << 1) & 0x3fe)
                            | ((((self.uf4_counter + 0x1c) >> 4) & 0x01) as u32);
                        self.last_read_data &= 0x3ff;

                        self.write_next_bit(self.last_write_data & 0x80);

                        self.last_write_data = (self.last_write_data << 1) & 0xff;

                        self.accum = (cyc_sum_frv * 2) as u32;

                        self.bit_counter += 1;
                        if self.bit_counter == 8 {
                            self.bit_counter = 0;
                            self.last_write_data = self.gcr_write_value;

                            if (self.byte_ready_active & BRA_BYTE_READY) != 0 {
                                self.so_delay =
                                    16 - ((self.cycle_index as i32 + (todo as i32 - 1)) & 15);
                                if self.so_delay < 10 {
                                    self.so_delay += 16;
                                }
                            }
                        }
                    }
                }

                self.cycle_index = self.cycle_index.wrapping_add(todo as u32);
                ref_cycles -= todo;
            }
        }
    }

    /// PORT OF: rotation.ts:670-705 (rotation.c:572-610 rotation_1541_gcr_cycle).
    /// C `static`. Top-level GCR dispatcher.
    fn rotation_1541_gcr_cycle(&mut self, clk: u64) {
        // rotation.ts:675.
        let one_rotation: u64 = if self.frequency != 0 { 400_000 } else { 200_000 };

        // rotation.ts:678-680.
        let mut cpu_cycles = clk.wrapping_sub(self.rotation_last_clk);
        self.rotation_last_clk = clk;
        // rotation.ts:682-684.
        while cpu_cycles > one_rotation * 2 {
            cpu_cycles -= one_rotation;
        }

        // rotation.ts:687.
        let mut ref_cycles: u64 = cpu_cycles * (if self.frequency != 0 { 8 } else { 16 });

        // rotation.ts:690-693.
        let mut ref_advance_cycles = self.req_ref_cycles;
        self.req_ref_cycles = 0;
        ref_advance_cycles &= 15;
        ref_cycles += ref_advance_cycles;

        // rotation.ts:696-704.
        if ref_cycles > 0 {
            if ref_cycles > self.ref_advance {
                ref_cycles -= self.ref_advance;
                self.ref_advance = ref_advance_cycles;
                self.rotation_1541_gcr(ref_cycles);
            } else {
                self.ref_advance -= ref_cycles;
            }
        }
    }

    /// PORT OF: rotation.ts:712-716 (rotation.c:618-631 rotation_p64_get_delta).
    /// P64 OoS stub — panics with the spec marker (never silent).
    #[allow(dead_code)]
    fn rotation_p64_get_delta(&mut self) -> u32 {
        panic!("P64 disk images are not supported yet (PAL first; P64 is deferred)");
    }

    /// PORT OF: rotation.ts:721-725 (rotation.c:635-942 rotation_1541_p64).
    #[allow(dead_code)]
    fn rotation_1541_p64(&mut self, _ref_cycles: u64) {
        panic!("P64 disk images are not supported yet (PAL first; P64 is deferred)");
    }

    /// PORT OF: rotation.ts:730-734 (rotation.c:944-983 rotation_1541_p64_cycle).
    #[allow(dead_code)]
    fn rotation_1541_p64_cycle(&mut self) {
        panic!("P64 disk images are not supported yet (PAL first; P64 is deferred)");
    }

    /// PORT OF: rotation.ts:741-864 (rotation.c:989-1100 rotation_1541_simple).
    /// C `static`. "Very simple and fast emulation for perfect images like those
    /// coming from dxx files." Used when complicated_image_loaded == 0.
    fn rotation_1541_simple(&mut self, clk: u64) {
        self.req_ref_cycles = 0;

        // rotation.ts:748-750.
        let mut delta = clk.wrapping_sub(self.rotation_last_clk);
        self.rotation_last_clk = clk;

        // rotation.ts:753-762.
        let mut tmp: i64 = 1_000_000;
        // rotation.ts:757 — `(long)wobble_factor * 1000000 / 3200000` (trunc).
        tmp += (self.wobble_factor as i64 * 1_000_000) / 3_200_000;
        tmp *= 30_000;
        // PL-7: NO `rpm || 30000` guard — divide unconditionally.
        let rpmscale: i64 = tmp / self.rpm as i64;

        let mut bits_moved: i64 = 0;
        while delta > 0 {
            let tdelta = if delta > 1000 { 1000 } else { delta };
            delta -= tdelta;
            self.accum = self.accum.wrapping_add(
                ROT_SPEED_BPS[self.frequency][self.speed_zone].wrapping_mul(tdelta as u32),
            );
            bits_moved += self.accum as i64 / rpmscale;
            self.accum = (self.accum as i64 % rpmscale) as u32;
        }

        if self.read_write_mode {
            // rotation.ts:773-838 — READ path.
            let mut off = self.gcr_head_offset;
            // rotation.ts:783 — `last_read_data = rptr->last_read_data << 7;`
            let mut last_read_data: u32 = self.last_read_data << 7;
            let mut bit_counter = self.bit_counter;

            // rotation.ts:787-793 — initial `byte` window.
            let track = self.current_track().cloned();
            let track_loaded = self.gcr_image_loaded != 0 && track.is_some();
            let mut byte: u32 = if !track_loaded {
                0
            } else {
                let t = track.as_ref().unwrap();
                ((*t.data.get((off >> 3) as usize).unwrap_or(&0) as u32) << (off & 7)) & 0xffff_ffff
            };

            // rotation.ts:795-831 — `while (bits_moved-- != 0)`.
            while bits_moved != 0 {
                bits_moved -= 1;
                // rotation.ts:797 — `byte <<= 1; off++;`
                byte <<= 1;
                off = off.wrapping_add(1);
                if off & 7 == 0 {
                    if (off >> 3) >= self.gcr_current_track_size as u32 {
                        off = 0;
                    }
                    byte = if !track_loaded {
                        0
                    } else {
                        let t = track.as_ref().unwrap();
                        *t.data.get((off >> 3) as usize).unwrap_or(&0) as u32
                    };
                }

                // rotation.ts:811-814.
                last_read_data <<= 1;
                last_read_data |= byte & 0x80;
                self.last_write_data = (self.last_write_data << 1) & 0xff;

                // sync test on bits 7..16 — rotation.ts:817.
                if (!last_read_data) & 0x1ff80 != 0 {
                    bit_counter += 1;
                    if bit_counter == 8 {
                        bit_counter = 0;
                        // rotation.ts:821 — `GCR_read = (uint8_t)(last_read_data >> 7);`
                        self.gcr_read = ((last_read_data >> 7) & 0xff) as u8;
                        self.last_write_data = self.gcr_read;
                        if (self.byte_ready_active & BRA_BYTE_READY) != 0 {
                            self.byte_ready_edge = 1;
                            self.byte_ready_level = 1;
                        }
                    }
                } else {
                    bit_counter = 0;
                }
            }

            // rotation.ts:835-838.
            self.last_read_data = (last_read_data >> 7) & 0x3ff;
            self.bit_counter = bit_counter;
            self.gcr_head_offset = off;
            if self.gcr_read == 0 {
                self.gcr_read = 0x11;
            }
        } else {
            // rotation.ts:840-863 — WRITE path.
            while bits_moved != 0 {
                bits_moved -= 1;
                self.last_read_data = (self.last_read_data << 1) & 0x3fe;
                if (self.last_read_data & 0xf) == 0 {
                    self.last_read_data |= 1;
                }
                // rotation.ts:847 (D47) — emit current bit BEFORE shift.
                self.write_next_bit(self.last_write_data & 0x80);
                self.last_write_data = (self.last_write_data << 1) & 0xff;
                self.bit_counter += 1;
                if self.bit_counter == 8 {
                    self.bit_counter = 0;
                    self.last_write_data = self.gcr_write_value;
                    if (self.byte_ready_active & BRA_BYTE_READY) != 0 {
                        self.byte_ready_edge = 1;
                        self.byte_ready_level = 1;
                    }
                }
            }
            // rotation.ts:862 — force the GCR engine for all future rotations.
            self.complicated_image_loaded = 1;
        }
    }

    /// PORT OF: rotation.ts:871-890 (rotation.c:1106-1125 rotation_rotate_disk).
    pub fn rotate_disk(&mut self, clk: u64) {
        if (self.byte_ready_active & BRA_MOTOR_ON) == 0 {
            self.req_ref_cycles = 0;
            return;
        }

        self.rotation_do_wobble(clk);

        if self.complicated_image_loaded != 0 {
            if self.p64_image_loaded != 0 {
                // P64 is out of scope for the port: stub, never silent.
                panic!(
                    "P64 disk images are not supported yet (PAL first; P64 is deferred)"
                );
            }
            self.rotation_1541_gcr_cycle(clk);
        } else {
            self.rotation_1541_simple(clk);
        }
    }

    /// PORT OF: rotation.ts:895-901 (rotation.c:1134-1143 rotation_sync_found).
    /// VICE signature `uint8_t rotation_sync_found(drive_t *dptr)`.
    #[inline]
    pub fn sync_found(&self) -> u8 {
        if !self.read_write_mode || self.attach_clk != 0 {
            return 0x80;
        }
        if self.last_read_data == 0x3ff {
            0
        } else {
            0x80
        }
    }

    /// PORT OF: rotation.ts:909-928 (rotation.c:1145-1165 rotation_byte_read).
    /// Writes `dptr->GCR_read` and returns void (the assembled byte is read at
    /// the call site via [`pra_pin`]).
    pub fn byte_read(&mut self, clk: u64) {
        // Spec 784 loader-lens — PASSIVE read-set instrumentation. This is the
        // via2d `read_pra`/`GCR_read` consume point: one GCR data byte latched off
        // the disk surface. Count it so the loader-lens can tell a sector the drive
        // physically READ from one the head merely rotated past (the 78×T35 bug).
        // Never read by the emulation → zero behavioural effect (see field doc).
        self.gcr_read_count = self.gcr_read_count.wrapping_add(1);
        if self.attach_clk != 0 {
            if clk.wrapping_sub(self.attach_clk) < DRIVE_ATTACH_DELAY {
                self.gcr_read = 0;
            } else {
                self.attach_clk = 0;
            }
        } else if self.attach_detach_clk != 0 {
            if clk.wrapping_sub(self.attach_detach_clk) < DRIVE_ATTACH_DETACH_DELAY {
                self.gcr_read = 0;
            } else {
                self.attach_detach_clk = 0;
            }
        } else {
            self.rotate_disk(clk);
        }
        self.req_ref_cycles = 0;
    }

    // =========================================================================
    // SECTION 6 — drive.c head helpers the engine + via2d wire to (drive.ts)
    // =========================================================================

    /// [`Self::set_half_track_side`] on side 0 — the 1541's `drive_set_half_track(num, 0)`.
    pub fn set_half_track(&mut self, num: u32) {
        self.set_half_track_side(num, 0);
    }

    /// PORT OF: drive.ts:1153-1225 (drive.c:689-733 drive_set_half_track). Clamp [2,84]
    /// (`DRIVE_HALFTRACKS_1541` for the 1541 and 1570, `DRIVE_HALFTRACKS_1571` for the 1571:
    /// both 84), store the side, select `gcr.tracks[num - 2 + side * tmp]`, rescale the head
    /// offset by the new track size, update the active track size.
    pub fn set_half_track_side(&mut self, mut num: u32, side: i32) {
        self.stale_slot = None;
        // drive.ts:1161-1171.
        if num > DRIVE_HALFTRACKS_1541_U32 {
            num = DRIVE_HALFTRACKS_1541_U32;
        }
        if num < 2 {
            num = 2;
        }

        if self.current_half_track != num || self.side != side {
            self.current_half_track = num;
            // P64 pulse-stream reset is OoS (no-op).
        }
        self.side = side;

        // drive.ts:1200-1224, with drive.c:719-723's `side * tmp` in the slot.
        let idx = self.track_idx();
        match self.image.as_ref().and_then(|img| img.tracks.get(idx)) {
            Some(trk) => {
                let new_size = trk.size;
                if self.gcr_current_track_size != 0 {
                    self.gcr_head_offset = ((self.gcr_head_offset as u64 * new_size as u64)
                        / self.gcr_current_track_size as u64)
                        as u32;
                } else {
                    self.gcr_head_offset = 0;
                }
                self.gcr_current_track_size = new_size;
            }
            None => {
                self.gcr_current_track_size = 0;
                self.gcr_head_offset = 0;
            }
        }
    }

    /// fdd.c:708 `drv->drive->current_half_track = (drv->track + 1) * 2`: the WD's seek pulse
    /// assigns the half-track and nothing else — no `drive_set_half_track`, so the track the
    /// engine reads (`GCR_track_start_ptr`, its size, the head offset) stays what the last
    /// `drive_set_half_track` chose until the next one (a VIA2 step, a side select, an attach).
    pub fn assign_half_track_raw(&mut self, half_track: u32) {
        if self.stale_slot.is_none() {
            self.stale_slot = Some(self.track_idx());
        }
        self.current_half_track = half_track;
    }

    /// PORT OF: drive.ts:1231-1242 (drive.c:739-747 drive_move_head). Step the
    /// head by ±1/±2 half-tracks. VICE calls `drive_gcr_data_writeback(drive)`
    /// BEFORE stepping (drive.ts:1235) so any dirty track at the current head
    /// position is flushed to the image before the head leaves it — we do the
    /// same here. (`drive_sound_head` is a no-op headless.)
    pub fn move_head(&mut self, step: i32) {
        self.drive_gcr_data_writeback();
        let new = (self.current_half_track as i32 + step).max(2) as u32;
        // drive.c:743 — the side is kept.
        self.set_half_track_side(new, self.side);
    }

    /// PORT OF: drive.ts:1253-1367 (drive.c:749-847 drive_gcr_data_writeback). If the
    /// current track is dirty, serialize it back into the raw on-disk image bytes via
    /// [`GcrImage::write_half_track_on_side`] and clear the dirty flag.
    ///
    /// VICE always writes the requested track for GCR images (no extend needed);
    /// for D64 it writes the in-range track, and a track past the image is dropped under
    /// the default extend policy (`DRIVE_EXTEND_NEVER`), which the D64 writer's refusal
    /// of a track past its image amounts to. The one extension that does happen is the
    /// side-2 write of a D64 in a 1570/1571 (drive.c:779-848; see
    /// [`GcrImage::write_half_track_on_side`]). Returns whether a flush ran.
    pub fn drive_gcr_data_writeback(&mut self) -> bool {
        // drive.c:759 — `if (drive->image == NULL) return;`
        if self.image.is_none() {
            return false;
        }
        // drive.c:780 — `if (!drive->GCR_dirty_track) return;`
        if self.gcr_dirty_track == 0 {
            return false;
        }

        // The half-track to flush. VICE uses `current_half_track + side*tmp`;
        // side is 0 for the 1541, so it is `current_half_track`. We use the
        // recorded `dirty_half_track` (the head position at write time) which
        // equals `current_half_track` here (the flush precedes the step).
        let half_track = self.folded_half_track(self.dirty_half_track) as usize;

        // No write-back target wired (e.g. snapshot-restored disk): the in-memory
        // GCR already carries the write; nothing to serialize.
        let folded = match self.writeback_bytes.take() {
            Some(mut bytes) => {
                let folded = self.fold_dirty_track(&mut bytes, half_track);
                self.writeback_bytes = Some(bytes);
                folded
            }
            None => false,
        };
        // Always clear the dirty flag (matches every VICE return path).
        self.gcr_dirty_track = 0;
        if folded {
            self.writeback_gen = self.writeback_gen.wrapping_add(1);
        }
        folded
    }

    /// Serialize `half_track`'s GCR into `bytes` in the mounted format — the one
    /// encoder of the write-back, shared by the flush above and by
    /// [`Self::writeback_image`]. False when there is no format to write in.
    fn fold_dirty_track(&self, bytes: &mut Vec<u8>, half_track: usize) -> bool {
        match (self.image.as_ref(), self.writeback_kind) {
            (Some(image), Some(kind)) => {
                image.write_half_track_on_side(kind, bytes, half_track, self.read_only != 0, self.side);
                true
            }
            _ => false,
        }
    }

    /// The on-disk image as a write-back would leave it now: the write-back image
    /// with the pending dirty track folded in, built on a copy. Nothing on the
    /// drive changes — the dirty track stays dirty, the write-back image stays as it
    /// is. `None` without a write-back target.
    pub fn writeback_image(&self) -> Option<Vec<u8>> {
        let mut bytes = self.writeback_bytes.clone()?;
        if self.image.is_some() && self.gcr_dirty_track != 0 {
            self.fold_dirty_track(&mut bytes, self.folded_half_track(self.dirty_half_track) as usize);
        }
        Some(bytes)
    }

    /// Flush ALL pending dirty tracks (= VICE `drive_gcr_data_writeback_all`,
    /// drive.c:849-870, called at snapshot/detach/exit). For the single 1541
    /// here there is at most one dirty track, so this is `drive_gcr_data_writeback`.
    pub fn drive_gcr_data_writeback_all(&mut self) -> bool {
        self.drive_gcr_data_writeback()
    }

    // =========================================================================
    // SECTION 7 — via2d / drive wiring helpers (kept from the merged port)
    // =========================================================================

    /// Attach a GCR-encoded disk and park the head at track 18 (half-track 36),
    /// selecting that track's GCR buffer. Sets the attach-settle window.
    /// (= driveimage.ts disk_image_attach → drive_set_half_track + attach_clk.)
    ///
    /// `writeback` carries the raw on-disk image bytes + format the dirty GCR
    /// track is serialized back into on a head move / detach / explicit flush
    /// (= VICE `fsimage->fd` + `image->type`). `None` ⇒ no write-back target
    /// (the GCR image is the only copy, e.g. a snapshot-restored disk).
    pub fn attach(&mut self, image: GcrImage, clk: u64) {
        self.attach_with_writeback(image, clk, None);
    }

    /// [`attach`] with an explicit write-back target (`bytes`, `kind`, `read_only`).
    /// [`attach`]: Rotation::attach
    pub fn attach_with_writeback(
        &mut self,
        image: GcrImage,
        clk: u64,
        writeback: Option<(Vec<u8>, WritebackKind, bool)>,
    ) {
        self.image = Some(image);
        self.track_gen = self.track_gen.wrapping_add(1);
        self.gcr_image_loaded = 1;
        // VICE `drive_image_attach` (driveimage.c:222) decides HERE which of the
        // two rotation engines this medium runs on, and it re-decides on every
        // attach — including back to 0 for a dxx image:
        //
        //   complicated_image_loaded = (P64 || G64 || G71)
        //
        // `docs/internal/vice-1541-arch.md:231` writes that rule down and it was never
        // implemented: the flag was only ever SET (by a write, or a snapshot
        // restore) and never cleared, so it stayed at its power-on 0. Measured
        // across the 7-game gate, five of the seven titles — every G64 — ran on
        // `rotation_1541_simple` while VICE runs the read-channel circuit for
        // exactly those images. The protected loaders were green against a
        // channel VICE does not use for them.
        //
        // A caller that hands over a writeback kind tells us what the medium IS;
        // without one (a raw GcrImage, e.g. a synthesised fixture) keep the
        // conservative simple engine, which is what a dxx image gets.
        self.complicated_image_loaded = match writeback.as_ref().map(|(_, k, _)| k) {
            Some(WritebackKind::G64) | Some(WritebackKind::G71) => 1,
            _ => 0,
        };
        // drive.c:719 — the image type decides where side 1 starts.
        self.image_g71 = matches!(writeback.as_ref().map(|(_, k, _)| k), Some(WritebackKind::G71));
        self.gcr_current_track_size = 0;
        self.gcr_head_offset = 0;
        match writeback {
            Some((bytes, kind, read_only)) => {
                self.writeback_bytes = Some(bytes);
                self.writeback_kind = Some(kind);
                self.read_only = read_only as i32;
            }
            None => {
                self.writeback_bytes = None;
                self.writeback_kind = None;
            }
        }
        self.gcr_dirty_track = 0;
        self.dirty_half_track = 0;
        // Force track (re)selection at the current half-track, on the side it is on
        // (driveimage.c:186 `drive_set_half_track(current_half_track, side)`).
        let ht = self.current_half_track;
        self.current_half_track = 0; // force the != check in set_half_track
        self.set_half_track_side(ht, self.side);
        self.attach_clk = if clk == 0 { 1 } else { clk };
        // driveimage.c:187 — an attach while the last detach is still on record opens
        // the attach-after-detach window too.
        if self.detach_clk > 0 {
            self.attach_detach_clk = self.attach_clk;
        }
        self.rotation_last_clk = clk;
    }

    /// Read out the activity LED's brightness for the last period, 0..1000.
    ///
    /// PORT OF: `drive_led_update` (drive.c:888-922). Close the open interval
    /// (the LED was `on_now` since `led_last_change_clk`), divide the accumulated
    /// on-time by the period since the last read-out, and bend the result with
    /// the square-root curve VICE applies because the eye perceives brightness
    /// far earlier in the duty cycle than linearly.
    ///
    /// `&mut self` because reading CONSUMES the accumulator — the answer is
    /// "how busy since you last asked", which is the only question with a stable
    /// meaning when several clients poll at different rates.
    pub fn led_pwm(&mut self, clk: u64, on_now: bool) -> u32 {
        if on_now {
            self.led_active_ticks += clk.wrapping_sub(self.led_last_change_clk);
        }
        self.led_last_change_clk = clk;

        let period = clk.wrapping_sub(self.led_last_uiupdate_clk);
        self.led_last_uiupdate_clk = clk;
        if period == 0 {
            // drive.c:898 — no time passed, so there is nothing to average over.
            return self.led_last_pwm;
        }

        // drive.c:902-909 — clamp, because a reset or an attach can leave more
        // on-time on the books than the period it is measured against.
        let raw = if self.led_active_ticks > period {
            1000u64
        } else {
            self.led_active_ticks * 1000 / period
        };
        self.led_active_ticks = 0;
        let pwm = (1000.0 * (raw as f64 / 1000.0).sqrt()) as u32;
        self.led_last_pwm = pwm;
        pwm
    }

    /// Detach the disk. VICE's `drive_image_detach` flushes any dirty track
    /// (`drive_gcr_data_writeback`) BEFORE releasing the GCR buffer
    /// (driveimage.ts disk_image_detach), so an eject persists a pending write.
    pub fn detach(&mut self) {
        self.drive_gcr_data_writeback();
        self.image = None;
        self.track_gen = self.track_gen.wrapping_add(1);
        self.gcr_image_loaded = 0;
        self.gcr_current_track_size = 0;
        self.gcr_head_offset = 0;
        self.writeback_bytes = None;
        self.writeback_kind = None;
        self.image_g71 = false;
        self.gcr_dirty_track = 0;
        self.dirty_half_track = 0;
    }

    /// [`Self::detach`] as a disk EJECT at drive clock `clk`: the disk passing the
    /// write-protect sensor on its way out darkens it for DRIVE_DETACH_DELAY
    /// (driveimage.c:278 `drive->detach_clk = diskunit_clk`). This is how the DOS
    /// notices a removal; a mechanism swap that is not an eject calls `detach`.
    pub fn eject(&mut self, clk: u64) {
        self.detach();
        self.detach_clk = if clk == 0 { 1 } else { clk };
    }

    /// Take the (possibly mutated) raw on-disk image bytes out for the daemon to
    /// persist / hash / snapshot. Flushes any pending dirty track first
    /// (= VICE `drive_gcr_data_writeback_all` before reading `fsimage->fd`), then
    /// returns a clone of the current image bytes (the write-back target stays
    /// installed so subsequent writes keep accumulating).
    pub fn writeback_bytes_synced(&mut self) -> Option<Vec<u8>> {
        self.drive_gcr_data_writeback_all();
        self.writeback_bytes.clone()
    }

    /// True if there is a dirty GCR track pending flush (a write occurred since
    /// the last writeback).
    #[inline]
    pub fn has_dirty_track(&self) -> bool {
        self.gcr_dirty_track != 0
    }

    /// Drive one bit-level write at the current head exactly as the rotation
    /// engine's WRITE path does (`write_next_bit`). This is the SAME call the
    /// engine makes internally on a drive write (rotation.rs:670/855); it is
    /// exposed only so a cross-crate integration test (the daemon's disk
    /// auto-persist proof) can produce a REAL dirty GCR track without booting the
    /// drive CPU + a full SAVE. Never called in product code (the engine has its
    /// own internal caller). Marked `#[doc(hidden)]` to keep it off the public API
    /// surface docs.
    #[doc(hidden)]
    pub fn write_one_bit_for_test(&mut self, value: u8) {
        self.write_next_bit(value);
    }

    /// VIA2 PRA pin input = the current `GCR_read` byte (via2d read_pra). The
    /// caller advances the model via [`byte_read`] first, then samples this.
    #[inline]
    pub fn pra_pin(&self) -> u8 {
        self.gcr_read
    }

    /// PORT OF: drive-writeprotect.c:34-76 `drive_writeprotect_sense` — returns 0x10
    /// (sensor lit: write-enabled, or no disk) / 0x00 (dark: write-protected, or a
    /// disk passing the sensor), and clears each window once it has elapsed (the
    /// via2d read_prb WPS path). The three windows in VICE's order: eject (dark),
    /// attach-after-detach (lit), attach (dark).
    pub fn writeprotect_sense(&mut self, clk: u64) -> u8 {
        if self.detach_clk != 0 {
            if clk.wrapping_sub(self.detach_clk) < DRIVE_DETACH_DELAY {
                return 0x0;
            }
            self.detach_clk = 0;
        }
        if self.attach_detach_clk != 0 {
            if clk.wrapping_sub(self.attach_detach_clk) < DRIVE_ATTACH_DETACH_DELAY {
                return 0x10;
            }
            self.attach_detach_clk = 0;
        }
        if self.attach_clk != 0 {
            if clk.wrapping_sub(self.attach_clk) < DRIVE_ATTACH_DELAY {
                return 0x0;
            }
            self.attach_clk = 0;
        }
        if self.gcr_image_loaded == 0 {
            return 0x10;
        }
        if self.read_only != 0 {
            0x0
        } else {
            0x10
        }
    }

    /// VIA2 PRB pin input default (DDRB=0): `sync | wps | 0x6f` (via2d read_prb).
    /// `sync_found` is sampled FIRST (while `attach_clk` may still be set), THEN
    /// `writeprotect_sense` clears the spin-up window.
    #[inline]
    pub fn prb_pin(&mut self, clk: u64) -> u8 {
        let sync = self.sync_found();
        let wps = self.writeprotect_sense(clk);
        sync | wps | 0x6f
    }

    /// `rpmscale` helper kept for the existing unit test (= rotation_1541_simple
    /// inner divisor with wobble_factor = 0).
    #[cfg(test)]
    fn rpmscale(&self) -> i64 {
        let mut tmp: i64 = 1_000_000;
        tmp += (self.wobble_factor as i64 * 1_000_000) / 3_200_000;
        tmp *= 30_000;
        tmp / self.rpm as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank_image() -> GcrImage {
        GcrImage::from_d64(&vec![0u8; 683 * 256])
    }

    /// Spec 907 — the head over header N's bits reports N (header part), over data N's
    /// bits N (data part); never the sector ahead.
    #[test]
    fn block_region_is_the_block_the_head_is_in() {
        let mut r = Rotation::new();
        r.attach(blank_image(), 0);
        let idx = r.track_idx();
        let raw = r.image.as_ref().unwrap().tracks[idx].clone();
        let bits = (raw.size as i64) * 8;
        let h0 = crate::gcr::gcr_find_sync(&raw, 0, bits);
        let d0 = crate::gcr::gcr_find_sync(&raw, h0, bits);
        let h1 = crate::gcr::gcr_find_sync(&raw, d0, bits);
        let mut hdr = [0u8; 4];
        crate::gcr::gcr_decode_block(&raw, h0, &mut hdr, 1);
        let n = hdr[2];
        r.gcr_head_offset = (h0 + 40) as u32;
        assert_eq!(r.block_region_at_head(), Some((n, false)));
        r.gcr_head_offset = (d0 + 40) as u32;
        assert_eq!(r.block_region_at_head(), Some((n, true)));
        r.gcr_head_offset = (h1 - 20) as u32;
        assert_eq!(r.block_region_at_head(), Some((n, true)), "still in data N just before header N+1");
    }

    /// Spec 907 — a sync that straddles the track's index (its ones split between the
    /// end and the start of the track) still starts a block.
    #[test]
    fn block_region_finds_a_sync_across_the_index() {
        let mut r = Rotation::new();
        r.attach(blank_image(), 0);
        let idx = r.track_idx();
        let (h0, n) = {
            let raw = &r.image.as_ref().unwrap().tracks[idx];
            let bits = (raw.size as i64) * 8;
            let h0 = crate::gcr::gcr_find_sync(raw, 0, bits);
            let mut hdr = [0u8; 4];
            crate::gcr::gcr_decode_block(raw, h0, &mut hdr, 1);
            (h0, hdr[2])
        };
        assert!(h0 >= 16 && h0 % 8 == 0, "first header sync ends on a byte boundary");
        // Rotate the track so only one byte of that sync's ones stays at the start.
        let k = (h0 / 8 - 1) as usize;
        {
            let t = &mut r.image.as_mut().unwrap().tracks[idx];
            t.data[..t.size].rotate_left(k);
        }
        r.invalidate_block_regions();
        let start = 8i64; // the header block now begins one byte into the track
        r.gcr_head_offset = (start + 40) as u32;
        assert_eq!(r.block_region_at_head(), Some((n, false)));
    }

    #[test]
    fn attach_parks_at_track18() {
        let mut r = Rotation::new();
        r.attach(blank_image(), 0);
        assert_eq!(r.current_half_track, 36);
        // Track 18 raw size = 7142.
        assert_eq!(r.gcr_current_track_size, 7142);
        assert_eq!(r.gcr_image_loaded, 1);
    }

    #[test]
    fn motor_off_does_not_rotate() {
        let mut r = Rotation::new();
        r.attach(blank_image(), 0);
        r.attach_clk = 0; // bypass settle
        r.byte_ready_active = BRA_BYTE_READY; // motor OFF
        let before = r.gcr_head_offset;
        r.rotate_disk(100_000);
        assert_eq!(r.gcr_head_offset, before, "head must not move with motor off");
    }

    #[test]
    fn rotation_advances_head_and_assembles_bytes() {
        let path =
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../../C64ReverseEngineeringMCP/samples/scramble_infinity.d64");
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(_) => return, // skip without sample
        };
        let mut r = Rotation::new();
        r.attach(GcrImage::from_d64(&bytes), 0);
        r.attach_clk = 0; // bypass settle window for the unit test
        r.read_write_mode = true;
        // Spin ~20000 drive cycles (well over one byte time).
        r.byte_read(20_000);
        assert!(r.gcr_head_offset > 0, "head advanced");
        // A sync should have been seen at some point → byte assembly ran.
        assert!(r.gcr_read != 0, "GCR_read populated");
    }

    #[test]
    fn sync_found_while_writing_is_not_found() {
        let mut r = Rotation::new();
        r.read_write_mode = false;
        assert_eq!(r.sync_found(), 0x80);
    }

    #[test]
    fn prb_pin_layout() {
        let mut r = Rotation::new();
        r.read_write_mode = true;
        r.attach_clk = 0; // settled — SYNC visible
        r.last_read_data = 0; // not sync
        // sync(0x80) | wps(0x10) | 0x6f = 0xff
        assert_eq!(r.prb_pin(0), 0xff);
        // When sync found (last_read_data == 0x3ff), PB7 clears → 0x7f.
        r.last_read_data = 0x3ff;
        assert_eq!(r.prb_pin(0), 0x7f);
    }

    #[test]
    fn rpmscale_default_is_1_000_000() {
        // rotation.ts:753-762: tmp=1_000_000; tmp += 0; tmp *= 30_000; tmp /= rpm.
        // = 30_000_000_000 / 30_000 = 1_000_000 (NOT 33333 — the old distilled
        // module-doc comment was wrong; the helper itself returned 1_000_000).
        let r = Rotation::new();
        assert_eq!(r.rpmscale(), 1_000_000);
    }


    // ── Spec 924 step 3 — the side, the index, rotation_init, 2 MHz ──────────

    /// A D71 of 1366 distinct blocks (block `n`, byte `k` = `(n * 7 + k) % 251`).
    fn synthetic_d71() -> Vec<u8> {
        let mut b = vec![0u8; crate::gcr::D71_FILE_SIZE];
        for blk in 0..crate::gcr::NUM_BLOCKS_1571 {
            for k in 0..256 {
                b[blk * 256 + k] = ((blk * 7 + k) % 251) as u8;
            }
        }
        b[crate::gcr::d71_linear_sector(18, 0).unwrap() * 256 + 3] = 0x80;
        b
    }

    /// drive.c:689-733 — side 1 of a D71 starts at slot 70, of a G71 at slot 84, and the
    /// head's active track size follows the slot it lands on. Side 0 is the 1541's index.
    #[test]
    fn the_track_index_follows_the_side_and_the_image_type() {
        let d71 = synthetic_d71();
        let mut r = Rotation::new();
        r.attach_with_writeback(GcrImage::from_d71(&d71), 0, Some((d71.clone(), WritebackKind::D71, false)));
        assert_eq!((r.side, r.track_idx()), (0, 34), "attach parks at half-track 36 on side 0");
        r.set_half_track_side(2, 1);
        assert_eq!(r.track_idx(), 70, "a D71's side 1 starts at slot 70");
        assert_eq!(r.gcr_current_track_size, r.image.as_ref().unwrap().tracks[70].size);
        assert_eq!(r.folded_half_track(2), 72);
        r.set_half_track_side(36, 0);
        assert_eq!(r.track_idx(), 34);
        assert_eq!(r.folded_half_track(36), 36);
        // move_head keeps the side (drive.c:743).
        r.set_half_track_side(10, 1);
        r.move_head(2);
        assert_eq!((r.current_half_track, r.side, r.track_idx()), (12, 1, 80));

        let mut hdr = vec![0u8; 12 + 168 * 8];
        hdr[..8].copy_from_slice(b"GCR-1571");
        hdr[9] = 168;
        hdr[10] = 0x0c;
        hdr[11] = 0x1e;
        let mut g = Rotation::new();
        g.attach_with_writeback(GcrImage::from_g71(&hdr), 0, Some((hdr.clone(), WritebackKind::G71, false)));
        assert_eq!(g.complicated_image_loaded, 1, "a G71 runs the circuit (driveimage.c:222)");
        g.set_half_track_side(2, 1);
        assert_eq!(g.track_idx(), 84, "a G71's side 1 starts at slot 84");
        g.detach();
        g.set_half_track_side(2, 1);
        assert_eq!(g.track_idx(), 70, "no image: 70");
    }

    /// A D71 is the simple engine (driveimage.c:222-224: G64, G71 and P64 only are complicated).
    #[test]
    fn a_d71_runs_the_simple_engine_and_a_g64_the_circuit() {
        let d71 = synthetic_d71();
        let mut r = Rotation::new();
        r.attach_with_writeback(GcrImage::from_d71(&d71), 0, Some((d71, WritebackKind::D71, false)));
        assert_eq!(r.complicated_image_loaded, 0);
    }

    /// A write on side 2 is folded into the D71 file at the sector index of track
    /// `ht / 2 + 35` — and only there.
    #[test]
    fn a_write_on_side_two_lands_in_the_d71_file() {
        let d71 = synthetic_d71();
        let mut r = Rotation::new();
        r.attach_with_writeback(GcrImage::from_d71(&d71), 0, Some((d71.clone(), WritebackKind::D71, false)));
        r.attach_clk = 0;
        r.set_half_track_side(36, 1); // side 2, track 18 → D71 track 53
        assert_eq!(r.track_idx(), 34 + 70);
        // Change a data byte of track 53 in the GCR the way a sector write would: re-encode
        // sector 4 of track 53 with new content.
        let slot = r.track_idx();
        let mut sector = [0xa5u8; 256];
        sector[0] = 0x42;
        {
            let img = r.image.as_mut().unwrap();
            assert_eq!(crate::gcr::gcr_write_sector(&mut img.tracks[slot], &sector, 4), crate::gcr::CBMDOS_FDC_ERR_OK);
        }
        r.write_next_bit(0); // marks the track dirty (and rewrites one bit)
        assert!(r.has_dirty_track());
        assert_eq!(r.dirty_half_track, 36);
        assert!(r.drive_gcr_data_writeback());
        let out = r.writeback_bytes.as_ref().unwrap();
        let lin = crate::gcr::d71_linear_sector(53, 4).unwrap();
        assert_eq!(&out[lin * 256..lin * 256 + 256], &sector[..], "the sector is in the file");
        // Every block outside track 53 is as it was.
        let t53 = crate::gcr::d71_linear_sector(53, 0).unwrap();
        for blk in 0..crate::gcr::NUM_BLOCKS_1571 {
            if (t53..t53 + 19).contains(&blk) {
                continue;
            }
            assert_eq!(&out[blk * 256..blk * 256 + 256], &d71[blk * 256..blk * 256 + 256], "block {blk}");
        }
        assert_eq!(r.writeback_gen, 1);
    }

    /// rotation.c:93-109 — `rotation_init` sets the speed switch and zeroes the circuit's
    /// counters, and leaves what `rotation_reset` owns alone.
    #[test]
    fn rotation_init_sets_the_frequency_and_zeroes_the_counters() {
        let mut r = Rotation::new();
        r.accum = 7;
        r.ue7_counter = 3;
        r.uf4_counter = 5;
        r.fr_randcount = 9;
        r.filter_counter = 2;
        r.filter_state = 1;
        r.filter_last_state = 1;
        r.write_flux = 1;
        r.pulse_head_position = 11;
        r.so_delay = 4;
        r.cycle_index = 8;
        r.ref_advance = 99;
        r.xor_shift32 = 1;
        r.last_read_data = 0x155;
        r.bit_counter = 6;
        r.seed = 77;
        r.speed_zone = 2;
        r.rotation_last_clk = 1234;
        r.init(1);
        assert_eq!(r.frequency, 1);
        assert_eq!(
            (r.accum, r.ue7_counter, r.uf4_counter, r.fr_randcount, r.filter_counter, r.filter_state, r.filter_last_state),
            (0, 0, 0, 0, 0, 0, 0)
        );
        assert_eq!((r.write_flux, r.pulse_head_position, r.so_delay, r.cycle_index, r.ref_advance), (0, 0, 0, 0, 0));
        assert_eq!(r.xor_shift32, 0x1234abcd);
        assert_eq!((r.last_read_data, r.bit_counter, r.seed, r.speed_zone, r.rotation_last_clk), (0x155, 6, 77, 2, 1234));
        r.init(0);
        assert_eq!(r.frequency, 0);
    }

    /// rotation.c:572-613 and :1019-1100 — at `frequency = 1` the platter turns half as far
    /// per drive cycle (the same time passes in twice the cycles): both engines.
    #[test]
    fn at_two_mhz_the_disk_turns_half_as_far_per_drive_cycle() {
        let d64 = synthetic_d64();
        let mk = |freq: usize, g64: bool| {
            let mut r = Rotation::new();
            let img = GcrImage::from_d64(&d64);
            r.attach_with_writeback(img, 0, Some((d64.clone(), if g64 { WritebackKind::G64 } else { WritebackKind::D64 }, false)));
            r.attach_clk = 0;
            r.complicated_image_loaded = g64 as i32;
            r.byte_ready_active |= BRA_MOTOR_ON;
            r.init(freq);
            r.rotation_last_clk = 0;
            r.rotate_disk(80_000);
            r.gcr_head_offset as i64
        };
        for g64 in [false, true] {
            let full = mk(0, g64);
            let half = mk(1, g64);
            assert!(full > 1000, "the head moved (circuit={g64}): {full}");
            assert!((full - 2 * half).abs() <= 16, "circuit={g64}: 1 MHz moved {full} bits, 2 MHz {half}");
        }
    }

    // ── write-back wiring ────────────────────────────────────────────────────

    /// A 35-track D64 with distinct per-sector content (so a write-back can be
    /// byte-checked after re-mount).
    fn synthetic_d64() -> Vec<u8> {
        use crate::gcr::{d64_linear_sector, d64_sectors_per_track, D64_TRACKS};
        let mut d = vec![0u8; 683 * 256];
        for track in 1..=D64_TRACKS {
            for sector in 0..d64_sectors_per_track(track) {
                let off = d64_linear_sector(track, sector, D64_TRACKS).unwrap() * 256;
                for i in 0..256 {
                    d[off + i] = (track ^ sector ^ (i as u8)) & 0xff;
                }
            }
        }
        d
    }

    /// A bit-level write through the rotation engine sets `gcr_dirty_track`, and
    /// `drive_gcr_data_writeback` then serializes the dirty half-track back into
    /// the write-back image bytes — i.e. a drive write persists.
    #[test]
    fn rotation_write_marks_dirty_and_writeback_persists() {
        let d64 = synthetic_d64();
        let img = GcrImage::from_d64(&d64);
        let mut r = Rotation::new();
        r.attach_with_writeback(
            img,
            0,
            Some((d64.clone(), WritebackKind::D64, false)),
        );
        r.attach_clk = 0; // settled

        // Nothing dirty yet.
        assert!(!r.has_dirty_track());
        assert!(!r.drive_gcr_data_writeback(), "no flush when clean");

        // Drive a single bit-level write at the current head (track 18). This is
        // exactly what the WRITE-path of the rotation engine calls.
        r.write_next_bit(1);
        assert!(r.has_dirty_track(), "write_next_bit set GCR_dirty_track");
        assert_eq!(r.dirty_half_track, 36, "dirtied the current half-track (T18)");

        // The flush serializes the dirty track and clears the flag.
        assert!(r.drive_gcr_data_writeback(), "flush ran");
        assert!(!r.has_dirty_track(), "dirty cleared after flush");

        // The write-back bytes are still a valid 174848-byte D64 (the writeback
        // re-encoded T18 from its GCR — a single flipped bit may corrupt one
        // T18 sector's GCR framing, but the image size + all OTHER tracks are
        // intact, which is the persistence contract we assert here).
        let bytes = r.writeback_bytes.as_ref().unwrap();
        assert_eq!(bytes.len(), d64.len(), "image size preserved");
        // Track 1 (untouched) must be byte-identical to the source.
        let t1_off = 0;
        assert_eq!(&bytes[t1_off..t1_off + 256 * 21], &d64[t1_off..t1_off + 256 * 21]);
    }

    /// A full sector write injected into the GCR track persists round-trip
    /// through the rotation write-back into the .d64 image and back out on
    /// re-mount (the behavioral "a sector write reaches the image" proof).
    #[test]
    fn rotation_sector_write_round_trips_through_writeback() {
        use crate::gcr::{
            d64_linear_sector, gcr_read_sector, gcr_write_sector, CBMDOS_FDC_ERR_OK, D64_TRACKS,
        };
        let d64 = synthetic_d64();
        let mut img = GcrImage::from_d64(&d64);

        // New payload for T18 S3 (T18 is the head-parked track).
        let track: u8 = 18;
        let sector: u8 = 3;
        let slot = (track as usize) * 2 - 2;
        let new_sector: Vec<u8> = (0..256).map(|i| (0x80u16 + i as u16) as u8).collect();
        assert_eq!(gcr_write_sector(&mut img.tracks[slot], &new_sector, sector), CBMDOS_FDC_ERR_OK);

        let mut r = Rotation::new();
        r.attach_with_writeback(img, 0, Some((d64.clone(), WritebackKind::D64, false)));
        r.attach_clk = 0;
        // Mark dirty as the engine would, at the head (T18 = half-track 36).
        r.gcr_dirty_track = 1;
        r.dirty_half_track = 36;

        // Flush + take the synced bytes.
        let bytes = r.writeback_bytes_synced().expect("writeback bytes");
        let off = d64_linear_sector(track, sector, D64_TRACKS).unwrap() * 256;
        assert_eq!(&bytes[off..off + 256], &new_sector[..], "sector write reached the .d64");

        // Re-mount the mutated image → the new sector decodes back.
        let img2 = GcrImage::from_d64(&bytes);
        let mut decoded = [0u8; 256];
        assert_eq!(gcr_read_sector(&img2.tracks[slot], &mut decoded, sector), CBMDOS_FDC_ERR_OK);
        assert_eq!(&decoded[..], &new_sector[..], "round-trips after re-mount");
    }

    /// Detach flushes a pending dirty track before releasing the GCR buffer.
    #[test]
    fn detach_flushes_pending_write() {
        let d64 = synthetic_d64();
        let img = GcrImage::from_d64(&d64);
        let mut r = Rotation::new();
        r.attach_with_writeback(img, 0, Some((d64.clone(), WritebackKind::D64, false)));
        r.attach_clk = 0;
        r.write_next_bit(0);
        assert!(r.has_dirty_track());
        // Detach must flush (clear dirty) before tearing the image down.
        r.detach();
        assert!(!r.has_dirty_track(), "detach flushed the dirty track");
        assert!(r.image.is_none());
        assert!(r.writeback_bytes.is_none());
    }

    /// BUG-064 — an eject darkens the write-protect sensor for DRIVE_DETACH_DELAY
    /// (that is what the DOS sees as a removal), and an insert right after it runs
    /// VICE's attach-after-detach window: lit, then dark, then the disk's own state.
    #[test]
    fn eject_darkens_the_sensor_and_a_quick_insert_runs_the_detach_windows() {
        let d64 = synthetic_d64();
        let mut r = Rotation::new();
        r.attach_with_writeback(GcrImage::from_d64(&d64), 0, Some((d64.clone(), WritebackKind::D64, false)));
        r.attach_clk = 0;
        assert_eq!(r.writeprotect_sense(10_000_000), 0x10, "a write-enabled disk: lit");
        // A plain detach (a mechanism swap) leaves no window.
        let mut plain = Rotation::new();
        plain.detach();
        assert_eq!(plain.writeprotect_sense(1), 0x10);

        let t = 10_000_000;
        r.eject(t);
        assert_eq!(r.writeprotect_sense(t + 1), 0x0, "the disk passing the sensor");
        assert_eq!(r.writeprotect_sense(t + DRIVE_DETACH_DELAY - 1), 0x0);
        assert_eq!(r.writeprotect_sense(t + DRIVE_DETACH_DELAY), 0x10, "empty drive: lit");
        assert_eq!(r.detach_clk, 0, "the window is consumed");

        // An insert while the eject is still on record (nobody sensed its end).
        let mut q = Rotation::new();
        q.attach_with_writeback(GcrImage::from_d64(&d64), 0, Some((d64.clone(), WritebackKind::D64, false)));
        q.attach_clk = 0;
        q.eject(t);
        q.attach_with_writeback(GcrImage::from_d64(&d64), t, Some((d64.clone(), WritebackKind::D64, false)));
        assert_eq!(q.attach_detach_clk, t);
        assert_eq!(q.writeprotect_sense(t + 1), 0x0, "still the eject window");
        assert_eq!(q.writeprotect_sense(t + DRIVE_DETACH_DELAY), 0x10, "attach-after-detach: lit");
        assert_eq!(q.writeprotect_sense(t + DRIVE_ATTACH_DETACH_DELAY), 0x0, "the attach window");
        assert_eq!(q.writeprotect_sense(t + DRIVE_ATTACH_DELAY), 0x10, "settled on the disk");
    }

    /// A read-only mount rejects the write-back (the image bytes are untouched).
    #[test]
    fn read_only_mount_rejects_writeback() {
        let d64 = synthetic_d64();
        let img = GcrImage::from_d64(&d64);
        let mut r = Rotation::new();
        r.attach_with_writeback(img, 0, Some((d64.clone(), WritebackKind::D64, true)));
        r.attach_clk = 0;
        r.write_next_bit(1);
        assert!(r.has_dirty_track());
        r.drive_gcr_data_writeback();
        // Read-only → write_dxx_half_track returned -1, bytes unchanged.
        assert_eq!(r.writeback_bytes.as_ref().unwrap(), &d64, "read-only image untouched");
    }

    /// Spec 924 open point 1 — fdd.c:708: a WD seek pulse moves `current_half_track` and nothing
    /// else, so the engine keeps reading the track of the last `drive_set_half_track`, and its
    /// size and head offset stay too, until the next `set_half_track` (a VIA2 step, a side select,
    /// an attach) brings the pointer to where the number already is.
    #[test]
    fn a_wd_seek_pulse_leaves_the_track_pointer_where_it_was() {
        let d64 = synthetic_d64();
        let mut r = Rotation::new();
        r.attach_with_writeback(GcrImage::from_d64(&d64), 0, Some((d64.clone(), WritebackKind::D64, false)));
        r.set_half_track(36);
        let idx = r.track_idx();
        assert_eq!(idx, 34);
        let size = r.gcr_current_track_size;
        r.assign_half_track_raw(40);
        assert_eq!(r.current_half_track, 40, "the number moved: PA0 and the write-back see it");
        assert_eq!(r.track_idx(), idx, "the data under the head did not");
        assert_eq!(r.gcr_current_track_size, size);
        r.assign_half_track_raw(44);
        assert_eq!(r.track_idx(), idx, "a second pulse keeps the first pointer");
        // A write lands in the old track's data, and is recorded against the new number.
        r.write_next_bit(1);
        assert!(r.has_dirty_track());
        assert_eq!(r.dirty_half_track, 44);
        r.set_half_track(44);
        assert_eq!(r.track_idx(), 42, "the next drive_set_half_track resolves it");
        assert_ne!(r.gcr_current_track_size, 0);
        // The 1541 never gets a stale slot: its number and its pointer always agree.
        let mut q = Rotation::new();
        q.attach_with_writeback(GcrImage::from_d64(&d64), 0, Some((d64.clone(), WritebackKind::D64, false)));
        q.move_head(2);
        assert_eq!(q.track_idx(), q.current_half_track as usize - 2);
    }
}
