//! drive1571.rs — the 1570/1571 board (Spec 924 D1, D11): its own NMOS 6502, 2 KiB RAM, 32 KiB
//! ROM, two 6522 VIAs (`viacore.rs`), a CIA 6526 (`ciacore.rs`) and a WD1770 with its mechanism
//! (`wd177x.rs`, `fdd.rs`), ported from VICE's `drive/iec` exactly. The 1570 is this board with one
//! head and its own ROM; the 1541's code path is not touched.
//!
//! The CIA's glue is `cia1571d.c`: PA and PB are inputs pulled up (no parallel cable,
//! `DRIVE_PC_NONE`), the serial port's byte goes to `iec_fast_drive_write` — which, with no
//! C64-side burst mod (`BURST_MOD_NONE`, Spec 924 D7), reaches no CIA, and is logged here.

use crate::ciacore::{CiaBackend, CiaCore, CiaPins, CIA_DDRA, CIA_DDRB, CIA_PRA, CIA_PRB};
use crate::drive1581::FastSerialLog;

/// The CIA's port hooks, over the board's fast-serial state (cia1571d.c).
pub(crate) struct Ports1571<'a> {
    /// `fast_drive_direction[number]` (c64fastiec.c:43): PA1 of VIA1, set by `store_pra`.
    pub fast_dir: &'a bool,
    pub fast_log: &'a mut FastSerialLog,
}

impl CiaBackend for Ports1571<'_> {
    /// cia1571d.c:230-233 read_ciapa.
    fn read_pa(&mut self, pins: &CiaPins) -> u8 {
        let c = &pins.c_cia;
        (0xff & !c[CIA_DDRA]) | (c[CIA_PRA] & c[CIA_DDRA])
    }

    /// cia1571d.c:235-248 read_ciapb: no parallel cable, `byte = 0xff`.
    fn read_pb(&mut self, pins: &CiaPins) -> u8 {
        let c = &pins.c_cia;
        (0xff & !c[CIA_DDRB]) | (c[CIA_PRB] & c[CIA_DDRB])
    }

    /// cia1571d.c:259-266 store_sdr → c64fastiec.c:100-110 iec_fast_drive_write: the byte
    /// reaches the bus only with the direction bit set, and then only a C64 burst mod would
    /// take it (none: Spec 924 D7). It is counted when it would have gone out.
    fn store_sdr(&mut self, _byte: u8) {
        if *self.fast_dir {
            self.fast_log.bytes_out += 1;
        }
    }
    // undump_ciapa/b, store_ciapa/b, pulse_ciapc (parallel cable: none), read_ciaicr,
    // read_sdr, do_reset_cia: cia1571d.c leaves them empty for `DRIVE_PC_NONE`.
}

/// cia1571_setup_context + cia1571_init (cia1571d.c:268-326): `CIA1571D<number>`, a 6526 (model
/// 0, BCD TOD) whose TOD ticks come from `cia1571_set_timing(1000000, 50)` — drive cycles at
/// "1 MHz" even when the drive runs at 2 MHz.
pub(crate) fn new_cia1571(number: u32) -> CiaCore {
    let mut cia = CiaCore::new(&format!("CIA1571D{number}"));
    cia.set_timing(1_000_000, 50);
    cia
}

// =============================================================================
// The board (Spec 924 step 7)
// =============================================================================

use crate::drive::{new_via1_ctx, new_via2_ctx};
use crate::drive_6510core::{drive_6510core_execute, DriveCore6510, DriveCore6510Bus, IntStatus, IK_RESET};
use crate::gcr::GcrImage;
use crate::iec::IecbusT;
use crate::rotation::Rotation;
use crate::viacore::{self, Board1571Link, Via1Irq, Via1dBackend, Via2Irq, Via2dBackend, ViaContext};
use crate::wd177x::Wd1770;

/// The 6502 hardware-reset sequence (drivecpu.c:165 `cpu_reset` → clk = 6).
const DRIVE_RESET_CYCLES: u64 = 6;

/// `drivesync.c:92-96` — a 1570/1571 starts at 1 MHz; only PA5 of VIA1 moves it.
pub const CLOCK_FREQUENCY_1571_INIT: u32 = 1;

/// The drive CPU's bus: `memiec.c:178-198` for a 1570/1571.
///
/// | range         | device                                                        |
/// |---------------|---------------------------------------------------------------|
/// | `$0000-$00FF` | RAM, page zero                                                |
/// | `$0100-$0FFF` | RAM, `addr & 0x7ff` (2 KiB, mirrored from `$0800`)            |
/// | `$1000-$17FF` | nothing: the open bus                                         |
/// | `$1800-$1BFF` | VIA1                                                          |
/// | `$1C00-$1FFF` | VIA2                                                          |
/// | `$2000-$2FFF` | WD1770 (`addr & 3`)                                           |
/// | `$3000-$3FFF` | nothing                                                       |
/// | `$4000-$7FFF` | CIA 6526 (`addr & 15`), or RAM at `$4800-$5FFF` / `$6000-$7FFF` |
/// | `$8000-$FFFF` | 32 KiB ROM; a write selects nothing                           |
struct Bus1571<'a> {
    ram: &'a mut [u8; 0x800],
    /// `$4800-$7FFF` of `drive_ram` (the optional expansion), where the flags put RAM.
    ram_x: Option<&'a mut [u8; 0x3800]>,
    ram4: bool,
    ram6: bool,
    rom: &'a [u8; 0x8000],
    via1: &'a mut ViaContext,
    via1_irq: &'a mut Via1Irq,
    iecbus: &'a mut IecbusT,
    via2: &'a mut ViaContext,
    via2_irq: &'a mut Via2Irq,
    cia: &'a mut CiaCore,
    wd: &'a mut Wd1770,
    rotation: &'a mut Rotation,
    clock_frequency: &'a mut u32,
    fast_dir: &'a mut bool,
    fast_log: &'a mut FastSerialLog,
    clk_ptr: *mut u64,
    cpu_last_data: &'a mut u8,
    pending_set_overflow: bool,
    number: usize,
}

impl Bus1571<'_> {
    #[inline]
    fn clk(&self) -> u64 {
        // SAFETY: `clk_ptr` points at `Drive1571.core.clk`, disjoint from every field this
        // bus borrows; read synchronously inside a bus call the core made (the 1541's
        // `DriveBus::clk` and the 1581's `Bus1581::clk` argue the same).
        unsafe { *self.clk_ptr }
    }

    /// The VIA1 hooks with the 1570/1571 link (via1d1541.c's `type` branches).
    #[inline]
    fn via1_with<R>(&mut self, f: impl FnOnce(&mut ViaContext, &mut Via1dBackend) -> R) -> R {
        self.via1.clk = self.clk();
        let mut b = Via1dBackend {
            number: self.number,
            iecbus: &mut *self.iecbus,
            irq: &mut *self.via1_irq,
            board: Some(Board1571Link {
                rotation: &mut *self.rotation,
                clock_frequency: &mut *self.clock_frequency,
                fast_dir: &mut *self.fast_dir,
                fast_log: &mut *self.fast_log,
            }),
        };
        f(&mut *self.via1, &mut b)
    }

    /// The VIA2 hooks (via2d.c has no drive-type branch: the 1541's backend).
    #[inline]
    fn via2_with<R>(&mut self, f: impl FnOnce(&mut ViaContext, &mut Via2dBackend) -> R) -> R {
        self.via2.clk = self.clk();
        let has_image = self.rotation.image.is_some();
        let mut b = Via2dBackend {
            drive: &mut *self.rotation,
            number: self.number,
            irq: &mut *self.via2_irq,
            pending_set_overflow: false,
            has_image,
        };
        let r = f(&mut *self.via2, &mut b);
        if b.pending_set_overflow {
            self.pending_set_overflow = true;
        }
        r
    }

    #[inline]
    fn cia_read(&mut self, addr: u16) -> u8 {
        let clk = self.clk();
        self.cia.clk = clk;
        let mut p = Ports1571 { fast_dir: &*self.fast_dir, fast_log: &mut *self.fast_log };
        self.cia.read(&mut p, addr)
    }

    #[inline]
    fn cia_store(&mut self, addr: u16, val: u8) {
        let clk = self.clk();
        self.cia.clk = clk;
        let mut p = Ports1571 { fast_dir: &*self.fast_dir, fast_log: &mut *self.fast_log };
        self.cia.store(&mut p, addr, val);
    }

    /// The expansion's backing byte for `addr` in `$4800-$7FFF`, when the flags put RAM there.
    #[inline]
    fn x_index(&self, addr: u16) -> Option<usize> {
        let hit = match addr >> 8 {
            0x48..=0x5f => self.ram4,
            0x60..=0x7f => self.ram6,
            _ => false,
        };
        if hit && self.ram_x.is_some() {
            Some(addr as usize - 0x4800)
        } else {
            None
        }
    }
}

impl DriveCore6510Bus for Bus1571<'_> {
    #[inline]
    fn read(&mut self, addr: u16) -> u8 {
        let v = match addr >> 8 {
            0x00..=0x0f => self.ram[(addr & 0x7ff) as usize],
            0x18..=0x1b => self.via1_with(|c, b| viacore::viacore_read(c, b, addr)),
            0x1c..=0x1f => self.via2_with(|c, b| viacore::viacore_read(c, b, addr)),
            0x20..=0x2f => {
                let clk = self.clk();
                let v = self.wd.read(clk, addr & 3);
                self.take_seek_report();
                v
            }
            0x40..=0x7f => match self.x_index(addr) {
                Some(i) => self.ram_x.as_ref().unwrap()[i],
                None => self.cia_read(addr),
            },
            0x80..=0xff => self.rom[(addr & 0x7fff) as usize],
            _ => return *self.cpu_last_data, // drive_read_free
        };
        *self.cpu_last_data = v;
        v
    }

    #[inline]
    fn write(&mut self, addr: u16, val: u8) {
        // Every store puts its byte on the bus first (`drive_store_free`).
        *self.cpu_last_data = val;
        match addr >> 8 {
            0x00..=0x0f => self.ram[(addr & 0x7ff) as usize] = val,
            0x18..=0x1b => self.via1_with(|c, b| viacore::viacore_store(c, b, addr, val)),
            0x1c..=0x1f => self.via2_with(|c, b| viacore::viacore_store(c, b, addr, val)),
            0x20..=0x2f => {
                let clk = self.clk();
                self.wd.store(clk, addr & 3, val);
                self.take_seek_report();
            }
            0x40..=0x7f => match self.x_index(addr) {
                Some(i) => self.ram_x.as_mut().unwrap()[i] = val,
                None => self.cia_store(addr, val),
            },
            _ => {} // the ROM selects nothing for a write; the gaps are open bus
        }
    }

    /// drivecpu_rotate (drivecpu.c:423-433), as the 1541's bus does it.
    #[inline]
    fn rotate(&mut self) {
        if self.rotation.image.is_some() {
            let clk = self.clk();
            self.rotation.rotate_disk(clk);
        }
    }
    #[inline]
    fn byte_ready(&mut self) -> bool {
        self.rotation.byte_ready_edge != 0
    }
    #[inline]
    fn byte_ready_edge_clear(&mut self) {
        self.rotation.byte_ready_edge = 0;
    }

    /// PROCESS_ALARMS (6510core.c:139-143): the alarms of both VIAs and the CIA up to `clk`.
    #[inline]
    fn process_alarms(&mut self, clk: u64) {
        self.run_alarms(clk);
    }

    /// cpu_reset (drivecpu.c:165-184): `clk = 6`, `rotation_reset` of the unit's drive —
    /// its counters and `rotation_last_clk` — and the machine's drive reset (`iec_drive_reset`,
    /// which `Drive1571::reset` has run already, as the 1541's `cold_reset` does). Side,
    /// `clock_frequency`, `frequency` and the head stay (Spec 924 S8).
    #[inline]
    fn cpu_reset(&mut self) {
        // SAFETY: see `clk`; drivecpu.c:165 `drv->clk_ptr->value = 6`.
        unsafe { *self.clk_ptr = DRIVE_RESET_CYCLES };
        self.rotation.reset(DRIVE_RESET_CYCLES);
    }
}

impl Bus1571<'_> {
    /// Dispatch the alarms of VIA1, VIA2 and the CIA due at or before `clk`.
    #[inline]
    fn run_alarms(&mut self, clk: u64) {
        self.via1.clk = clk;
        self.via1_with(|c, b| viacore::run_pending_alarms(c, b, clk, 0));
        self.via2.clk = clk;
        self.via2_with(|c, b| viacore::run_pending_alarms(c, b, clk, 0));
        if clk >= self.cia.next_alarm_clk() {
            self.cia.clk = clk;
            let mut p = Ports1571 { fast_dir: &*self.fast_dir, fast_log: &mut *self.fast_log };
            self.cia.process_alarms(&mut p, clk);
        }
    }

    /// fdd.c:708 — a WD seek pulse assigns `current_half_track` of the unit's GCR drive, and
    /// only that: the track data the engine reads stays the one of the last `drive_set_half_track`.
    #[inline]
    fn take_seek_report(&mut self) {
        if let Some(ht) = self.wd.fdd.seek_report.take() {
            self.rotation.assign_half_track_raw(ht);
        }
    }
}

/// The 1570/1571 board.
#[derive(Clone)]
pub struct Drive1571 {
    pub core: DriveCore6510,
    pub int: IntStatus,
    ram: Box<[u8; 0x800]>,
    /// The optional RAM expansion `$4800-$7FFF` (`Drive%iRAM4000/6000`), allocated when a flag is set.
    ram_x: Option<Box<[u8; 0x3800]>>,
    ram4: bool,
    ram6: bool,
    rom: Box<[u8; 0x8000]>,
    rom_next: Option<Box<[u8; 0x8000]>>,
    via1: ViaContext,
    via1_irq: Via1Irq,
    via2: ViaContext,
    via2_irq: Via2Irq,
    pub cia: CiaCore,
    pub wd: Wd1770,
    /// The drive's `iecbus` (VICE's `iecbus` pointer), as the 1541 and the 1581 hold it.
    pub iecbus: IecbusT,
    /// The unit's `drives[0]`: the GCR mechanism, its side, its head, its engine speed.
    pub rotation: Rotation,
    /// `dc->clock_frequency`: 1 or 2, written only by VIA1 PA5 (drivesync_set_1571).
    pub clock_frequency: u32,
    pub cpu_last_data: u8,
    stop_clk: u64,
    sync_accum: u32,
    reset_pending: bool,
    pub drive_clk: u64,
    last_sample_pc: Option<u16>,
    /// `fast_drive_direction[number]` (c64fastiec.c:43), initially 1.
    fast_dir: bool,
    pub fast_log: FastSerialLog,
    /// A 1570: one head, its own ROM (Spec 924 D2).
    is_1570: bool,
    number: usize,
    /// A VIA2 store latched a byte-ready → V request (`drive_cpu_set_overflow`).
    pending_set_overflow: bool,
}

impl Drive1571 {
    /// A fresh board: RAM zero, a zero ROM, the chips at their power-on context.
    pub fn new(mynumber: u32, is_1570: bool) -> Self {
        Self {
            core: DriveCore6510::new(),
            int: IntStatus::new(),
            ram: Box::new([0u8; 0x800]),
            ram_x: None,
            ram4: false,
            ram6: false,
            rom: Box::new([0u8; 0x8000]),
            rom_next: None,
            via1: new_via1_ctx(),
            via1_irq: Via1Irq::new(),
            via2: new_via2_ctx(),
            via2_irq: Via2Irq::new(),
            cia: new_cia1571(mynumber),
            wd: Wd1770::new_1770(mynumber),
            iecbus: IecbusT::new_power_on(),
            rotation: Rotation::new(),
            clock_frequency: CLOCK_FREQUENCY_1571_INIT,
            cpu_last_data: 0,
            stop_clk: 0,
            sync_accum: 0,
            reset_pending: true,
            drive_clk: 0,
            last_sample_pc: None,
            fast_dir: true,
            fast_log: FastSerialLog::default(),
            is_1570,
            number: mynumber as usize,
            pending_set_overflow: false,
        }
    }

    /// The 1570 is this board with one head (D2); the name of the board.
    pub fn is_1570(&self) -> bool {
        self.is_1570
    }

    /// "1570" / "1571".
    pub fn name(&self) -> &'static str {
        if self.is_1570 {
            "1570"
        } else {
            "1571"
        }
    }

    /// `drive_get_num_heads` (drive-check.c:91-104): a 1570 has one head, a 1571 two.
    pub fn heads(&self) -> u8 {
        if self.is_1570 {
            1
        } else {
            2
        }
    }

    /// iecrom.c:113-123 — a 1570/1571 takes exactly 32 KiB (`dos1570-315090-01.bin`,
    /// `dos1571-310654-05.bin`), at `$8000-$FFFF`. Anything else is refused naming the size and
    /// the type. In force from the board's next power-on.
    pub fn set_rom(&mut self, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() != 0x8000 {
            return Err(format!(
                "a {} DOS ROM is 32768 bytes; {} bytes refused",
                self.name(),
                bytes.len()
            ));
        }
        let mut rom = Box::new([0u8; 0x8000]);
        rom.copy_from_slice(bytes);
        self.rom_next = Some(rom);
        Ok(())
    }

    pub fn rom(&self) -> &[u8] {
        &self.rom[..]
    }
    pub fn rom_pending(&self) -> bool {
        self.rom_next.is_some()
    }
    pub(crate) fn latch_rom(&mut self) {
        if let Some(rom) = self.rom_next.take() {
            self.rom = rom;
        }
    }

    /// `Drive%iRAM4000` / `Drive%iRAM6000` (iec-resources.c:285-294, drive-check.c:214-240): the
    /// RAM expansion that replaces the CIA window at `$4800-$5FFF` / `$6000-$7FFF`. Off by default.
    pub fn set_ram_expansion(&mut self, ram4: bool, ram6: bool) {
        self.ram4 = ram4;
        self.ram6 = ram6;
        if (ram4 || ram6) && self.ram_x.is_none() {
            self.ram_x = Some(Box::new([0u8; 0x3800]));
        }
    }
    pub fn ram_expansion(&self) -> (bool, bool) {
        (self.ram4, self.ram6)
    }
    /// The expansion's bytes zero (a power-on allocates it zeroed); nothing when it is off.
    pub fn clear_ram_expansion(&mut self) {
        if let Some(x) = self.ram_x.as_mut() {
            x.fill(0);
        }
    }

    /// VIA2's PRA/DDRA/PCR and the port-B byte its `store_prb` last received, as the pins see
    /// them without a read's side effects: `(pra_out, pcr, oldpb)`.
    pub fn via2_pins(&self) -> (u8, u8, u8) {
        use crate::viacore::{VIA_DDRA, VIA_PCR, VIA_PRA};
        ((self.via2.via[VIA_PRA] | !self.via2.via[VIA_DDRA]) & 0xff, self.via2.via[VIA_PCR], self.via2.oldpb)
    }

    /// The electronics' reset (iec.c:87-128 for a 1570/1571, then the CPU's): VIA1, the CIA and
    /// VIA2 through their reset, the **WD1770 not** (S4). The mechanism keeps its side, its
    /// `clock_frequency` and its head (S8): `drive_cpu_trigger_reset` touches none of them; the
    /// board's own medium bookkeeping (the engine's counters) restarts as the 1541's does on
    /// its reset, and the position re-attaches the medium.
    pub fn reset(&mut self, number: usize) {
        self.number = number;
        self.core = DriveCore6510::new();
        self.core.clk = 0;
        self.int = IntStatus::new();
        self.int.global_pending_int |= IK_RESET;
        self.drive_clk = 0;
        self.stop_clk = 0;
        self.sync_accum = 0;
        self.reset_pending = true;
        self.last_sample_pc = None;
        self.pending_set_overflow = false;
        self.iecbus = IecbusT::new_power_on();
        // The mechanism: what survives a reset, carried onto a fresh engine at clock 0.
        let (ht, side, freq) = (self.rotation.current_half_track, self.rotation.side, self.rotation.frequency);
        self.rotation = Rotation::new();
        self.rotation.current_half_track = ht;
        self.rotation.side = side;
        self.rotation.frequency = freq;
        // VIA1 (viacore_reset does not call store_pra: PA5 and PA2 are not cleared).
        self.via1 = new_via1_ctx();
        self.via1_irq = Via1Irq::new();
        self.via1.clk = 0;
        {
            let mut b = Via1dBackend {
                number,
                iecbus: &mut self.iecbus,
                irq: &mut self.via1_irq,
                board: Some(Board1571Link {
                    rotation: &mut self.rotation,
                    clock_frequency: &mut self.clock_frequency,
                    fast_dir: &mut self.fast_dir,
                    fast_log: &mut self.fast_log,
                }),
            };
            viacore::viacore_reset(&mut self.via1, &mut b);
        }
        // The CIA.
        let name = self.cia.myname.clone();
        self.cia = new_cia1571(0);
        self.cia.myname = name;
        self.cia.clk = 0;
        {
            let mut p = Ports1571 { fast_dir: &self.fast_dir, fast_log: &mut self.fast_log };
            self.cia.reset(&mut p);
        }
        self.cia.irq_events.clear();
        // VIA2 (iecieee_drive_reset).
        self.via2 = new_via2_ctx();
        self.via2_irq = Via2Irq::new();
        self.via2.clk = 0;
        {
            let mut b = Via2dBackend {
                drive: &mut self.rotation,
                number,
                irq: &mut self.via2_irq,
                pending_set_overflow: false,
                has_image: false,
            };
            viacore::viacore_reset(&mut self.via2, &mut b);
        }
    }

    /// The board's power-on: RAM zero, the ROM given since the last power-on into force,
    /// the reset. The medium stays in the mechanism.
    pub fn power_on(&mut self, number: usize) {
        self.ram.fill(0);
        if let Some(x) = self.ram_x.as_mut() {
            x.fill(0);
        }
        self.cpu_last_data = 0;
        self.latch_rom();
        self.reset(number);
    }

    fn advance_stop_clk(&mut self, c64_cycles: u64, sync_factor: u32) {
        let mut remaining = c64_cycles;
        while remaining != 0 {
            let tcycles = remaining.min(10000) as u32;
            remaining -= tcycles as u64;
            self.sync_accum = self.sync_accum.wrapping_add(sync_factor.wrapping_mul(tcycles));
            self.stop_clk = self.stop_clk.wrapping_add((self.sync_accum >> 16) as u64);
            self.sync_accum &= 0xffff;
        }
    }

    /// Advance by `n` C64 cycles. `sync_factor_1mhz` is the machine's ratio for a 1 MHz drive;
    /// the slice's factor is `clock_frequency * sync_factor`, **read here, at the top**
    /// (drivecpu.c:383-390): a PA5 store inside the slice acts from the next one. `drv_port`,
    /// `cpu_bus` and `drv_bus` are the bus as the machine's IEC core holds it.
    pub fn run_cycles(
        &mut self,
        n: u64,
        sync_factor_1mhz: u32,
        number: usize,
        drv_port: u8,
        cpu_bus: u8,
        drv_bus: &[u8; crate::iec::IECBUS_NUM],
    ) {
        self.number = number;
        self.advance_stop_clk(n, sync_factor_1mhz * self.clock_frequency);
        self.iecbus.cpu_bus = cpu_bus;
        self.iecbus.drv_port = drv_port;
        let own = number + 8;
        let bus_slots = 4..(8 + crate::iec::NUM_DISK_UNITS);
        for (slot, (mine, theirs)) in self.iecbus.drv_bus.iter_mut().zip(drv_bus).enumerate() {
            if bus_slots.contains(&slot) && slot != own {
                *mine = *theirs;
            }
        }
        let stop_clk = self.stop_clk;
        let core = &mut self.core;
        let int = &mut self.int;
        let reset_pending = &mut self.reset_pending;
        let clk_ptr: *mut u64 = &mut core.clk;
        let mut bus = Bus1571 {
            ram: &mut self.ram,
            ram_x: self.ram_x.as_deref_mut(),
            ram4: self.ram4,
            ram6: self.ram6,
            rom: &self.rom,
            via1: &mut self.via1,
            via1_irq: &mut self.via1_irq,
            iecbus: &mut self.iecbus,
            via2: &mut self.via2,
            via2_irq: &mut self.via2_irq,
            cia: &mut self.cia,
            wd: &mut self.wd,
            rotation: &mut self.rotation,
            clock_frequency: &mut self.clock_frequency,
            fast_dir: &mut self.fast_dir,
            fast_log: &mut self.fast_log,
            clk_ptr,
            cpu_last_data: &mut self.cpu_last_data,
            pending_set_overflow: false,
            number,
        };
        while *reset_pending || core.clk < stop_clk {
            *reset_pending = false;
            // The instruction boundary: alarms due now, then the IRQ lines as the chips drove
            // them since the last boundary — VIA1 source 0, VIA2 source 1, the CIA source 2.
            let clk = core.clk;
            bus.run_alarms(clk);
            Self::refresh_irq_lines(int, bus.via1_irq, bus.via2_irq, bus.cia, clk);
            drive_6510core_execute(core, &mut bus, int);
            if bus.pending_set_overflow {
                bus.pending_set_overflow = false;
                core.reg_p |= 0x40; // P_OVERFLOW
            }
        }
        Self::drain_cia_events(int, bus.cia);
        self.drive_clk = core.clk;
    }

    /// The 1541's `refresh_irq_line` for VIA1 and VIA2, plus the CIA's events in order.
    #[inline]
    fn refresh_irq_lines(int: &mut IntStatus, via1: &Via1Irq, via2: &Via2Irq, cia: &mut CiaCore, now: u64) {
        let s1 = if via1.active { via1.stamp } else { now };
        let s2 = if via2.active { via2.stamp } else { now };
        int.set_irq(0, via1.active, s1);
        int.set_irq(1, via2.active, s2);
        Self::drain_cia_events(int, cia);
    }

    #[inline]
    fn drain_cia_events(int: &mut IntStatus, cia: &mut CiaCore) {
        for (level, rclk) in cia.irq_events.drain(..) {
            int.set_irq(2, level, rclk);
        }
    }

    /// A falling-or-rising ATN edge on VIA1 CA1 (iecbus.c:264-266), at drive clock `clk`.
    pub fn atn_edge_to_via1_ca1(&mut self, sig: u8, clk: u64) {
        self.via1.clk = clk;
        let number = self.number;
        let mut b = Via1dBackend {
            number,
            iecbus: &mut self.iecbus,
            irq: &mut self.via1_irq,
            board: Some(Board1571Link {
                rotation: &mut self.rotation,
                clock_frequency: &mut self.clock_frequency,
                fast_dir: &mut self.fast_dir,
                fast_log: &mut self.fast_log,
            }),
        };
        viacore::run_pending_alarms(&mut self.via1, &mut b, clk, 0);
        viacore::viacore_signal(&mut self.via1, &mut b, crate::iec::VIA_SIG_CA1, sig);
    }

    /// The port-B output the machine folds into the shared IEC core (`~drv_data`).
    #[inline]
    pub fn pb_iec_output(&self) -> u8 {
        !self.iecbus.drv_data[self.number + 8]
    }

    /// The activity LED: VIA2 PB bit 3 as an output (as the 1541's).
    pub fn led_on(&self) -> bool {
        let prb = self.via2.via[crate::viacore::VIA_PRB];
        let ddrb = self.via2.via[crate::viacore::VIA_DDRB];
        prb & ddrb & 0x08 != 0
    }

    /// VIA2's PB as a CPU read would not disturb it — the stepper, motor, LED, density.
    pub fn via2_pb(&self) -> (u8, u8) {
        (self.via2.via[crate::viacore::VIA_PRB], self.via2.via[crate::viacore::VIA_DDRB])
    }

    /// Side-effect-free peek of the drive CPU's map.
    pub fn peek(&self, addr: u16) -> u8 {
        let driveid = ((self.number << 5) & 0x60) as u8;
        match addr >> 8 {
            0x00..=0x0f => self.ram[(addr & 0x7ff) as usize],
            0x18..=0x1b => {
                if (addr & 0xf) as usize == crate::viacore::VIA_PRB {
                    let tmp = ((self.iecbus.drv_port ^ 0x85) | 0x1a | driveid) & 0xff;
                    let ddrb = self.via1.via[crate::viacore::VIA_DDRB];
                    ((self.via1.via[crate::viacore::VIA_PRB] & ddrb) | (tmp & !ddrb)) & 0xff
                } else {
                    viacore::viacore_peek_no_hooks(&self.via1, addr)
                }
            }
            0x1c..=0x1f => viacore::viacore_peek_no_hooks(&self.via2, addr),
            0x20..=0x2f => self.wd.peek(addr & 3),
            0x40..=0x7f => {
                let in_x = match addr >> 8 {
                    0x48..=0x5f => self.ram4,
                    0x60..=0x7f => self.ram6,
                    _ => false,
                };
                match (&self.ram_x, in_x) {
                    (Some(x), true) => x[addr as usize - 0x4800],
                    _ => self.cia.peek(addr),
                }
            }
            0x80..=0xff => self.rom[(addr & 0x7fff) as usize],
            _ => self.cpu_last_data,
        }
    }

    pub fn ram(&self) -> &[u8] {
        &self.ram[..]
    }
    pub fn ram_mut(&mut self) -> &mut [u8] {
        &mut self.ram[..]
    }

    /// Deduplicated drive-PC sample (the 1541's `sample_pc_change`).
    pub fn sample_pc_change(&mut self) -> Option<(u16, u8, u8, u8, u8, u8, u64)> {
        let pc = self.core.reg_pc;
        if self.last_sample_pc == Some(pc) {
            return None;
        }
        self.last_sample_pc = Some(pc);
        Some((pc, self.core.reg_a, self.core.reg_x, self.core.reg_y, self.core.reg_sp, self.core.status(), self.drive_clk))
    }

    /// The fast-serial direction as VIA1 PA1 last set it (initially out, c64fastiec.c:61-68).
    pub fn fast_dir(&self) -> bool {
        self.fast_dir
    }

    /// `unit − 8` as the board last saw it.
    pub fn number(&self) -> usize {
        self.number
    }
    pub(crate) fn set_number(&mut self, number: usize) {
        self.number = number;
    }

    // ── the medium ──────────────────────────────────────────────────────────

    /// Mount a GCR image with its write-back target (driveimage.c `drive_image_attach`).
    pub fn attach_gcr(&mut self, gcr: GcrImage, writeback: Option<(Vec<u8>, crate::gcr::WritebackKind, bool)>) {
        self.rotation.attach_with_writeback(gcr, self.drive_clk, writeback);
    }

    /// Eject: the dirty track is written back first, the write-protect sensor goes dark.
    pub fn eject(&mut self) {
        self.rotation.eject(self.drive_clk);
    }

    // ── snapshot hooks (drive_snapshot.rs) ──────────────────────────────────

    /// Run `f` over VIA1 with the live hooks and the 1570/1571 link (the module read and write).
    pub(crate) fn snapshot_via1<R>(&mut self, f: impl FnOnce(&mut ViaContext, &mut Via1dBackend) -> R) -> R {
        self.via1.clk = self.core.clk;
        let mut b = Via1dBackend {
            number: self.number,
            iecbus: &mut self.iecbus,
            irq: &mut self.via1_irq,
            board: Some(Board1571Link {
                rotation: &mut self.rotation,
                clock_frequency: &mut self.clock_frequency,
                fast_dir: &mut self.fast_dir,
                fast_log: &mut self.fast_log,
            }),
        };
        f(&mut self.via1, &mut b)
    }

    /// Run `f` over VIA2 with the live hooks.
    pub(crate) fn snapshot_via2<R>(&mut self, f: impl FnOnce(&mut ViaContext, &mut Via2dBackend) -> R) -> R {
        self.via2.clk = self.core.clk;
        let has_image = self.rotation.image.is_some();
        let mut b = Via2dBackend {
            drive: &mut self.rotation,
            number: self.number,
            irq: &mut self.via2_irq,
            pending_set_overflow: false,
            has_image,
        };
        f(&mut self.via2, &mut b)
    }

    /// The CIA module (`CIA1571D0`) at the live clock. `ciacore_snapshot_write_module` brings
    /// the timers and the delay line up to it first; what that raises goes to the CPU's third
    /// interrupt source as the run loop would hand it.
    pub(crate) fn snapshot_write_cia(&mut self, s: &mut crate::vice_snapshot_stream::SnapshotT) {
        self.cia.clk = self.core.clk;
        let mut p = Ports1571 { fast_dir: &self.fast_dir, fast_log: &mut self.fast_log };
        self.cia.snapshot_write_module(&mut p, s);
        Self::drain_cia_events(&mut self.int, &mut self.cia);
    }

    /// Read the CIA module back at the restored clock; `cia_restore_int` puts the source's
    /// pending bit to the restored line level, and the restore's own IFR_NEXT events belong to
    /// the restored machine's future.
    pub(crate) fn snapshot_read_cia(&mut self, s: &mut crate::vice_snapshot_stream::SnapshotT) -> Result<(), String> {
        self.cia.clk = self.core.clk;
        let irq = {
            let mut p = Ports1571 { fast_dir: &self.fast_dir, fast_log: &mut self.fast_log };
            self.cia.snapshot_read_module(&mut p, s)?
        };
        let evs: Vec<(bool, u64)> = self.cia.irq_events.drain(..).collect();
        if irq {
            self.int.pending_int[2] |= crate::drive_6510core::IK_IRQ;
        } else {
            self.int.pending_int[2] &= !crate::drive_6510core::IK_IRQ;
        }
        for (level, rclk) in evs {
            self.int.set_irq(2, level, rclk);
        }
        Ok(())
    }

    /// `interrupt_restore_irq`'s pending half for VIA1 and VIA2 (the CIA's is in
    /// [`Self::snapshot_read_cia`]): each source's IRQ bit follows the level its chip restored.
    pub(crate) fn snapshot_restore_pending_int(&mut self) {
        for (n, active) in [self.via1_irq.active, self.via2_irq.active].into_iter().enumerate() {
            if active {
                self.int.pending_int[n] |= crate::drive_6510core::IK_IRQ;
            } else {
                self.int.pending_int[n] &= !crate::drive_6510core::IK_IRQ;
            }
        }
    }

    pub(crate) fn ram_array(&self) -> &[u8; 0x800] {
        &self.ram
    }
    pub(crate) fn ram_array_mut(&mut self) -> &mut [u8; 0x800] {
        &mut self.ram
    }

    pub(crate) fn snapshot_stop_clk(&self) -> u64 {
        self.stop_clk
    }
    pub(crate) fn snapshot_set_stop_clk(&mut self, v: u64) {
        self.stop_clk = v;
    }
    pub(crate) fn snapshot_sync_accum(&self) -> u32 {
        self.sync_accum
    }
    pub(crate) fn snapshot_set_sync_accum(&mut self, v: u32) {
        self.sync_accum = v;
    }
    pub(crate) fn snapshot_clear_pending_reset(&mut self) {
        self.reset_pending = false;
        self.int.global_pending_int &= !IK_RESET;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ciacore::CiaCore;

    const PRA: u16 = 0;
    const PRB: u16 = 1;
    const DDRA: u16 = 2;
    const DDRB: u16 = 3;
    const TA_LO: u16 = 4;
    const TA_HI: u16 = 5;
    const TOD_10THS: u16 = 8;
    const TOD_SEC: u16 = 9;
    const SDR: u16 = 12;
    const ICR: u16 = 13;
    const CRA: u16 = 14;

    struct Rig {
        cia: CiaCore,
        dir: bool,
        log: FastSerialLog,
    }

    impl Rig {
        fn new() -> Self {
            let mut cia = new_cia1571(0);
            let mut log = FastSerialLog::default();
            let dir = true;
            cia.clk = 0;
            cia.reset(&mut Ports1571 { fast_dir: &dir, fast_log: &mut log });
            cia.irq_events.clear();
            Rig { cia, dir, log }
        }
        fn store(&mut self, clk: u64, addr: u16, v: u8) {
            self.cia.clk = clk;
            self.cia.store(&mut Ports1571 { fast_dir: &self.dir, fast_log: &mut self.log }, addr, v);
        }
        fn read(&mut self, clk: u64, addr: u16) -> u8 {
            self.cia.clk = clk;
            self.cia.read(&mut Ports1571 { fast_dir: &self.dir, fast_log: &mut self.log }, addr)
        }
        /// Run the alarms cycle by cycle up to `to`.
        fn run(&mut self, from: u64, to: u64) {
            for c in from..=to {
                self.cia.clk = c;
                if c >= self.cia.next_alarm_clk() {
                    self.cia.process_alarms(&mut Ports1571 { fast_dir: &self.dir, fast_log: &mut self.log }, c);
                }
            }
        }
    }

    /// The CIA is the 6526 of the 1571, named `CIA1571D0`, TOD ticks from 1 000 000 / 50.
    #[test]
    fn the_cia_is_a_6526_named_and_timed_as_vice_sets_it() {
        let cia = new_cia1571(1);
        assert_eq!(cia.myname, "CIA1571D1");
        assert_eq!((cia.ticks_per_sec, cia.power_freq, cia.todticks), (1_000_000, 50, 20_000));
        assert_eq!(cia.model, 0, "a 6526");
        assert!(matches!(cia.tod_kind, crate::ciacore::TodKind::Bcd));
    }

    /// cia1571d.c:230-248 — both ports read `(0xff & ~DDR) | (PR & DDR)`: an input is pulled
    /// up, an output reads its own latch; no jumper or IEC line is wired to them.
    #[test]
    fn the_ports_read_inputs_high_and_outputs_as_latched() {
        let mut r = Rig::new();
        assert_eq!(r.read(10, PRA), 0xff);
        assert_eq!(r.read(10, PRB), 0xff);
        r.store(20, PRA, 0x05);
        r.store(20, DDRA, 0x0f);
        assert_eq!(r.read(30, PRA), 0xf5);
        r.store(40, PRB, 0xa0);
        r.store(40, DDRB, 0xf0);
        assert_eq!(r.read(50, PRB), 0xaf);
        assert_eq!(r.read(60, PRA + 16), 0xf5, "the 16-byte window mirrors");
    }

    /// Timer A underflow raises the IRQ line through the hook the board maps onto its third
    /// interrupt source, and an ICR read acknowledges it.
    #[test]
    fn a_timer_underflow_raises_the_irq_and_an_icr_read_clears_it() {
        let mut r = Rig::new();
        r.store(100, ICR, 0x81); // enable TA
        r.store(100, TA_LO, 20);
        r.store(100, TA_HI, 0);
        r.store(101, CRA, 0x01); // start, continuous
        r.run(101, 200);
        let up = r.cia.irq_events.iter().find(|(v, _)| *v).copied().expect("the IRQ line rose");
        assert!((120..=130).contains(&up.1), "after ~21 cycles: {}", up.1);
        r.cia.irq_events.clear();
        let icr = r.read(210, ICR);
        assert_eq!(icr & 0x81, 0x81, "TA flagged with the summary bit: {icr:#x}");
        assert!(r.cia.irq_events.iter().any(|(v, _)| !*v), "the read lowers the line");
        assert_eq!(r.read(220, ICR), 0, "and cleared it");
    }

    /// The BCD TOD advances a tenth per 5 mains ticks of 20 000 cycles at the 50 Hz setting.
    #[test]
    fn the_tod_counts_drive_cycles_at_a_nominal_megahertz() {
        let mut r = Rig::new();
        r.store(10, CRA, 0x80); // 50 Hz
        r.store(10, TOD_SEC, 0x00); // writing the seconds, then 10ths, starts the clock
        r.store(11, TOD_10THS, 0x00);
        r.run(11, 11 + 100_000 + 30_000);
        assert_eq!(r.read(140_000, TOD_10THS) & 0x0f, 1, "one tenth after 100 000 cycles");
    }

    /// cia1571d.c:259 → c64fastiec.c:100-110 — a byte shifted out of the serial port is
    /// counted when PA1's direction bit is set, and not when it is clear.
    #[test]
    fn a_serial_byte_goes_to_the_fast_serial_path_when_the_direction_is_out() {
        let mut r = Rig::new();
        for (dir, want) in [(true, 1u64), (false, 1)] {
            r.dir = dir;
            r.store(10, TA_LO, 2);
            r.store(10, TA_HI, 0);
            r.store(11, CRA, 0x41); // SP output, timer A running
            r.store(12, SDR, 0xa5);
            r.run(12, 400);
            assert_eq!(r.log.bytes_out, want, "dir={dir}");
            r.store(401, CRA, 0x00);
            r.cia.irq_events.clear();
        }
    }

    // ── Spec 924 step 6 — the 1570/1571 branches of VIA1 ─────────────────────

    use crate::drive::new_via1_ctx;
    use crate::gcr::{GcrImage, WritebackKind};
    use crate::iec::IecbusT;
    use crate::rotation::Rotation;
    use crate::viacore::{viacore_read, viacore_store, Board1571Link, Via1Irq, Via1dBackend, ViaBackend, ViaContext};

    const V_PRB: u16 = 0;
    const V_PRA: u16 = 1;
    const V_DDRA: u16 = 3;

    struct Via1Rig {
        via: ViaContext,
        iec: IecbusT,
        irq: Via1Irq,
        rot: Rotation,
        freq: u32,
        dir: bool,
        log: FastSerialLog,
    }

    impl Via1Rig {
        fn new() -> Self {
            let mut r = Via1Rig {
                via: new_via1_ctx(),
                iec: IecbusT::new_power_on(),
                irq: Via1Irq::new(),
                rot: Rotation::new(),
                freq: 1,
                dir: false,
                log: FastSerialLog::default(),
            };
            r.via.clk = 1000;
            r
        }
        fn with<R>(&mut self, f: impl FnOnce(&mut ViaContext, &mut Via1dBackend) -> R) -> R {
            let mut b = Via1dBackend {
                number: 0,
                iecbus: &mut self.iec,
                irq: &mut self.irq,
                board: Some(Board1571Link {
                    rotation: &mut self.rot,
                    clock_frequency: &mut self.freq,
                    fast_dir: &mut self.dir,
                    fast_log: &mut self.log,
                }),
            };
            f(&mut self.via, &mut b)
        }
        fn store(&mut self, addr: u16, v: u8) {
            self.with(|c, b| viacore_store(c, b, addr, v));
        }
        fn read(&mut self, addr: u16) -> u8 {
            self.with(|c, b| viacore_read(c, b, addr))
        }
    }

    /// via1d1541.c:290-306 — PA0 is the track-0 sensor (low at half-track 2), PA7 is byte-ready
    /// (low while the level is set), PA1-PA6 read 0 as inputs — the 1541 reads them 1.
    #[test]
    fn pa0_follows_half_track_two_and_pa7_follows_byte_ready() {
        let mut r = Via1Rig::new();
        r.store(V_DDRA, 0x00);
        r.rot.byte_ready_level = 1;
        assert_eq!(r.read(V_PRA), 0x01, "half-track 36: PA0 high, byte-ready set: PA7 low, PA1-6 low");
        r.rot.current_half_track = 2;
        assert_eq!(r.read(V_PRA), 0x00, "track-0 stop: PA0 low");
        r.rot.byte_ready_level = 0;
        assert_eq!(r.read(V_PRA), 0x80, "byte-ready clear: PA7 high");
        // An output bit reads its latch: DDRA = 0xff reads PRA.
        r.store(V_DDRA, 0xff);
        r.store(V_PRA, 0x5a);
        assert_eq!(r.read(V_PRA), 0x5a);
        // The 1541's backend (no board) reads PA1-PA6 as 1.
        r.via.via[V_DDRA as usize] = 0;
        let mut b = Via1dBackend { number: 0, iecbus: &mut r.iec, irq: &mut r.irq, board: None };
        assert_eq!(viacore_read(&mut r.via, &mut b, V_PRA), 0xff);
    }

    /// via1d1541.c:141-150, drivesync.c:64-76 — a PA5 change switches to 2 MHz: the platter
    /// is caught up, the circuit is re-initialised, `clock_frequency` follows; a store that
    /// leaves PA5 alone does nothing.
    #[test]
    fn pa5_switches_the_drive_to_two_megahertz() {
        let mut r = Via1Rig::new();
        r.store(V_DDRA, 0xff);
        r.rot.accum = 7;
        r.rot.xor_shift32 = 3;
        r.store(V_PRA, 0x20);
        assert_eq!((r.freq, r.rot.frequency), (2, 1));
        assert_eq!((r.rot.accum, r.rot.xor_shift32), (0, 0x1234abcd), "rotation_init ran");
        r.rot.accum = 9;
        r.store(V_PRA, 0x21); // PA0 changed, PA5 did not
        assert_eq!((r.freq, r.rot.frequency, r.rot.accum), (2, 1, 9), "no re-init without a PA5 change");
        r.store(V_PRA, 0x01);
        assert_eq!((r.freq, r.rot.frequency), (1, 0));
    }

    /// glue1571.c:34-41 — a PA2 change rotates, writes the dirty track back, then moves the
    /// head to the same half-track on the other side: the track written is the OLD side's.
    #[test]
    fn pa2_selects_the_side_after_writing_the_old_track_back() {
        let mut d71 = vec![0u8; crate::gcr::D71_FILE_SIZE];
        for (i, b) in d71.iter_mut().enumerate() {
            *b = (i % 249) as u8;
        }
        d71[crate::gcr::d71_linear_sector(18, 0).unwrap() * 256 + 3] = 0x80;
        let mut r = Via1Rig::new();
        r.rot.attach_with_writeback(GcrImage::from_d71(&d71), 0, Some((d71.clone(), WritebackKind::D71, false)));
        r.rot.attach_clk = 0;
        r.store(V_DDRA, 0xff);
        // A new sector 6 on side 1's track 18 (the head is at half-track 36).
        let mut sector = [0x3cu8; 256];
        sector[0] = 0x99;
        let slot = r.rot.track_idx();
        assert_eq!(crate::gcr::gcr_write_sector(&mut r.rot.image.as_mut().unwrap().tracks[slot], &sector, 6), 1);
        r.rot.write_next_bit(0);
        assert!(r.rot.has_dirty_track());
        r.store(V_PRA, 0x04);
        assert_eq!(r.rot.side, 1);
        assert_eq!(r.rot.track_idx(), 34 + 70, "the same half-track, other side");
        assert!(!r.rot.has_dirty_track(), "the old track was written back first");
        let out = r.rot.writeback_bytes.as_ref().unwrap();
        let lin = crate::gcr::d71_linear_sector(18, 6).unwrap();
        assert_eq!(&out[lin * 256..lin * 256 + 256], &sector[..], "into side 1's track 18, not track 53");
        r.store(V_PRA, 0x00);
        assert_eq!((r.rot.side, r.rot.track_idx()), (0, 34));
    }

    /// via1d1541.c:151-153 — PA1 is the fast-serial direction: the log gets the change.
    #[test]
    fn pa1_sets_the_fast_serial_direction() {
        let mut r = Via1Rig::new();
        r.store(V_DDRA, 0xff);
        r.via.clk = 2000;
        r.store(V_PRA, 0x02);
        assert!(r.dir);
        r.via.clk = 3000;
        r.store(V_PRA, 0x00);
        assert!(!r.dir);
        assert_eq!(r.log.pb5_changes, vec![(2000, true), (3000, false)]);
    }

    /// via1d1541.c:112-124 — a restore puts the speed and the side back from the PA byte.
    #[test]
    fn undump_pra_restores_the_speed_and_the_side() {
        let mut r = Via1Rig::new();
        r.with(|c, b| b.undump_pra(c, 0x24));
        assert_eq!((r.freq, r.rot.frequency, r.rot.side), (2, 1, 1));
        r.with(|c, b| b.undump_pra(c, 0x00));
        assert_eq!((r.freq, r.rot.frequency, r.rot.side), (1, 0, 0));
    }

    /// The IEC half of VIA1 is the 1541's and unchanged: a PB write folds the drive's line into
    /// the bus (`drv_data` holds `~byte`).
    #[test]
    fn port_b_still_folds_into_the_iec_bus() {
        let mut r = Via1Rig::new();
        r.store(2, 0xff); // DDRB
        r.store(V_PRB, 0x02); // DATA out
        assert_eq!(r.iec.drv_data[8], !0x02u8);
    }

    // ── Spec 924 step 7 — the board ──────────────────────────────────────────

    use std::path::PathBuf;

    const ROM_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../C64ReverseEngineeringMCP/resources/roms");
    const VICE_DRIVES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../vice/vice/data/DRIVES");
    pub(crate) const DOS_1571: &str = "dos1571-310654-05.bin";
    pub(crate) const DOS_1570: &str = "dos1570-315090-01.bin";

    /// The 1570/1571 DOS from `$TRX64_1571_ROM_DIR`, the ROM dir, then VICE's data dir — or a
    /// `[skip]` line on stderr and `None`.
    pub(crate) fn dos_rom(name: &str) -> Option<Vec<u8>> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Ok(d) = std::env::var("TRX64_1571_ROM_DIR") {
            dirs.push(d.into());
        }
        dirs.push(ROM_DIR.into());
        dirs.push(VICE_DRIVES.into());
        let r = dirs.iter().find_map(|d| std::fs::read(d.join(name)).ok());
        if r.is_none() {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "[skip] {name} not found in $TRX64_1571_ROM_DIR, {ROM_DIR}, {VICE_DRIVES}");
        }
        r
    }

    /// memiec.c:178-198 — the 1570/1571 map: RAM mirrored through `$0FFF`, open bus at
    /// `$1000-$17FF` and `$3000-$3FFF`, the WD1770 every 4 bytes through `$2000-$2FFF`, the
    /// CIA every 16 through `$4000-$7FFF`, the ROM from `$8000` which a write does not reach.
    #[test]
    fn the_map_has_open_bus_gaps_and_mirrors() {
        let mut d = Drive1571::new(0, false);
        let mut rom = vec![0u8; 0x8000];
        rom[0] = 0x42;
        d.set_rom(&rom).unwrap();
        d.power_on(0);
        let mut clk = 100u64;
        let clk_ptr: *mut u64 = &mut clk;
        let mut bus = Bus1571 {
            ram: &mut d.ram,
            ram_x: d.ram_x.as_deref_mut(),
            ram4: false,
            ram6: false,
            rom: &d.rom,
            via1: &mut d.via1,
            via1_irq: &mut d.via1_irq,
            iecbus: &mut d.iecbus,
            via2: &mut d.via2,
            via2_irq: &mut d.via2_irq,
            cia: &mut d.cia,
            wd: &mut d.wd,
            rotation: &mut d.rotation,
            clock_frequency: &mut d.clock_frequency,
            fast_dir: &mut d.fast_dir,
            fast_log: &mut d.fast_log,
            clk_ptr,
            cpu_last_data: &mut d.cpu_last_data,
            pending_set_overflow: false,
            number: 0,
        };
        bus.write(0x07ff, 0x5a);
        assert_eq!(bus.read(0x07ff), 0x5a, "RAM to $07FF");
        assert_eq!(bus.read(0x0fff), 0x5a, "mirrored at $0800");
        bus.write(0x0010, 0x77);
        assert_eq!(bus.read(0x0810), 0x77);
        bus.write(0x1234, 0x13);
        assert_eq!(bus.read(0x1000), 0x13, "$1000-$17FF reads the open bus: the last byte on it");
        assert_eq!(bus.read(0x3456), 0x13, "$3000-$3FFF too");
        assert_eq!(bus.read(0x0434), 0x00, "and a write there reaches no RAM");
        bus.write(0x2001, 0x21); // WD track register
        assert_eq!(bus.read(0x2005), 0x21, "the WD every 4 bytes");
        assert_eq!(bus.read(0x2ffd), 0x21, "through $2FFF");
        bus.write(0x4003, 0xa5); // CIA DDRB
        assert_eq!(bus.read(0x7ff3), 0xa5, "the CIA every 16 bytes through $7FFF");
        bus.write(0x180b, 0x40); // VIA1 ACR
        assert_eq!(bus.read(0x1bfb), 0x40, "VIA1 every 16 through $1BFF");
        bus.write(0x1c03, 0xf0); // VIA2 DDRB... DDRA at 3
        assert_eq!(bus.read(0x1ff3) & 0xf0, 0xf0, "VIA2 every 16 through $1FFF");
        bus.write(0x8000, 0x00);
        assert_eq!(bus.read(0x8000), 0x42, "the ROM ignores a write");
    }

    /// drive-check.c:214-240, memiec.c:187-197 — with the expansion flags the CIA window
    /// shrinks and RAM stands at `$4800-$5FFF` / `$6000-$7FFF`.
    #[test]
    fn the_ram_expansion_replaces_the_cia_window_when_asked() {
        for (r4, r6) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut d = Drive1571::new(0, true);
            d.set_ram_expansion(r4, r6);
            let mut clk = 100u64;
            let clk_ptr: *mut u64 = &mut clk;
            let mut bus = Bus1571 {
                ram: &mut d.ram,
                ram_x: d.ram_x.as_deref_mut(),
                ram4: r4,
                ram6: r6,
                rom: &d.rom,
                via1: &mut d.via1,
                via1_irq: &mut d.via1_irq,
                iecbus: &mut d.iecbus,
                via2: &mut d.via2,
                via2_irq: &mut d.via2_irq,
                cia: &mut d.cia,
                wd: &mut d.wd,
                rotation: &mut d.rotation,
                clock_frequency: &mut d.clock_frequency,
                fast_dir: &mut d.fast_dir,
                fast_log: &mut d.fast_log,
                clk_ptr,
                cpu_last_data: &mut d.cpu_last_data,
                pending_set_overflow: false,
                number: 0,
            };
            // CIA DDRA at $4002 stays the CIA's in $4000-$47FF either way.
            bus.write(0x4002, 0x0f);
            assert_eq!(bus.read(0x4002) & 0x0f, 0x0f, "{r4} {r6}: $4000-$47FF is the CIA");
            bus.write(0x4900, 0x99);
            let ram4 = bus.read(0x4900) == 0x99 && bus.read(0x4902) != 0x99;
            let cia_mirror = bus.read(0x4902) & 0x0f == 0x0f;
            assert_eq!(ram4, r4, "ram4 = {r4}");
            assert_eq!(cia_mirror, !r4, "the CIA mirror at $4900 follows ram4");
            bus.write(0x6100, 0x77);
            assert_eq!(bus.read(0x6100) == 0x77 && bus.read(0x6101) != 0x77, r6, "ram6 = {r6}");
        }
        assert!(Drive1571::new(0, false).ram_x.is_none(), "off by default");
    }

    /// The board's facts: a 1570 has one head, a 1571 two; a ROM is exactly 32 KiB.
    #[test]
    fn the_1570_is_the_1571_board_with_one_head() {
        let a = Drive1571::new(0, true);
        let b = Drive1571::new(0, false);
        assert_eq!((a.name(), a.heads(), b.name(), b.heads()), ("1570", 1, "1571", 2));
        let mut c = Drive1571::new(0, false);
        let e = c.set_rom(&[0u8; 0x4000]).unwrap_err();
        assert!(e.contains("1571 DOS ROM is 32768 bytes") && e.contains("16384"), "{e}");
        assert_eq!(c.clock_frequency, 1);
        assert!(b.fast_dir(), "the fast-serial direction starts out");
    }

    /// Boot the DOS on the bare board (nothing on the IEC bus): it reaches its idle loop, runs
    /// at 1 MHz, and builds its power-up message in RAM — `73,CBM DOS V3.0 1571` for the 1571's
    /// ROM, and the 1570's own string for the other.
    #[test]
    fn the_dos_boots_and_builds_its_power_up_message() {
        for (name, is1570, want) in [(DOS_1571, false, "CBM DOS V3.0 1571"), (DOS_1570, true, "CBM DOS V3.0 1570")] {
            let Some(rom) = dos_rom(name) else { continue };
            let mut d = Drive1571::new(0, is1570);
            d.set_rom(&rom).unwrap();
            d.power_on(0);
            let bus = [0xffu8; crate::iec::IECBUS_NUM];
            for _ in 0..30 {
                d.run_cycles(100_000, 66517, 0, 0x85, 0xff, &bus);
            }
            assert!(d.core.reg_pc >= 0x8000, "{name}: the CPU runs in the ROM, pc = {:#06x}", d.core.reg_pc);
            let text = String::from_utf8_lossy(&d.ram().iter().map(|&b| b & 0x7f).collect::<Vec<u8>>()).to_string();
            assert!(text.contains(want), "{name}: the power-up message is in RAM");
            assert!(d.drive_clk > 2_500_000, "{name}: ran 3 s of drive time: {}", d.drive_clk);
        }
    }

    /// Spec 924 D3 — the drive's interrupt status carries three sources and the CIA's is
    /// the third: a raise on it holds the IRQ line like VIA1 and VIA2.
    #[test]
    fn the_third_interrupt_source_holds_the_irq_line() {
        use crate::drive_6510core::{IntStatus, DRIVE_NUM_INT_SOURCES, IK_IRQ};
        assert_eq!(DRIVE_NUM_INT_SOURCES, 3);
        let mut int = IntStatus::new();
        int.set_irq(2, true, 100);
        assert!(int.global_pending_int & IK_IRQ != 0);
        int.set_irq(0, true, 105);
        int.set_irq(2, false, 110);
        assert!(int.global_pending_int & IK_IRQ != 0, "VIA1 still holds it");
        int.set_irq(0, false, 120);
        assert!(int.global_pending_int & IK_IRQ == 0);
    }
}
