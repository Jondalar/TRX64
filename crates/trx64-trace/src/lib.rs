//! trx64-trace — binary TraceOp encoder.
//!
//! Writes `.c64retrace` frames byte-identical to the TS `binary-format.ts` /
//! `binary-log-writer.ts` (the immovable trace format = the conformance oracle).
//! Implements [`trx64_core::Observer`], so the core stays agnostic to the sink.
//!
//! On-disk layout (little-endian), authoritative per binary-format.ts:
//!   FileHeader := MAGIC(8) version(u16) flags(u16) metaLen(u32) metaJson(metaLen)
//!   MARK (0x01):            op(1) cycle(f64) len(u16) label(len ≤ 200)
//!       TRX64 writes one kind: the media record (`media/1 …`, Spec 909), a medium
//!       going in or out while the trace runs. Every reader skips a MARK by its length.
//!   CPU_STEP (0x10):        op(1) cycle(f64) pc(u16) opcode(u8) a x y sp p b1 b2  = 19 bytes
//!   RAM/IO_WRITE (0x11/0x12): op(1) cycle(f64) addr(u16) value(u8) pc(u16)
//!       access(u8, bit0=r/w, bit7=hasOld) oldValue(u8)                            = 16 bytes
//!   DRIVE_CPU_STEP (0x30):  same layout as CPU_STEP — 19 bytes total
//!   DRIVE_RAM_WRITE (0x31): same layout as RAM_WRITE — 16 bytes total
//!   DRIVE_HEAD (0x34):      op(1) cycle(f64) halftrack(u8) sector(u8) — 11 bytes (Spec 784)
//!   CART_READ (0x36):       op(1) cycle(f64) bank(u16) slot(u8) off_lo(u16) off_hi(u16)
//!       bytes(u32)                                                        — 20 bytes (Spec 785)
//!   BLOCK_READ2 (0x37):     op(1) drv_clk f64(8) c64_clk f64(8) halftrack(u8) sector(u8)
//!       header_bytes(u16) data_bytes(u16)                                 — 23 bytes (Spec 907)
//!   KAWARI_CPU_STEP (0x38): same layout as CPU_STEP — 19 bytes; the Kawari co-processor's
//!       instruction, stamped with the C64 master clock it completed in (Spec 927 §5.10)
//!     (0x32/0x33 are RESERVED in binary-format.ts for VIA_REG_WRITE / GCR_EVENT.)
//!
//! access/oldValue (Spec 753): WRITE records carry the pre-write value for RAM
//! (addr in $0002..$D000) — the RAM byte the store replaced, which under a banked-in
//! ROM or cart is NOT the byte a CPU read shows; reads and I/O-window writes omit it (hasOld=0).

use trx64_core::{BusKind, Observer};

/// TraceOp opcodes — MUST match TS `binary-format.ts` (the contract).
#[repr(u8)]
#[derive(Clone, Copy, Debug)]
pub enum TraceOp {
    Mark = 0x01,
    CpuStep = 0x10,
    RamWrite = 0x11,
    IoWrite = 0x12,
    VicRegWrite = 0x20,
    IecLine = 0x23,
    /// Drive 1541 CPU instruction retire (op 0x30 — binary-format.ts DRIVE_CPU_STEP).
    DriveCpuStep = 0x30,
    /// Drive 1541 memory bus access (op 0x31 — binary-format.ts DRIVE_RAM_WRITE).
    DriveRamWrite = 0x31,
    /// Drive 1541 disk-mechanism head position (op 0x34): halftrack + sector under
    /// head. Spec 784 loader-lens; emitted only when the `drive-mechanism` channel is
    /// armed on command — never present in parity/oracle traces. 0x34 (NOT 0x32/0x33,
    /// which binary-format.ts reserves for VIA_REG_WRITE / GCR_EVENT).
    DriveHead = 0x34,
    /// Spec 784 loader-lens READ-SET (op 0x35): one record per physical block the
    /// drive actually READ (latched ≥1 GCR byte off) — halftrack + sector + byte count.
    /// The head-position lane (0x34) records every transition; THIS lane keeps only the
    /// consumed sectors, the ground-truth read-set validate_extraction diffs a manifest
    /// against. Emitted only when the `drive-mechanism` channel is armed.
    BlockRead = 0x35,
    /// Spec 785 C1 CART read-set (op 0x36): the CARTRIDGE counterpart of 0x35 — one
    /// record per BANK RESIDENCY, carrying the bank, the window (ROML/ROMH), the
    /// range of window offsets touched and the number of reads the mapper served.
    /// Where the disk lane's authority is the drive's own byte latch, this lane's is
    /// the mapper's own read: independent of whether the C64 kept the bytes.
    /// Emitted only when the `cart-read` channel is armed.
    CartRead = 0x36,
    /// Spec 907 READ-SET v2 (op 0x37): replaces 0x35 for new captures. One record per
    /// (half-track, sector) bucket, credited to the block the head was IN, with the
    /// header-block bytes and the data-block bytes apart, and BOTH clocks: the drive's
    /// own (restarts at 0 on a drive cold reset) and the C64 master clock (comparable
    /// with every C64-side event). 0x35 stays decodable for old captures.
    BlockRead2 = 0x37,
    /// Spec 927 §5.10 — the Kawari VIC-II co-processor's instruction retire (op 0x38):
    /// CPU_STEP's layout, the registers as the next instruction sees them, the C64
    /// master clock of the cycle it completed in. Emitted only when the `kawari-coproc`
    /// channel is armed.
    KawariCpuStep = 0x38,
}

pub const MAGIC: &[u8; 8] = b"C64RETR1";
pub const FORMAT_VERSION: u16 = 2;

/// Longest MARK label in bytes (= the TS `encodeMark` cap).
pub const MARK_LABEL_MAX: usize = 200;

pub const ACCESS_READ: u8 = 0;
pub const ACCESS_WRITE: u8 = 1;

/// Forensic firehose sink: encodes events little-endian into a growable buffer.
pub struct FrameSink {
    pub buf: Vec<u8>,
}

impl FrameSink {
    /// Create a sink with the file header already written, capturing `meta` JSON.
    pub fn with_header(meta_json: &str) -> Self {
        let mut buf = Vec::with_capacity(1 << 16);
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // flags
        let meta = meta_json.as_bytes();
        buf.extend_from_slice(&(meta.len() as u32).to_le_bytes());
        buf.extend_from_slice(meta);
        Self { buf }
    }

    /// Create a header-less sink (events appended to an existing file's stream).
    pub fn events_only() -> Self {
        Self { buf: Vec::with_capacity(1 << 16) }
    }

    #[inline]
    fn write_cpu_step(
        &mut self,
        cycle: u64,
        pc: u16,
        opcode: u8,
        a: u8,
        x: u8,
        y: u8,
        sp: u8,
        p: u8,
        b1: u8,
        b2: u8,
    ) {
        self.buf.push(TraceOp::CpuStep as u8);
        self.buf.extend_from_slice(&(cycle as f64).to_le_bytes());
        self.buf.extend_from_slice(&pc.to_le_bytes());
        self.buf.push(opcode);
        self.buf.push(a);
        self.buf.push(x);
        self.buf.push(y);
        self.buf.push(sp);
        self.buf.push(p);
        self.buf.push(b1);
        self.buf.push(b2);
    }

    /// Encode a DRIVE_CPU_STEP (0x30) record — same layout as CPU_STEP (0x10).
    ///
    /// Emitted by the `drive8-cpu` trace domain (sampled at C64 instruction
    /// boundaries, deduplicated by PC). The `opcode`/`b1`/`b2` fields are 0 in
    /// the sampled path (the TS oracle does not observe per-instruction operands
    /// from the drive; see integrated-session.ts:855 ADR-015 note).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn write_drive_cpu_step(
        &mut self,
        cycle: u64,
        pc: u16,
        a: u8,
        x: u8,
        y: u8,
        sp: u8,
        p: u8,
    ) {
        self.buf.push(TraceOp::DriveCpuStep as u8);
        self.buf.extend_from_slice(&(cycle as f64).to_le_bytes());
        self.buf.extend_from_slice(&pc.to_le_bytes());
        self.buf.push(0); // opcode: not observable in sampled mode
        self.buf.push(a);
        self.buf.push(x);
        self.buf.push(y);
        self.buf.push(sp);
        self.buf.push(p);
        self.buf.push(0); // b1: not observable
        self.buf.push(0); // b2: not observable
    }

    /// Encode a KAWARI_CPU_STEP (0x38) record — CPU_STEP's layout, every field observed.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn write_kawari_cpu_step(
        &mut self,
        cycle: u64,
        pc: u16,
        opcode: u8,
        a: u8,
        x: u8,
        y: u8,
        sp: u8,
        p: u8,
        b1: u8,
        b2: u8,
    ) {
        self.write_cpu_step(cycle, pc, opcode, a, x, y, sp, p, b1, b2);
        let at = self.buf.len() - 19;
        self.buf[at] = TraceOp::KawariCpuStep as u8;
    }

    /// Encode a DRIVE_HEAD (0x34) record: the 1541 disk-mechanism state — which
    /// physical (halftrack, sector) the read head is over at `cycle`. Loader-agnostic
    /// ground truth for the SOURCE of decoded bytes (Spec 784 landing-map). Layout:
    /// op(1) cycle(f64) halftrack(u8) sector(u8, 0xff = between sectors) = 11 bytes.
    /// Emitted ONLY when the `drive-mechanism` channel is armed (never in parity traces).
    /// Encode a MARK (0x01): op(1) cycle(f64) len(u16) label(len). The label is cut
    /// at [`MARK_LABEL_MAX`] bytes, on a character boundary — the TS encoder caps it
    /// at 200 and its streaming reader sizes its window by that cap.
    pub fn write_mark(&mut self, cycle: u64, label: &str) {
        let mut end = label.len().min(MARK_LABEL_MAX);
        while !label.is_char_boundary(end) {
            end -= 1;
        }
        let bytes = &label.as_bytes()[..end];
        self.buf.push(TraceOp::Mark as u8);
        self.buf.extend_from_slice(&(cycle as f64).to_le_bytes());
        self.buf.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        self.buf.extend_from_slice(bytes);
    }

    #[inline]
    pub fn write_drive_head(&mut self, cycle: u64, halftrack: u8, sector: u8) {
        self.buf.push(TraceOp::DriveHead as u8);
        self.buf.extend_from_slice(&(cycle as f64).to_le_bytes());
        self.buf.push(halftrack);
        self.buf.push(sector);
    }

    /// Encode a BLOCK_READ2 (0x37) record: the 1541 read-set of one (halftrack, sector)
    /// bucket (Spec 907). Layout: op(1) drv_clk f64(8) c64_clk f64(8) halftrack(u8)
    /// sector(u8) header_bytes u16 LE data_bytes u16 LE = 23 bytes. `sector` 0xff = the
    /// half-track has no header (every byte is then a data byte). Emitted ONLY when the
    /// `drive-mechanism` channel is armed.
    #[inline]
    pub fn write_block_read2(
        &mut self,
        drv_clk: u64,
        c64_clk: u64,
        halftrack: u8,
        sector: u8,
        header_bytes: u16,
        data_bytes: u16,
    ) {
        self.buf.push(TraceOp::BlockRead2 as u8);
        self.buf.extend_from_slice(&(drv_clk as f64).to_le_bytes());
        self.buf.extend_from_slice(&(c64_clk as f64).to_le_bytes());
        self.buf.push(halftrack);
        self.buf.push(sector);
        self.buf.extend_from_slice(&header_bytes.to_le_bytes());
        self.buf.extend_from_slice(&data_bytes.to_le_bytes());
    }

    /// Encode a BLOCK_READ (0x35) record (superseded by 0x37 for new captures): the 1541 read-set — the drive latched
    /// `bytes` GCR data bytes off physical (halftrack, sector) before the head moved
    /// on. Loader-agnostic ground truth of which block the loader actually READ
    /// (Spec 784). Layout: op(1) cycle(f64) halftrack(u8) sector(u8) bytes(u16 LE) =
    /// 13 bytes. Emitted ONLY when the `drive-mechanism` channel is armed.
    #[inline]
    pub fn write_block_read(&mut self, cycle: u64, halftrack: u8, sector: u8, bytes: u16) {
        self.buf.push(TraceOp::BlockRead as u8);
        self.buf.extend_from_slice(&(cycle as f64).to_le_bytes());
        self.buf.push(halftrack);
        self.buf.push(sector);
        self.buf.extend_from_slice(&bytes.to_le_bytes());
    }

    /// Encode a CART_READ (0x36) record: the cartridge read-set — while `bank` was
    /// the bank serving `slot` (0 = ROML $8000-$9FFF, 1 = ROMH $A000-$BFFF /
    /// $E000-$FFFF), the CPU read `bytes` bytes out of it, touching window offsets
    /// `off_lo..=off_hi` (Spec 785 C1). `cycle` is the C64 master clock of the
    /// residency's FIRST served read. Layout: op(1) cycle(f64) bank(u16 LE)
    /// slot(u8) off_lo(u16 LE) off_hi(u16 LE) bytes(u32 LE) = 20 bytes.
    ///
    /// `bytes` is 32-bit, unlike the disk lane's 16: a sector caps at ~300 latched
    /// bytes, but code EXECUTING out of a bank can serve millions of reads from one
    /// residency, and a saturating u16 would report a wrong number rather than a
    /// big one. Emitted ONLY when the `cart-read` channel is armed.
    #[inline]
    pub fn write_cart_read(
        &mut self,
        cycle: u64,
        bank: u16,
        slot: u8,
        off_lo: u16,
        off_hi: u16,
        bytes: u32,
    ) {
        self.buf.push(TraceOp::CartRead as u8);
        self.buf.extend_from_slice(&(cycle as f64).to_le_bytes());
        self.buf.extend_from_slice(&bank.to_le_bytes());
        self.buf.push(slot);
        self.buf.extend_from_slice(&off_lo.to_le_bytes());
        self.buf.extend_from_slice(&off_hi.to_le_bytes());
        self.buf.extend_from_slice(&bytes.to_le_bytes());
    }

    /// Encode a VIC_REG_WRITE frame (op 0x20, 13 bytes total: op + cycle f64 +
    /// rasterY u16 + kind u8 + value u8) — byte-identical to TS
    /// binary-format.ts `encodeVicEvent`. kind = VIC_KIND_CODE
    /// (1=raster,2=mode,3=irq,4=badline).
    ///
    /// RESERVED in practice: the TS oracle's vic channel has no live producer, so
    /// a parity trace never contains these. Provided for binary-format
    /// completeness + future machine-integration use.
    #[inline]
    pub fn write_vic_event(&mut self, cycle: u64, raster_y: u16, kind: u8, value: u8) {
        self.buf.push(TraceOp::VicRegWrite as u8);
        self.buf.extend_from_slice(&(cycle as f64).to_le_bytes());
        self.buf.extend_from_slice(&raster_y.to_le_bytes());
        self.buf.push(kind);
        self.buf.push(value);
    }

    /// reverse-debug Phase 1c — encode ONE always-on delta-ring entry (its CPU
    /// PRE-state header + every write it performed) as the trace's CPU_STEP (0x10) +
    /// RAM_WRITE (0x11) records, so a `trace/build_from_ring` dump round-trips through
    /// the EXISTING read path (swimlane / map / taint — native since Spec 802,
    /// `trx64-traceindex`) identically to a live trace. Returns the number of records
    /// written (1 cpu row + N mem rows).
    ///
    /// FIELD MAPPING (ring → trace), and the two documented GAPS:
    ///  * `cycle` ← `e.cycle` (the instruction's clock stamp) — EXACT; this is the
    ///    field swimlane/map/taint query on, so the window is faithful.
    ///  * `pc`    ← `e.pc` (the opcode address) — EXACT.
    ///  * `a/x/y/sp/p` ← the ring's PRE-execute registers. GAP vs a live CPU_STEP,
    ///    which carries POST-execute regs (and `p` with N/Z masked): the always-on
    ///    delta ring stores the PRE-state (the state reverse-step lands on), so a
    ///    rebuilt row reports pre-instruction regs. The PC/cycle the readers key on are
    ///    unaffected; the reg columns are pre- not post-state. Self-consistent.
    ///  * `opcode/b1/b2` ← `e.opcode`/`e.b1`/`e.b2`. REAL: the delta entry now carries
    ///    the decoded opcode + operand bytes, stamped at retire by `DeltaRing::set_opcode`
    ///    from the SAME fields the `cpu_history` ring receives (no re-decode). So a
    ///    rebuilt trace's disasm column shows real mnemonics (LDA/STA/JMP/…), not a blank
    ///    / BRK-for-every-row column. (An interrupt-only dispatch with no opcode body
    ///    leaves these at 0 — the same as a live trace's interrupt rows.)
    ///  * each write → RAM_WRITE (0x11) with `value`=new, `pc`=`e.pc`, `cycle`=`e.cycle`,
    ///    and `old_value` carried under the SAME rule as the live `on_bus` tap (Spec
    ///    753): only for a write to the side-effect-free RAM window `$0002..$D000`.
    pub fn write_delta_entry(
        &mut self,
        e: &trx64_core::DeltaEntry,
        writes: &[trx64_core::WriteRec],
    ) -> u64 {
        // CPU row (PRE-state regs; opcode/operands are REAL, stamped at retire).
        self.write_cpu_step(e.cycle, e.pc, e.opcode, e.a, e.x, e.y, e.sp, e.p, e.b1, e.b2);
        let mut count = 1u64;
        for w in writes {
            // Same old-value rule as TracingObserver::on_bus (Spec 753): carry the
            // pre-write byte only inside the RAM window; I/O-window writes omit it.
            let old_opt = if (0x0002..0xd000).contains(&w.addr) { Some(w.old_value) } else { None };
            self.write_mem_access(TraceOp::RamWrite, e.cycle, w.addr, w.new_value, e.pc, ACCESS_WRITE, old_opt);
            count += 1;
        }
        count
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn write_mem_access(
        &mut self,
        op: TraceOp,
        cycle: u64,
        addr: u16,
        value: u8,
        pc: u16,
        access: u8,
        old: Option<u8>,
    ) {
        self.buf.push(op as u8);
        self.buf.extend_from_slice(&(cycle as f64).to_le_bytes());
        self.buf.extend_from_slice(&addr.to_le_bytes());
        self.buf.push(value);
        self.buf.extend_from_slice(&pc.to_le_bytes());
        let has_old = old.is_some();
        self.buf.push((access & 0x7f) | if has_old { 0x80 } else { 0 });
        self.buf.push(old.unwrap_or(0));
    }
}

/// Active trace channels, derived from the requested trace domains exactly like
/// TS `domainsToChannels` (trace-definition.ts): c64-cpu→cpu, memory→bus_access
/// (+io), vic→vic, iec→iec, sid→sid, drive8-cpu→drive_cpu. A record is emitted
/// ONLY if its channel is enabled.
///
/// NOTE (ADR-015-style empirical finding): the `sid` channel is RESERVED with
/// NO live producer in the TS oracle — confirmed by tracing a SID exerciser:
/// SID register writes appear only as op-0x11 RAM_WRITE from the CPU bus tap,
/// never as op-0x22 SID_REG_WRITE. The `sid` field here only selects the SID
/// isolation bus for the run; no SID trace frames are ever emitted.
#[derive(Clone, Copy, Debug)]
pub struct TraceChannels {
    /// `cpu` channel — emits CPU_STEP (0x10).
    pub cpu: bool,
    /// `bus_access` + `io` channels — emit RAM_WRITE (0x11) / IO_WRITE (0x12).
    pub mem: bool,
    /// `vic` channel — emits VIC_REG_WRITE (0x20). NO live producer (reserved).
    pub vic: bool,
    /// `sid` channel — RESERVED, NO live producer. Activates the SID isolation
    /// bus so the exerciser runs against the SID model, but op-0x22 is never
    /// emitted. The `sid` domain enables ONLY this channel (= TS: sid → {"sid"});
    /// it does NOT co-enable `cpu`/`memory` (audit formats-state-6).
    pub sid: bool,
    /// `drive_pc` channel — emits DRIVE_CPU_STEP (0x30). Activated by "drive8-cpu"
    /// domain. Sampled at C64 instruction boundaries, deduplicated by PC.
    pub drive_cpu: bool,
    /// `drive-mechanism` channel — emits DRIVE_HEAD (0x34): the 1541 read head's
    /// (halftrack, sector) timeline. OFF by default; armed only by the
    /// "drive-mechanism" domain (Spec 784 loader-lens). The always-on CPU ring and
    /// the parity path are unaffected.
    pub drive_mechanism: bool,
    /// `cart-read` channel — emits CART_READ (0x36): the cartridge read-set
    /// (Spec 785 C1). Its own channel, its own domain, OFF by default; never in a
    /// parity trace and never in the always-on ring. Independent of
    /// `drive_mechanism` — a title that loads from disk AND banks a cart can arm
    /// both, and each lane answers for its own medium.
    pub cart_read: bool,
    /// Spec 927 §5.10 — `kawari-coproc` channel: emits KAWARI_CPU_STEP (0x38), every
    /// instruction of the Kawari VIC-II's co-processor. Its own domain, OFF by default.
    pub kawari_coproc: bool,
}

impl TraceChannels {
    /// Map trace domains → channels (= TS domainsToChannels).
    pub fn from_domains<S: AsRef<str>>(domains: &[S]) -> Self {
        let mut c = TraceChannels {
            cpu: false,
            mem: false,
            vic: false,
            sid: false,
            drive_cpu: false,
            drive_mechanism: false,
            cart_read: false,
            kawari_coproc: false,
        };
        for d in domains {
            match d.as_ref() {
                "c64-cpu" => c.cpu = true,
                "memory" => c.mem = true,
                "vic" | "c64-vic" => c.vic = true,
                "drive-mechanism" => c.drive_mechanism = true,
                "cart-read" => c.cart_read = true,
                // audit formats-state-6 — `sid` enables ONLY the sid channel (= TS
                // domainsToChannels: sid → {"sid"}). The sid channel has no live
                // producer, so a sid-only domain yields an empty stream; it must NOT
                // co-enable cpu/mem (that wrongly inflated a sid trace with every
                // CPU step + RAM/IO write).
                "sid" => { c.sid = true; }
                "drive8-cpu" => c.drive_cpu = true,
                "kawari-coproc" => c.kawari_coproc = true,
                _ => {}
            }
        }
        c
    }

    /// Default capture set (no domains given) = cpu + memory (TS daemon default).
    pub fn default_cpu_mem() -> Self {
        TraceChannels {
            cpu: true,
            mem: true,
            vic: true,
            sid: false,
            drive_cpu: false,
            drive_mechanism: false,
            cart_read: false,
            kawari_coproc: false,
        }
    }

    /// Spec 708 §11 / 708.7 — mask the (domain-derived) channels by the DECLARED
    /// capture kinds. The domains opened the channels; the captures select which
    /// rows are KEPT (= TS `declaredCaptures.has(captureKind)`, trace-run.ts:287).
    /// An EMPTY capture list means "captureAll" (the `trace/start_domains` path,
    /// where every domain-implied row is kept) and is left untouched. A non-empty
    /// list gates each channel: a def opening the `memory` domain but declaring only
    /// `cpu-row` drops mem rows (mem channel masked off). The channel→capture-kind
    /// mapping mirrors TS CHANNEL_TO_CAPTURE: cpu→cpu-row, bus_access/io→mem-row,
    /// vic→vic-row, iec→iec-row, drive_pc→cpu-row(drive8-cpu).
    pub fn mask_by_captures<S: AsRef<str>>(mut self, captures: &[S]) -> Self {
        if captures.is_empty() {
            return self; // captureAll: keep every domain-implied row.
        }
        let has = |k: &str| captures.iter().any(|c| c.as_ref() == k);
        self.cpu &= has("cpu-row");
        self.mem &= has("mem-row");
        self.vic &= has("vic-row");
        // The 1541 drive CPU row is a `cpu-row` capture with the drive8-cpu domain
        // (= TS CHANNEL_TO_CAPTURE drive_pc → cpu-row).
        self.drive_cpu &= has("cpu-row");
        // Spec 927 — the co-processor's row is a `cpu-row` capture too.
        self.kawari_coproc &= has("cpu-row");
        // Spec 784 — the 1541 disk-mechanism head row (drive-mechanism domain).
        self.drive_mechanism &= has("drive-mechanism-row");
        // Spec 785 C1 — the cartridge read-set row (cart-read domain).
        self.cart_read &= has("cart-read-row");
        // `sid` is reserved (no producer); leave it untouched (no sid-row capture).
        self
    }
}

/// Streaming trace observer: encodes CpuStep + RAM/IO mem-access frames as the
/// CPU executes, FILTERED by the active [`TraceChannels`]. Bus events carry the
/// live reg_pc + clk + pre-write old byte so each record is stamped exactly as
/// the TS writer does.
pub struct TracingObserver {
    pub sink: FrameSink,
    pub event_count: u64,
    pub channels: TraceChannels,
}

impl TracingObserver {
    /// New observer capturing cpu + memory (the daemon default).
    pub fn new(sink: FrameSink) -> Self {
        Self { sink, event_count: 0, channels: TraceChannels::default_cpu_mem() }
    }
    /// New observer capturing only the given channels.
    pub fn with_channels(sink: FrameSink, channels: TraceChannels) -> Self {
        Self { sink, event_count: 0, channels }
    }
    pub fn into_buf(self) -> Vec<u8> {
        self.sink.buf
    }

    /// Emit a DRIVE_CPU_STEP record directly (called from the daemon's drive-sampled
    /// run loop, not via the Observer trait — the drive CPU runs with NullSink).
    #[inline]
    pub fn emit_drive_step(&mut self, pc: u16, a: u8, x: u8, y: u8, sp: u8, p: u8, drv_clk: u64) {
        if !self.channels.drive_cpu {
            return;
        }
        self.sink.write_drive_cpu_step(drv_clk, pc, a, x, y, sp, p);
        self.event_count += 1;
    }

    /// Spec 927 §5.10 — emit a KAWARI_CPU_STEP record (0x38), gated on the
    /// `kawari-coproc` channel. Called from the daemon's run loops with the steps the
    /// co-processor recorded during a segment (they come back from the machine, not
    /// through the Observer trait).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn emit_kawari_step(&mut self, cycle: u64, pc: u16, opcode: u8, a: u8, x: u8, y: u8, sp: u8, p: u8, b1: u8, b2: u8) {
        if !self.channels.kawari_coproc {
            return;
        }
        self.sink.write_kawari_cpu_step(cycle, pc, opcode, a, x, y, sp, p, b1, b2);
        self.event_count += 1;
    }

    /// Emit a DRIVE_HEAD record (0x34) — gated on the `drive-mechanism` channel.
    /// Called from the drive-sampled run loop when the sector under the head changes.
    /// `sector` = 0xff when the head is between sectors (rotation gap).
    #[inline]
    pub fn emit_drive_head(&mut self, halftrack: u8, sector: u8, drv_clk: u64) {
        if !self.channels.drive_mechanism {
            return;
        }
        self.sink.write_drive_head(drv_clk, halftrack, sector);
        self.event_count += 1;
    }

    /// Emit a BLOCK_READ2 record (0x37) — gated on the `drive-mechanism` channel.
    /// Called with each closed read-set bucket (Spec 907).
    #[inline]
    pub fn emit_block_read2(
        &mut self,
        halftrack: u8,
        sector: u8,
        header_bytes: u16,
        data_bytes: u16,
        drv_clk: u64,
        c64_clk: u64,
    ) {
        if !self.channels.drive_mechanism {
            return;
        }
        self.sink.write_block_read2(drv_clk, c64_clk, halftrack, sector, header_bytes, data_bytes);
        self.event_count += 1;
    }

    /// Emit a legacy BLOCK_READ record (0x35) — gated on the `drive-mechanism`
    /// channel. The daemon no longer calls it (0x37 replaced it); kept for tools that
    /// still write the old record.
    #[inline]
    pub fn emit_block_read(&mut self, halftrack: u8, sector: u8, bytes: u16, drv_clk: u64) {
        if !self.channels.drive_mechanism {
            return;
        }
        self.sink.write_block_read(drv_clk, halftrack, sector, bytes);
        self.event_count += 1;
    }

    /// Emit a CART_READ record (0x36) — gated on the `cart-read` channel. Called
    /// from the run loop when the machine's cart read-set is drained (Spec 785 C1).
    #[inline]
    pub fn emit_cart_read(
        &mut self,
        cycle: u64,
        bank: u16,
        slot: u8,
        off_lo: u16,
        off_hi: u16,
        bytes: u32,
    ) {
        if !self.channels.cart_read {
            return;
        }
        self.sink.write_cart_read(cycle, bank, slot, off_lo, off_hi, bytes);
        self.event_count += 1;
    }
}

impl Observer for TracingObserver {
    fn on_instruction(
        &mut self,
        pc: u16,
        opcode: u8,
        b1: u8,
        b2: u8,
        a: u8,
        x: u8,
        y: u8,
        sp: u8,
        p: u8,
        clk: u64,
    ) {
        if !self.channels.cpu {
            return;
        }
        self.sink.write_cpu_step(clk, pc, opcode, a, x, y, sp, p, b1, b2);
        self.event_count += 1;
    }

    fn on_bus(&mut self, kind: BusKind, addr: u16, value: u8, pc: u16, clk: u64, old: u8) {
        if !self.channels.mem {
            return;
        }
        // integrated-session.ts forwards only WRITE + READ to the producer;
        // FETCH and DUMMY_* are NOT emitted to the trace. The op byte
        // distinguishes read vs write.
        let access = match kind {
            BusKind::Write => ACCESS_WRITE,
            BusKind::Read => ACCESS_READ,
            _ => return,
        };
        // EMPIRICAL (ADR-015-style, CIA gate): the TS oracle's binary trace is
        // produced by the `bus_access` CPU per-access tap (Spec 142), which emits
        // op 0x11 (RAM_WRITE) for EVERY C64 access regardless of region — including
        // the $D000-$DFFF I/O window (VIC/SID/CIA1/CIA2). The op-0x12 (IO_WRITE)
        // code is a RESERVED opcode with NO live producer in this build: a CIA
        // exerciser ($DC00-$DDFF reads+writes) and even a full BASIC boot emit
        // ZERO io frames — $D016/$DC0D/$DD0D all come through as op 0x11. So we
        // emit RAM_WRITE for all bus accesses; routing $Dxxx → IoWrite diverged at
        // the first $DC04 write (trace[2].family expected="ram" got="io").
        let op = TraceOp::RamWrite;
        // oldValue: the TS writer carries the pre-write byte ONLY for writes in the
        // side-effect-free RAM window ($0002..$D000). Reads and I/O-window writes
        // ($D000-$DFFF) omit it (hasOld=0 ⇒ access byte 0x01, old=0) — Spec 753.
        let old_opt = if access == ACCESS_WRITE && (0x0002..0xd000).contains(&addr) {
            Some(old)
        } else {
            None
        };
        self.sink.write_mem_access(op, clk, addr, value, pc, access, old_opt);
        self.event_count += 1;
    }

    fn on_interrupt(&mut self, _vector: u16, _clk: u64) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    // Spec 927 §5.10 — the `kawari-coproc` domain arms only its channel; its record is
    // CPU_STEP's layout under op 0x38, and the emit is gated.
    #[test]
    fn kawari_coproc_domain_and_record() {
        let c = TraceChannels::from_domains(&["kawari-coproc"]);
        assert!(c.kawari_coproc && !c.cpu && !c.mem && !c.drive_cpu);
        assert!(!TraceChannels::default_cpu_mem().kawari_coproc);
        assert!(!c.mask_by_captures(&["mem-row"]).kawari_coproc, "a cpu-row capture");
        let mut on = TracingObserver::with_channels(FrameSink::events_only(), c);
        on.emit_kawari_step(1000, 0x1007, 0x8d, 1, 2, 3, 0xfd, 0x24, 0x00, 0x20);
        let mut off = TracingObserver::with_channels(FrameSink::events_only(), TraceChannels::from_domains(&["c64-cpu"]));
        off.emit_kawari_step(1000, 0x1007, 0x8d, 1, 2, 3, 0xfd, 0x24, 0x00, 0x20);
        assert_eq!(off.into_buf().len(), 0);
        let b = on.into_buf();
        let mut cpu = FrameSink::events_only();
        cpu.write_cpu_step(1000, 0x1007, 0x8d, 1, 2, 3, 0xfd, 0x24, 0x00, 0x20);
        assert_eq!(b.len(), 19);
        assert_eq!(b[0], 0x38);
        assert_eq!(&b[1..], &cpu.buf[1..], "the CPU_STEP layout");
    }

    // Spec 784 A1 — the "drive-mechanism" domain arms ONLY the new head channel.
    #[test]
    fn drive_mechanism_domain_arms_only_head_channel() {
        let c = TraceChannels::from_domains(&["drive-mechanism"]);
        assert!(c.drive_mechanism, "drive-mechanism domain arms the head channel");
        assert!(!c.cpu && !c.mem && !c.vic && !c.sid && !c.drive_cpu, "and nothing else");
        // OFF by default (always-on CPU ring unaffected).
        assert!(!TraceChannels::from_domains(&["c64-cpu", "memory"]).drive_mechanism);
    }

    // DRIVE_HEAD (0x34) byte layout: op(1) + cycle f64(8) + halftrack(1) + sector(1) = 11.
    #[test]
    fn write_drive_head_byte_layout() {
        let mut sink = FrameSink::events_only();
        sink.write_drive_head(0x0102_0304_0506_0708, 71, 17);
        assert_eq!(sink.buf.len(), 11, "11-byte record");
        assert_eq!(sink.buf[0], TraceOp::DriveHead as u8, "op 0x34");
        assert_eq!(sink.buf[9], 71, "halftrack");
        assert_eq!(sink.buf[10], 17, "sector");
        // cycle is f64 LE of the u64 clock.
        let mut c = [0u8; 8];
        c.copy_from_slice(&sink.buf[1..9]);
        assert_eq!(f64::from_le_bytes(c), 0x0102_0304_0506_0708u64 as f64);
    }

    // emit_drive_head is gated: silent when the channel is off, 11 bytes when armed.
    #[test]
    fn emit_drive_head_gated_by_channel() {
        let mut off = TracingObserver::with_channels(
            FrameSink::events_only(),
            TraceChannels::from_domains(&["c64-cpu"]),
        );
        off.emit_drive_head(71, 17, 1000);
        assert_eq!(off.into_buf().len(), 0, "not armed -> no record");

        let mut on = TracingObserver::with_channels(
            FrameSink::events_only(),
            TraceChannels::from_domains(&["drive-mechanism"]),
        );
        on.emit_drive_head(71, 17, 1000);
        assert_eq!(on.event_count, 1);
        assert_eq!(on.into_buf().len(), 11, "armed -> one 11-byte record");
    }

    // 0xff sector = "between sectors" (rotation gap) round-trips.
    #[test]
    fn drive_head_gap_sector() {
        let mut sink = FrameSink::events_only();
        sink.write_drive_head(0, 71, 0xff);
        assert_eq!(sink.buf[10], 0xff);
    }

    // BLOCK_READ (0x35) byte layout: op(1) + cycle f64(8) + ht(1) + sec(1) + bytes u16(2) = 13.
    #[test]
    fn write_block_read_byte_layout() {
        let mut sink = FrameSink::events_only();
        sink.write_block_read(0x0102_0304_0506_0708, 70, 17, 0x0154);
        assert_eq!(sink.buf.len(), 13, "13-byte record");
        assert_eq!(sink.buf[0], TraceOp::BlockRead as u8, "op 0x35");
        assert_eq!(sink.buf[9], 70, "halftrack");
        assert_eq!(sink.buf[10], 17, "sector");
        assert_eq!(u16::from_le_bytes([sink.buf[11], sink.buf[12]]), 0x0154, "bytes LE");
        let mut c = [0u8; 8];
        c.copy_from_slice(&sink.buf[1..9]);
        assert_eq!(f64::from_le_bytes(c), 0x0102_0304_0506_0708u64 as f64);
    }

    // BLOCK_READ2 (0x37) byte layout: op(1) + drv_clk f64(8) + c64_clk f64(8) + ht(1) +
    // sec(1) + header_bytes u16(2) + data_bytes u16(2) = 23.
    #[test]
    fn write_block_read2_byte_layout() {
        let mut sink = FrameSink::events_only();
        sink.write_block_read2(1000, 2000, 70, 17, 0x000a, 0x0145);
        assert_eq!(sink.buf.len(), 23, "23-byte record");
        assert_eq!(sink.buf[0], 0x37, "op 0x37");
        let f = |r: std::ops::Range<usize>| {
            let mut c = [0u8; 8];
            c.copy_from_slice(&sink.buf[r]);
            f64::from_le_bytes(c)
        };
        assert_eq!(f(1..9), 1000.0, "drv_clk");
        assert_eq!(f(9..17), 2000.0, "c64_clk");
        assert_eq!(sink.buf[17], 70, "halftrack");
        assert_eq!(sink.buf[18], 17, "sector");
        assert_eq!(u16::from_le_bytes([sink.buf[19], sink.buf[20]]), 0x000a, "header_bytes");
        assert_eq!(u16::from_le_bytes([sink.buf[21], sink.buf[22]]), 0x0145, "data_bytes");
    }

    #[test]
    fn emit_block_read2_gated_by_channel() {
        let mut off = TracingObserver::with_channels(
            FrameSink::events_only(),
            TraceChannels::from_domains(&["c64-cpu"]),
        );
        off.emit_block_read2(70, 17, 10, 325, 1, 2);
        assert_eq!(off.into_buf().len(), 0);
        let mut on = TracingObserver::with_channels(
            FrameSink::events_only(),
            TraceChannels::from_domains(&["drive-mechanism"]),
        );
        on.emit_block_read2(70, 17, 10, 325, 1, 2);
        assert_eq!(on.event_count, 1);
        assert_eq!(on.into_buf().len(), 23);
    }

    // Spec 785 C1 — the "cart-read" domain arms ONLY the cart channel, and is not
    // implied by the disk lane or by any parity domain.
    #[test]
    fn cart_read_domain_arms_only_cart_channel() {
        let c = TraceChannels::from_domains(&["cart-read"]);
        assert!(c.cart_read, "cart-read domain arms the cart channel");
        assert!(
            !c.cpu && !c.mem && !c.vic && !c.sid && !c.drive_cpu && !c.drive_mechanism,
            "and nothing else"
        );
        // OFF by default; the two read-set lanes are independent.
        assert!(!TraceChannels::from_domains(&["c64-cpu", "memory"]).cart_read);
        assert!(!TraceChannels::from_domains(&["drive-mechanism"]).cart_read);
        assert!(!TraceChannels::default_cpu_mem().cart_read);
        // Both can be armed together (a title that loads from disk AND banks a cart).
        let both = TraceChannels::from_domains(&["drive-mechanism", "cart-read"]);
        assert!(both.cart_read && both.drive_mechanism);
    }

    // CART_READ (0x36) byte layout: op(1) + cycle f64(8) + bank u16(2) + slot(1) +
    // off_lo u16(2) + off_hi u16(2) + bytes u32(4) = 20.
    #[test]
    fn write_cart_read_byte_layout() {
        let mut sink = FrameSink::events_only();
        sink.write_cart_read(0x0102_0304_0506_0708, 0x002e, 1, 0x0040, 0x1fff, 0x0001_2345);
        assert_eq!(sink.buf.len(), 20, "20-byte record");
        assert_eq!(sink.buf[0], TraceOp::CartRead as u8, "op 0x36");
        assert_eq!(u16::from_le_bytes([sink.buf[9], sink.buf[10]]), 0x002e, "bank LE");
        assert_eq!(sink.buf[11], 1, "slot (0 = ROML, 1 = ROMH)");
        assert_eq!(u16::from_le_bytes([sink.buf[12], sink.buf[13]]), 0x0040, "off_lo LE");
        assert_eq!(u16::from_le_bytes([sink.buf[14], sink.buf[15]]), 0x1fff, "off_hi LE");
        assert_eq!(
            u32::from_le_bytes([sink.buf[16], sink.buf[17], sink.buf[18], sink.buf[19]]),
            0x0001_2345,
            "bytes LE — 32-bit: a bank executed out of can serve millions of reads"
        );
        let mut c = [0u8; 8];
        c.copy_from_slice(&sink.buf[1..9]);
        assert_eq!(f64::from_le_bytes(c), 0x0102_0304_0506_0708u64 as f64);
    }

    // emit_cart_read is gated: silent when the channel is off, 20 bytes when armed.
    #[test]
    fn emit_cart_read_gated_by_channel() {
        let mut off = TracingObserver::with_channels(
            FrameSink::events_only(),
            // The DISK lane armed must not open the cart lane.
            TraceChannels::from_domains(&["drive-mechanism"]),
        );
        off.emit_cart_read(1000, 3, 0, 0, 0x1fff, 8192);
        assert_eq!(off.into_buf().len(), 0, "not armed -> no record");

        let mut on = TracingObserver::with_channels(
            FrameSink::events_only(),
            TraceChannels::from_domains(&["cart-read"]),
        );
        on.emit_cart_read(1000, 3, 0, 0, 0x1fff, 8192);
        assert_eq!(on.event_count, 1);
        assert_eq!(on.into_buf().len(), 20, "armed -> one 20-byte record");
    }

    // A registered definition that declares captures gates the lane by its own
    // capture kind — and by nothing else.
    #[test]
    fn cart_read_row_capture_masks_the_lane() {
        let armed = TraceChannels::from_domains(&["cart-read"]);
        assert!(armed.mask_by_captures(&["cart-read-row"]).cart_read);
        assert!(!armed.mask_by_captures(&["cpu-row"]).cart_read);
        // An empty capture list is captureAll — untouched.
        assert!(armed.mask_by_captures::<&str>(&[]).cart_read);
    }

    // emit_block_read is gated: silent when the channel is off, 13 bytes when armed.
    #[test]
    fn emit_block_read_gated_by_channel() {
        let mut off = TracingObserver::with_channels(
            FrameSink::events_only(),
            TraceChannels::from_domains(&["c64-cpu"]),
        );
        off.emit_block_read(70, 17, 254, 1000);
        assert_eq!(off.into_buf().len(), 0, "not armed -> no record");

        let mut on = TracingObserver::with_channels(
            FrameSink::events_only(),
            TraceChannels::from_domains(&["drive-mechanism"]),
        );
        on.emit_block_read(70, 17, 254, 1000);
        assert_eq!(on.event_count, 1);
        assert_eq!(on.into_buf().len(), 13, "armed -> one 13-byte record");
    }
}
