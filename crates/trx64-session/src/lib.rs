//! trx64-session — instance lifecycle.
//!
//! Boot-paused, idle-safe, opChain-serialized mutations, media mount, snapshot ring /
//! rewind tree. Phase-2 home of warp + parallel `explore()` over COW machine forks.

use trx64_core::cart::{CartMapper, ParsedCartridgeImage};
use trx64_core::drive::DiskImage;
use trx64_core::Machine;

/// Spec 786 — a cartridge held in the session's media registry while the
/// machine is powered OFF. The live mapper + parsed image are transplanted
/// verbatim (NOT rebuilt from bytes) so EasyFlash flash state persists across
/// a power-cycle: a physical cartridge does not lose its contents when the
/// C64 is switched off.
pub struct InsertedCart {
    pub image: ParsedCartridgeImage,
    pub mapper: Box<dyn CartMapper>,
    /// Host `.crt` path (persist/eject writeback + reporting). Empty for
    /// uploaded bytes with no backing file.
    pub path: String,
}

/// One session = one machine instance. Long-lived, outlives MCP reconnects.
pub struct Session {
    pub id: String,
    pub machine: Machine,
    /// A bare session boots PAUSED (idle-safe, Spec 744.3); the daemon starts it running
    /// (`build_state`) and its run loop advances it (Spec 910 D6).
    pub running: bool,
    /// An ISA/chip EXERCISER: a scenario that builds its program by poking bytes and
    /// setting PC, and wants the cycle-exact CPU-isolated core (FlatRam/CiaBus/VicBus),
    /// not a booted C64. Set ONLY by `session/create {exerciser: true}`; nothing else —
    /// no monitor write, no PRG load — turns a booted machine into one. A mounted disk,
    /// an inserted cart or a VIC-directed trace still keep the full machine.
    pub exerciser: bool,
    /// Active trace: sibling `.c64retrace` path + accumulated meta. When set,
    /// session/run streams CpuStep/RAM_WRITE/IO_WRITE frames into a FrameSink and
    /// flushes to this path. `None` = no trace.
    pub trace: Option<TraceState>,
    pub disk_path: String,
    /// BUG-023-cart / Spec 742 — the host `.crt` path of the live cartridge (= the
    /// c64re `session.cartPath`), so a writable (EasyFlash) cart can write its
    /// programmed flash back on eject/persist. Empty when no cart or uploaded bytes
    /// with no backing path. Set by the CRT media/ingress path; cleared on eject.
    pub cart_path: String,
    /// Spec 786 — machine power state. `true` = built + booted (live);
    /// `false` = powered off (blank `Machine::new()`, no live state). Guards
    /// the three lifecycle primitives (`power_on` / `power_off` / `warm_reset`).
    pub powered: bool,
    /// Spec 786 — media registry: cartridge held WHILE POWERED OFF. A
    /// power-off transplants the live cart here (flash intact); a power-on
    /// transplants it back into the fresh machine. `None` while powered (the
    /// machine is the source of truth then). Cart insert/eject mutate this
    /// across a power-cycle (off → mutate → on).
    pub inserted_cart: Option<InsertedCart>,
    /// Spec 786 — media registry: disk image held while powered off (writes
    /// intact). Same off↔machine transplant as the cartridge.
    pub inserted_disk: Option<DiskImage>,
    /// Spec 871 — the disk in drive position B, held the same way.
    pub inserted_disk_b: Option<DiskImage>,
    /// Whether the flush that took the registered disk (A, B) out of its drive
    /// reported a write. The report goes back into the drive with the disk, so the
    /// daemon's lazy host-file write still arms on it after the power cycle.
    pub inserted_disk_unreported: [bool; 2],
    /// Spec 871 — position B's jumpers and power across a power cycle (`None`: B as a
    /// machine is built — off, jumpers at 9).
    pub drive_b_state: Option<(u8, bool)>,
    /// Spec 872 / 924 — the board (1541, 1570, 1571 or 1581) in positions A and B across a power cycle (`None`: both as a
    /// machine is built, 1541s).
    pub drive_types: Option<[trx64_core::drive::Board; 2]>,
    /// Spec 873/874 — the IEC devices across a power cycle (folders, a host's own): a
    /// device on the bus has its own power, like drive B, and a C64 power cut does not
    /// unplug it.
    pub iec_devices_held: trx64_core::iec_device::IecDevices,
    /// Spec 875 — the host's controllers in the 1581s at A and B across a power cycle:
    /// part of the board, which is a device of its own.
    pub fdc_held: [Option<Box<dyn trx64_core::fdc_controller::FdcController>>; 2],
    /// Spec 863 — which C64 this session is (a `models.toml` row). Session identity, like
    /// the machine profile: every machine the session builds — power-on, the power-off
    /// blank — is built on it, so it survives a power cycle; a warm reset keeps the
    /// machine's own. Only a new session starts at the default.
    pub model: &'static trx64_core::model::C64Model,
    /// Every ROM directory candidate, in order. The machine boots from the one given to
    /// [`Self::boot`] / [`Self::power_on`]; the 1581 DOS is then looked up per file in
    /// these as well (issue #4: it often sits in another directory than the KERNAL).
    pub rom_dirs: Vec<std::path::PathBuf>,
}

/// Trace bookkeeping for an active `.c64retrace` capture.
pub struct TraceState {
    /// Absolute `.c64retrace` path (sibling of the `.duckdb` outputPath).
    pub retrace_path: std::path::PathBuf,
    /// JSON meta string embedded in the file header.
    pub meta_json: String,
    /// Cycle at which the trace started (= TS cycleStart).
    pub cycle_start: u64,
    /// Frames not yet on disk (the header first, then events). It is appended to the
    /// `.c64retrace` whenever it passes [`TraceState::SPILL_BYTES`] and once more at
    /// stop, so the file — the authority — grows while recording and the daemon's
    /// memory stays flat. (It used to hold the WHOLE run until stop: hundreds of MB per
    /// ten seconds of machine time, all of it lost on a crash.)
    pub buf: Vec<u8>,
    /// Bytes of this run already appended to `retrace_path`. 0 = the file has not been
    /// started; the next spill creates (truncates) it.
    pub spilled: u64,
    /// runId for status replies.
    pub run_id: String,
    pub event_count: u64,
    /// Domains requested for this trace (= TS trace/start_domains domains). The
    /// daemon maps these → channels to filter which records are emitted, and
    /// whether the VIC must be ticked (vic domain → VIC-isolated run path).
    pub domains: Vec<String>,
    /// T2.6 — manual phase markers: (cpu_clk, label). Matches TS `run.marks[]`
    /// (`trace-run.ts` ActiveRun.run.marks + markCount).
    pub marks: Vec<(u64, String)>,
    /// ws-trace-monitor-misc-23 — the real trace definition id (= TS RuntimeTraceRun
    /// .definitionId = def.id). For a `trace/start_domains` (captureAll) trace this is
    /// "live-capture"; for a `trace/run/start` of a registered definition it is THAT
    /// definition's id. finalize_trace echoes it (NOT a hardcoded "live-capture").
    pub definition_id: String,
    /// The definition's version (= TS RuntimeTraceRun.definitionVersion).
    pub definition_version: i64,
    /// Wall-clock ms at trace start (= TS ActiveRun.startWall = Date.now()); used to
    /// compute `overheadMs` at stop (= TS run.overheadMs = Date.now() - startWall).
    pub start_wall_ms: u128,
    /// The mounted-media identity SHA captured at start (= TS run.media.sha256), or
    /// empty when no disk was attached. Echoed in the stop descriptor's `media`.
    pub media_sha: String,
    /// The mounted-media source name (basename), echoed in the stop descriptor's
    /// `media` (= TS run.media.sourceName). Empty when none.
    pub media_name: String,
    /// Spec 708 §11 / 708.7 — the DECLARED capture kinds for this run (`cpu-row`,
    /// `mem-row`, `vic-row`, `iec-row`, `drive-cpu-row`). The trace DOMAINS open the
    /// channels; the CAPTURES select which rows are KEPT (= TS `declaredCaptures`,
    /// trace-run.ts:287). A `trace/start_domains` (captureAll) trace declares ALL the
    /// kinds its domains imply; a `trace/run/start` of a registered definition declares
    /// exactly the def's captures, so a def opening the `memory` domain but declaring
    /// only `cpu-row` DROPS mem rows (the 708.7 selection — not a silent no-op).
    pub captures: Vec<String>,
    /// Spec 909 — what was in each media slot the last time the trace looked
    /// (`cart`, `drive8`, `drive9`, …). A slot whose medium changed since gets a
    /// `media/1` MARK record at the cycle it was seen.
    pub media_seen: Vec<MediaSeen>,
}

/// Spec 909 — one medium as a running trace last saw it.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaSeen {
    /// `cart`, or `drive<unit>`.
    pub slot: String,
    /// Which image this is: its byte buffer's address and length and its host path.
    /// The bytes of a disk change as the drive writes; this key does not.
    pub key: (usize, usize, Option<String>),
    pub sha256: String,
}

impl TraceState {
    /// Spill threshold: pending frames are appended to the file once they pass this.
    pub const SPILL_BYTES: usize = 4 << 20;

    /// True before anything of this run exists — the header still has to be written.
    pub fn needs_header(&self) -> bool {
        self.spilled == 0 && self.buf.is_empty()
    }

    /// Bytes of the run so far, on disk and pending.
    pub fn total_bytes(&self) -> u64 {
        self.spilled + self.buf.len() as u64
    }

    /// Append the pending frames to the `.c64retrace` when they pass the threshold, or
    /// always with `force` (stop). The first spill creates the file, truncating any
    /// earlier run's; later ones append. On an error the frames stay pending.
    pub fn spill(&mut self, force: bool) -> std::io::Result<()> {
        use std::io::Write;
        if self.buf.is_empty() || (!force && self.buf.len() < Self::SPILL_BYTES) {
            return Ok(());
        }
        if let Some(parent) = self.retrace_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut f = if self.spilled == 0 {
            std::fs::File::create(&self.retrace_path)?
        } else {
            std::fs::OpenOptions::new().append(true).open(&self.retrace_path)?
        };
        f.write_all(&self.buf)?;
        self.spilled += self.buf.len() as u64;
        self.buf.clear();
        Ok(())
    }
}

impl Session {
    pub fn new(id: impl Into<String>) -> Self {
        Self::new_with_model(id, trx64_core::model::default_model())
    }

    /// A session of `model` — the machine is built on the row before it boots, so nothing
    /// ever runs on another. Pass a row from `trx64_core::model::resolve`.
    pub fn new_with_model(id: impl Into<String>, model: &'static trx64_core::model::C64Model) -> Self {
        Self {
            id: id.into(),
            machine: Machine::new_with_model(model),
            running: false,
            exerciser: false,
            trace: None,
            disk_path: String::new(),
            cart_path: String::new(),
            powered: false,
            inserted_cart: None,
            inserted_disk: None,
            inserted_disk_b: None,
            inserted_disk_unreported: [false; 2],
            drive_b_state: None,
            drive_types: None,
            iec_devices_held: Default::default(),
            fdc_held: [None, None],
            model,
            rom_dirs: Vec::new(),
        }
    }

    /// Boot the session: load ROMs from `rom_dir` and cold-reset the machine.
    /// This is the daemon-startup init; it leaves the session PAUSED
    /// (`running` stays false — Spec 744.3) but POWERED (the machine is now
    /// live). The run loop is started separately by the daemon/UI.
    pub fn boot(&mut self, rom_dir: &std::path::Path) -> Result<(), trx64_core::RomError> {
        self.machine.boot_from_dir(rom_dir)?;
        self.machine.find_1581_dos(&self.rom_dirs);
        self.machine.find_1571_dos(&self.rom_dirs);
        self.machine.find_1570_dos(&self.rom_dirs);
        self.powered = true;
        Ok(())
    }

    // ---- Spec 786 — power lifecycle: 3 guarded primitives ----------------

    /// Power the machine ON: full initialisation IDENTICAL to the daemon
    /// startup (`Machine::new()` + `boot_from_dir`), then re-attach whatever
    /// media is registered. This is the ONLY path that yields fresh I/O chips
    /// (VIC / CIA1 / CIA2 come only from `Machine::new()`; `cold_reset` cannot
    /// clear stale chip state) — so nothing from a previous run survives.
    /// Comes up RUNNING. No-op if already powered (a real machine can't be
    /// switched on twice).
    pub fn power_on(&mut self, rom_dir: &std::path::Path) -> Result<(), trx64_core::RomError> {
        if self.powered {
            return Ok(());
        }
        let mut machine = Machine::new_with_model(self.model);
        machine.boot_from_dir(rom_dir)?;
        machine.find_1581_dos(&self.rom_dirs);
        machine.find_1571_dos(&self.rom_dirs);
        machine.find_1570_dos(&self.rom_dirs);
        // Re-insert the registered cartridge: transplant the live mapper +
        // image (flash preserved), then cold-reset so the machine re-vectors
        // $FFFC THROUGH the cart (boots INTO it, like a real insert + power-on).
        // No cart ⇒ the KERNAL boot from `boot_from_dir` stands.
        if let Some(cart) = self.inserted_cart.take() {
            self.cart_path = cart.path.clone();
            machine.cartridge = Some(cart.mapper);
            // The physical cartridge survives the power cut; whatever it holds in RAM
            // does not (an Action Replay's 8 KiB come back as the chips power up).
            if let Some(c) = machine.cartridge.as_mut() {
                c.power_up();
            }
            machine.cartridge_image = Some(cart.image);
            machine.cold_reset();
        }
        // Spec 872 / 924 — each position keeps its board across the C64's power cycle: a 1581,
        // a 1570 or a 1571 is a device of its own. The type is chosen with the drive off, so
        // position A, which comes up on with the machine, goes off, changes and comes back on —
        // its power-on — after its disk is back in.
        let types = self.drive_types.take();
        let a_board = match types {
            Some([a, _]) if a != trx64_core::drive::Board::B1541 => Some(a),
            _ => None,
        };
        if let Some(a) = a_board {
            let _ = machine.set_drive_power(trx64_core::drive::DrivePosition::A, false);
            let _ = machine.set_drive_board(trx64_core::drive::DrivePosition::A, a);
        }
        if let Some([_, b]) = types {
            let _ = machine.set_drive_board(trx64_core::drive::DrivePosition::B, b);
        }
        // Spec 875 §7 — the controllers go back into their boards while the positions
        // are off (A was switched off above for its type; B is off as it is built),
        // before the disks and before either comes back on: `rebase` here, `power(true)`
        // and `drive_reset` at the power-on below.
        let [fdc_a, fdc_b] = std::mem::take(&mut self.fdc_held);
        for (pos, dev) in [(trx64_core::drive::DrivePosition::A, fdc_a), (trx64_core::drive::DrivePosition::B, fdc_b)] {
            if let Some(dev) = dev {
                if let Err(e) = machine.attach_fdc_controller(pos, dev) {
                    trx64_core::elog!("[session] power_on: {e}");
                }
            }
        }
        // Re-attach the registered disk (writes intact, an unreported write still
        // unreported).
        let [unreported_a, unreported_b] = std::mem::take(&mut self.inserted_disk_unreported);
        if let Some(disk) = self.inserted_disk.take() {
            machine.drive8.attach_disk_with_unreported_write(disk, unreported_a);
        }
        if a_board.is_some() {
            let _ = machine.set_drive_power(trx64_core::drive::DrivePosition::A, true);
        }
        // Spec 871 — drive position B is a device of its own: a C64 power cycle does
        // not unplug it. Its disk goes back in, its jumpers stand where they stood, and
        // if it was on it comes up again (its DOS from power-on, as the C64's does).
        if let Some(disk) = self.inserted_disk_b.take() {
            machine.drive_b.attach_disk_with_unreported_write(disk, unreported_b);
        }
        if let Some((jumpers, powered)) = self.drive_b_state.take() {
            let _ = machine.drive_b.set_unit(jumpers);
            if powered {
                let _ = machine.set_drive_power(trx64_core::drive::DrivePosition::B, true);
            }
        }
        // Spec 873/874 — the IEC devices come back on the bus.
        let devices = std::mem::take(&mut self.iec_devices_held);
        if !devices.is_empty() {
            machine.reattach_iec_devices(devices);
        }
        self.machine = machine;
        self.running = true;
        self.powered = true;
        self.exerciser = false;
        Ok(())
    }

    /// Power the machine OFF: everything off, no live state. Flush pending disk
    /// writes, transplant the live media into the registry (physical media
    /// survive a power cut — EasyFlash flash + disk writes), then blank the
    /// machine to a dead `Machine::new()` (no ROMs). No-op if already off.
    pub fn power_off(&mut self) {
        if !self.powered {
            return;
        }
        // Physical cart survives: move the live mapper + image into the
        // registry so the next power-on re-inserts it (flash intact).
        if let Some(mapper) = self.machine.cartridge.take() {
            let image = self
                .machine
                .cartridge_image
                .take()
                .expect("cartridge_image present whenever cartridge is present");
            self.inserted_cart = Some(InsertedCart { image, mapper, path: self.cart_path.clone() });
        }
        // Physical disk survives: flush in-flight writes into the image bytes,
        // then move the image — and whether the flush reported a write — into the
        // registry.
        let unreported_a = self.machine.drive8.flush_disk_writeback();
        self.inserted_disk = self.machine.drive8.disk.take();
        // Spec 871 — position B's disk, jumpers and power survive the C64's power cut.
        let unreported_b = self.machine.drive_b.flush_disk_writeback();
        self.inserted_disk_b = self.machine.drive_b.disk.take();
        self.inserted_disk_unreported = [unreported_a, unreported_b];
        self.drive_b_state = Some((self.machine.drive_b.unit_jumpers(), self.machine.drive_b.powered()));
        self.drive_types = Some([self.machine.drive8.board(), self.machine.drive_b.board()]);
        self.iec_devices_held = self.machine.take_iec_devices();
        self.fdc_held = self.machine.take_fdc_controllers();
        self.machine = Machine::new_with_model(self.model);
        self.running = false;
        self.powered = false;
    }

    /// HW RESET line: jump through $FFFC ($FCE2 for the stock KERNAL), RAM +
    /// media preserved, I/O chips reset (= `Machine::warm_reset`). Recovers a
    /// running OR jammed machine. No-op if powered off.
    pub fn warm_reset(&mut self) {
        if !self.powered {
            return;
        }
        self.machine.warm_reset();
    }

    /// Spec 786 — register a cartridge in the media registry (insert). Parses
    /// the `.crt` bytes into a fresh mapper; takes effect on the next
    /// `power_on`. The daemon composes an insert as power_off → set → power_on.
    pub fn set_inserted_cart(
        &mut self,
        bytes: &[u8],
        name: &str,
        path: &str,
    ) -> Result<trx64_core::cart::MapperType, trx64_core::cart::CrtError> {
        self.set_inserted_cart_typed(bytes, name, path, trx64_core::cart::CartType::Auto)
    }

    /// [`set_inserted_cart`](Self::set_inserted_cart) with the cartridge type named: a raw
    /// `.bin` carries none in-band, and a `.crt` can be read as another type than its header says.
    pub fn set_inserted_cart_typed(
        &mut self,
        bytes: &[u8],
        name: &str,
        path: &str,
        ty: trx64_core::cart::CartType,
    ) -> Result<trx64_core::cart::MapperType, trx64_core::cart::CrtError> {
        let (image, mapper) = trx64_core::cart::load_cartridge_typed(bytes, name, ty)?;
        let mt = image.mapper_type;
        self.inserted_cart = Some(InsertedCart { image, mapper, path: path.to_string() });
        Ok(mt)
    }

    /// Spec 786 — drop the registered cartridge (eject). Takes effect on the
    /// next `power_on`. The daemon composes an eject as power_off → clear →
    /// power_on.
    pub fn clear_inserted_cart(&mut self) {
        self.inserted_cart = None;
        self.cart_path = String::new();
    }

    /// Spec 863 — the session's identity follows the machine: after a restore put the
    /// machine back on the row a snapshot was taken on, the session is that model too (a
    /// power cycle then builds the same machine again). Returns whether it changed.
    pub fn adopt_machine_model(&mut self) -> bool {
        let m = self.machine.model();
        let changed = !std::ptr::eq(m, self.model);
        self.model = m;
        changed
    }

    /// Native fast snapshot: clone the Machine (ADR-002).
    /// Zero-copy for Phase-2 COW forks.
    pub fn take_snapshot(&self) -> Machine {
        self.machine.clone()
    }

    /// Restore from a native snapshot.
    pub fn restore_snapshot(&mut self, snap: Machine) {
        self.machine = snap;
    }
}

/// Phase-2 mutation-search primitive (sketch — built after Phase-1 parity is green).
///
/// COW-fork `base` per overlay, warp `run_for(budget)` with probes, stream compact
/// verdicts back. The reason TRX64 exists; Node's single-thread loop can't do this.
pub struct Overlay {
    /// (addr, bytes) patches = coder overlay / crack applied to a forked machine.
    pub patches: Vec<(u16, Vec<u8>)>,
}
