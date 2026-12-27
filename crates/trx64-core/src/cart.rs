//! cart.rs — STRICT 1:1 port of the c64re TS cartridge layer (read-only mapper
//! tier). Source of truth (port VERBATIM, `ts:` line tags):
//!
//!   C64ReverseEngineeringMCP/src/runtime/headless/cartridge.ts
//!     CrtBank/ParsedCartridgeImage (ts:14-32), parseCrt (ts:156-214),
//!     inferMapperType (ts:226-263), HeadlessCartridgeMapper (ts:39-107),
//!     BaseMapper (ts:320-421), Normal8k/16k/Ultimax (ts:423-435),
//!     MagicDeskMapper (ts:440-459), MagicDesk16Mapper (ts:463-482),
//!     OceanMapper (ts:487-514), bankMaskForImage/totalImageBytes (ts:308-318),
//!     normalizeBankData (ts:216-224), cloneBankData (ts:273-279),
//!     readU16Be/readU32Be (ts:265-271), mapperFromImage (ts:120-154).
//!   types.ts: HeadlessBankInfo (ts:11-22), HeadlessCartridgeMapperType (ts:40-52).
//!
//! Scope: the READ-ONLY mappers (Normal 8K/16K/Ultimax, Magic Desk, Magic
//! Desk 16, Ocean) PLUS the WRITABLE flash/EEPROM tier (EasyFlash, GMOD2,
//! MegaByter) — flash carts that write back. The writable mappers (ts:829-1137)
//! own a `Flash040` (flash040.rs) and, for GMOD2, an `M93c86` EEPROM (m93c86.rs);
//! a flash command sequence (AA/55/A0/...) programs/erases the flash array, and
//! the written image persists in the mapper (exposed via `writable_image`).
//!
//! In BOTH the TS oracle and VICE the cartridge is a PER-MEMORY-ACCESS bus hook,
//! NOT a clocked device (no `cartridge.tick()`): the mapper is consulted
//! synchronously from the FullBus `read()`/`write()` (full.rs). The flash erase
//! busy-window / DQ6 toggle need a clock, modelled LAZILY: the live maincpu_clk
//! is THREADED INTO `read`/`write`/`peek` (the bus passes `self.clk`), and the
//! flash catches its erase alarm up on the next access at-or-after the due clk.
//! (c64re's TS wired a `()->clk` closure; the Rust port passes the value through
//! the call, which fits the FullBus where `self.clk` is live at every access.)
//!
//! NOTE: `read`/`peek` take `&mut self` (flash reads advance the command FSM,
//! latch last_read, toggle DQ status, and catch the erase alarm up). The
//! read-only mappers ignore the new `clk` arg and stay byte-identical.

use std::collections::BTreeMap;

/// ts:40-52 — HeadlessCartridgeMapperType (the read-only subset we build mappers
/// for; the flash/serial families parse but are unsupported in this tier).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapperType {
    Normal8k,
    Normal16k,
    Ultimax,
    MagicDesk,
    MagicDesk16,
    Ocean,
    /// Writable flash mappers (the WRITABLE tier).
    EasyFlash, // CARTRIDGE_EASYFLASH (hw 0x20)
    /// Internal development vehicle for 4 MB CRT simulation. Cart type 232,
    /// TRX64 only.
    ///
    /// An EasyFlash with an eight-bit `$DE00` bank register: 256 banks × 16 KB =
    /// 4 MB in two 2 MB chips. Mode register, jumper, IO2 RAM, EAPI and the
    /// programming rules are unchanged.
    ///
    /// Not hardware. No board exists for it, and nothing outside TRX64 reads type
    /// 232. Use it to develop against 4 MB before deciding how the content ships.
    /// The separate id is what keeps a 4 MB dev cart from being read as a 1 MB
    /// EasyFlash — do not write one of these as type 32.
    EasyFlashXl,
    Gmod2,     // CARTRIDGE_GMOD2 (hw 0x3c) — flash + M93C86 EEPROM
    MegaByter, // CARTRIDGE_MEGABYTER (hw 0x56) — MX29F800CB flash, ROML only
    C64MegaCart, // C64MegaCart (hw 88, shared unofficial id; martinpiper's fork uses 61 = MAX Basic) — M29F160FT flash
    /// Protovision TwoMegabyter (hw 89, shared id) — 2 MiB MX29F016 flash, 128 banks of
    /// 16 KiB (ROML + ROMH), a bank register at $DE00 and a mode register at $DE02.
    TwoMegabyter,
    /// GMod4, first hardware generation (hw 91, CRT revision 0; shared id) — 4/8/16 MiB SPI
    /// flash, one set of bank registers, three independently disableable ROM windows. The
    /// first cartridge here that is a *serial*-flash family (`spi_flash`), not a parallel
    /// one (`flash040`).
    Gmod4,
    /// GMod4, the 2026 hardware (hw 91, CRT revision 1) — 8 MiB, dual banking contexts,
    /// other register addresses. Software for one generation does not run on the other.
    Gmod4Rev1,
    /// CARTRIDGE_EASYFLASH3 (hw 90, shared id) — skoe's EasyFlash 3: one 8 MB MX29LV640EB,
    /// eight slots of 64 banks, three buttons. See `ef3.rs`.
    EasyFlash3,
    /// CARTRIDGE_ACTION_REPLAY (hw 1) — Action Replay 4.2 / V5 / V6: 32 KiB ROM in four
    /// 8 KiB banks, 8 KiB RAM, a freeze button. See `action_replay.rs`.
    ActionReplay,
    /// Spec 790 S2 — a raw `.bin` attached with `CartType::Auto` that the S1
    /// structural detect could not settle, now driven by the runtime
    /// self-configuring harness (`SelfConfigCartMapper`). This is the harness's
    /// mapper type UNTIL it locks a concrete family at runtime, at which point
    /// `mapper_type()` returns the concrete type (never `SelfConfig`). It is not a
    /// real cartridge hardware family — it carries no `.bin` geometry and is never
    /// built by `mapper_from_image` (the harness is constructed directly).
    SelfConfig,
}

/// ts:14-18 — CrtBank. Per-bank ROM windows; any may be absent.
#[derive(Clone, Default)]
pub struct CrtBank {
    pub roml: Option<[u8; 0x2000]>,     // $8000-$9FFF
    pub romh_a000: Option<[u8; 0x2000]>, // $A000-$BFFF
    pub romh_e000: Option<[u8; 0x2000]>, // $E000-$FFFF (ultimax ROMH)
}

/// ts:12 — CrtLoadProfile.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CrtLoadProfile {
    Roml,
    RomhA000,
    RomhE000,
}

/// ts:20-32 — ParsedCartridgeImage (the read-only-relevant fields; the writable
/// `rawBytes` is kept so a future writable tier can re-pack, but the read-only
/// mappers never use it for banking).
#[derive(Clone)]
pub struct ParsedCartridgeImage {
    pub name: String,
    pub mapper_type: MapperType,
    pub exrom: u8,
    pub game: u8,
    /// Bank index → CrtBank. BTreeMap so `keys()` iterate in ascending order
    /// (= the JS Map insertion/`Math.max` reduce ordering the mask helpers use).
    pub banks: BTreeMap<u16, CrtBank>,
    pub profiles: std::collections::BTreeSet<u8>, // bitset via CrtLoadProfile as u8
    pub raw_bytes: Vec<u8>,
}

/// ts:11-22 (types.ts) — HeadlessBankInfo. The banking-context struct passed into
/// every read/write/peek. GMod4 reads `cpu_port_direction`/`cpu_port_value` (its
/// fake-ultimax memconfig); Action Replay and C64MegaCart read `phi1`, Action Replay
/// `ram_under`. The read-only mappers ignore `bank_info` for read decisions (PLA-gated
/// before the mapper is called).
#[derive(Clone, Copy)]
pub struct BankInfo {
    pub cpu_port_direction: u8,
    pub cpu_port_value: u8,
    pub basic_visible: bool,
    pub kernal_visible: bool,
    pub io_visible: bool,
    pub char_visible: bool,
    pub cartridge_attached: bool,
    pub cartridge_exrom: Option<u8>,
    pub cartridge_game: Option<u8>,
    /// The live phi1 float-bus byte (= memory-bus.ts openBusProvider / VICE
    /// vicii_read_phi1()). GMOD2's IO1 read mixes the EEPROM DO bit (bit 7) with
    /// open-bus low bits; the read-only mappers ignore this. No-cart bus → 0xFF.
    pub phi1: u8,
    /// The C64's own RAM byte at the address being read — the byte VICE's
    /// `mem_read_without_ultimax()` returns, for a cartridge whose ROML read ORs
    /// its own RAM into it (an Action Replay in mode $22). Filled by the bus for a
    /// cartridge read and for a peek; 0 elsewhere.
    pub ram_under: u8,
}

/// ts:34-37 — HeadlessCartridgeLines: the EXROM/GAME expansion-port lines (each a
/// 0/1 level). No cart → both 1 (released).
#[derive(Clone, Copy)]
pub struct CartLines {
    pub exrom: u8,
    pub game: u8,
}

/// Persistable mapper continuation state (ts:54+ HeadlessCartridgeState subset
/// the read-only tier round-trips: currentBank + controlRegister). Used by
/// get_state/set_state for VSF/checkpoint parity.
#[derive(Clone, Default)]
pub struct CartState {
    pub current_bank: u16,
    pub control_register: Option<u8>,
    /// Writable-tier continuation (= HeadlessCartridgeState flash fields). Present
    /// only for the flash mappers; None for the read-only tier. The flash DATA is
    /// NOT here (it rides in the separate writable image) — only the command-FSM
    /// continuation + EEPROM serial state + the EasyFlash jumper/IO2-RAM.
    pub flash: Option<FlashCartState>,
    /// A freezer cartridge's registers, lines, pending freeze and RAM.
    pub freezer: Option<FreezerCartState>,
}

/// A freezer cartridge's continuation (Action Replay): everything the cartridge holds
/// beside its ROM. The 8 KiB cartridge RAM is volatile and rides here, never in the
/// writable image — it is not flash and must not be persisted into the `.crt`.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct FreezerCartState {
    /// The cartridge answers at `$DE00-$DFFF` (cleared by the kill bit, set by a freeze).
    pub active: bool,
    /// The last `$DE00` value (VICE `regvalue`).
    pub regvalue: u8,
    /// The configuration in force, VICE's `mode_phi2 & 3`: bit 0 = GAME asserted,
    /// bit 1 = EXROM released (0 = 8K, 1 = 16K, 2 = off, 3 = ultimax).
    pub mode: u8,
    pub bank: u8,
    /// RAM instead of ROM at ROML and IO2 (`export_ram`).
    pub export_ram: bool,
    /// The cartridge holds /NMI.
    pub nmi: bool,
    /// A freeze button press waiting for its cycle.
    pub freeze_at: Option<u64>,
    /// The cartridge's freeze waiting for its cycle (three after the NMI).
    pub nmi_at: Option<u64>,
    pub ram: Vec<u8>,
}

/// The freeze button's schedule: the press (`c64cart.c`'s `cartridge_freeze_alarm`), and
/// the freeze that waits for the CPU to take the NMI. Deliberately not VICE's alarm three
/// cycles after the NMI (`c64cart.c:1369-1372`): that switches the map under whatever
/// instruction is in flight; this switches it when the CPU is at the NMI vector fetch.
/// Held by the freezer cartridge itself, so a checkpoint carries a pending freeze without
/// the machine knowing about it.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct FreezeSched {
    pub freeze_at: Option<u64>,
    /// The cycle the cartridge pulled NMI; its freeze waits for the vector fetch.
    pub nmi_at: Option<u64>,
}

/// What came due.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FreezeStep {
    /// The press: if the cartridge allows a freeze, assert NMI and arm the freeze.
    Press,
}

impl FreezeSched {
    /// The press, if it is due at or before `clk`, taken off the schedule.
    pub fn take_due(&mut self, clk: u64) -> Option<FreezeStep> {
        match self.freeze_at {
            Some(t) if t <= clk => {
                self.freeze_at = None;
                Some(FreezeStep::Press)
            }
            _ => None,
        }
    }
}

/// The writable mapper continuation (small; the flash array itself is the
/// separate writable image). Captured for VSF/checkpoint parity.
#[derive(Clone, Default)]
pub struct FlashCartState {
    pub flash_lo: Option<crate::flash040::Flash040SnapState>,
    pub flash_hi: Option<crate::flash040::Flash040SnapState>,
    pub eeprom: Option<crate::m93c86::M93c86SnapState>,
    /// GMod4: the serial-flash command FSM. The image itself rides
    /// in the separate writable image, as with the parallel-flash families.
    pub spi: Option<crate::spi_flash::SpiFlashSnapState>,
    /// GMod4: the bank registers of both contexts and the serial lines.
    pub gmod4: Option<Gmod4CartState>,
    pub easyflash_jumper: u8,
    pub easyflash_ram: Vec<u8>, // 256 bytes IO2 RAM
    /// EasyFlash 3: slot, `$DE02`, boot flag, mode enables — everything the CPLD holds
    /// beside the flash and the IO2 RAM. The chip is `flash_lo`.
    pub ef3: Option<crate::ef3::Ef3State>,
}

/// What a GMod4 holds beside its CONTROL register and the flash chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gmod4CartState {
    /// The live bank context: 0 = A, 1 = B.
    pub context: u8,
    pub rom8000_bank_a: u8,
    pub roma000_bank_a: u8,
    pub rom8000_bank_b: u8,
    pub roma000_bank_b: u8,
    pub spi_cs: u8,
    pub spi_data_in: u8,
    pub spi_clock: u8,
}

// ── Spec 785 C1 — the cartridge READ-SET ─────────────────────────────────────
//
// The bank analogue of the 1541 read-set (Spec 784 BLOCK_READ). There the DRIVE
// is the authority: it counts the GCR bytes physically latched off a sector,
// independent of when — or whether — the C64 later copied them. Here the CART is
// the authority: we count the reads the mapper actually SERVED out of a ROM
// window and attribute them to the bank that was live while they happened, one
// record per bank residency.
//
// Read `../C64ReverseEngineeringMCP/specs/785-crt-extraction.md` §2.1 + §5 Part C
// before changing the shape. Two things it insists on: the offset range is the part
// a byte count alone cannot give (which part of the 8 KB window was touched, which
// is what a manifest slot span is validated against), and the lane proves USED and
// never UNUSED — it is a lower bound on one run, and every surface that shows it
// must say "used in run X".

/// Which 8 KB CPU window a cart read was served through.
///
/// This is the WINDOW, and for the families whose geometry is 1:1 it is also the
/// CHIP a `.crt` CHIP packet records: EasyFlash (lo flash → ROML, hi flash →
/// ROMH), TwoMegabyter (ROML + ROMH of one 16 KB bank), MegaByter and C64MegaCart (ROML only). The MIRRORED families are the
/// exception — Ocean's 16 KB config serves its single 8 KB ROML bank at BOTH
/// $8000 and $A000, so a mirror read reports `Romh` although the bytes come out
/// of the ROML image. The window is what the CPU saw; the mirror is a property of
/// the family, not of the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CartSlot {
    /// ROML — $8000-$9FFF.
    Roml = 0,
    /// ROMH — $A000-$BFFF, or $E000-$FFFF under ultimax. Both addresses are the
    /// same CHIP; the offset is taken inside the 8 KB window, so they fold onto
    /// one 0..$1FFF range (exactly as the mappers' own `chip_offset` does).
    Romh = 1,
}

impl CartSlot {
    /// The ROM window `addr` belongs to. `None` for $DE00-$DFFF — IO1/IO2 is a
    /// cart read (register shadow, EasyFlash's 256-byte IO2 RAM, GMOD2's EEPROM
    /// bit) but never cart ROM payload — and for every address outside the three
    /// ROM windows.
    #[inline]
    pub fn for_address(addr: u16) -> Option<CartSlot> {
        match addr {
            0x8000..=0x9fff => Some(CartSlot::Roml),
            0xa000..=0xbfff | 0xe000..=0xffff => Some(CartSlot::Romh),
            _ => None,
        }
    }
}

/// One BANK RESIDENCY: while `bank` was the bank serving `slot`, the CPU read
/// `bytes` bytes out of it, touching window offsets `off_lo..=off_hi`.
///
/// `bytes` counts SERVED READS (every real bus read the mapper answered —
/// opcode fetches included, since code executing out of a bank is exactly what
/// "this bank was used" means), not distinct addresses: a byte read twice counts
/// twice, precisely as the disk lane counts a sector re-read twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CartReadRecord {
    /// C64 master clock of the residency's FIRST served read — when this bank
    /// STARTED being read. (The disk lane stamps its record at the closing
    /// boundary instead; a cart residency has no head to leave, and stamping the
    /// start is what lets the tail residency be flushed without inventing a
    /// closing clock.)
    pub cycle: u64,
    pub bank: u16,
    /// [`CartSlot`] as `u8` — 0 = ROML, 1 = ROMH.
    pub slot: u8,
    /// Lowest / highest window offset touched (0..=$1FFF), inclusive.
    pub off_lo: u16,
    pub off_hi: u16,
    pub bytes: u32,
}

/// A live (unclosed) residency.
#[derive(Clone, Copy, Debug)]
struct CartResidency {
    bank: u16,
    off_lo: u16,
    off_hi: u16,
    bytes: u32,
    cycle: u64,
}

impl CartResidency {
    #[inline]
    fn close(self, slot: usize) -> CartReadRecord {
        CartReadRecord {
            cycle: self.cycle,
            bank: self.bank,
            slot: slot as u8,
            off_lo: self.off_lo,
            off_hi: self.off_hi,
            bytes: self.bytes,
        }
    }
}

/// The armed cart read-set accumulator. ONE live residency per slot, so a title
/// interleaving ROML and ROMH reads inside one bank does not ping-pong: each
/// window closes only when ITS OWN bank changes.
///
/// Armed-only. The `Machine` hands the bus a `&mut` to this ONLY while
/// `cart_read_armed`; disarmed, the bus holds `None` and the hot read path is
/// byte-for-byte the pre-785 path.
#[derive(Clone, Debug, Default)]
pub struct CartReadSet {
    records: Vec<CartReadRecord>,
    /// Indexed by `CartSlot as usize`.
    live: [Option<CartResidency>; 2],
}

impl CartReadSet {
    /// Drop everything, live residencies included (arming clears).
    pub fn clear(&mut self) {
        self.records.clear();
        self.live = [None, None];
    }

    /// Account ONE served cart-ROM read. The hot path: one bank compare, a
    /// min/max on the offset and an increment. A bank change closes the slot's
    /// residency and opens the next — which is why a title that reads bank 3,
    /// switches to 7, reads, and switches back to 3 and reads yields THREE
    /// records and not two.
    #[inline]
    pub fn on_read(&mut self, slot: CartSlot, bank: u16, off: u16, clk: u64) {
        // Split the borrows explicitly: `live` is indexed, `records` is pushed to.
        let CartReadSet { records, live } = self;
        let cell = &mut live[slot as usize];
        match cell {
            Some(r) if r.bank == bank => {
                if off < r.off_lo {
                    r.off_lo = off;
                }
                if off > r.off_hi {
                    r.off_hi = off;
                }
                r.bytes = r.bytes.saturating_add(1);
            }
            _ => {
                if let Some(prev) = cell.take() {
                    records.push(prev.close(slot as usize));
                }
                *cell = Some(CartResidency { bank, off_lo: off, off_hi: off, bytes: 1, cycle: clk });
            }
        }
    }

    /// Take every record, CLOSING the live residencies first so the tail of a run
    /// is never lost (the last bank a title reads is usually the one that never
    /// switches again). A residency that spans two drains is therefore reported
    /// as two consecutive records for the same bank — aggregate by `(bank, slot)`
    /// and the totals are identical; nothing is dropped and nothing is invented.
    ///
    /// Sorted by `cycle`: with both slots live the close order is not the start
    /// order, and the lane is meant to read as a timeline.
    pub fn drain(&mut self) -> Vec<CartReadRecord> {
        for i in 0..self.live.len() {
            if let Some(r) = self.live[i].take() {
                self.records.push(r.close(i));
            }
        }
        self.records.sort_by_key(|r| r.cycle);
        std::mem::take(&mut self.records)
    }

    /// Nothing observed at all (no closed records, no live residency).
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && self.live.iter().all(|r| r.is_none())
    }
}

/// ts:39-107 — HeadlessCartridgeMapper. The bus depends on read/write/peek,
/// get_lines, reset, get_state/set_state (the read-only surface; the writable
/// flash/clock/phi1 hooks are out of scope for this tier).
///
/// `Send` supertrait: the daemon owns the `Machine` (which owns the cartridge)
/// inside an `Arc<Mutex<State>>` moved across tokio tasks, so the trait object
/// must be `Send`. The read-only mappers are plain owned data ⇒ naturally `Send`.
pub trait CartMapper: Send {
    fn mapper_type(&self) -> MapperType;
    /// ts:45 getLines(): the EXROM/GAME lines for the live bank/mode.
    fn get_lines(&self) -> CartLines;
    /// ts:46 read(address, bankInfo, clk): the ROM-window byte, or None ⇒ not
    /// handled (the bus falls back to RAM / open-bus). `&mut self` + `clk` because
    /// the flash read advances the command FSM / latches DQ status / catches the
    /// erase alarm up; the read-only mappers ignore `clk` and do a pure index.
    fn read(&mut self, address: u16, bank_info: &BankInfo, clk: u64) -> Option<u8>;
    /// ts:55 peek(address, bankInfo): side-effect-free read. For flash this is the
    /// raw array byte (no command/DQ mutation); for the read-only tier == read.
    fn peek(&self, address: u16, bank_info: &BankInfo) -> Option<u8>;
    /// ts:59 write(address, value, bankInfo, clk) → consumed? true = the cart
    /// handled the write (does NOT fall through to RAM); false = pass to RAM
    /// underneath. `clk` drives the flash erase-alarm schedule.
    fn write(&mut self, address: u16, value: u8, bank_info: &BankInfo, clk: u64) -> bool;
    /// ts:106/420 reset(): the expansion-port RESET line — bank + mode/control
    /// return to the boot config so GAME/EXROM re-vector $FFFC from the cart.
    fn reset(&mut self);
    /// Spec 785 C1 — the bank currently serving the ROM window `addr` falls in,
    /// for the cart read-set. Called once per SERVED cart read while the lane is
    /// armed, and never otherwise.
    ///
    /// Deliberately NOT `get_state().current_bank`: that is a snapshot call, and
    /// on the flash families it CLONES the whole flash array (`MegabyterMapper::
    /// get_state` clones a 1 MB `Flash040` just to expose one register byte).
    /// This must be a field read.
    ///
    /// It takes the ADDRESS rather than a bank number because there is no single
    /// `current_bank` to lift: MegaByter keeps its bank in `register00`,
    /// C64MegaCart assembles a 14-bit bank from $DE00 + $DF00, and GMod4 keeps a
    /// SEPARATE bank per window per banking context — with $E000 not banked at
    /// all. Each family answers for the window the way its own `read()` resolves
    /// it. A family without banking answers 0.
    fn active_bank(&self, addr: u16) -> u16;
    fn get_state(&self) -> CartState;
    fn set_state(&mut self, state: CartState);
    /// Clone into a fresh box (the `Machine` derives `Clone` for snapshots; a
    /// `dyn` trait object is not `Clone` directly). Each read-only mapper's state
    /// is small (bank + register + the cloned bank ROM map), so this is cheap.
    fn clone_box(&self) -> Box<dyn CartMapper>;

    // ── Writable tier (flash/EEPROM) — default no-op for the read-only mappers ──

    /// Whether this cartridge holds ULTIMAX permanently and resolves the windows
    /// ITSELF, declining the ones it does not drive (VICE's "fake ultimax": the cart
    /// read functions end in `mem_read_without_ultimax`). For such a cart a declined
    /// window must fall back to the NON-ultimax memory map — real ultimax would show
    /// open bus at $C000 and $E000, which is exactly what these carts do not want.
    /// False for every classic family, so their behaviour is unchanged.
    fn fake_ultimax(&self) -> bool {
        false
    }

    /// The 8 KiB this cart drives through the ULTIMAX ROMH window ($E000-$FFFF), for
    /// the bank in force right now — what the VIC-II sees, not what the CPU reads.
    ///
    /// Under ultimax the VIC's own fetches in $3000-$3FFF of every bank come out of
    /// the cart's ROMH instead of RAM (`vicii.c:842-875`). That is not a nicety: RAM
    /// exists only at $0000-$0FFF there, so a cart whose charset lives in ROMH — a
    /// MAX-machine game like Jupiter Lander — has nowhere else to put it.
    ///
    /// `None` is VICE's NULL `ultimax_romh_phi1_ptr`: this cart does not drive the
    /// window, and the fetch falls back to the ordinary map. Default for every mapper,
    /// so a family that has not been taught this keeps exactly the behaviour it had.
    /// It stays `None` for the mappers whose ultimax mode exists only to open a flash
    /// programming window and serves no ROM there (GMOD2, MegaByter) and for the
    /// fake-ultimax carts, which resolve their windows themselves.
    ///
    /// Flash-backed carts hand back the raw array, as VICE does — the VIC is not a
    /// bus master the command FSM answers to, so a chip mid-erase shows the VIC its
    /// bytes rather than a status register.
    fn vic_romh(&self) -> Option<&[u8]> {
        None
    }
    /// Whether this mapper's flash/EEPROM has been mutated since attach (= the TS
    /// isWritableDirty). Read-only mappers are never dirty.
    fn is_writable_dirty(&self) -> bool {
        false
    }
    /// A monotonic mutation counter (flash + EEPROM generations) for an
    /// auto-persist debounce (= the TS writableGeneration).
    fn writable_generation(&self) -> u64 {
        0
    }
    /// Spec 714.5 — true when this mapper's full mutable hardware state (flash,
    /// EEPROM, …) is faithfully captured/restored by `writable_image`/
    /// `set_writable_image`, so a DIRTY cartridge IS persistable (no reject from
    /// the media-ingress dirty guard / checkpoint chokepoint). Read-only mappers
    /// and families without a writable port return `false` (default) and stay
    /// reject-on-dirty. (= the TS `persistsWritableState?(): boolean`,
    /// cartridge.ts:67; the writable families EasyFlash/Megabyter/TwoMegabyter/
    /// Gmod2/C64MegaCart, EasyFlash 3 and GMod4 return true.)
    fn persists_writable_state(&self) -> bool {
        false
    }
    /// The live writable image (flash array + any EEPROM), for snapshot /
    /// write-back. None ⇒ this mapper has no writable backing (read-only tier).
    /// `clk` so the flash catches its erase alarm up before serializing.
    fn writable_image(&mut self, _clk: u64) -> Option<Vec<u8>> {
        None
    }
    /// Load a previously-saved writable image (flash + EEPROM) back into the
    /// mapper. No-op for the read-only tier.
    fn set_writable_image(&mut self, _bytes: &[u8]) {}
    /// Re-pack the live flash back into the original `.crt` structure (preserving
    /// header / CHIP packets / load addresses; only data changes) for write-back
    /// to a `.crt` file. None ⇒ unsupported. `clk` to catch the erase alarm up.
    fn crt_image(&mut self, _clk: u64) -> Option<Vec<u8>> {
        None
    }

    // ── Reset line and buttons (EasyFlash 3) — defaults: none ───────────────────

    /// A reset the cartridge itself asked for (EF3: a `$DE0F` write of 0/7, a button).
    /// The machine polls this after an instruction that touched the cartridge, holds
    /// the C64 in reset and runs it; taken once.
    fn take_reset_request(&mut self) -> bool {
        false
    }
    /// The RESET line when the cartridge itself pulled it — not the C64's own reset,
    /// which is [`reset`](Self::reset). Defaults to the same thing.
    fn reset_generated(&mut self) {
        self.reset();
    }
    /// The CPU has fetched the reset vector. A cartridge that holds a line until then
    /// (EF3's `go_64` pull on GAME) lets it go here.
    fn reset_vector_fetched(&mut self) {}
    /// The buttons this cartridge has, by name. Empty = none.
    fn buttons(&self) -> &'static [&'static str] {
        &[]
    }
    /// Press and release a button. The machine runs any reset the press asked for.
    fn press_button(&mut self, _button: &str) -> Result<(), String> {
        Err("this cartridge has no buttons".into())
    }
    /// EasyFlash 3's mode/slot status for the cart panel; `None` for every other cart.
    fn ef3_status(&self) -> Option<crate::ef3::Ef3Status> {
        None
    }

    // ── Freezer cartridges (Spec 913) — defaults: not one ───────────────────────

    /// The cartridge is a freezer: it has a freeze button and may drive /NMI, so the
    /// machine keeps the expansion port's per-cycle work on for it.
    fn is_freezer(&self) -> bool {
        false
    }
    /// The cartridge holds /NMI (`maincpu_set_nmi(cartridge_int_num, IK_NMI)` while
    /// it is up). Sampled every cycle onto the expansion NMI source.
    fn nmi_line(&self) -> bool {
        false
    }
    /// Raise or release the cartridge's /NMI.
    fn drive_nmi(&mut self, _on: bool) {}
    /// `cart_freeze_allowed()` for this cartridge.
    fn freeze_allowed(&self) -> bool {
        false
    }
    /// The cartridge's own freeze (`XXX_freeze()`): what it does to its lines and
    /// registers when the CPU takes the NMI (at its vector fetch). The machine re-runs the PLA after it.
    fn freeze(&mut self) {}
    /// The freeze button's alarms, if this is a freezer.
    fn freeze_sched(&mut self) -> Option<&mut FreezeSched> {
        None
    }
    /// Dispatch the press if it is due at or before `clk` — `cart_freeze_alarm_triggered`
    /// (`c64cart.c`): if a freeze is allowed, NMI goes up and the cartridge's freeze waits
    /// for the CPU to take it ([`nmi_vector_fetch`](Self::nmi_vector_fetch)). VICE runs the
    /// freeze three cycles after the NMI instead; that lands in the middle of whatever
    /// instruction is executing and corrupts it (owner decision 2026-10-16). Returns whether
    /// the cartridge's lines changed.
    fn run_alarms(&mut self, clk: u64) -> bool {
        let step = match self.freeze_sched() {
            Some(s) => s.take_due(clk),
            None => return false,
        };
        if step == Some(FreezeStep::Press) && self.freeze_allowed() {
            self.drive_nmi(true);
            if let Some(s) = self.freeze_sched() {
                s.nmi_at = Some(clk);
            }
        }
        false
    }
    /// The CPU is at the `$FFFA` fetch of an NMI sequence (after its three pushes). A
    /// cartridge that pulled NMI for a freeze runs its own freeze now. Returns whether
    /// its lines changed.
    fn nmi_vector_fetch(&mut self) -> bool {
        let armed = self.freeze_sched().is_some_and(|s| s.nmi_at.take().is_some());
        if armed {
            self.freeze();
        }
        armed
    }
    /// A read with a side effect on the cartridge's configuration (an Action Replay's
    /// IO1 read) sets this; the bus re-runs the PLA once and the flag is taken.
    fn take_config_changed(&mut self) -> bool {
        false
    }
    /// A store the C64 makes into ROML with the cartridge's RAM behind it, in a
    /// configuration where the store also lands in C64 RAM (8K / 16K game;
    /// `roml_no_ultimax_store` / `raml_no_ultimax_store`). The C64 RAM store follows.
    fn write_under_roml(&mut self, _addr: u16, _value: u8) {}
    /// Whether a read this cartridge just served at `addr` came out of its ROM image.
    /// The read-set lane counts ROM payload only; a cartridge serving RAM at a ROM
    /// window says so here.
    fn read_is_rom(&self, _addr: u16) -> bool {
        true
    }
    /// The cartridge's power has been cut and restored: volatile contents are back to
    /// their power-up state. The physical cartridge survives a power cycle of the C64
    /// (flash does); its RAM does not.
    fn power_up(&mut self) {}
    /// [`press_button`](Self::press_button) on a given machine cycle.
    fn press_button_at(&mut self, button: &str, _clk: u64) -> Result<(), String> {
        self.press_button(button)
    }

    // ── Banked code overlay (Spec 795) ──────────────────────────────────────────

    /// Overlay one byte into a cart bank IMAGE for an EXPLICIT bank at a CPU-window
    /// address (`space` = "roml" $8000-$9FFF / "romh" $A000-$BFFF or $E000-$FFFF).
    /// This is a WHAT-IF patch of the stored bank image, bypassing any flash command
    /// FSM and every dirty/persist flag — NOT a program/erase sequence. Ephemeral:
    /// a checkpoint restore re-attaches the cartridge from its original bytes (then
    /// lays the anchor's flash image over it), so the patch does not survive it.
    /// Default: unsupported (a mapper that does not implement it).
    fn overlay_bank_write(&mut self, _space: &str, _bank: u16, _addr: u16, _byte: u8) -> Result<(), String> {
        Err("banked overlay write not implemented for this mapper".into())
    }

    /// Read one byte back from a cart bank IMAGE (side-effect-free), for the overlay
    /// read-back / bank-isolation check. Default: unsupported.
    fn overlay_bank_read(&self, _space: &str, _bank: u16, _addr: u16) -> Result<u8, String> {
        Err("banked overlay read not implemented for this mapper".into())
    }
}

/// Spec 795 — resolve a cart overlay `(space, addr)` to `(use_hi_flash, window_base)`.
/// roml → the lo flash at $8000; romh → the hi flash at $A000 (16k) or $E000 (ultimax).
pub(crate) fn cart_overlay_target(space: &str, addr: u16) -> Result<(bool, u16), String> {
    match space {
        "roml" => {
            if (0x8000..=0x9fff).contains(&addr) {
                Ok((false, 0x8000))
            } else {
                Err(format!("overlay roml addr ${addr:04X} outside $8000-$9FFF"))
            }
        }
        "romh" => {
            if (0xa000..=0xbfff).contains(&addr) {
                Ok((true, 0xa000))
            } else if (0xe000..=0xffff).contains(&addr) {
                Ok((true, 0xe000))
            } else {
                Err(format!("overlay romh addr ${addr:04X} outside $A000-$BFFF/$E000-$FFFF"))
            }
        }
        other => Err(format!("unknown cart overlay space {other:?} (want roml|romh)")),
    }
}

impl Clone for Box<dyn CartMapper> {
    fn clone(&self) -> Self {
        self.clone_box()
    }
}

// ── parse_crt support ───────────────────────────────────────────────────────

/// ts:8 — CRT_SIGNATURE.
const CRT_SIGNATURE: &[u8; 16] = b"C64 CARTRIDGE   ";

/// ts:265-267 — readU16Be.
#[inline]
fn read_u16_be(data: &[u8], offset: usize) -> u16 {
    let hi = *data.get(offset).unwrap_or(&0) as u16;
    let lo = *data.get(offset + 1).unwrap_or(&0) as u16;
    (hi << 8) | lo
}

/// ts:269-271 — readU32Be.
#[inline]
fn read_u32_be(data: &[u8], offset: usize) -> u32 {
    let b0 = *data.get(offset).unwrap_or(&0) as u32;
    let b1 = *data.get(offset + 1).unwrap_or(&0) as u32;
    let b2 = *data.get(offset + 2).unwrap_or(&0) as u32;
    let b3 = *data.get(offset + 3).unwrap_or(&0) as u32;
    (b0 << 24) | (b1 << 16) | (b2 << 8) | b3
}

/// ts:216-224 — normalizeBankData: copy `data` into a fixed-size $2000 window,
/// 0xFF-padding short data and truncating long data.
fn normalize_bank_data(data: &[u8]) -> [u8; 0x2000] {
    let mut result = [0xffu8; 0x2000];
    let n = data.len().min(0x2000);
    result[..n].copy_from_slice(&data[..n]);
    result
}

/// ts:226-263 — inferMapperType: the VICE hardwareType → mapper map. Returns None
/// only for a truly unknown hardware type (the bus then errors); a known
/// flash/serial type maps to `Unsupported`.
fn infer_mapper_type(
    hardware_type: u16,
    revision: u8,
    exrom: u8,
    game: u8,
    profiles: &std::collections::BTreeSet<u8>,
) -> Option<MapperType> {
    let has = |p: CrtLoadProfile| profiles.contains(&(p as u8));
    match hardware_type {
        0 => {
            // ts:234-242
            if has(CrtLoadProfile::RomhE000) || (exrom == 1 && game == 1) {
                Some(MapperType::Ultimax)
            } else if has(CrtLoadProfile::RomhA000) {
                Some(MapperType::Normal16k)
            } else if has(CrtLoadProfile::Roml) {
                Some(MapperType::Normal8k)
            } else {
                None
            }
        }
        1 => Some(MapperType::ActionReplay), // CARTRIDGE_ACTION_REPLAY (4.2 / V5 / V6)
        5 => Some(MapperType::Ocean),       // ts:244-245
        19 => Some(MapperType::MagicDesk),  // ts:246-247 CARTRIDGE_MAGIC_DESK
        85 => Some(MapperType::MagicDesk16), // ts:248-249 CARTRIDGE_MAGIC_DESK_16
        // ts:250-259 — flash/serial families. The WRITABLE tier now builds these:
        32 => Some(MapperType::EasyFlash),  // CARTRIDGE_EASYFLASH
        // Internal development vehicle for 4 MB CRT simulation. Not a hardware
        // cartridge and not a VICE id — see MapperType::EasyFlashXl.
        232 => Some(MapperType::EasyFlashXl),
        60 => Some(MapperType::Gmod2),      // CARTRIDGE_GMOD2 (flash + M93C86)
        86 => Some(MapperType::MegaByter),  // CARTRIDGE_MEGABYTER (MX29F800CB)
        // CARTRIDGE_GMOD4 — unofficial: VICE has not merged a GMod4 (patch #368), and the
        // number in that patch has been 83, 84, 85, 87 and 88. 83-87 are other
        // cartridges in VICE 3.11 and 88 is the C64MegaCart below.
        // The CRT revision tells the two hardware generations apart (`cartconv -s 1`).
        91 => match revision {
            0 => Some(MapperType::Gmod4),
            1 => Some(MapperType::Gmod4Rev1),
            _ => None,
        },
        // The GMod4 number here before 91. VICE 3.11 gives 87 to Magic Desk Plus, which has
        // EXROM 0 / GAME 1 in the header; only the GMod4 lines are read as a GMod4.
        // Those images were made for the only layout there was here then, the 2026 one.
        87 if exrom == 1 && game == 0 => Some(MapperType::Gmod4Rev1),
        // Shared with TRX64-Ultimate, TRX_CRT_cli and C64RE: 88 C64MegaCart,
        // 89 TwoMegabyter, 90 EasyFlash3, 91 GMod4.
        89 => Some(MapperType::TwoMegabyter),
        90 => Some(MapperType::EasyFlash3),
        // C64MegaCart: M29F160FT 2MB flash, GMOD2-derived. Not in mainline VICE; 88 is
        // the id TRX64, TRX_CRT_cli, C64RE and TRX64-Ultimate share (2026-10-03). The
        // martinpiper fork's 61 is MAX Basic in mainline and is not read as this.
        88 => Some(MapperType::C64MegaCart),
        _ => None, // ts:260-261
    }
}

/// CRT parse error.
#[derive(Debug)]
pub enum CrtError {
    /// Not a "C64 CARTRIDGE   " image.
    NotCrt,
    /// Hardware type has no mapper mapping at all (truly unknown).
    UnknownHardware(u16),
    /// A known flash/serial family that this read-only tier does not implement.
    Unsupported(MapperType),
    /// Spec 790 — a raw `.bin` whose byte length is not a whole number of the
    /// type's bank units, or exceeds the type's bank capacity. Never silently
    /// truncated (the whole point of the typed attach is faithful geometry).
    BadBinSize {
        len: usize,
        bank_unit: usize,
        max_banks: usize,
    },
    /// Spec 790 — `resolve_cart_type` was handed a string that is neither a known
    /// VICE numeric id nor a known mnemonic. Carries the offending string; the
    /// Display lists the valid set.
    UnknownCartType(String),
    /// Spec 790 S1 — a raw `.bin` was attached with `CartType::Auto`, and the
    /// structural-only first-cut detect (eapi / CBM80 / reset-vector + size) could
    /// not settle on a single confident type. The caller must pass an explicit
    /// `--cart-type`. Resolving the genuinely ambiguous cases (watch $DE00/$DE02/
    /// $DF00 + the AMD flash command sequence, lock the type in-place) is the
    /// runtime self-configuring cart harness = Spec 790 S2, NOT this slice.
    BinTypeAmbiguous,
    /// A CHIP packet names a bank the cartridge does not have (EasyFlash 3: `slot*64 +
    /// bank` is 0..511). Never dropped silently.
    BankOutOfRange { bank: u16, limit: u16 },
    /// The image does not have the chips this cartridge type is made of (an Action Replay
    /// is four 8 KiB banks at `$8000`).
    BadLayout(String),
}

impl std::fmt::Display for CrtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CrtError::NotCrt => write!(f, "Not a CRT image"),
            CrtError::UnknownHardware(t) => {
                write!(f, "Unsupported CRT hardware type {t}. Pass mapper_type explicitly if the layout is known.")
            }
            CrtError::Unsupported(t) => {
                write!(f, "Unsupported cartridge type {t:?} — no authoritative read-only VICE implementation (flash/serial tier out of scope).")
            }
            CrtError::BadBinSize { len, bank_unit, max_banks } => {
                write!(
                    f,
                    "Bad raw .bin size {len} bytes: must be a whole number of {bank_unit}-byte bank units, 1..={max_banks} banks (no silent truncation)."
                )
            }
            CrtError::UnknownCartType(s) => {
                write!(
                    f,
                    "Unknown cart type '{s}'. Valid: a VICE numeric id (1, 5, 19, 32, 60, 85, 86, -2, -3, -6, 0), the shared ids 88 (C64MegaCart), 89 (TwoMegabyter), 90 (EasyFlash 3) and 91 (GMod4), the TRX64 id 232, \
                     or a mnemonic (ar/action-replay, ef/easyflash, ef3/easyflash3, efxl, gmod2, gmod4, gmod4-rev1 (the 2026 hardware), megabyter/mb, twomegabyter/tmb, c64megacart/c64mc, magicdesk/md, md16, ocean, 8k, 16k, ultimax, crt/auto)."
                )
            }
            CrtError::BankOutOfRange { bank, limit } => {
                write!(f, "CHIP packet bank {bank} is outside this cartridge (banks 0..{}).", limit - 1)
            }
            CrtError::BadLayout(why) => write!(f, "{why}"),
            CrtError::BinTypeAmbiguous => {
                write!(
                    f,
                    "Raw .bin cartridge type could not be structurally auto-detected. \
                     Pass an explicit --cart-type <id|mnemonic> (e.g. megabyter, c64megacart, ef, magicdesk)."
                )
            }
        }
    }
}

impl std::error::Error for CrtError {}

/// ts:156-214 — parseCrt. Verbatim: the "C64 CARTRIDGE" signature check,
/// headerLen/hardwareType/EXROM/GAME extraction, and the CHIP-packet walk into a
/// bank map.
pub fn parse_crt(
    data: &[u8],
    path: &str,
    mapper_type: Option<MapperType>,
) -> Result<ParsedCartridgeImage, CrtError> {
    // ts:157-159
    if data.len() < 16 || data[0..16] != CRT_SIGNATURE[..] {
        return Err(CrtError::NotCrt);
    }
    // ts:160-166
    let header_len = read_u32_be(data, 0x10) as usize;
    let hardware_type = read_u16_be(data, 0x16);
    let exrom = *data.get(0x18).unwrap_or(&0);
    let game = *data.get(0x19).unwrap_or(&0);
    // The hardware revision exists since CRT 1.1; the byte is reserved in 1.0.
    let revision = if read_u16_be(data, 0x14) >= 0x0101 { *data.get(0x1a).unwrap_or(&0) } else { 0 };
    let name = {
        let raw = data.get(0x20..0x40).unwrap_or(&[]);
        let zero = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let s = String::from_utf8_lossy(&raw[..zero]).trim().to_string();
        if s.is_empty() {
            // ts:166 basename(path) fallback.
            std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.to_string())
        } else {
            s
        }
    };

    // ts:168-197 — CHIP-packet walk.
    let mut banks: BTreeMap<u16, CrtBank> = BTreeMap::new();
    let mut profiles: std::collections::BTreeSet<u8> = std::collections::BTreeSet::new();
    let mut offset = header_len;
    while offset + 0x10 <= data.len() {
        // ts:172-174
        if data.get(offset..offset + 4) != Some(b"CHIP") {
            break;
        }
        let packet_len = read_u32_be(data, offset + 4) as usize;
        let bank = read_u16_be(data, offset + 10);
        let load_address = read_u16_be(data, offset + 12);
        let size = read_u16_be(data, offset + 14) as usize;
        let rom_end = (offset + 16 + size).min(data.len());
        let rom = &data[offset + 16..rom_end];
        let existing = banks.entry(bank).or_default();
        // ts:181-194
        if load_address == 0x8000 {
            existing.roml = Some(normalize_bank_data(&rom[..rom.len().min(0x2000)]));
            profiles.insert(CrtLoadProfile::Roml as u8);
            if rom.len() > 0x2000 {
                existing.romh_a000 = Some(normalize_bank_data(&rom[0x2000..]));
                profiles.insert(CrtLoadProfile::RomhA000 as u8);
            }
        } else if load_address == 0xa000 {
            existing.romh_a000 = Some(normalize_bank_data(rom));
            profiles.insert(CrtLoadProfile::RomhA000 as u8);
        } else if load_address == 0xe000 {
            existing.romh_e000 = Some(normalize_bank_data(rom));
            profiles.insert(CrtLoadProfile::RomhE000 as u8);
        }
        // ts:196 — advance by the declared packet length (a malformed 0 length
        // would loop forever; guard with the minimum CHIP-packet stride).
        offset += packet_len.max(0x10 + size);
    }

    // ts:199-202
    let inferred = mapper_type
        .map(Some)
        .unwrap_or_else(|| infer_mapper_type(hardware_type, revision, exrom, game, &profiles))
        .ok_or(CrtError::UnknownHardware(hardware_type))?;

    Ok(ParsedCartridgeImage {
        name,
        mapper_type: inferred,
        exrom,
        game,
        banks,
        profiles,
        raw_bytes: data.to_vec(),
    })
}

/// ts:308-313 — bankMaskForImage: round the highest 8K bank index up to the next
/// power-of-two-minus-one, then AND with the family cap.
fn bank_mask_for_image(image: &ParsedCartridgeImage, cap: u16) -> u16 {
    let highest = image.banks.keys().copied().fold(0u16, u16::max);
    let mut mask: u16 = 1;
    while mask < highest {
        mask = (mask << 1) | 1;
    }
    mask & cap
}

/// ts:315-318 — totalImageBytes: (highestBankIndex + 1) * 0x2000.
fn total_image_bytes(image: &ParsedCartridgeImage) -> u32 {
    let highest = image.banks.keys().copied().fold(0u16, u16::max) as u32;
    (highest + 1) * 0x2000
}

/// ts:285-302 — buildLinearChipData: lay the per-bank ROM windows out into one
/// linear flash array (bank b at `b * 0x2000`), 0xFF-padding absent banks. The
/// `selector` picks ROML (lo flash) or ROMH (hi flash) from each bank; `bank_count`
/// is the device's bank capacity (so a partially-populated flash is full size).
fn build_linear_chip_data(
    image: &ParsedCartridgeImage,
    selector: impl Fn(&CrtBank) -> Option<&[u8; 0x2000]>,
    bank_count: usize,
) -> Vec<u8> {
    let highest = image.banks.keys().copied().fold(0u16, u16::max) as usize;
    let total_banks = bank_count.max(highest + 1);
    let mut result = vec![0xffu8; total_banks * 0x2000];
    for (&bank_number, bank) in image.banks.iter() {
        if let Some(segment) = selector(bank) {
            let off = (bank_number as usize) * 0x2000;
            if off + 0x2000 <= result.len() {
                result[off..off + 0x2000].copy_from_slice(segment);
            }
        }
    }
    result
}

/// The CHIP load address of the GMod2's EEPROM.
const GMOD2_EEPROM_LOAD: u16 = 0xde00;

/// A CHIP packet of a `.crt`; `data` is where its contents are in the file.
struct CrtChip {
    bank: usize,
    load: u16,
    data: std::ops::Range<usize>,
}

/// The CHIP packets of a `.crt`, in file order. A raw `.bin` has none.
fn crt_chips(crt: &[u8]) -> impl Iterator<Item = CrtChip> + '_ {
    let mut at = if is_crt(crt) { read_u32_be(crt, 0x10) as usize } else { crt.len() };
    std::iter::from_fn(move || {
        if at + 0x10 > crt.len() || &crt[at..at + 4] != b"CHIP" {
            return None;
        }
        let size = read_u16_be(crt, at + 14) as usize;
        let data = at + 0x10..(at + 0x10 + size).min(crt.len());
        let chip = CrtChip { bank: read_u16_be(crt, at + 10) as usize, load: read_u16_be(crt, at + 12), data };
        at += (read_u32_be(crt, at + 4) as usize).max(0x10 + size);
        Some(chip)
    })
}

fn push_chip(crt: &mut Vec<u8>, chip_type: u16, bank: u16, load: u16, data: &[u8]) {
    crt.extend_from_slice(b"CHIP");
    crt.extend_from_slice(&(0x10 + data.len() as u32).to_be_bytes());
    crt.extend_from_slice(&chip_type.to_be_bytes());
    crt.extend_from_slice(&bank.to_be_bytes());
    crt.extend_from_slice(&load.to_be_bytes());
    crt.extend_from_slice(&(data.len() as u16).to_be_bytes());
    crt.extend_from_slice(data);
}

/// The live flash as the raw `.bin` it was attached from. The file keeps its length unless
/// something was programmed behind its end; then it grows by whole banks.
fn save_bin(raw: &[u8], flash: &[u8], bank_size: usize) -> Vec<u8> {
    let used = flash.iter().rposition(|&b| b != 0xff).map_or(0, |i| i + 1);
    let len = used.next_multiple_of(bank_size).max(raw.len()).min(flash.len());
    flash[..len].to_vec()
}

/// The live flash of a cartridge with 8K banks at `$8000`, in the file it was attached from.
/// In a `.crt` the header and the CHIP packets stay and get the live data; a bank that no
/// packet covers and that is not blank gets a flash packet at the end, so nothing is lost.
fn save_roml_banks(raw: &[u8], flash: &[u8]) -> Vec<u8> {
    if !is_crt(raw) {
        return save_bin(raw, flash, 0x2000);
    }
    let mut out = raw.to_vec();
    let banks = flash.len() / 0x2000;
    let mut covered = vec![false; banks];
    for chip in crt_chips(raw).filter(|c| c.load == 0x8000 && c.bank < banks) {
        let n = chip.data.len().min(0x2000);
        let bank = chip.bank * 0x2000;
        out[chip.data][..n].copy_from_slice(&flash[bank..bank + n]);
        covered[chip.bank] = true;
    }
    for (bank, data) in flash.chunks_exact(0x2000).enumerate() {
        if !covered[bank] && data.iter().any(|&b| b != 0xff) {
            push_chip(&mut out, 2, bank as u16, 0x8000, data);
        }
    }
    out
}

// ── BaseMapper + the read-only mapper families ──────────────────────────────

/// ts:320-421 — BaseMapper. The shared bank store + the pure-array-index read.
/// The Rust port folds the TS overridable visibility predicates
/// (romlVisible/romhA000Visible/romhE000Visible) into a `Visibility` config the
/// concrete mappers set at construction (Rust has no protected-method override).
#[derive(Clone)]
struct Base {
    mapper_type: MapperType,
    exrom: u8,
    game: u8,
    current_bank: u16,
    banks: BTreeMap<u16, CrtBank>,
    // ts:390-400 — the visibility predicates (constant per family).
    roml_visible: bool,
    romh_a000_visible: bool,
    romh_e000_visible: bool,
}

impl Base {
    /// ts:324-328 — constructor: clone the image's bank map.
    fn new(image: &ParsedCartridgeImage) -> Self {
        Base {
            mapper_type: image.mapper_type,
            exrom: image.exrom,
            game: image.game,
            current_bank: 0,
            // ts:273-279 cloneBankData — owned per-mapper copy.
            banks: image.banks.clone(),
            roml_visible: true,        // ts:398-400
            romh_a000_visible: true,   // ts:390-392
            romh_e000_visible: false,  // ts:394-396
        }
    }

    /// The windows this family serves (for the banked overlay).
    fn served(&self) -> crate::cart_overlay::Served {
        crate::cart_overlay::Served {
            roml: self.roml_visible,
            romh_a000: self.romh_a000_visible,
            romh_e000: self.romh_e000_visible,
        }
    }

    /// ts:356-371 — read: pure array index over the current bank's windows, gated
    /// by the visibility predicates.
    fn read(&self, address: u16) -> Option<u8> {
        let bank = self.banks.get(&self.current_bank)?;
        if (0x8000..=0x9fff).contains(&address) && self.roml_visible {
            if let Some(roml) = &bank.roml {
                return Some(roml[(address - 0x8000) as usize]);
            }
        }
        if (0xa000..=0xbfff).contains(&address) && self.romh_a000_visible {
            if let Some(romh) = &bank.romh_a000 {
                return Some(romh[(address - 0xa000) as usize]);
            }
        }
        if (0xe000..=0xffff).contains(&address) && self.romh_e000_visible {
            if let Some(romh) = &bank.romh_e000 {
                return Some(romh[(address - 0xe000) as usize]);
            }
        }
        None
    }
}

/// ts:423/425/427 — Normal8k / Normal16k / Ultimax: BaseMapper with the only
/// difference being the ultimax visibility predicates. `control_register` is
/// always None (no banking register).
#[derive(Clone)]
pub struct NormalMapper {
    base: Base,
}

impl NormalMapper {
    pub fn new(image: &ParsedCartridgeImage) -> Self {
        let mut base = Base::new(image);
        // ts:427-435 — UltimaxMapper overrides: ROMH@A000 off, ROMH@E000 on.
        if image.mapper_type == MapperType::Ultimax {
            base.romh_a000_visible = false;
            base.romh_e000_visible = true;
        }
        NormalMapper { base }
    }
}

impl CartMapper for NormalMapper {
    fn overlay_bank_write(&mut self, space: &str, bank: u16, addr: u16, byte: u8) -> Result<(), String> {
        let served = self.base.served();
        crate::cart_overlay::banked_write(&mut self.base.banks, served, space, bank, addr, byte)
    }
    fn overlay_bank_read(&self, space: &str, bank: u16, addr: u16) -> Result<u8, String> {
        let served = self.base.served();
        crate::cart_overlay::banked_read(&self.base.banks, served, space, bank, addr)
    }
    fn mapper_type(&self) -> MapperType {
        self.base.mapper_type
    }
    /// The classic families: whichever bank is in force, and only when the header's
    /// lines actually put ROMH at $E000 — a 16K cart's ROMH lives at $A000 and the VIC
    /// never sees it.
    fn vic_romh(&self) -> Option<&[u8]> {
        if !self.base.romh_e000_visible {
            return None;
        }
        self.base.banks.get(&self.base.current_bank)?.romh_e000.as_ref().map(|b| &b[..])
    }
    /// ts:349-354 — static GAME/EXROM from the CRT header.
    fn get_lines(&self) -> CartLines {
        CartLines { exrom: self.base.exrom, game: self.base.game }
    }
    fn read(&mut self, address: u16, _bank_info: &BankInfo, _clk: u64) -> Option<u8> {
        self.base.read(address)
    }
    fn peek(&self, address: u16, _bank_info: &BankInfo) -> Option<u8> {
        self.base.read(address)
    }
    /// ts:383-388 — BaseMapper.write: never consumes.
    fn write(&mut self, _address: u16, _value: u8, _bank_info: &BankInfo, _clk: u64) -> bool {
        false
    }
    /// ts:420 — reset to bank 0 (static lines).
    fn reset(&mut self) {
        self.base.current_bank = 0;
    }
    /// Unbanked family — `current_bank` never leaves 0, for either window.
    fn active_bank(&self, _addr: u16) -> u16 {
        self.base.current_bank
    }
    fn get_state(&self) -> CartState {
        CartState { current_bank: self.base.current_bank, control_register: None, flash: None, freezer: None }
    }
    fn set_state(&mut self, state: CartState) {
        self.base.current_bank = state.current_bank & 0xff;
    }
    fn clone_box(&self) -> Box<dyn CartMapper> {
        Box::new(self.clone())
    }
}

/// ts:440-459 — MagicDeskMapper. 8K-game banked cart. IO1 ($DE00-$DEFF) store:
/// bit 7 = disable (EXROM released → cart off), bits 0..6 = ROM bank (& bankmask).
/// ROML only; $A000-$BFFF stays BASIC. `regval` is the snapshot register.
#[derive(Clone)]
pub struct MagicDeskMapper {
    base: Base,
    regval: u8,
    bankmask: u16,
}

impl MagicDeskMapper {
    pub fn new(image: &ParsedCartridgeImage) -> Self {
        let mut base = Base::new(image);
        // ts:454 — romhA000Visible() = false.
        base.romh_a000_visible = false;
        MagicDeskMapper {
            regval: 0,
            // ts:442 — bankMaskForImage(image, 0x7f).
            bankmask: bank_mask_for_image(image, 0x7f),
            base,
        }
    }
}

impl CartMapper for MagicDeskMapper {
    fn overlay_bank_write(&mut self, space: &str, bank: u16, addr: u16, byte: u8) -> Result<(), String> {
        let served = self.base.served();
        crate::cart_overlay::banked_write(&mut self.base.banks, served, space, bank, addr, byte)
    }
    fn overlay_bank_read(&self, space: &str, bank: u16, addr: u16) -> Result<u8, String> {
        let served = self.base.served();
        crate::cart_overlay::banked_read(&self.base.banks, served, space, bank, addr)
    }
    fn mapper_type(&self) -> MapperType {
        self.base.mapper_type
    }
    /// ts:451-453 — bit7 set → cart off {1,1}; else {0,1} (8K game).
    fn get_lines(&self) -> CartLines {
        if self.regval & 0x80 != 0 {
            CartLines { exrom: 1, game: 1 }
        } else {
            CartLines { exrom: 0, game: 1 }
        }
    }
    fn read(&mut self, address: u16, _bank_info: &BankInfo, _clk: u64) -> Option<u8> {
        self.base.read(address)
    }
    fn peek(&self, address: u16, _bank_info: &BankInfo) -> Option<u8> {
        self.base.read(address)
    }
    /// ts:443-450 — IO1 store sets regval + currentBank, consumes.
    fn write(&mut self, address: u16, value: u8, _bank_info: &BankInfo, _clk: u64) -> bool {
        if (0xde00..=0xdeff).contains(&address) {
            self.regval = value & (0x80 | self.bankmask as u8);
            self.base.current_bank = (value & self.bankmask as u8) as u16;
            return true;
        }
        false
    }
    /// ts:458 — reset: bank 0, regval 0 (EXROM asserted, 8K).
    fn reset(&mut self) {
        self.base.current_bank = 0;
        self.regval = 0;
    }
    /// One $DE00 bank register; ROML only ($A000 stays BASIC), so the ROMH answer
    /// is never consulted — a ROMH read is never SERVED by this family.
    fn active_bank(&self, _addr: u16) -> u16 {
        self.base.current_bank
    }
    fn get_state(&self) -> CartState {
        CartState { current_bank: self.base.current_bank, control_register: Some(self.regval), flash: None, freezer: None }
    }
    fn set_state(&mut self, state: CartState) {
        self.base.current_bank = state.current_bank & 0xff;
        self.regval = state.control_register.unwrap_or(0);
    }
    fn clone_box(&self) -> Box<dyn CartMapper> {
        Box::new(self.clone())
    }
}

/// ts:463-482 — MagicDesk16Mapper. 16K-game banked cart. IO1 store: bit 7 =
/// disable, bits 0..6 = bank; the bank maps to BOTH ROML ($8000) and ROMH ($A000).
#[derive(Clone)]
pub struct MagicDesk16Mapper {
    base: Base,
    regval: u8,
    bankmask: u16,
}

impl MagicDesk16Mapper {
    pub fn new(image: &ParsedCartridgeImage) -> Self {
        // ts:463 — no romhA000Visible override → BaseMapper default (true), so the
        // bank's romhA000 window (from the CRT's $A000 CHIP / the $8000 CHIP's
        // second $2000) is read at $A000-$BFFF when the bus maps bankA="cart_hi".
        MagicDesk16Mapper {
            regval: 0,
            bankmask: bank_mask_for_image(image, 0x7f), // ts:465
            base: Base::new(image),
        }
    }
}

impl CartMapper for MagicDesk16Mapper {
    fn overlay_bank_write(&mut self, space: &str, bank: u16, addr: u16, byte: u8) -> Result<(), String> {
        let served = self.base.served();
        crate::cart_overlay::banked_write(&mut self.base.banks, served, space, bank, addr, byte)
    }
    fn overlay_bank_read(&self, space: &str, bank: u16, addr: u16) -> Result<u8, String> {
        let served = self.base.served();
        crate::cart_overlay::banked_read(&self.base.banks, served, space, bank, addr)
    }
    fn mapper_type(&self) -> MapperType {
        self.base.mapper_type
    }
    /// ts:474-477 — bit7 set → cart off {1,1}; else 16K game {0,0}.
    fn get_lines(&self) -> CartLines {
        if self.regval & 0x80 != 0 {
            CartLines { exrom: 1, game: 1 }
        } else {
            CartLines { exrom: 0, game: 0 }
        }
    }
    fn read(&mut self, address: u16, _bank_info: &BankInfo, _clk: u64) -> Option<u8> {
        self.base.read(address)
    }
    fn peek(&self, address: u16, _bank_info: &BankInfo) -> Option<u8> {
        self.base.read(address)
    }
    /// ts:466-473.
    fn write(&mut self, address: u16, value: u8, _bank_info: &BankInfo, _clk: u64) -> bool {
        if (0xde00..=0xdeff).contains(&address) {
            self.regval = value & (0x80 | self.bankmask as u8);
            self.base.current_bank = (value & self.bankmask as u8) as u16;
            return true;
        }
        false
    }
    /// ts:481 — reset: bank 0, regval 0 (16K game).
    fn reset(&mut self) {
        self.base.current_bank = 0;
        self.regval = 0;
    }
    /// One $DE00 bank register feeding BOTH windows (ROML + ROMH of the same bank).
    fn active_bank(&self, _addr: u16) -> u16 {
        self.base.current_bank
    }
    fn get_state(&self) -> CartState {
        CartState { current_bank: self.base.current_bank, control_register: Some(self.regval), flash: None, freezer: None }
    }
    fn set_state(&mut self, state: CartState) {
        self.base.current_bank = state.current_bank & 0xff;
        self.regval = state.control_register.unwrap_or(0);
    }
    fn clone_box(&self) -> Box<dyn CartMapper> {
        Box::new(self.clone())
    }
}

/// ts:487-514 — OceanMapper. Banked cart, 8K bank → ROML. 512KB images use
/// 8K-game config; every other size uses 16K-game and MIRRORS the same 8K bank to
/// ROML and ROMH. IO1 store: bank = value & io1_mask & 0x3f. No disable bit.
#[derive(Clone)]
pub struct OceanMapper {
    base: Base,
    regval: u8,
    io1_mask: u16,
    is_8k: bool,
}

impl OceanMapper {
    pub fn new(image: &ParsedCartridgeImage) -> Self {
        OceanMapper {
            regval: 0,
            // ts:489 — bankMaskForImage(image, 0x3f).
            io1_mask: bank_mask_for_image(image, 0x3f),
            // ts:490 — is8k only for exactly 512KB.
            is_8k: total_image_bytes(image) == 0x80000,
            base: Base::new(image),
        }
    }

    /// The windows the Ocean read path serves: ROML always, the $A000 mirror only in
    /// the 16K config (the overlay maps that mirror onto the ROML image).
    fn overlay_served(&self) -> crate::cart_overlay::Served {
        crate::cart_overlay::Served { roml: true, romh_a000: false, romh_e000: false }
    }
    fn overlay_alias<'a>(&self, space: &'a str, addr: u16) -> (&'a str, u16) {
        if space == "romh" && !self.is_8k && (0xa000..=0xbfff).contains(&addr) {
            ("roml", addr - 0x2000)
        } else {
            (space, addr)
        }
    }

    /// ts:502-509 — own read: ROML at $8000-$9FFF; the 16K mirror reads the SAME
    /// 8K ROML bank at $A000-$BFFF (ocean.c romh_read). Ignores the Base
    /// visibility predicates (verbatim — the TS OceanMapper overrides read()).
    fn ocean_read(&self, address: u16) -> Option<u8> {
        let bank = self.base.banks.get(&self.base.current_bank)?;
        let roml = bank.roml.as_ref()?;
        if (0x8000..=0x9fff).contains(&address) {
            return Some(roml[(address - 0x8000) as usize]);
        }
        if !self.is_8k && (0xa000..=0xbfff).contains(&address) {
            return Some(roml[(address - 0xa000) as usize]);
        }
        None
    }
}

impl CartMapper for OceanMapper {
    /// The stored image is the ROML bank; in the 16 KB config `romh $A000-$BFFF` is
    /// that same bank mirrored, so it addresses the ROML image. The 8 KB (512 KB)
    /// config has no ROMH.
    fn overlay_bank_write(&mut self, space: &str, bank: u16, addr: u16, byte: u8) -> Result<(), String> {
        let (space, addr) = self.overlay_alias(space, addr);
        let served = self.overlay_served();
        crate::cart_overlay::banked_write(&mut self.base.banks, served, space, bank, addr, byte)
    }
    fn overlay_bank_read(&self, space: &str, bank: u16, addr: u16) -> Result<u8, String> {
        let (space, addr) = self.overlay_alias(space, addr);
        crate::cart_overlay::banked_read(&self.base.banks, self.overlay_served(), space, bank, addr)
    }
    fn mapper_type(&self) -> MapperType {
        self.base.mapper_type
    }
    /// ts:499-501 — 8K config → {0,1}; else 16K → {0,0}.
    fn get_lines(&self) -> CartLines {
        if self.is_8k {
            CartLines { exrom: 0, game: 1 }
        } else {
            CartLines { exrom: 0, game: 0 }
        }
    }
    /// ts:502-509 — own read: ROML at $8000-$9FFF; the 16K mirror reads the SAME
    /// 8K ROML bank at $A000-$BFFF (ocean.c romh_read). Note: ignores the Base
    /// visibility predicates (verbatim — the TS OceanMapper overrides read()).
    fn read(&mut self, address: u16, _bank_info: &BankInfo, _clk: u64) -> Option<u8> {
        self.ocean_read(address)
    }
    fn peek(&self, address: u16, _bank_info: &BankInfo) -> Option<u8> {
        self.ocean_read(address)
    }
    /// ts:491-498.
    fn write(&mut self, address: u16, value: u8, _bank_info: &BankInfo, _clk: u64) -> bool {
        if (0xde00..=0xdeff).contains(&address) {
            self.regval = value;
            self.base.current_bank = (value as u16) & self.io1_mask & 0x3f;
            return true;
        }
        false
    }
    /// ts:513 — reset: bank 0 (size-fixed lines).
    fn reset(&mut self) {
        self.base.current_bank = 0;
        self.regval = 0;
    }
    /// One $DE00 bank register. In the 16 KB config the SAME 8 KB ROML bank is
    /// mirrored at $A000, so both slots report it (see [`CartSlot`] — a `Romh`
    /// record on this family means "the ROML bank, read through the mirror").
    fn active_bank(&self, _addr: u16) -> u16 {
        self.base.current_bank
    }
    fn get_state(&self) -> CartState {
        CartState { current_bank: self.base.current_bank, control_register: Some(self.regval), flash: None, freezer: None }
    }
    fn set_state(&mut self, state: CartState) {
        self.base.current_bank = state.current_bank & 0xff;
        self.regval = state.control_register.unwrap_or(0);
    }
    fn clone_box(&self) -> Box<dyn CartMapper> {
        Box::new(self.clone())
    }
}

// ── WRITABLE flash tier ──────────────────────────────────────────────────────

use crate::flash040::{Flash040, FLASH040B, FLASH040_160, FLASH040_NORMAL, FLASH800_CB};
use crate::m93c86::M93c86;

/// resolveRelativeOffset (ts:281-283): the $2000-window offset of `address`.
#[inline]
fn resolve_relative_offset(base: u16, address: u16) -> u32 {
    ((address.wrapping_sub(base)) & 0x1fff) as u32
}

/// ts:822-825 / easyflash.c — easyflash_memconfig[(jumper<<3)|(register_02 & 7)]
/// → CMODE (0=8k, 1=16k, 2=RAM/off, 3=ultimax).
const EASYFLASH_MEMCONFIG: [u8; 16] = [
    3, 3, 1, 1, 2, 3, 0, 1, // jumper off
    2, 3, 0, 1, 2, 3, 0, 1, // jumper on
];

/// ts:826-827 — the 4 EasyFlash modes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EasyFlashMode {
    M8k,
    M16k,
    Off,
    Ultimax,
}

/// VICE eapiam29f040[768] — the EAPI replacement block. On attach, if the cart's
/// romh bank-0 $1800 (= $B800) holds the "eapi" signature, VICE replaces the
/// cart's EAPI with this known-good implementation (cart EAPIs vary / assume
/// real-HW timing; the replacement drives this flash040 port correctly).
/// Verbatim from c64re eapi-am29f040.ts (= VICE src/c64/cart/easyflash.c).
#[rustfmt::skip]
const EAPI_AM29F040: [u8; 768] = [
    0x65,0x61,0x70,0x69,0xc1,0x4d,0x2f,0xcd,0x32,0x39,0xc6,0x30,0x34,0x30,0x20,0xd6,0x31,0x2e,0x34,0x00,0x08,0x78,0xa5,0x4b,0x48,0xa5,0x4c,0x48,0xa9,0x60,0x85,0x4b,0x20,0x4b,0x00,0xba,0xbd,0x00,0x01,0x85,0x4c,0xca,0xbd,0x00,0x01,0x85,0x4b,0x18,0x90,0x70,0x4c,0x67,0x01,0x4c,0xa4,0x01,0x4c,0x39,0x02,0x4c,0x40,0x02,0x4c,0x44,0x02,0x4c,0x4e,0x02,0x4c,0x58,0x02,0x4c,0x8e,0x02,0x4c,0xd9,0x02,0x4c,0xd9,0x02,0x8d,0x02,0xde,0xa9,0xaa,0x8d,0x55,0x85,0xa9,0x55,0x8d,0xaa,0x82,0xa9,0xa0,0x8d,0x55,0x85,0xad,0xf2,0xdf,0x8d,0x00,0xde,0xa9,0x00,0x8d,0xff,0xff,0xa2,0x07,0x8e,0x02,0xde,0x60,0x8d,0x02,0xde,0xa9,0xaa,0x8d,0x55,0xe5,0xa9,0x55,0x8d,0xaa,0xe2,0xa9,0xa0,0x8d,0x55,0xe5,0xd0,0xdb,0xa2,0x55,0x8e,0xe3,0xdf,0x8c,0xe4,0xdf,0xa2,0x85,0x8e,0x02,0xde,0x8d,0xff,0xff,0x4c,0xbb,0xdf,0xad,0xff,0xff,0x60,0xcd,0xff,0xff,0x60,0xa2,0x6f,0xa0,0x7f,0xb1,0x4b,0x9d,0x80,0xdf,0xdd,0x80,0xdf,0xd0,0x21,0x88,0xca,0x10,0xf2,0xa2,0x00,0xe8,0x18,0xbd,0x80,0xdf,0x65,0x4b,0x9d,0x80,0xdf,0xe8,0xbd,0x80,0xdf,0x65,0x4c,0x9d,0x80,0xdf,0xe8,0xe0,0x1e,0xd0,0xe8,0x18,0x90,0x06,0xa9,0x01,0x8d,0xb9,0xdf,0x38,0x68,0x85,0x4c,0x68,0x85,0x4b,0xb0,0x48,0xa9,0xaa,0xa0,0xe5,0x20,0xd5,0xdf,0xa0,0x85,0x20,0xd5,0xdf,0xa9,0x55,0xa2,0xaa,0xa0,0xe2,0x20,0xd7,0xdf,0xa2,0xaa,0xa0,0x82,0x20,0xd7,0xdf,0xa9,0x90,0xa0,0xe5,0x20,0xd5,0xdf,0xa0,0x85,0x20,0xd5,0xdf,0xad,0x00,0xa0,0x8d,0xf1,0xdf,0xae,0x01,0xa0,0x8e,0xb9,0xdf,0xc9,0x01,0xd0,0x06,0xe0,0xa4,0xd0,0x02,0xf0,0x0c,0xc9,0x20,0xd0,0x39,0xe0,0xe2,0xd0,0x35,0xf0,0x02,0xb0,0x50,0xad,0x00,0x80,0xae,0x01,0x80,0xc9,0x01,0xd0,0x06,0xe0,0xa4,0xd0,0x02,0xf0,0x08,0xc9,0x20,0xd0,0x19,0xe0,0xe2,0xd0,0x15,0xa0,0x3f,0x8c,0x00,0xde,0xae,0x02,0x80,0xd0,0x13,0xae,0x02,0xa0,0xd0,0x12,0x88,0x10,0xf0,0x18,0x90,0x12,0xa9,0x02,0xd0,0x0a,0xa9,0x03,0xd0,0x06,0xa9,0x04,0xd0,0x02,0xa9,0x05,0x8d,0xb9,0xdf,0x38,0xa9,0x00,0x8d,0x00,0xde,0xa0,0xe0,0xa9,0xf0,0x20,0xd7,0xdf,0xa0,0x80,0x20,0xd7,0xdf,0xad,0xb9,0xdf,0xb0,0x08,0xae,0xf1,0xdf,0xa0,0x40,0x28,0x18,0x60,0x28,0x38,0x60,0x8d,0xb7,0xdf,0x8e,0xb9,0xdf,0x8e,0xed,0xdf,0x8c,0xba,0xdf,0x08,0x78,0x98,0x29,0xbf,0x8d,0xee,0xdf,0xa9,0x00,0x8d,0x00,0xde,0xa9,0x85,0xc0,0xe0,0x90,0x05,0x20,0xc1,0xdf,0xb0,0x03,0x20,0x9e,0xdf,0xa2,0x14,0x20,0xec,0xdf,0xf0,0x06,0xca,0xd0,0xf8,0x18,0x90,0x63,0xad,0xf2,0xdf,0x8d,0x00,0xde,0x18,0x90,0x72,0x8d,0xb7,0xdf,0x8e,0xb9,0xdf,0x8c,0xba,0xdf,0x08,0x78,0x98,0xc0,0x80,0xf0,0x04,0xa0,0xe0,0xa9,0xa0,0x8d,0xee,0xdf,0xc8,0xc8,0xc8,0xc8,0xc8,0xa9,0xaa,0x20,0xd5,0xdf,0xa9,0x55,0xa2,0xaa,0x88,0x88,0x88,0x20,0xd7,0xdf,0xa9,0x80,0xc8,0xc8,0xc8,0x20,0xd5,0xdf,0xa9,0xaa,0x20,0xd5,0xdf,0xa9,0x55,0xa2,0xaa,0x88,0x88,0x88,0x20,0xd7,0xdf,0xad,0xb7,0xdf,0x8d,0x00,0xde,0xa2,0x00,0x8e,0xed,0xdf,0x88,0x88,0xa9,0x30,0x20,0xd7,0xdf,0xa9,0xff,0xaa,0xa8,0xd0,0x24,0xad,0xf2,0xdf,0x8d,0x00,0xde,0xa0,0x80,0xa9,0xf0,0x20,0xd7,0xdf,0xa0,0xe0,0xa9,0xf0,0x20,0xd7,0xdf,0x28,0x38,0xb0,0x02,0x28,0x18,0xac,0xba,0xdf,0xae,0xb9,0xdf,0xad,0xb7,0xdf,0x60,0x20,0xec,0xdf,0xf0,0x09,0xca,0xd0,0xf8,0x88,0xd0,0xf5,0x18,0x90,0xce,0xad,0xf2,0xdf,0x8d,0x00,0xde,0x18,0x90,0xdd,0x8d,0xf2,0xdf,0x8d,0x00,0xde,0x60,0xad,0xf2,0xdf,0x60,0x8d,0xf3,0xdf,0x8e,0xe9,0xdf,0x8c,0xea,0xdf,0x60,0x8e,0xf4,0xdf,0x8c,0xf5,0xdf,0x8d,0xf6,0xdf,0x60,0xad,0xf2,0xdf,0x8d,0x00,0xde,0x20,0xe8,0xdf,0x8d,0xb7,0xdf,0x8e,0xf0,0xdf,0x8c,0xf1,0xdf,0xa9,0x00,0x8d,0xba,0xdf,0xf0,0x3b,0xad,0xf4,0xdf,0xd0,0x10,0xad,0xf5,0xdf,0xd0,0x08,0xad,0xf6,0xdf,0xf0,0x0b,0xce,0xf6,0xdf,0xce,0xf5,0xdf,0xce,0xf4,0xdf,0x90,0x45,0x38,0xb0,0x42,0x8d,0xb7,0xdf,0x8e,0xf0,0xdf,0x8c,0xf1,0xdf,0xae,0xe9,0xdf,0xad,0xea,0xdf,0xc9,0xa0,0x90,0x02,0x09,0x40,0xa8,0xad,0xb7,0xdf,0x20,0x80,0xdf,0xb0,0x24,0xee,0xe9,0xdf,0xd0,0x19,0xee,0xea,0xdf,0xad,0xf3,0xdf,0x29,0xe0,0xcd,0xea,0xdf,0xd0,0x0c,0xad,0xf3,0xdf,0x0a,0x0a,0x0a,0x8d,0xea,0xdf,0xee,0xf2,0xdf,0x18,0xad,0xba,0xdf,0xf0,0xa1,0xac,0xf1,0xdf,0xae,0xf0,0xdf,0xad,0xb7,0xdf,0x60,0xff,0xff,0xff,0xff,
];

/// ts:829-1052 — EasyFlashMapper. 1MB cart = 2 × AM29F040B flash chips (lo = the
/// 64 ROML banks, hi = the 64 ROMH banks). IO1 ($DE00) decodes `addr & 2`:
/// even = bank register (& 0x3f), odd = mode register (& 0x87). IO2 ($DF00) is a
/// 256-byte RAM. The memconfig table selects 8k/16k/off/ultimax from the mode
/// register + jumper. Flash is PROGRAMMED only in ultimax ($8000→lo, $E000→hi).
#[derive(Clone)]
pub struct EasyFlashMapper {
    image: ParsedCartridgeImage,
    current_bank: u16,
    register02: u8, // VICE easyflash_register_02 (& 0x87)
    jumper: u8,
    io_ram: [u8; 256], // VICE easyflash_ram ($DF00 IO2)
    lo_flash: Flash040,
    hi_flash: Flash040,
    /// What `$DE00` keeps of a bank write. `0x3f` is EasyFlash and the hardware;
    /// `0xff` is the XL variant (cart type 232, emulator-only).
    bank_mask: u8,
    /// Which of the two this instance is. One struct serves both, so
    /// `mapper_type()` reads this rather than returning a constant — otherwise
    /// `identify` and the daemon status report a 4 MB dev cart as an EasyFlash.
    mapper_type: MapperType,
}

impl EasyFlashMapper {
    pub fn new(image: &ParsedCartridgeImage) -> Self {
        Self::with_geometry(image, 0x3f, 64, FLASH040B, MapperType::EasyFlash)
    }

    /// Internal development vehicle for 4 MB CRT simulation — see
    /// [`MapperType::EasyFlashXl`]. 256 banks of 16 KB in two 2 MB chips.
    /// Identical to EasyFlash apart from the wider bank register and the sector
    /// decode, so EAPI and hand-written flash routines keep working.
    pub fn new_xl(image: &ParsedCartridgeImage) -> Self {
        Self::with_geometry(image, 0xff, 256, crate::flash040::FLASH040B_XL, MapperType::EasyFlashXl)
    }

    fn with_geometry(
        image: &ParsedCartridgeImage,
        bank_mask: u8,
        min_banks: usize,
        flash: crate::flash040::Flash040Type,
        mapper_type: MapperType,
    ) -> Self {
        let lo_data = build_linear_chip_data(image, |b| b.roml.as_ref(), min_banks);
        let mut hi_data = build_linear_chip_data(
            image,
            |b| b.romh_a000.as_ref().or(b.romh_e000.as_ref()),
            min_banks,
        );
        // ts:840-849 — if the EAPI signature "eapi" is in hi bank-0 $1800, replace
        // the cart's EAPI with VICE's known-good eapiam29f040 block.
        if hi_data.len() >= 0x1800 + 768
            && hi_data[0x1800] == 0x65
            && hi_data[0x1801] == 0x61
            && hi_data[0x1802] == 0x70
            && hi_data[0x1803] == 0x69
        {
            hi_data[0x1800..0x1800 + 768].copy_from_slice(&EAPI_AM29F040);
        }
        let mut io_ram = [0u8; 256];
        // ts:852-855 — easyflash_powerup IO2 RAM pattern: FF 00 00 FF FF 00 00 FF...
        for (i, slot) in io_ram.iter_mut().enumerate() {
            *slot = if (((i + 1) >> 1) & 1) != 0 { 0x00 } else { 0xff };
        }
        EasyFlashMapper {
            image: image.clone(),
            current_bank: 0,
            register02: 0,
            jumper: 0,
            io_ram,
            lo_flash: Flash040::new(lo_data, "easyflash-lo", flash),
            hi_flash: Flash040::new(hi_data, "easyflash-hi", flash),
            bank_mask,
            mapper_type,
        }
    }

    /// ts:865-870 — the flash offset for a ROM-window address in the current bank.
    fn chip_offset(&self, address: u16) -> u32 {
        let relative = if address >= 0xe000 {
            resolve_relative_offset(0xe000, address)
        } else if address >= 0xa000 {
            resolve_relative_offset(0xa000, address)
        } else {
            resolve_relative_offset(0x8000, address)
        };
        ((self.current_bank as u32) << 13) | relative
    }

    /// ts:872-875 — the live memconfig mode.
    fn current_mode(&self) -> EasyFlashMode {
        let cmode = EASYFLASH_MEMCONFIG
            [(((self.jumper << 3) | (self.register02 & 0x07)) & 0x0f) as usize];
        match cmode {
            0 => EasyFlashMode::M8k,
            1 => EasyFlashMode::M16k,
            3 => EasyFlashMode::Ultimax,
            _ => EasyFlashMode::Off,
        }
    }
}

impl CartMapper for EasyFlashMapper {
    /// The hi flash at the current bank — the same window `read` serves at $E000,
    /// taken straight from the array (`chip_offset($E000)` is `bank << 13`).
    fn vic_romh(&self) -> Option<&[u8]> {
        let off = self.chip_offset(0xe000) as usize;
        self.hi_flash.data.get(off..off + 0x2000)
    }
    fn mapper_type(&self) -> MapperType {
        self.mapper_type
    }
    /// ts:877-884 — lines per the current memconfig mode.
    fn get_lines(&self) -> CartLines {
        match self.current_mode() {
            EasyFlashMode::Off => CartLines { exrom: 1, game: 1 },
            EasyFlashMode::Ultimax => CartLines { exrom: 1, game: 0 },
            EasyFlashMode::M8k => CartLines { exrom: 0, game: 1 },
            EasyFlashMode::M16k => CartLines { exrom: 0, game: 0 },
        }
    }
    /// ts:971-978 — read: IO2 RAM + the flash windows (the bus PLA-gates which
    /// window it calls; the mapper responds purely by address).
    fn read(&mut self, address: u16, _bank_info: &BankInfo, clk: u64) -> Option<u8> {
        if (0xdf00..=0xdfff).contains(&address) {
            return Some(self.io_ram[(address & 0xff) as usize]); // IO2 RAM
        }
        let offset = self.chip_offset(address);
        if (0x8000..=0x9fff).contains(&address) {
            return Some(self.lo_flash.read(offset, clk)); // ROML
        }
        if (0xa000..=0xbfff).contains(&address) {
            return Some(self.hi_flash.read(offset, clk)); // ROMH @ $A000 (16k)
        }
        if (0xe000..=0xffff).contains(&address) {
            return Some(self.hi_flash.read(offset, clk)); // ROMH @ $E000 (ultimax)
        }
        None
    }
    /// ts:983-996 — side-effect-free peek (flash array byte, IO RAM, register
    /// shadows). IO1 reads the write-only register shadow (monitor lane).
    fn peek(&self, address: u16, _bank_info: &BankInfo) -> Option<u8> {
        if (0xde00..=0xdeff).contains(&address) {
            return Some(if address & 2 != 0 { self.register02 } else { self.current_bank as u8 });
        }
        if (0xdf00..=0xdfff).contains(&address) {
            return Some(self.io_ram[(address & 0xff) as usize]);
        }
        let offset = self.chip_offset(address);
        if (0x8000..=0x9fff).contains(&address) {
            return Some(self.lo_flash.peek(offset));
        }
        if (0xa000..=0xbfff).contains(&address) {
            return Some(self.hi_flash.peek(offset));
        }
        if (0xe000..=0xffff).contains(&address) {
            return Some(self.hi_flash.peek(offset));
        }
        None
    }
    /// ts:1008-1033 — write: IO1 bank/mode registers, IO2 RAM, and flash
    /// programming (ONLY in ultimax: $8000→lo, $E000→hi).
    fn write(&mut self, address: u16, value: u8, _bank_info: &BankInfo, clk: u64) -> bool {
        if (0xde00..=0xdeff).contains(&address) {
            if address & 2 != 0 {
                self.register02 = value & 0x87;
            } else {
                self.current_bank = (value & self.bank_mask) as u16;
            }
            return true;
        }
        if (0xdf00..=0xdfff).contains(&address) {
            self.io_ram[(address & 0xff) as usize] = value;
            return true;
        }
        if self.current_mode() == EasyFlashMode::Ultimax {
            let offset = self.chip_offset(address);
            if (0x8000..=0x9fff).contains(&address) {
                self.lo_flash.store(offset, value, clk);
                return true;
            }
            if (0xe000..=0xffff).contains(&address) {
                self.hi_flash.store(offset, value, clk);
                return true;
            }
        }
        false
    }
    /// ts:1051 — reset: bank 0, register_02 = 0 (memconfig[jumper<<3] = ULTIMAX so
    /// $FFFC re-vectors INTO the cart). Jumper, IO2 RAM and flash data are kept.
    fn reset(&mut self) {
        self.current_bank = 0;
        self.register02 = 0x00;
    }
    /// ONE bank register ($DE00, & $3F) selects the same bank in BOTH flash chips —
    /// lo serves ROML, hi serves ROMH ($A000 in 16 K, $E000 in ultimax). So both
    /// slots answer with `current_bank`, and the SLOT is what separates the two
    /// chips in a record.
    fn active_bank(&self, _addr: u16) -> u16 {
        self.current_bank
    }
    fn get_state(&self) -> CartState {
        let mut lo = self.lo_flash.clone();
        let mut hi = self.hi_flash.clone();
        CartState {
            freezer: None,
            current_bank: self.current_bank,
            control_register: Some(self.register02),
            flash: Some(FlashCartState {
                flash_lo: Some(lo.snapshot_state(0)),
                flash_hi: Some(hi.snapshot_state(0)),
                eeprom: None,
                spi: None,
                gmod4: None,
                ef3: None,
                easyflash_jumper: self.jumper,
                easyflash_ram: self.io_ram.to_vec(),
            }),
        }
    }
    fn set_state(&mut self, state: CartState) {
        self.current_bank = state.current_bank & 0x3f;
        self.register02 = state.control_register.unwrap_or(0) & 0x87;
        if let Some(f) = &state.flash {
            self.jumper = f.easyflash_jumper & 1;
            if f.easyflash_ram.len() >= 256 {
                self.io_ram.copy_from_slice(&f.easyflash_ram[..256]);
            }
            if let Some(s) = &f.flash_lo {
                self.lo_flash.restore_state(s);
            }
            if let Some(s) = &f.flash_hi {
                self.hi_flash.restore_state(s);
            }
        }
    }
    fn clone_box(&self) -> Box<dyn CartMapper> {
        Box::new(self.clone())
    }
    fn is_writable_dirty(&self) -> bool {
        self.lo_flash.is_dirty() || self.hi_flash.is_dirty()
    }
    // ts:911 — EasyFlash persists its full flash state (writable_image/crt_image),
    // so a dirty EasyFlash is captured, not rejected by the dirty-media guard.
    fn persists_writable_state(&self) -> bool {
        true
    }
    fn writable_generation(&self) -> u64 {
        self.lo_flash.writable_generation() + self.hi_flash.writable_generation()
    }
    /// ts:913-920 — writable image = lo flash array ++ hi flash array.
    fn writable_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        let lo = self.lo_flash.get_data(clk).to_vec();
        let hi = self.hi_flash.get_data(clk).to_vec();
        let mut out = Vec::with_capacity(lo.len() + hi.len());
        out.extend_from_slice(&lo);
        out.extend_from_slice(&hi);
        Some(out)
    }
    fn set_writable_image(&mut self, bytes: &[u8]) {
        let lo_len = self.lo_flash.data.len();
        self.lo_flash.load_data(&bytes[..bytes.len().min(lo_len)]);
        if bytes.len() > lo_len {
            self.hi_flash.load_data(&bytes[lo_len..]);
        }
    }
    /// Re-pack the live flash into the original .crt: header, existing CHIP
    /// packets and their load addresses are kept and only their data is patched.
    /// A 8 KB half (ROML or ROMH of a bank) that no existing packet covers and
    /// that is not all $FF (programmed at runtime) is appended as a new flash
    /// CHIP packet, ordered by bank, ROML before ROMH, so no programmed half is
    /// lost.
    fn crt_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        if !is_crt(&self.image.raw_bytes) {
            // A raw `.bin` has ROML and ROMH of a bank one after the other.
            let lo = self.lo_flash.get_data(clk).to_vec();
            let hi = self.hi_flash.get_data(clk);
            let flat: Vec<u8> = lo.chunks(0x2000).zip(hi.chunks(0x2000)).flat_map(|(l, h)| [l, h].concat()).collect();
            return Some(save_bin(&self.image.raw_bytes, &flat, 0x4000));
        }
        let orig = &self.image.raw_bytes;
        if orig.len() < 0x40 {
            return None;
        }
        let mut out = orig.clone();
        let lo = self.lo_flash.get_data(clk).to_vec();
        let hi = self.hi_flash.get_data(clk).to_vec();
        let header_len = read_u32_be(&out, 0x10) as usize;
        let mut offset = header_len;
        let banks = lo.len().max(hi.len()) >> 13;
        let mut covered_lo = vec![false; banks];
        let mut covered_hi = vec![false; banks];
        while offset + 0x10 <= out.len() {
            if out.get(offset..offset + 4) != Some(b"CHIP") {
                break;
            }
            let packet_len = read_u32_be(&out, offset + 4) as usize;
            let bank = read_u16_be(&out, offset + 10) as usize;
            let load_address = read_u16_be(&out, offset + 12);
            let size = read_u16_be(&out, offset + 14) as usize;
            let data_off = offset + 16;
            let bank_off = bank << 13;
            let first = size.min(0x2000);
            if bank < banks {
                if load_address == 0x8000 {
                    covered_lo[bank] = true;
                    covered_hi[bank] |= size > 0x2000;
                } else {
                    covered_hi[bank] = true;
                }
            }
            let src = if load_address == 0x8000 { &lo } else { &hi };
            if bank_off + first <= src.len() && data_off + first <= out.len() {
                out[data_off..data_off + first]
                    .copy_from_slice(&src[bank_off..bank_off + first]);
            }
            // 16K chip ($8000 carrying ROML+ROMH): second 8K from hiFlash.
            if load_address == 0x8000 && size > 0x2000 {
                let second = size - 0x2000;
                if bank_off + second <= hi.len() && data_off + 0x2000 + second <= out.len() {
                    out[data_off + 0x2000..data_off + 0x2000 + second]
                        .copy_from_slice(&hi[bank_off..bank_off + second]);
                }
            }
            offset += packet_len;
        }
        // Halves programmed at runtime that the input had no packet for.
        for bank in 0..banks {
            for (covered, flash, load) in [
                (&covered_lo, &lo, 0x8000u16),
                (&covered_hi, &hi, 0xa000u16),
            ] {
                let off = bank << 13;
                let Some(half) = flash.get(off..off + 0x2000) else { continue };
                if covered[bank] || half.iter().all(|&x| x == 0xff) {
                    continue;
                }
                out.extend_from_slice(b"CHIP");
                out.extend_from_slice(&(0x10u32 + 0x2000).to_be_bytes());
                out.extend_from_slice(&2u16.to_be_bytes()); // chip type: flash
                out.extend_from_slice(&(bank as u16).to_be_bytes());
                out.extend_from_slice(&load.to_be_bytes());
                out.extend_from_slice(&0x2000u16.to_be_bytes());
                out.extend_from_slice(half);
            }
        }
        Some(out)
    }

    /// Spec 795 — overlay a byte into an EF bank's flash array (what-if patch,
    /// bypasses the flash command FSM). Index mirrors `chip_offset`:
    /// `(bank << 13) | (addr - window_base)` into lo_flash (roml) / hi_flash (romh).
    fn overlay_bank_write(&mut self, space: &str, bank: u16, addr: u16, byte: u8) -> Result<(), String> {
        let (hi, base) = cart_overlay_target(space, addr)?;
        let offset = (((bank as u32) << 13) | ((addr - base) as u32)) as usize;
        let flash = if hi { &mut self.hi_flash } else { &mut self.lo_flash };
        if offset >= flash.data.len() {
            return Err(format!(
                "overlay bank {bank} {space} ${addr:04X} → offset ${offset:X} exceeds flash (${:X})",
                flash.data.len()
            ));
        }
        flash.data[offset] = byte;
        Ok(())
    }

    fn overlay_bank_read(&self, space: &str, bank: u16, addr: u16) -> Result<u8, String> {
        let (hi, base) = cart_overlay_target(space, addr)?;
        let offset = (((bank as u32) << 13) | ((addr - base) as u32)) as usize;
        let flash = if hi { &self.hi_flash } else { &self.lo_flash };
        flash
            .data
            .get(offset)
            .copied()
            .ok_or_else(|| format!("overlay read bank {bank} {space} ${addr:04X} → offset ${offset:X} exceeds flash"))
    }
}

/// ts:1148-1291 — Gmod2Mapper. 512KB AM29F040 flash (64×8K banks) + M93C86 serial
/// EEPROM. IO1 ($DE00) store: bits 0-5 = ROM bank; bits 7-6 select cmode
/// (0xc0=ULTIMAX, b6=0 → 8K, b6=1(b7=0) → off); bit 6 = EEPROM CS, bit 4 = DI,
/// bit 5 = CLK. IO1 read: CS ? (eeprom.read_data()<<7)|phi1(0x7f) : phi1. Flash
/// is READ at $8000 in 8K mode; PROGRAMMED in ULTIMAX ($8000/$E000).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gmod2Cmode {
    M8k,
    Off,
    Ultimax,
}

#[derive(Clone)]
pub struct Gmod2Mapper {
    current_bank: u16,
    register: u8,
    cmode: Gmod2Cmode,
    eeprom_cs: u8,
    eeprom_data: u8,
    eeprom_clock: u8,
    flash: Flash040,
    eeprom: M93c86,
    /// The file it was attached from, for the save-back.
    raw_bytes: std::sync::Arc<Vec<u8>>,
}

impl Gmod2Mapper {
    pub fn new(image: &ParsedCartridgeImage) -> Self {
        let mut eeprom = M93c86::new();
        if let Some(data) = crt_chips(&image.raw_bytes).find(|c| c.load == GMOD2_EEPROM_LOAD).map(|c| c.data) {
            eeprom.load_data(&image.raw_bytes[data]);
        }
        Gmod2Mapper {
            current_bank: 0,
            register: 0,
            cmode: Gmod2Cmode::M8k,
            eeprom_cs: 0,
            eeprom_data: 0,
            eeprom_clock: 0,
            flash: Flash040::new(
                build_linear_chip_data(image, |b| b.roml.as_ref(), 64),
                "gmod2",
                FLASH040_NORMAL,
            ),
            eeprom,
            raw_bytes: std::sync::Arc::new(image.raw_bytes.clone()),
        }
    }

    /// ts:1167-1169 — (addr & 0x1fff) + (bank << 13).
    fn flash_offset(&self, address: u16) -> u32 {
        ((address & 0x1fff) as u32) + ((self.current_bank as u32) << 13)
    }
}

impl CartMapper for Gmod2Mapper {
    fn overlay_bank_write(&mut self, space: &str, bank: u16, addr: u16, byte: u8) -> Result<(), String> {
        let off = crate::cart_overlay::flat_offset(self.flash.data.len(), false, space, bank, addr)?;
        self.flash.data[off] = byte;
        Ok(())
    }
    fn overlay_bank_read(&self, space: &str, bank: u16, addr: u16) -> Result<u8, String> {
        let off = crate::cart_overlay::flat_offset(self.flash.data.len(), false, space, bank, addr)?;
        Ok(self.flash.data[off])
    }
    fn mapper_type(&self) -> MapperType {
        MapperType::Gmod2
    }
    /// ts:1171-1177 — lines per cmode.
    fn get_lines(&self) -> CartLines {
        match self.cmode {
            Gmod2Cmode::M8k => CartLines { exrom: 0, game: 1 },
            Gmod2Cmode::Ultimax => CartLines { exrom: 1, game: 0 },
            Gmod2Cmode::Off => CartLines { exrom: 1, game: 1 },
        }
    }
    /// ts:1188-1201 — read: IO1 EEPROM (CS ? DO<<7|phi1 : phi1); ROML flash in 8K.
    fn read(&mut self, address: u16, bank_info: &BankInfo, clk: u64) -> Option<u8> {
        if (0xde00..=0xdeff).contains(&address) {
            let phi1 = bank_info.phi1;
            return Some(if self.eeprom_cs != 0 {
                ((self.eeprom.read_data() & 1) << 7) | (phi1 & 0x7f)
            } else {
                phi1
            });
        }
        if self.cmode == Gmod2Cmode::M8k && (0x8000..=0x9fff).contains(&address) {
            return Some(self.flash.read(self.flash_offset(address), clk));
        }
        None
    }
    /// ts:1209-1215 — peek: IO1 → open-bus (don't clock the EEPROM); flash array.
    fn peek(&self, address: u16, _bank_info: &BankInfo) -> Option<u8> {
        if (0xde00..=0xdeff).contains(&address) {
            return None; // → bus open-bus (EEPROM read_data advances the FSM)
        }
        if self.cmode == Gmod2Cmode::M8k && (0x8000..=0x9fff).contains(&address) {
            return Some(self.flash.peek(self.flash_offset(address)));
        }
        None
    }
    /// ts:1217-1242 — write: IO1 bank/cmode + EEPROM lines; flash program in ultimax.
    fn write(&mut self, address: u16, value: u8, _bank_info: &BankInfo, clk: u64) -> bool {
        if (0xde00..=0xdeff).contains(&address) {
            self.register = value;
            self.current_bank = (value & 0x3f) as u16;
            if (value & 0xc0) == 0xc0 {
                self.cmode = Gmod2Cmode::Ultimax;
            } else if (value & 0x40) == 0x00 {
                self.cmode = Gmod2Cmode::M8k;
            } else {
                self.cmode = Gmod2Cmode::Off;
            }
            self.eeprom_cs = (value >> 6) & 1;
            self.eeprom_data = (value >> 4) & 1;
            self.eeprom_clock = (value >> 5) & 1;
            self.eeprom.write_select(self.eeprom_cs);
            if self.eeprom_cs != 0 {
                self.eeprom.write_data(self.eeprom_data);
                self.eeprom.write_clock(self.eeprom_clock);
            }
            return true;
        }
        if self.cmode == Gmod2Cmode::Ultimax
            && ((0x8000..=0x9fff).contains(&address) || (0xe000..=0xffff).contains(&address))
        {
            self.flash.store(self.flash_offset(address), value, clk);
            return true;
        }
        false
    }
    /// ts:1284-1290 — reset: 8K mode, EEPROM CS 0. Flash DATA preserved.
    fn reset(&mut self) {
        self.current_bank = 0;
        self.register = 0;
        self.cmode = Gmod2Cmode::M8k;
        self.eeprom_cs = 0;
        self.eeprom.write_select(0);
    }
    /// One $DE00 bank register; the family serves ROML only (8 K mode).
    fn active_bank(&self, _addr: u16) -> u16 {
        self.current_bank
    }
    fn get_state(&self) -> CartState {
        let mut flash = self.flash.clone();
        CartState {
            freezer: None,
            current_bank: self.current_bank,
            control_register: Some(self.register),
            flash: Some(FlashCartState {
                flash_lo: Some(flash.snapshot_state(0)),
                flash_hi: None,
                eeprom: Some(self.eeprom.snapshot_state()),
                spi: None,
                gmod4: None,
                ef3: None,
                easyflash_jumper: 0,
                easyflash_ram: Vec::new(),
            }),
        }
    }
    fn set_state(&mut self, state: CartState) {
        self.register = state.control_register.unwrap_or(0);
        self.current_bank = state.current_bank & 0x3f;
        if (self.register & 0xc0) == 0xc0 {
            self.cmode = Gmod2Cmode::Ultimax;
        } else if (self.register & 0x40) == 0x00 {
            self.cmode = Gmod2Cmode::M8k;
        } else {
            self.cmode = Gmod2Cmode::Off;
        }
        self.eeprom_cs = (self.register >> 6) & 1;
        if let Some(f) = &state.flash {
            if let Some(s) = &f.flash_lo {
                self.flash.restore_state(s);
            }
            if let Some(s) = &f.eeprom {
                self.eeprom.restore_state(s);
            }
        }
    }
    fn clone_box(&self) -> Box<dyn CartMapper> {
        Box::new(self.clone())
    }
    fn is_writable_dirty(&self) -> bool {
        self.flash.is_dirty() || self.eeprom.is_dirty()
    }
    // ts:1266 — GMOD2 persists flash + M93C86 EEPROM (writable_image/crt_image).
    fn persists_writable_state(&self) -> bool {
        true
    }
    fn writable_generation(&self) -> u64 {
        self.flash.writable_generation() + self.eeprom.writable_generation()
    }
    /// ts:1270-1275 — writable image = flash array ++ EEPROM 2KB.
    fn writable_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        let flash = self.flash.get_data(clk).to_vec();
        let eeprom = self.eeprom.get_data().to_vec();
        let mut out = Vec::with_capacity(flash.len() + eeprom.len());
        out.extend_from_slice(&flash);
        out.extend_from_slice(&eeprom);
        Some(out)
    }
    fn set_writable_image(&mut self, bytes: &[u8]) {
        let flash_len = self.flash.data.len();
        self.flash.load_data(&bytes[..bytes.len().min(flash_len)]);
        if bytes.len() > flash_len {
            self.eeprom.load_data(&bytes[flash_len..]);
        }
    }
    /// The flash like every 8K-bank cartridge, and the EEPROM in a CHIP packet of its own at
    /// `$DE00`. A raw `.bin` has no place for the EEPROM: only the flash is saved there.
    ///
    /// A `.crt` that gets a new packet gets all 64 banks, in order, and the EEPROM last: VICE
    /// refuses a packet that is not an 8K flash bank but stops reading after 64, and its
    /// cartconv goes by the order of the packets, not by their bank numbers.
    fn crt_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        let flash = self.flash.get_data(clk);
        let mut out = save_roml_banks(&self.raw_bytes, flash);
        if !is_crt(&out) {
            return Some(out);
        }
        let eeprom = self.eeprom.get_data();
        let packet = crt_chips(&out).find(|c| c.load == GMOD2_EEPROM_LOAD).map(|c| c.data);
        let new_eeprom = packet.is_none() && eeprom.iter().any(|&b| b != 0xff);
        if new_eeprom || out.len() > self.raw_bytes.len() {
            let mut all = self.raw_bytes.to_vec();
            for bank in 0..64 {
                if !crt_chips(&self.raw_bytes).any(|c| c.load == 0x8000 && c.bank == bank) {
                    push_chip(&mut all, 2, bank as u16, 0x8000, &[0xff; 0x2000]);
                }
            }
            out = save_roml_banks(&all, flash);
        }
        if let Some(data) = packet {
            let n = data.len().min(eeprom.len());
            out[data][..n].copy_from_slice(&eeprom[..n]);
        } else if new_eeprom {
            push_chip(&mut out, 3, 0, GMOD2_EEPROM_LOAD, eeprom);
        }
        Some(out)
    }
}

/// ts:1060-1137 — MegabyterMapper. Protovision MegaByter: 1MB MX29F800CB flash
/// (128×8K banks, ROML only). IO1 ($DE00): addr bit1 → register_02 (mode in bits
/// 0..1, LED in bit7), else register_00 (ROM bank & 0x7f). Mode selects
/// 8K/16K/RAM(off)/ULTIMAX. Flash read AND programmed at ROML $8000-$9FFF; no ROMH.
#[derive(Clone)]
pub struct MegabyterMapper {
    register00: u8, // bank
    register02: u8, // mode (bits 0-1) + LED (bit 7)
    flash: Flash040,
    /// The file it was attached from, for the save-back.
    raw_bytes: std::sync::Arc<Vec<u8>>,
}

impl MegabyterMapper {
    pub fn new(image: &ParsedCartridgeImage) -> Self {
        MegabyterMapper {
            register00: 0,
            register02: 0,
            flash: Flash040::new(
                build_linear_chip_data(image, |b| b.roml.as_ref(), 128),
                "megabyter",
                FLASH800_CB,
            ),
            raw_bytes: std::sync::Arc::new(image.raw_bytes.clone()),
        }
    }
    fn flash_offset(&self, address: u16) -> u32 {
        ((self.register00 as u32) * 0x2000) + ((address & 0x1fff) as u32)
    }
}

impl CartMapper for MegabyterMapper {
    fn overlay_bank_write(&mut self, space: &str, bank: u16, addr: u16, byte: u8) -> Result<(), String> {
        let off = crate::cart_overlay::flat_offset(self.flash.data.len(), false, space, bank, addr)?;
        self.flash.data[off] = byte;
        Ok(())
    }
    fn overlay_bank_read(&self, space: &str, bank: u16, addr: u16) -> Result<u8, String> {
        let off = crate::cart_overlay::flat_offset(self.flash.data.len(), false, space, bank, addr)?;
        Ok(self.flash.data[off])
    }
    fn mapper_type(&self) -> MapperType {
        MapperType::MegaByter
    }
    /// ts:1073-1080 — lines per register_02 mode bits.
    fn get_lines(&self) -> CartLines {
        match self.register02 & 0x03 {
            0x00 => CartLines { exrom: 0, game: 1 }, // 8K
            0x01 => CartLines { exrom: 0, game: 0 }, // 16K
            0x02 => CartLines { exrom: 1, game: 1 }, // RAM (off)
            _ => CartLines { exrom: 1, game: 0 },    // ULTIMAX
        }
    }
    /// ts:1082-1085 — read: ROML flash only.
    fn read(&mut self, address: u16, _bank_info: &BankInfo, clk: u64) -> Option<u8> {
        if (0x8000..=0x9fff).contains(&address) {
            return Some(self.flash.read(self.flash_offset(address), clk));
        }
        None
    }
    /// ts:1088-1091 — peek the ROML flash window.
    fn peek(&self, address: u16, _bank_info: &BankInfo) -> Option<u8> {
        if (0x8000..=0x9fff).contains(&address) {
            return Some(self.flash.peek(self.flash_offset(address)));
        }
        None
    }
    /// ts:1093-1110 — write: IO1 bank/mode; flash program only in ultimax.
    fn write(&mut self, address: u16, value: u8, _bank_info: &BankInfo, clk: u64) -> bool {
        if (0xde00..=0xdeff).contains(&address) {
            if address & 2 != 0 {
                self.register02 = value & 0x83;
            } else {
                self.register00 = value & 0x7f;
            }
            return true;
        }
        if (0x8000..=0x9fff).contains(&address) {
            if (self.register02 & 0x03) == 0x03 {
                self.flash.store(self.flash_offset(address), value, clk);
                return true;
            }
            return false;
        }
        false
    }
    /// ts:1136 — reset: bank 0, mode 0 (8K game). Flash DATA preserved.
    fn reset(&mut self) {
        self.register00 = 0;
        self.register02 = 0;
    }
    /// The bank lives in `register00` ($DE00 with A1 clear, & $7F) — NOT in a
    /// field called `current_bank`, and NOT reachable through `get_state` without
    /// cloning the whole 1 MB flash. ROML is the only window this family serves.
    fn active_bank(&self, _addr: u16) -> u16 {
        self.register00 as u16
    }
    fn get_state(&self) -> CartState {
        let mut flash = self.flash.clone();
        CartState {
            freezer: None,
            current_bank: self.register00 as u16,
            control_register: Some(self.register02),
            flash: Some(FlashCartState {
                flash_lo: Some(flash.snapshot_state(0)),
                flash_hi: None,
                eeprom: None,
                spi: None,
                gmod4: None,
                ef3: None,
                easyflash_jumper: 0,
                easyflash_ram: Vec::new(),
            }),
        }
    }
    fn set_state(&mut self, state: CartState) {
        self.register00 = (state.current_bank & 0x7f) as u8;
        self.register02 = state.control_register.unwrap_or(0) & 0x83;
        if let Some(f) = &state.flash {
            if let Some(s) = &f.flash_lo {
                self.flash.restore_state(s);
            }
        }
    }
    fn clone_box(&self) -> Box<dyn CartMapper> {
        Box::new(self.clone())
    }
    fn is_writable_dirty(&self) -> bool {
        self.flash.is_dirty()
    }
    // ts:1439 — Megabyter persists its MX29F800 flash (writable_image/crt_image).
    fn persists_writable_state(&self) -> bool {
        true
    }
    fn writable_generation(&self) -> u64 {
        self.flash.writable_generation()
    }
    fn writable_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        Some(self.flash.get_data(clk).to_vec())
    }
    fn set_writable_image(&mut self, bytes: &[u8]) {
        self.flash.load_data(bytes);
    }
    fn crt_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        Some(save_roml_banks(&self.raw_bytes, self.flash.get_data(clk)))
    }
}

/// Protovision TwoMegabyter (CRT hw 89). One 2 MiB MX29F016 flash, 128 banks of 16 KiB:
/// bank b holds ROML at `b * $4000` and ROMH at `b * $4000 + $2000`. IO1 writes decode
/// A1: clear = bank register ($DE00, & $7F), set = mode register ($DE02, & 3). IO1 reads
/// and IO2 are open bus. Mode bit 0 is the EXROM line, bit 1 the GAME line: 0 = 16K,
/// 1 = Ultimax, 2 = 8K, 3 = off. The flash is read through ROML and ROMH ($A000 in 16K,
/// $E000 in Ultimax) and programmed only through ROML and the Ultimax ROMH window.
#[derive(Clone)]
pub struct TwoMegabyterMapper {
    image: ParsedCartridgeImage,
    bank: u8,
    mode: u8,
    flash: Flash040,
}

const TWOMEGABYTER_BANKS: usize = 128;

impl TwoMegabyterMapper {
    pub fn new(image: &ParsedCartridgeImage) -> Result<Self, CrtError> {
        let mut data = vec![0xffu8; TWOMEGABYTER_BANKS * 0x4000];
        for (&bank, b) in image.banks.iter() {
            if bank as usize >= TWOMEGABYTER_BANKS {
                return Err(CrtError::BankOutOfRange { bank, limit: TWOMEGABYTER_BANKS as u16 });
            }
            let base = (bank as usize) << 14;
            if let Some(roml) = &b.roml {
                data[base..base + 0x2000].copy_from_slice(roml);
            }
            if let Some(romh) = b.romh_a000.as_ref().or(b.romh_e000.as_ref()) {
                data[base + 0x2000..base + 0x4000].copy_from_slice(romh);
            }
        }
        Ok(TwoMegabyterMapper {
            image: image.clone(),
            bank: 0,
            mode: 0,
            flash: Flash040::new(data, "twomegabyter", crate::flash040::FLASH_MX29F016),
        })
    }
    /// Flash offset for a ROM-window address in `bank`.
    fn offset_in(bank: u32, address: u16) -> u32 {
        let romh = (0xa000..0xc000).contains(&address) || address >= 0xe000;
        (bank << 14) | if romh { 0x2000 } else { 0 } | (address & 0x1fff) as u32
    }
    fn flash_offset(&self, address: u16) -> u32 {
        Self::offset_in(self.bank as u32, address)
    }
}

impl CartMapper for TwoMegabyterMapper {
    fn mapper_type(&self) -> MapperType {
        MapperType::TwoMegabyter
    }
    fn get_lines(&self) -> CartLines {
        CartLines { exrom: self.mode & 1, game: (self.mode >> 1) & 1 }
    }
    fn vic_romh(&self) -> Option<&[u8]> {
        let off = self.flash_offset(0xe000) as usize;
        self.flash.data.get(off..off + 0x2000)
    }
    fn read(&mut self, address: u16, _bank_info: &BankInfo, clk: u64) -> Option<u8> {
        match address {
            0x8000..=0xbfff | 0xe000..=0xffff => Some(self.flash.read(self.flash_offset(address), clk)),
            _ => None,
        }
    }
    fn peek(&self, address: u16, _bank_info: &BankInfo) -> Option<u8> {
        match address {
            0xde00..=0xdeff => Some(if address & 2 != 0 { self.mode } else { self.bank }),
            0x8000..=0xbfff | 0xe000..=0xffff => Some(self.flash.peek(self.flash_offset(address))),
            _ => None,
        }
    }
    fn write(&mut self, address: u16, value: u8, _bank_info: &BankInfo, clk: u64) -> bool {
        if (0xde00..=0xdeff).contains(&address) {
            if address & 2 != 0 {
                self.mode = value & 3;
            } else {
                self.bank = value & 0x7f;
            }
            return true;
        }
        if self.mode == 1 && ((0x8000..=0x9fff).contains(&address) || address >= 0xe000) {
            self.flash.store(self.flash_offset(address), value, clk);
            return true;
        }
        false
    }
    fn reset(&mut self) {
        self.bank = 0;
        self.mode = 0;
    }
    fn active_bank(&self, _addr: u16) -> u16 {
        self.bank as u16
    }
    fn get_state(&self) -> CartState {
        let mut flash = self.flash.clone();
        CartState {
            freezer: None,
            current_bank: self.bank as u16,
            control_register: Some(self.mode),
            flash: Some(FlashCartState {
                flash_lo: Some(flash.snapshot_state(0)),
                flash_hi: None,
                eeprom: None,
                spi: None,
                gmod4: None,
                ef3: None,
                easyflash_jumper: 0,
                easyflash_ram: Vec::new(),
            }),
        }
    }
    fn set_state(&mut self, state: CartState) {
        self.bank = (state.current_bank & 0x7f) as u8;
        self.mode = state.control_register.unwrap_or(0) & 3;
        if let Some(f) = &state.flash {
            if let Some(s) = &f.flash_lo {
                self.flash.restore_state(s);
            }
        }
    }
    fn clone_box(&self) -> Box<dyn CartMapper> {
        Box::new(self.clone())
    }
    fn is_writable_dirty(&self) -> bool {
        self.flash.is_dirty()
    }
    fn persists_writable_state(&self) -> bool {
        true
    }
    fn writable_generation(&self) -> u64 {
        self.flash.writable_generation()
    }
    fn writable_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        Some(self.flash.get_data(clk).to_vec())
    }
    fn set_writable_image(&mut self, bytes: &[u8]) {
        self.flash.load_data(bytes);
    }
    /// Re-pack the live flash into the original .crt: header and existing CHIP packets
    /// keep their place and load addresses, only the data is patched. An 8 KiB half
    /// (ROML or ROMH of a bank) that no packet covers and is not all $FF (programmed at
    /// runtime) is appended as a new flash CHIP packet, so no programmed half is lost.
    fn crt_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        if !is_crt(&self.image.raw_bytes) {
            return Some(save_bin(&self.image.raw_bytes, self.flash.get_data(clk), 0x4000));
        }
        let orig = &self.image.raw_bytes;
        if orig.len() < 0x40 {
            return None;
        }
        let mut out = orig.clone();
        let flash = self.flash.get_data(clk).to_vec();
        let header_len = read_u32_be(&out, 0x10) as usize;
        let mut offset = header_len;
        // covered[bank * 2 + half]: half 0 = ROML, 1 = ROMH.
        let mut covered = vec![false; TWOMEGABYTER_BANKS * 2];
        while offset + 0x10 <= out.len() {
            if out.get(offset..offset + 4) != Some(b"CHIP") {
                break;
            }
            let packet_len = read_u32_be(&out, offset + 4) as usize;
            let bank = read_u16_be(&out, offset + 10) as usize;
            let load_address = read_u16_be(&out, offset + 12);
            let size = read_u16_be(&out, offset + 14) as usize;
            let data_off = offset + 16;
            if bank < TWOMEGABYTER_BANKS {
                let half = if load_address == 0x8000 { 0 } else { 1 };
                let src = (bank << 14) | (half << 13);
                if half == 0 {
                    covered[bank * 2] = true;
                    covered[bank * 2 + 1] |= size > 0x2000;
                } else {
                    covered[bank * 2 + 1] = true;
                }
                if src + size <= flash.len() && data_off + size <= out.len() {
                    out[data_off..data_off + size].copy_from_slice(&flash[src..src + size]);
                }
            }
            offset += packet_len.max(0x10 + size);
        }
        for bank in 0..TWOMEGABYTER_BANKS {
            for (half, load) in [(0usize, 0x8000u16), (1, 0xa000)] {
                let off = (bank << 14) | (half << 13);
                let Some(bytes) = flash.get(off..off + 0x2000) else { continue };
                if covered[bank * 2 + half] || bytes.iter().all(|&x| x == 0xff) {
                    continue;
                }
                out.extend_from_slice(b"CHIP");
                out.extend_from_slice(&(0x10u32 + 0x2000).to_be_bytes());
                out.extend_from_slice(&2u16.to_be_bytes()); // chip type: flash
                out.extend_from_slice(&(bank as u16).to_be_bytes());
                out.extend_from_slice(&load.to_be_bytes());
                out.extend_from_slice(&0x2000u16.to_be_bytes());
                out.extend_from_slice(bytes);
            }
        }
        Some(out)
    }
    fn overlay_bank_write(&mut self, space: &str, bank: u16, addr: u16, byte: u8) -> Result<(), String> {
        let off = self.overlay_offset(space, bank, addr)?;
        self.flash.data[off] = byte;
        Ok(())
    }
    fn overlay_bank_read(&self, space: &str, bank: u16, addr: u16) -> Result<u8, String> {
        let off = self.overlay_offset(space, bank, addr)?;
        Ok(self.flash.data[off])
    }
}

impl TwoMegabyterMapper {
    fn overlay_offset(&self, space: &str, bank: u16, addr: u16) -> Result<usize, String> {
        cart_overlay_target(space, addr)?;
        let off = Self::offset_in(bank as u32, addr) as usize;
        if bank as usize >= TWOMEGABYTER_BANKS || off >= self.flash.data.len() {
            return Err(format!("overlay bank {bank} {space} ${addr:04X} exceeds the 128 banks of this cartridge"));
        }
        Ok(off)
    }
}

/// C64MegaCart (Replica Software; Martin Piper's VICE fork `c64/cart/c64megacart.c`,
/// itself GMOD2-derived). Micron M29F160FT — 2MB flash (256×8K ROML banks, "top
/// boot"), device `{0x01,0xd2,2}` (`FLASH040_160`). Two write-only registers:
///   $DE00 (IO1, BANK):    low bank byte → bank bits 0-7.
///   $DF00 (IO2, CONTROL): bits 5-0 → bank bits 8-13; bits 7/6 → mode —
///     0xC0 ULTIMAX (flash-write mode, ROMH replaces KERNAL at $E000),
///     0x00 8K GAME, 0x80 Kill/RAM. (0x40 "illegal/float" leaves mode unchanged,
///     mirroring the fork's if/else-if that only handles 0xC0/0x00/0x80.)
/// Flash reads at ROML $8000-$9FFF AND (ultimax) ROMH $E000-$FFFF, and programs
/// ONLY in ultimax via the $E000 window (manual §4 — unlock $AAA/$555). Same
/// offset for both windows: (addr & $1FFF) + (bank << 13). Register reads are
/// open-bus (vicii_read_phi1 in the fork — the CPU never reads them back), so the
/// mapper does not claim IO reads. The fork's separate VIC-side config (cmodeVIC)
/// is folded into the single CPU-side CartLines this trait exposes, as
/// EasyFlash/Megabyter also do here.
#[derive(Clone, Copy, PartialEq)]
enum C64MegaCartMode {
    Game8k,  // $00: EXROM low, GAME high  → ROML $8000-$9FFF
    Ram,     // $80: EXROM high, GAME high → cart killed, internal RAM
    Ultimax, // $C0: EXROM high, GAME low  → ROMH replaces KERNAL at $E000 (flash mode)
}

#[derive(Clone)]
pub struct C64MegaCartMapper {
    bank: u16, // 14-bit ROML bank: bits 0-7 via $DE00, bits 8-13 via $DF00
    mode: C64MegaCartMode,
    flash: Flash040,
    /// The file it was attached from, for the save-back.
    raw_bytes: std::sync::Arc<Vec<u8>>,
}

impl C64MegaCartMapper {
    pub fn new(image: &ParsedCartridgeImage) -> Self {
        C64MegaCartMapper {
            bank: 0,
            mode: C64MegaCartMode::Game8k,
            flash: Flash040::new(
                build_linear_chip_data(image, |b| b.roml.as_ref(), 256),
                "c64megacart",
                FLASH040_160,
            ),
            raw_bytes: std::sync::Arc::new(image.raw_bytes.clone()),
        }
    }
    /// c64megacart.c — (addr & $1FFF) + (roml_bank << 13). Same for ROML ($8000)
    /// and the ultimax ROMH ($E000) window (both use the low 13 address bits).
    fn flash_offset(&self, address: u16) -> u32 {
        ((self.bank as u32) << 13) | ((address & 0x1fff) as u32)
    }
}

impl CartMapper for C64MegaCartMapper {
    fn overlay_bank_write(&mut self, space: &str, bank: u16, addr: u16, byte: u8) -> Result<(), String> {
        let off = crate::cart_overlay::flat_offset(self.flash.data.len(), true, space, bank, addr)?;
        self.flash.data[off] = byte;
        Ok(())
    }
    fn overlay_bank_read(&self, space: &str, bank: u16, addr: u16) -> Result<u8, String> {
        let off = crate::cart_overlay::flat_offset(self.flash.data.len(), true, space, bank, addr)?;
        Ok(self.flash.data[off])
    }
    /// One flash serves both windows here, so the VIC sees what a $E000 read would.
    fn vic_romh(&self) -> Option<&[u8]> {
        let off = self.flash_offset(0xe000) as usize;
        self.flash.data.get(off..off + 0x2000)
    }
    fn mapper_type(&self) -> MapperType {
        MapperType::C64MegaCart
    }
    /// CONTROL bits 7/6 → EXROM/GAME (manual §2 Control Bit Mapping).
    fn get_lines(&self) -> CartLines {
        match self.mode {
            C64MegaCartMode::Game8k => CartLines { exrom: 0, game: 1 },
            C64MegaCartMode::Ram => CartLines { exrom: 1, game: 1 },
            C64MegaCartMode::Ultimax => CartLines { exrom: 1, game: 0 },
        }
    }
    /// c64megacart_roml_read (+ ultimax ROMH): the current flash bank at both the
    /// $8000 and $E000 windows. The bus PLA-gates which window is live.
    fn read(&mut self, address: u16, _bank_info: &BankInfo, clk: u64) -> Option<u8> {
        if (0x8000..=0x9fff).contains(&address) || (0xe000..=0xffff).contains(&address) {
            return Some(self.flash.read(self.flash_offset(address), clk));
        }
        None
    }
    fn peek(&self, address: u16, _bank_info: &BankInfo) -> Option<u8> {
        if (0x8000..=0x9fff).contains(&address) || (0xe000..=0xffff).contains(&address) {
            return Some(self.flash.peek(self.flash_offset(address)));
        }
        None
    }
    /// c64megacart_io1_store / io2_store + romh_store. Flash program ONLY in
    /// ultimax via the $E000 ROMH window (manual §4: unlock/erase/program cycles).
    fn write(&mut self, address: u16, value: u8, _bank_info: &BankInfo, clk: u64) -> bool {
        if (0xde00..=0xdeff).contains(&address) {
            self.bank = (self.bank & 0xff00) | value as u16; // BANK: bits 0-7
            return true;
        }
        if (0xdf00..=0xdfff).contains(&address) {
            self.bank = (self.bank & 0x00ff) | (((value & 0x3f) as u16) << 8); // bits 8-13
            match value & 0xc0 {
                0xc0 => self.mode = C64MegaCartMode::Ultimax,
                0x00 => self.mode = C64MegaCartMode::Game8k,
                0x80 => self.mode = C64MegaCartMode::Ram,
                _ => {} // 0x40 illegal/float: mode unchanged (fork).
            }
            return true;
        }
        if self.mode == C64MegaCartMode::Ultimax && (0xe000..=0xffff).contains(&address) {
            self.flash.store(self.flash_offset(address), value, clk);
            return true;
        }
        false
    }
    /// c64megacart_reset: bank 0, 8K GAME. Flash DATA (state machine) preserved —
    /// the fork resets the FSM here too, harmlessly.
    fn reset(&mut self) {
        self.bank = 0;
        self.mode = C64MegaCartMode::Game8k;
    }
    /// A 14-bit bank assembled from $DE00 (low 8) + $DF00 (high 6). The SAME bank
    /// serves ROML ($8000) and the ultimax ROMH ($E000) — both use the low 13
    /// address bits — so both slots answer with it.
    fn active_bank(&self, _addr: u16) -> u16 {
        self.bank
    }
    fn get_state(&self) -> CartState {
        let mut flash = self.flash.clone();
        CartState {
            freezer: None,
            current_bank: self.bank,
            control_register: Some(match self.mode {
                C64MegaCartMode::Game8k => 0x00,
                C64MegaCartMode::Ram => 0x80,
                C64MegaCartMode::Ultimax => 0xc0,
            }),
            flash: Some(FlashCartState {
                flash_lo: Some(flash.snapshot_state(0)),
                flash_hi: None,
                eeprom: None,
                spi: None,
                gmod4: None,
                ef3: None,
                easyflash_jumper: 0,
                easyflash_ram: Vec::new(),
            }),
        }
    }
    fn set_state(&mut self, state: CartState) {
        self.bank = state.current_bank & 0x3fff;
        self.mode = match state.control_register.unwrap_or(0) & 0xc0 {
            0xc0 => C64MegaCartMode::Ultimax,
            0x80 => C64MegaCartMode::Ram,
            _ => C64MegaCartMode::Game8k,
        };
        if let Some(f) = &state.flash {
            if let Some(s) = &f.flash_lo {
                self.flash.restore_state(s);
            }
        }
    }
    fn clone_box(&self) -> Box<dyn CartMapper> {
        Box::new(self.clone())
    }
    fn is_writable_dirty(&self) -> bool {
        self.flash.is_dirty()
    }
    // C64MegaCart persists its M29F160FT flash (writable_image / crt_image).
    fn persists_writable_state(&self) -> bool {
        true
    }
    fn writable_generation(&self) -> u64 {
        self.flash.writable_generation()
    }
    fn writable_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        Some(self.flash.get_data(clk).to_vec())
    }
    fn set_writable_image(&mut self, bytes: &[u8]) {
        self.flash.load_data(bytes);
    }
    fn crt_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        Some(save_roml_banks(&self.raw_bytes, self.flash.get_data(clk)))
    }
}

/// ts:120-154 — mapperFromImage: build the concrete mapper for a parsed image.
/// The read-only families build their banked mapper; the writable flash families
/// (EasyFlash, GMOD2, MegaByter, TwoMegabyter, C64MegaCart) build their flash + EEPROM mapper.
pub fn mapper_from_image(
    image: &ParsedCartridgeImage,
) -> Result<Box<dyn CartMapper>, CrtError> {
    match image.mapper_type {
        MapperType::Normal8k | MapperType::Normal16k | MapperType::Ultimax => {
            Ok(Box::new(NormalMapper::new(image)))
        }
        MapperType::MagicDesk => Ok(Box::new(MagicDeskMapper::new(image))),
        MapperType::MagicDesk16 => Ok(Box::new(MagicDesk16Mapper::new(image))),
        MapperType::Ocean => Ok(Box::new(OceanMapper::new(image))),
        MapperType::EasyFlash => Ok(Box::new(EasyFlashMapper::new(image))),
        MapperType::EasyFlashXl => Ok(Box::new(EasyFlashMapper::new_xl(image))),
        MapperType::Gmod2 => Ok(Box::new(Gmod2Mapper::new(image))),
        MapperType::MegaByter => Ok(Box::new(MegabyterMapper::new(image))),
        MapperType::C64MegaCart => Ok(Box::new(C64MegaCartMapper::new(image))),
        MapperType::TwoMegabyter => Ok(Box::new(TwoMegabyterMapper::new(image)?)),
        MapperType::Gmod4 | MapperType::Gmod4Rev1 => Ok(Box::new(Gmod4Mapper::new(image))),
        MapperType::EasyFlash3 => Ok(Box::new(crate::ef3::Ef3Mapper::new(image)?)),
        MapperType::ActionReplay => Ok(Box::new(crate::action_replay::ActionReplayMapper::new(image)?)),
        // The self-config harness is constructed directly (SelfConfigCartMapper::new
        // / load_self_config_from_bin), never from a parsed image, and locks a
        // concrete family at runtime — so it has no image-driven build here.
        MapperType::SelfConfig => Err(CrtError::Unsupported(MapperType::SelfConfig)),
    }
}

/// GMod4 (iComp / individual Computers; VICE patch #368 `c64/cart/gmod4.c`, CRT hw 91).
/// **SPI** flash — the first serial-flash family here, so it uses `spi_flash` rather than
/// `flash040`. There are two hardware generations with different registers.
///
/// ## First generation (CRT revision 0)
///
/// VICE patch #368 up to r45451. 4, 8 or 16 MiB. `$DE00-$DE07`, mirrored across `$DExx`:
///
/// ```text
///   $DE00 both banks    $DE01 $A000 bank    $DE02 $8000 bank    $DE04-$07 CONTROL
/// ```
///
/// CONTROL bits 0-4 are as below; bit 5 is flash address line A23 while bitbang is off. No
/// contexts, no intrusive mode, and the bank registers always work. An address line a
/// smaller chip does not have is ignored. RESET clears the bank registers.
///
/// ## 2026 hardware (CRT revision 1)
///
/// 8 MiB. Register map (`$DE00-$DE0F`, mirrored 16× across `$DExx`):
///
/// ```text
///   $DE00 select context A            $DE08 select context B
///   $DE01 ctx-A $8000 bank            $DE09 ctx-B $8000 bank
///   $DE02 ctx-A $A000 bank            $DE0A ctx-B $A000 bank
///   $DE03 ctx-A both (common 16K)     $DE0B ctx-B both
///   $DE04-$07 + $DE0C-$0F  CONTROL
/// ```
///
/// Writing ANY banking register also selects that context — the point being that an
/// IRQ/NMI handler can switch banks without saving the foreground set.
///
/// CONTROL bits, whose meaning splits on bit 0:
///
/// | bit | bitbang off | bitbang on |
/// |-----|-------------|------------|
/// | 0   | 1 = enable SPI bitbang     | — |
/// | 1/2/3 | 1 = DISABLE ROM at $8000/$A000/$E000 (note the inversion) | same |
/// | 4   | flash address line A22     | — |
/// | 5   | intrusive mode             | SPI /CS (0 = selected) |
/// | 6   | enable banking registers   | SPI data out |
/// | 7   | AGR                        | SPI CLK (latch on 0→1) |
///
/// Offsets: `$8000` → `(addr & $1FFF) + (bank << 14) + (A22 << 22)`; `$A000` → the same
/// plus `$2000` (odd half of the 16K bank); `$E000` → **always bank 0** + `$2000`, which
/// is what lets a cartridge own the IRQ/NMI vectors.
///
/// **Fake ultimax.** The cart asserts ULTIMAX permanently and then decides per window and
/// per CPU-port config whether to answer. Where it declines, the bus must read as if
/// ultimax were NOT set (VICE calls `mem_read_without_ultimax`) — see
/// `CartMapper::fake_ultimax`.
///
/// **AGR is deliberately NOT implemented** — it is stored and never acted on, exactly as
/// upstream does. With AGR on, the VIC should see RAM at `$1000`/`$9000` instead of the
/// character generator. No emulator implements this and no vendor example tests it, so
/// building it means writing the first implementation and the first test, with real
/// hardware as the only oracle. That is a deliberate decision, recorded in Spec 803 §6.
#[derive(Clone)]
pub struct Gmod4Mapper {
    /// First hardware generation (CRT revision 0). It keeps its banks in the context A
    /// registers.
    first_gen: bool,
    flash: crate::spi_flash::SpiFlash,
    /// The file it was attached from, for the write-back. Shared: a checkpoint clones the mapper.
    raw_bytes: std::sync::Arc<Vec<u8>>,

    // ── CONTROL register ──────────────────────────────────────────────────────
    bitbang: bool,
    rom8000_enabled: bool,
    roma000_enabled: bool,
    rome000_enabled: bool,
    a22: u32,
    /// First generation only.
    a23: u32,
    intrusive: bool,
    banking_enabled: bool,
    /// Stored, never acted on. See the AGR note above.
    agr: bool,

    // ── SPI lines, live only while `bitbang` ──────────────────────────────────
    spi_cs: u8, // active low
    spi_data_in: u8,
    spi_clock: u8,

    // ── banking ───────────────────────────────────────────────────────────────
    context: u8, // 0 = A, 1 = B
    rom8000_bank_a: u8,
    roma000_bank_a: u8,
    rom8000_bank_b: u8,
    roma000_bank_b: u8,
}

impl Gmod4Mapper {
    pub fn new(image: &ParsedCartridgeImage) -> Self {
        use crate::spi_flash::{SpiFlash, SpiFlashType};
        let first_gen = image.mapper_type == MapperType::Gmod4;
        let data = Self::linear_image(image);
        // The first generation came with three chip sizes; the image says which one (the
        // chips are VICE's `gmod4_set_flash_image`).
        let chip = match data.len() {
            _ if !first_gen => SpiFlashType::W25q64cv,
            0..=0x40_0000 => SpiFlashType::Zd25q32c,
            0x40_0001..=0x80_0000 => SpiFlashType::En25qh64a,
            _ => SpiFlashType::En25qh128a,
        };
        Gmod4Mapper {
            first_gen,
            flash: SpiFlash::new(data, chip), // pads to the device capacity
            raw_bytes: std::sync::Arc::new(image.raw_bytes.clone()),
            bitbang: false,
            // The ROM-enable bits are INVERTED in the register: 0 = enabled. After a
            // power-up the register reads as 0, so all three windows are live.
            rom8000_enabled: true,
            roma000_enabled: true,
            rome000_enabled: true,
            a22: 0,
            a23: 0,
            intrusive: false,
            banking_enabled: false,
            agr: false,
            spi_cs: 1,
            spi_data_in: 0,
            spi_clock: 0,
            context: 0,
            rom8000_bank_a: 0,
            roma000_bank_a: 0,
            rom8000_bank_b: 0,
            roma000_bank_b: 0,
        }
    }

    /// The flash contents in address order. Two CHIP layouts exist:
    ///
    /// - 16K CHIPs at `$8000`, numbered by 16K bank: what VICE and its cartconv write
    ///   (`crt_read_chip(rawcart, chip.bank << 14, …)`). The parser splits one into
    ///   `roml` + `romh_a000`.
    /// - 8K CHIPs at `$8000`, numbered by 8K half-bank: what a raw `.bin` becomes here.
    ///
    /// A bank with an upper half can only come from the first one.
    fn linear_image(image: &ParsedCartridgeImage) -> Vec<u8> {
        if !image.banks.values().any(|b| b.romh_a000.is_some()) {
            return build_linear_chip_data(image, |b| b.roml.as_ref(), 1);
        }
        let highest = image.banks.keys().copied().max().unwrap_or(0) as usize;
        let mut data = vec![0xffu8; (highest + 1) * 0x4000];
        for (&bank, b) in &image.banks {
            let base = bank as usize * 0x4000;
            if let Some(roml) = b.roml.as_ref() {
                data[base..base + 0x2000].copy_from_slice(roml);
            }
            if let Some(romh) = b.romh_a000.as_ref() {
                data[base + 0x2000..base + 0x4000].copy_from_slice(romh);
            }
        }
        data
    }

    /// `mem_config = ((~pport.dir | pport.data) & 7)` — the EFFECTIVE LORAM/HIRAM/CHAREN,
    /// i.e. an input line reads as 1 when its data-direction bit says "input". GMod4
    /// consults this itself because under ultimax the PLA would otherwise hide the
    /// distinction the cartridge needs.
    fn mem_config(bank_info: &BankInfo) -> u8 {
        (!bank_info.cpu_port_direction | bank_info.cpu_port_value) & 0x07
    }

    /// Index into the 8 MiB image for an overlay `(space, bank, addr)`.
    fn overlay_offset(&self, space: &str, bank: u16, addr: u16) -> Result<usize, String> {
        let (_, base) = cart_overlay_target(space, addr)?;
        let half = if base == 0x8000 { 0 } else { 0x2000 };
        let off = ((bank as usize) << 14) + half + (addr & 0x1fff) as usize;
        let len = self.flash.image().len();
        if off >= len {
            return Err(format!(
                "overlay bank {bank} {space} ${addr:04X} → offset ${off:X} exceeds the image (${len:X})"
            ));
        }
        Ok(off)
    }

    fn bank_8000(&self) -> u32 {
        if self.context == 0 { self.rom8000_bank_a as u32 } else { self.rom8000_bank_b as u32 }
    }
    fn bank_a000(&self) -> u32 {
        if self.context == 0 { self.roma000_bank_a as u32 } else { self.roma000_bank_b as u32 }
    }

    /// The flash address lines above the bank registers.
    fn high_lines(&self) -> u32 {
        (self.a22 << 22) | (self.a23 << 23)
    }

    /// The bank registers take effect: always in the first generation, with CONTROL bit 6
    /// in the 2026 hardware.
    fn banks_live(&self) -> bool {
        self.first_gen || self.banking_enabled
    }

    /// `$8000` window offset. With banking off the bank bits drop out entirely — the
    /// window then shows the low half of bank 0.
    fn offset_8000(&self, address: u16) -> u32 {
        let base = (address & 0x1fff) as u32 + self.high_lines();
        if self.banks_live() { base + (self.bank_8000() << 14) } else { base }
    }
    /// `$A000` window — the ODD 8K half of the same 16K bank, hence `+ 0x2000`.
    fn offset_a000(&self, address: u16) -> u32 {
        let base = (address & 0x1fff) as u32 + 0x2000 + self.high_lines();
        if self.banks_live() { base + (self.bank_a000() << 14) } else { base }
    }
    /// `$E000` — never banked. Always the odd half of bank 0 ("bank #1" in the wiki's
    /// numbering), so the cart's vectors survive any banking the running code does.
    fn offset_e000(&self, address: u16) -> u32 {
        (address & 0x1fff) as u32 + 0x2000 + self.high_lines()
    }

    /// The `$DE00` trampoline: 256 bytes from bank 0, at `$1E00` (context A) or `$1F00`
    /// (context B). Not banked. This is what lets an NMI/IRQ handler live in I/O space
    /// and stay reachable no matter what the banking registers currently point at.
    fn offset_io1(&self, address: u16) -> u32 {
        let page = if self.context == 0 { 0x1e00 } else { 0x1f00 };
        (address & 0x00ff) as u32 + page + self.high_lines()
    }

    /// While bitbanging, a ROM window reads the SPI data line in bit 7 instead of flash
    /// contents; with the device deselected the line floats high (a pull-up).
    fn bitbang_read(&self) -> u8 {
        if self.spi_cs == 0 {
            self.flash.read_data() << 7
        } else {
            0x80
        }
    }

    fn flash_byte(&self, offset: u32) -> u8 {
        // A chip ignores the address lines it does not have.
        let img = self.flash.image();
        img[offset as usize & (img.len() - 1)]
    }

    /// Shared by `read` and `peek`: which byte (if any) this window yields. `peek` must
    /// not disturb the SPI FSM, but neither does a read here — the FSM only advances on
    /// register WRITES, so both can use this.
    fn window_byte(&self, address: u16, bank_info: &BankInfo) -> Option<u8> {
        let cfg = Self::mem_config(bank_info);
        match address {
            0x8000..=0x9fff => {
                // 8K-game-like configs: the cart owns the window.
                if cfg == 7 || cfg == 3 {
                    if !self.rom8000_enabled {
                        return None;
                    }
                } else if !(self.rom8000_enabled && self.intrusive) {
                    return None;
                }
                Some(if self.bitbang {
                    self.bitbang_read()
                } else {
                    self.flash_byte(self.offset_8000(address))
                })
            }
            0xa000..=0xbfff => {
                // 16K-game-like configs.
                if matches!(cfg, 7 | 6 | 3 | 2) {
                    if !self.roma000_enabled {
                        return None;
                    }
                } else if !(self.roma000_enabled && self.intrusive) {
                    return None;
                }
                Some(if self.bitbang {
                    self.bitbang_read()
                } else {
                    self.flash_byte(self.offset_a000(address))
                })
            }
            0xe000..=0xffff => {
                if !self.rome000_enabled {
                    return None;
                }
                Some(if self.bitbang {
                    self.bitbang_read()
                } else {
                    self.flash_byte(self.offset_e000(address))
                })
            }
            // IO1. Two quite different jobs share this window: while bitbanging it is the
            // SPI data line (bit 7) — which is how the vendor's own `spi_read_byte` reads
            // the flash — and otherwise it is the 256-byte trampoline page.
            0xde00..=0xdeff => {
                if !matches!(cfg, 7 | 6 | 5) {
                    return None;
                }
                Some(if self.bitbang {
                    self.bitbang_read()
                } else {
                    self.flash_byte(self.offset_io1(address))
                })
            }
            _ => None,
        }
    }
}

impl CartMapper for Gmod4Mapper {
    /// `bank` is the 16 KiB bank number (0..511; 256 and up is the A22 half). `roml`
    /// is the even 8 KiB half, `romh` the odd half — at `$A000` for the bank's own
    /// window, at `$E000` the half the cart pins to bank 0 (live only while bank 0).
    fn overlay_bank_write(&mut self, space: &str, bank: u16, addr: u16, byte: u8) -> Result<(), String> {
        let off = self.overlay_offset(space, bank, addr)?;
        self.flash.overlay_poke(off, byte);
        Ok(())
    }
    fn overlay_bank_read(&self, space: &str, bank: u16, addr: u16) -> Result<u8, String> {
        let off = self.overlay_offset(space, bank, addr)?;
        Ok(self.flash.image()[off])
    }
    fn mapper_type(&self) -> MapperType {
        if self.first_gen { MapperType::Gmod4 } else { MapperType::Gmod4Rev1 }
    }

    /// `cart_config_changed_slotmain(CMODE_RAM, CMODE_ULTIMAX, CMODE_READ)` — GMod4 holds
    /// ULTIMAX permanently and resolves the windows itself. See `fake_ultimax`.
    fn get_lines(&self) -> CartLines {
        CartLines { exrom: 1, game: 0 }
    }

    /// GMod4 declines a window instead of driving it; where it does, the bus must fall
    /// back to the NON-ultimax map, not to open bus.
    fn fake_ultimax(&self) -> bool {
        true
    }

    fn read(&mut self, address: u16, bank_info: &BankInfo, _clk: u64) -> Option<u8> {
        self.window_byte(address, bank_info)
    }

    fn peek(&self, address: u16, bank_info: &BankInfo) -> Option<u8> {
        self.window_byte(address, bank_info)
    }

    fn write(&mut self, address: u16, value: u8, bank_info: &BankInfo, _clk: u64) -> bool {
        if !(0xde00..=0xdeff).contains(&address) {
            return false;
        }
        // The registers answer only in the configs where I/O would be visible WITHOUT
        // ultimax. Elsewhere the write belongs to the memory underneath. (Upstream has an
        // open TODO to make $DE00-$DE0F always intrusive; we mirror today's behaviour.)
        let cfg = Self::mem_config(bank_info);
        if !matches!(cfg, 7 | 6 | 5) {
            return false;
        }

        // The first generation decodes three address lines and has one set of registers.
        let register = match (self.first_gen, address & 0x07) {
            (false, _) => address & 0x0f,
            (true, 0x00) => 0x03, // both banks
            (true, 0x01) => 0x02, // $A000 bank
            (true, 0x02) => 0x01, // $8000 bank
            (true, 0x03) => return true, // read side only
            (true, _) => 0x04,
        };
        match register {
            // Any banking write also selects its context.
            0x00 => self.context = 0,
            0x01 => {
                self.context = 0;
                self.rom8000_bank_a = value;
            }
            0x02 => {
                self.context = 0;
                self.roma000_bank_a = value;
            }
            0x03 => {
                self.context = 0;
                self.rom8000_bank_a = value;
                self.roma000_bank_a = value;
            }
            0x08 => self.context = 1,
            0x09 => {
                self.context = 1;
                self.rom8000_bank_b = value;
            }
            0x0a => {
                self.context = 1;
                self.roma000_bank_b = value;
            }
            0x0b => {
                self.context = 1;
                self.rom8000_bank_b = value;
                self.roma000_bank_b = value;
            }
            // CONTROL, mirrored at $x4-$x7 and $xC-$xF.
            _ => {
                self.bitbang = (value & 0x01) != 0;
                // Inverted: a SET bit DISABLES the window.
                self.rom8000_enabled = (value & 0x02) == 0;
                self.roma000_enabled = (value & 0x04) == 0;
                self.rome000_enabled = (value & 0x08) == 0;
                self.a22 = ((value >> 4) & 1) as u32;
                if self.bitbang {
                    self.spi_cs = (value >> 5) & 1;
                    self.spi_data_in = (value >> 6) & 1;
                    self.spi_clock = (value >> 7) & 1;
                    // Shares its bit with /CS; ROM is not visible in this mode.
                    self.a23 = 0;
                } else if self.first_gen {
                    self.a23 = ((value >> 5) & 1) as u32;
                } else {
                    self.intrusive = (value & 0x20) != 0;
                    self.banking_enabled = (value & 0x40) != 0;
                    self.agr = (value & 0x80) != 0;
                }
            }
        }

        if self.bitbang {
            self.flash.write_select(self.spi_cs);
            if self.spi_cs == 0 {
                self.flash.write_data(self.spi_data_in);
                self.flash.write_clock(self.spi_clock);
            }
        }
        true
    }

    /// The expansion-port RESET line. Note what does NOT happen: the banking registers
    /// are **not** cleared. The hardware leaves them undefined at power-up and the vendor
    /// documentation requires software to initialise them after every reset — so zeroing
    /// them here would be helpful in a way that hides a real class of bug.
    fn reset(&mut self) {
        self.bitbang = false;
        self.rom8000_enabled = true;
        self.roma000_enabled = true;
        self.rome000_enabled = true;
        self.a22 = 0;
        self.a23 = 0;
        if self.first_gen {
            // VICE `gmod4_reset` (r45451) clears the banks of this generation.
            self.rom8000_bank_a = 0;
            self.roma000_bank_a = 0;
        }
        self.intrusive = false;
        self.banking_enabled = false;
        self.agr = false;
        self.spi_cs = 1;
        self.spi_data_in = 0;
        self.spi_clock = 0;
    }

    /// The family that forced this method to take an ADDRESS: each window has its
    /// own bank, in the live context — and $E000 has none at all (it is pinned to
    /// bank 0's odd half so the cart's vectors survive whatever the running code
    /// banks in). With banking disabled every window shows bank 0.
    fn active_bank(&self, addr: u16) -> u16 {
        if !self.banks_live() {
            return 0;
        }
        match addr {
            0x8000..=0x9fff => self.bank_8000() as u16,
            0xa000..=0xbfff => self.bank_a000() as u16,
            // $E000 (and the IO1 trampoline) are never banked.
            _ => 0,
        }
    }

    fn get_state(&self) -> CartState {
        CartState {
            freezer: None,
            current_bank: self.bank_8000() as u16,
            control_register: Some(
                (self.bitbang as u8)
                    | ((!self.rom8000_enabled as u8) << 1)
                    | ((!self.roma000_enabled as u8) << 2)
                    | ((!self.rome000_enabled as u8) << 3)
                    | ((self.a22 as u8) << 4)
                    | ((self.intrusive as u8 | self.a23 as u8) << 5)
                    | ((self.banking_enabled as u8) << 6)
                    | ((self.agr as u8) << 7),
            ),
            flash: Some(FlashCartState {
                spi: Some(self.flash.snap_state()),
                gmod4: Some(Gmod4CartState {
                    context: self.context,
                    rom8000_bank_a: self.rom8000_bank_a,
                    roma000_bank_a: self.roma000_bank_a,
                    rom8000_bank_b: self.rom8000_bank_b,
                    roma000_bank_b: self.roma000_bank_b,
                    spi_cs: self.spi_cs,
                    spi_data_in: self.spi_data_in,
                    spi_clock: self.spi_clock,
                }),
                ..Default::default()
            }),
        }
    }

    fn set_state(&mut self, state: CartState) {
        if let Some(cr) = state.control_register {
            self.bitbang = (cr & 0x01) != 0;
            self.rom8000_enabled = (cr & 0x02) == 0;
            self.roma000_enabled = (cr & 0x04) == 0;
            self.rome000_enabled = (cr & 0x08) == 0;
            self.a22 = ((cr >> 4) & 1) as u32;
            if self.first_gen {
                self.a23 = ((cr >> 5) & 1) as u32;
            } else {
                self.intrusive = (cr & 0x20) != 0;
                self.banking_enabled = (cr & 0x40) != 0;
                self.agr = (cr & 0x80) != 0;
            }
        }
        match state.flash.as_ref().and_then(|f| f.gmod4) {
            Some(g) => {
                self.context = g.context;
                self.rom8000_bank_a = g.rom8000_bank_a;
                self.roma000_bank_a = g.roma000_bank_a;
                self.rom8000_bank_b = g.rom8000_bank_b;
                self.roma000_bank_b = g.roma000_bank_b;
                self.spi_cs = g.spi_cs;
                self.spi_data_in = g.spi_data_in;
                self.spi_clock = g.spi_clock;
            }
            // An older checkpoint, or a swap to a new build of the cartridge, names the $8000
            // bank only. Both windows get it, as with a write to the register for both.
            None => {
                self.context = 0;
                self.rom8000_bank_a = state.current_bank as u8;
                self.roma000_bank_a = state.current_bank as u8;
            }
        }
        if let Some(spi) = state.flash.as_ref().and_then(|f| f.spi.as_ref()) {
            self.flash.restore_snap_state(spi);
        }
    }

    fn clone_box(&self) -> Box<dyn CartMapper> {
        Box::new(self.clone())
    }

    fn is_writable_dirty(&self) -> bool {
        self.flash.is_dirty()
    }
    fn persists_writable_state(&self) -> bool {
        true
    }
    fn writable_generation(&self) -> u64 {
        self.flash.writable_generation()
    }
    fn writable_image(&mut self, _clk: u64) -> Option<Vec<u8>> {
        Some(self.flash.image().to_vec())
    }
    fn set_writable_image(&mut self, bytes: &[u8]) {
        self.flash.load_data(bytes);
    }
    /// The live flash in the file it was attached from: header and CHIP packets stay, their
    /// data is replaced. Programmed flash that no packet covers gets packets of its own, in
    /// the layout of the file (see `linear_image`). A raw `.bin` stays one and grows if needed.
    fn crt_image(&mut self, _clk: u64) -> Option<Vec<u8>> {
        const HALF: usize = 0x2000;
        let flash = self.flash.image();
        if !is_crt(&self.raw_bytes) {
            let used = flash.iter().rposition(|&b| b != 0xff).map_or(0, |i| i + 1);
            let len = used.next_multiple_of(2 * HALF).max(self.raw_bytes.len()).min(flash.len());
            return Some(flash[..len].to_vec());
        }
        let mut out = self.raw_bytes.to_vec();
        let mut chips = Vec::new(); // (bank, load address, data offset, size)
        let mut offset = read_u32_be(&out, 0x10) as usize;
        while out.get(offset..offset + 4) == Some(b"CHIP") && offset + 0x10 <= out.len() {
            let size = read_u16_be(&out, offset + 14) as usize;
            chips.push((
                read_u16_be(&out, offset + 10) as usize,
                read_u16_be(&out, offset + 12),
                offset + 0x10,
                size,
            ));
            offset += (read_u32_be(&out, offset + 4) as usize).max(0x10 + size);
        }
        let banks_16k = chips.iter().any(|&(_, load, _, size)| load == 0xa000 || size > HALF);
        let bank_size = if banks_16k { 2 * HALF } else { HALF };
        let mut covered = vec![false; flash.len() / HALF];
        for (bank, load, data, size) in chips {
            let at = bank * bank_size + if load == 0xa000 { HALF } else { 0 };
            if at + size > flash.len() || data + size > out.len() {
                continue;
            }
            out[data..data + size].copy_from_slice(&flash[at..at + size]);
            covered[at / HALF..(at + size).div_ceil(HALF)].fill(true);
        }
        for (bank, bytes) in flash.chunks_exact(bank_size).enumerate() {
            let halves = &covered[bank * bank_size / HALF..(bank + 1) * bank_size / HALF];
            // A bank without any packet gets one of the full size, else each half its own.
            let chunk = if halves.contains(&true) { HALF } else { bank_size };
            for (i, part) in bytes.chunks_exact(chunk).enumerate() {
                if halves[i] || part.iter().all(|&b| b == 0xff) {
                    continue;
                }
                out.extend_from_slice(b"CHIP");
                out.extend_from_slice(&(0x10 + chunk as u32).to_be_bytes());
                out.extend_from_slice(&2u16.to_be_bytes()); // chip type: flash
                out.extend_from_slice(&(bank as u16).to_be_bytes());
                out.extend_from_slice(&(0x8000 + (i * HALF) as u16).to_be_bytes());
                out.extend_from_slice(&(chunk as u16).to_be_bytes());
                out.extend_from_slice(part);
            }
        }
        Some(out)
    }
}

/// Convenience: parse `data` and build the mapper in one step (= the TS
/// loadCartridgeMapperFromBytes, ts:114-118). Returns the parsed image (for the
/// attach record / media bytes) alongside the mapper.
pub fn load_cartridge_from_bytes(
    data: &[u8],
    name: &str,
    mapper_type: Option<MapperType>,
) -> Result<(ParsedCartridgeImage, Box<dyn CartMapper>), CrtError> {
    let image = parse_crt(data, name, mapper_type)?;
    let mapper = mapper_from_image(&image)?;
    Ok((image, mapper))
}

// ══════════════════════════════════════════════════════════════════════════════
// Spec 790 — raw `.bin` cartridge front-end (typed attach)
//
// A raw `.bin` is the full LINEAR flash/ROM image (every bank present, NO CHIP
// packets), so it carries no cartridge type in-band; the type is supplied out of
// band (CLI `--cart-type` / API `cart_type`). This front-end splits the linear
// image into the SAME `ParsedCartridgeImage` shape `parse_crt` builds, per the
// type's geometry descriptor (§790.7), so every existing mapper works unchanged —
// it is a second FRONT-END, not a second mapper tier.
// ══════════════════════════════════════════════════════════════════════════════

/// The attach intent for a set of cart bytes: either header/structure-driven
/// auto-detect, or a caller-forced concrete type (= VICE `cartridge_attach_image`
/// `type == CARTRIDGE_CRT(0)` vs a positive `CARTRIDGE_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CartType {
    /// Detect from the bytes: `.crt` → header hw type; raw `.bin` → the Spec 790 S1
    /// structural first-cut detect (may yield `BinTypeAmbiguous`).
    Auto,
    /// Force a concrete mapper type: `.crt` → header override; raw `.bin` → the
    /// geometry for this type drives the linear split.
    Forced(MapperType),
}

/// How a bank's bank-unit slice maps onto the ROM windows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BinLayout {
    /// 8 KiB bank → ROML `$8000-$9FFF` only.
    Roml8k,
    /// 16 KiB bank → ROML `$8000-$9FFF` + ROMH `$A000-$BFFF`.
    Roml16kRomhA000,
    /// 16 KiB ultimax bank → ROML `$8000-$9FFF` + ROMH `$E000-$FFFF`.
    Roml16kRomhE000,
}

/// §790.7 — the per-type geometry descriptor. This is the SINGLE source of truth
/// for the `.bin` linear split; `max_banks` is kept in lock-step with each mapper's
/// existing `build_linear_chip_data(image, accessor, bank_count)` capacity so the
/// front-end and the mapper agree on geometry.
struct BinGeometry {
    /// Bytes per bank on disk (0x2000 for an 8K-bank type, 0x4000 for 16K/ultimax).
    bank_unit: usize,
    /// Window mapping for each bank slice.
    layout: BinLayout,
    /// Boot EXROM line (authoritative for the generic NormalMapper; a boot hint for
    /// the flash/banked mappers, which self-determine lines from their mode reg).
    exrom: u8,
    /// Boot GAME line (see `exrom`).
    game: u8,
    /// Bank capacity (matches the mapper's `build_linear_chip_data` bank_count).
    max_banks: usize,
}

/// §790.7 — resolve the geometry descriptor for a concrete mapper type. The
/// serial/SPI `Unsupported` family has no `.bin` geometry (no mapper is built).
fn bin_geometry(mapper_type: MapperType) -> Result<BinGeometry, CrtError> {
    use BinLayout::*;
    let g = match mapper_type {
        // Generic single-bank carts — lines authoritative (NormalMapper).
        MapperType::Normal8k => BinGeometry { bank_unit: 0x2000, layout: Roml8k, exrom: 0, game: 1, max_banks: 1 },
        MapperType::Normal16k => BinGeometry { bank_unit: 0x4000, layout: Roml16kRomhA000, exrom: 0, game: 0, max_banks: 1 },
        MapperType::Ultimax => BinGeometry { bank_unit: 0x4000, layout: Roml16kRomhE000, exrom: 1, game: 0, max_banks: 1 },
        // Banked read-only carts.
        MapperType::Ocean => BinGeometry { bank_unit: 0x2000, layout: Roml8k, exrom: 0, game: 0, max_banks: 64 },
        MapperType::MagicDesk => BinGeometry { bank_unit: 0x2000, layout: Roml8k, exrom: 0, game: 1, max_banks: 128 },
        MapperType::MagicDesk16 => BinGeometry { bank_unit: 0x4000, layout: Roml16kRomhA000, exrom: 0, game: 0, max_banks: 128 },
        // Writable flash carts — boot lines are a hint (mapper resets its own mode).
        // max_banks mirror the mapper build_linear_chip_data bank_count:
        //   EasyFlash 64 (cart.rs new()), Gmod2 64, Megabyter 128, C64MegaCart 256.
        MapperType::EasyFlash => BinGeometry { bank_unit: 0x4000, layout: Roml16kRomhA000, exrom: 1, game: 0, max_banks: 64 },
        MapperType::EasyFlashXl => BinGeometry { bank_unit: 0x4000, layout: Roml16kRomhA000, exrom: 1, game: 0, max_banks: 256 },
        MapperType::Gmod2 => BinGeometry { bank_unit: 0x2000, layout: Roml8k, exrom: 0, game: 1, max_banks: 64 },
        MapperType::MegaByter => BinGeometry { bank_unit: 0x2000, layout: Roml8k, exrom: 0, game: 1, max_banks: 128 },
        MapperType::C64MegaCart => BinGeometry { bank_unit: 0x2000, layout: Roml8k, exrom: 0, game: 1, max_banks: 256 },
        // TwoMegabyter: 128 banks of 16 KiB, ROML then ROMH per bank; boots in 16K.
        MapperType::TwoMegabyter => BinGeometry { bank_unit: 0x4000, layout: Roml16kRomhA000, exrom: 0, game: 0, max_banks: 128 },
        // The 2026 GMod4 holds 8 MiB, the first generation up to 16. Banking is in 16K units (bank << 14) with the low 8K at
        // $8000 and the high 8K at $A000, so a linear image is 1024 x 8K halves. The
        // cart asserts ULTIMAX permanently (see Gmod4Mapper::get_lines).
        MapperType::Gmod4 => BinGeometry { bank_unit: 0x2000, layout: Roml8k, exrom: 1, game: 0, max_banks: 2048 },
        MapperType::Gmod4Rev1 => BinGeometry { bank_unit: 0x2000, layout: Roml8k, exrom: 1, game: 0, max_banks: 1024 },
        // EasyFlash 3: 8 MB = 512 banks of 16 KB, slot-major (`slot*64 + bank`), ROML half
        // then ROMH half per bank, as a CRT's packets number them.
        MapperType::EasyFlash3 => BinGeometry { bank_unit: 0x4000, layout: Roml16kRomhA000, exrom: 1, game: 0, max_banks: 512 },
        // Action Replay: 32 KiB, four 8 KiB banks at $8000 (parse_bin insists on all four).
        MapperType::ActionReplay => BinGeometry { bank_unit: 0x2000, layout: Roml8k, exrom: 0, game: 1, max_banks: 4 },
        // The harness has no static geometry — it re-derives the concrete type's
        // geometry via `bin_geometry(concrete)` at lock time.
        MapperType::SelfConfig => return Err(CrtError::Unsupported(MapperType::SelfConfig)),
    };
    Ok(g)
}

/// §790.1 — `parse_bin`: build a `ParsedCartridgeImage` from a raw linear `.bin`
/// image of a KNOWN `mapper_type`. Same output shape as `parse_crt`; only the
/// source differs (linear `N*bank_unit` split vs CHIP packets).
///
/// - Optional 2-byte load-address strip when `data.len() % bank_unit == 2` (VICE
///   `UTIL_FILE_LOAD_SKIP_ADDRESS`, a PRG-style prepended address).
/// - Size rule (more lenient than VICE's exact gate, matching our 0xFF-pad): accept
///   `len == bank_unit * k`, `1 ≤ k ≤ max_banks`; absent trailing banks are 0xFF via
///   the mapper's `build_linear_chip_data`. A non-multiple or over-max size is a hard
///   `CrtError::BadBinSize` — never a silent truncation.
pub fn parse_bin(
    data: &[u8],
    path: &str,
    name: &str,
    mapper_type: MapperType,
) -> Result<ParsedCartridgeImage, CrtError> {
    let geom = bin_geometry(mapper_type)?;

    // Optional 2-byte load-address strip (§790.1 / VICE util.c:368 SKIP_ADDRESS).
    let slice: &[u8] = if geom.bank_unit != 0 && data.len() % geom.bank_unit == 2 {
        &data[2..]
    } else {
        data
    };

    // Size gate: a whole number of bank units, 1..=max_banks.
    if geom.bank_unit == 0 || slice.is_empty() || slice.len() % geom.bank_unit != 0 {
        return Err(CrtError::BadBinSize {
            len: data.len(),
            bank_unit: geom.bank_unit,
            max_banks: geom.max_banks,
        });
    }
    let k = slice.len() / geom.bank_unit;
    // An Action Replay is exactly 32 KiB (VICE loads `0x8000` bytes): a shorter image is
    // another cartridge, not an Action Replay with banks missing.
    if mapper_type == MapperType::ActionReplay && k != 4 {
        return Err(CrtError::BadBinSize { len: data.len(), bank_unit: geom.bank_unit, max_banks: geom.max_banks });
    }
    if k < 1 || k > geom.max_banks {
        return Err(CrtError::BadBinSize {
            len: data.len(),
            bank_unit: geom.bank_unit,
            max_banks: geom.max_banks,
        });
    }

    // Linear split: bank N at `N * bank_unit`.
    let mut banks: BTreeMap<u16, CrtBank> = BTreeMap::new();
    let mut profiles: std::collections::BTreeSet<u8> = std::collections::BTreeSet::new();
    for n in 0..k {
        let off = n * geom.bank_unit;
        let mut bank = CrtBank::default();
        match geom.layout {
            BinLayout::Roml8k => {
                bank.roml = Some(normalize_bank_data(&slice[off..off + 0x2000]));
                profiles.insert(CrtLoadProfile::Roml as u8);
            }
            BinLayout::Roml16kRomhA000 => {
                bank.roml = Some(normalize_bank_data(&slice[off..off + 0x2000]));
                bank.romh_a000 = Some(normalize_bank_data(&slice[off + 0x2000..off + 0x4000]));
                profiles.insert(CrtLoadProfile::Roml as u8);
                profiles.insert(CrtLoadProfile::RomhA000 as u8);
            }
            BinLayout::Roml16kRomhE000 => {
                bank.roml = Some(normalize_bank_data(&slice[off..off + 0x2000]));
                bank.romh_e000 = Some(normalize_bank_data(&slice[off + 0x2000..off + 0x4000]));
                profiles.insert(CrtLoadProfile::Roml as u8);
                profiles.insert(CrtLoadProfile::RomhE000 as u8);
            }
        }
        banks.insert(n as u16, bank);
    }

    let display_name = if name.trim().is_empty() {
        std::path::Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string())
    } else {
        name.to_string()
    };

    Ok(ParsedCartridgeImage {
        name: display_name,
        mapper_type,
        exrom: geom.exrom,
        game: geom.game,
        banks,
        profiles,
        raw_bytes: slice.to_vec(),
    })
}

/// True when `bytes` carry the `C64 CARTRIDGE   ` signature (a `.crt` container,
/// vs a raw `.bin`). The one structural discriminator the smart-attach door uses.
pub fn is_crt(bytes: &[u8]) -> bool {
    bytes.len() >= 16 && bytes[0..16] == CRT_SIGNATURE[..]
}

/// §790.1 — parse a raw `.bin` and build its mapper in one step (= the `.crt`
/// `load_cartridge_from_bytes`). `path` defaults to `name` for the image record.
pub fn load_cartridge_from_bin(
    data: &[u8],
    name: &str,
    mapper_type: MapperType,
) -> Result<(ParsedCartridgeImage, Box<dyn CartMapper>), CrtError> {
    let image = parse_bin(data, name, name, mapper_type)?;
    let mapper = mapper_from_image(&image)?;
    Ok((image, mapper))
}

/// Parse a cartridge image of either container with the type the caller named: a `.crt`
/// (the named type overrides the header's) or a raw `.bin` (the type is the only thing that
/// says what it is). `Auto` on a raw `.bin` is [`CrtError::BinTypeAmbiguous`] — the caller
/// has no structural detect to fall back on here.
pub fn load_cartridge_typed(
    data: &[u8],
    name: &str,
    ty: CartType,
) -> Result<(ParsedCartridgeImage, Box<dyn CartMapper>), CrtError> {
    match (is_crt(data), ty) {
        (true, CartType::Forced(t)) => load_cartridge_from_bytes(data, name, Some(t)),
        (true, CartType::Auto) => load_cartridge_from_bytes(data, name, None),
        (false, CartType::Forced(t)) => load_cartridge_from_bin(data, name, t),
        (false, CartType::Auto) => Err(CrtError::BinTypeAmbiguous),
    }
}

/// §790.2 — resolve a `--cart-type` / `cart_type` string (a VICE numeric id OR a
/// mnemonic, case-insensitive) into a `CartType`. `crt`/`auto`/`0` (the
/// `CARTRIDGE_CRT` sentinel) → `CartType::Auto`; every concrete name/id →
/// `CartType::Forced`. Unknown → `CrtError::UnknownCartType`.
///
/// (The declared signature in the spec is `-> Result<MapperType, CrtError>`, but
/// the sentinel `crt`/`auto`/`0` cannot be a `MapperType`; `CartType` is the type
/// that carries BOTH a concrete mapper and the auto sentinel, which is exactly what
/// "→ a sentinel meaning detect from header/auto" requires — so it is the coherent
/// return type and the CLI/attach layer consumes it directly.)
pub fn resolve_cart_type(s: &str) -> Result<CartType, CrtError> {
    let t = s.trim().to_ascii_lowercase();
    // Auto/detect sentinel (VICE CARTRIDGE_CRT == 0).
    if matches!(t.as_str(), "crt" | "auto" | "0") {
        return Ok(CartType::Auto);
    }
    // Numeric VICE id (positive = also the .crt header type; negatives = the
    // VICE-internal generic families).
    if let Ok(id) = t.parse::<i32>() {
        let mt = match id {
            -3 => MapperType::Normal8k,   // CARTRIDGE_GENERIC_8KB
            -2 => MapperType::Normal16k,  // CARTRIDGE_GENERIC_16KB
            -6 => MapperType::Ultimax,    // CARTRIDGE_ULTIMAX
            1 => MapperType::ActionReplay,
            5 => MapperType::Ocean,
            19 => MapperType::MagicDesk,
            32 => MapperType::EasyFlash,
            60 => MapperType::Gmod2,
            85 => MapperType::MagicDesk16,
            86 => MapperType::MegaByter,
            88 => MapperType::C64MegaCart, // shared unofficial id
            89 => MapperType::TwoMegabyter, // shared unofficial id
            90 => MapperType::EasyFlash3,  // shared unofficial id
            91 => MapperType::Gmod4,       // shared unofficial id
            _ => return Err(CrtError::UnknownCartType(s.to_string())),
        };
        return Ok(CartType::Forced(mt));
    }
    // Mnemonic (LLM-friendly).
    let mt = match t.as_str() {
        "ef" | "easyflash" => MapperType::EasyFlash,
        "efxl" | "easyflashxl" => MapperType::EasyFlashXl,
        "ef3" | "easyflash3" => MapperType::EasyFlash3,
        "gmod2" => MapperType::Gmod2,
        "gmod4" => MapperType::Gmod4,
        "gmod4-rev1" => MapperType::Gmod4Rev1,
        "megabyter" | "mb" => MapperType::MegaByter,
        "twomegabyter" | "tmb" => MapperType::TwoMegabyter,
        "c64megacart" | "c64mc" => MapperType::C64MegaCart,
        "magicdesk" | "md" => MapperType::MagicDesk,
        "md16" | "magicdesk16" => MapperType::MagicDesk16,
        "ocean" => MapperType::Ocean,
        "ar" | "actionreplay" | "action-replay" | "action_replay" => MapperType::ActionReplay,
        "8k" | "generic8k" => MapperType::Normal8k,
        "16k" | "generic16k" => MapperType::Normal16k,
        "ultimax" => MapperType::Ultimax,
        _ => return Err(CrtError::UnknownCartType(s.to_string())),
    };
    Ok(CartType::Forced(mt))
}

/// The name of a cartridge type that [`resolve_cart_type`] reads back. `None` for what has no
/// name to attach by: a self-configuring cartridge that has not found its type yet.
pub fn cart_type_name(ty: MapperType) -> Option<&'static str> {
    Some(match ty {
        MapperType::EasyFlash => "easyflash",
        MapperType::EasyFlashXl => "easyflashxl",
        MapperType::EasyFlash3 => "easyflash3",
        MapperType::Gmod2 => "gmod2",
        MapperType::Gmod4 => "gmod4",
        MapperType::Gmod4Rev1 => "gmod4-rev1",
        MapperType::MegaByter => "megabyter",
        MapperType::TwoMegabyter => "twomegabyter",
        MapperType::C64MegaCart => "c64megacart",
        MapperType::MagicDesk => "magicdesk",
        MapperType::MagicDesk16 => "magicdesk16",
        MapperType::Ocean => "ocean",
        MapperType::ActionReplay => "action-replay",
        MapperType::Normal8k => "8k",
        MapperType::Normal16k => "16k",
        MapperType::Ultimax => "ultimax",
        _ => return None,
    })
}

/// §790.3 (S1) — STRUCTURAL-ONLY first-cut type detect for a raw `.bin` attached
/// with `CartType::Auto`. This slice only settles the unambiguous structural cases;
/// the genuinely ambiguous flash carts are left to the caller's explicit
/// `--cart-type` (or, later, the Spec 790 S2 runtime self-configuring harness).
///
/// 1. EAPI signature `65 61 70 69` ("eapi") at bank-0 ROMH `$1800` (= file offset
///    `$3800` under the 16K-interleaved EasyFlash layout) → EasyFlash.
/// 2. CBM80 autostart signature (`C3 C2 CD 38 30`) at ROML `$8004` (= file offset
///    `$0004`) on a single-bank image → generic 8K (`$2000`) / 16K (`$4000`).
/// 3. A 16K image with no CBM80 whose reset vector (`$3FFC/$3FFD`, i.e. ROMH
///    `$1FFC/$1FFD`) points into `$E000-$FFFF` → ultimax.
/// Anything else → `BinTypeAmbiguous`.
pub fn detect_bin_type(data: &[u8]) -> Result<MapperType, CrtError> {
    // 1. EasyFlash EAPI at bank-0 ROMH $1800 (16K-interleaved: file offset $3800).
    if data.len() >= 0x3804 && &data[0x3800..0x3804] == b"eapi" {
        return Ok(MapperType::EasyFlash);
    }
    // 2. CBM80 autostart signature at ROML $8004.
    const CBM80: [u8; 5] = [0xc3, 0xc2, 0xcd, 0x38, 0x30];
    let has_cbm80 = data.len() >= 9 && data[4..9] == CBM80;
    if has_cbm80 {
        match data.len() {
            0x2000 => return Ok(MapperType::Normal8k),
            0x4000 => return Ok(MapperType::Normal16k),
            _ => {} // CBM80 but a multi-bank/odd size ⇒ not confidently generic.
        }
    }
    // 3. Ultimax: a 16K image, no low CBM80, reset vector into $E000-$FFFF.
    if data.len() == 0x4000 && !has_cbm80 {
        let reset = (data[0x3ffc] as u16) | ((data[0x3ffd] as u16) << 8);
        if (0xe000..=0xffff).contains(&reset) {
            return Ok(MapperType::Ultimax);
        }
    }
    Err(CrtError::BinTypeAmbiguous)
}

// ══════════════════════════════════════════════════════════════════════════════
// Spec 790 S2 — runtime self-configuring cart harness
//
// A raw multi-bank flash `.bin` carries no reliable STATIC type marker (S1's
// `detect_bin_type` returns `BinTypeAmbiguous` for it). Instead of erroring, the
// `Auto` path attaches this harness: it boots the image as a generic $DE00-banked
// 8K-game cart, then WATCHES the register accesses the loader makes and LOCKS the
// concrete family in-place on the first type-specific access. The nice property
// (confirmed by observing two real flash dumps of the same title): the FIRST
// cart-register write a loader makes is already the discriminator —
//   * a C64MegaCart image writes its $DF00 control register first, and never $DE02;
//   * a Megabyter image writes its $DE02 mode register first, and never $DF00.
// So very little type-specific behaviour is needed before the lock, and the lock
// is unambiguous.
//
// Detection rules (SPECIFIC-FIRST — a specific discriminator always pre-empts the
// generic $DE00 fallback):
//   * $DF00-$DFFF write (IO2)          → C64MegaCart   (EF's $DF00 IO2-RAM is
//                                        guarded by the eapi cue → EasyFlash).
//   * $DE00-$DEFF write with bit1 set  → EasyFlash if the eapi signature is
//     ($DE02-family = mode register)     present, else Megabyter.
//   * $DE00-$DEFF read used as an       → GMOD2 (needs a prior EEPROM clocking
//     M93C86 EEPROM DO poll               pattern, so it never misfires on a plain
//                                         C64MegaCart high-bank number).
//   * only $DE00 banking for a long     → MagicDesk (Ocean if 512 KiB) — the
//     while, no specific access           residual $DE00-only family (fallback).
//
// On lock the harness re-parses the raw image with the concrete type's geometry
// (`load_cartridge_from_bin`), transfers the tracked bank-low, and delegates ALL
// subsequent read/write/peek/get_lines/state/writable calls to the concrete
// mapper; `mapper_type()` then returns the concrete type (never `SelfConfig`).
// ══════════════════════════════════════════════════════════════════════════════

/// The residual $DE00-only fallback fires after this many $DE00 bank-select writes
/// with NO specific discriminator ($DF00 / $DE02-family / EEPROM read) seen — the
/// cart is then behaviourally a Magic Desk / Ocean ($DE00-banked 8K game). The two
/// real flash families this harness targets (C64MegaCart, Megabyter) fire their
/// specific register on the FIRST cart access (observed ~1.8M cycles into boot,
/// before any $DE00 write), so this fallback is never reached for them; it is the
/// clean answer only for a genuinely $DE00-only image. Kept generous so a
/// late-banking specific cart still locks correctly on its eventual mode write.
pub const SELFCONFIG_MAGICDESK_FALLBACK_WRITES: u32 = 256;

/// Spec 790 S2 — the runtime self-configuring cart mapper. See the module banner
/// above. Holds the raw `.bin`, a generic AMD flash FSM over its ROML image, the
/// pre-lock banking state, and (once resolved) the concrete delegate mapper.
pub struct SelfConfigCartMapper {
    /// The raw linear `.bin` (re-parsed with the concrete geometry on lock).
    raw: Vec<u8>,
    name: String,
    // ── structural boot-config (just enough to BOOT before discriminators fire) ──
    /// eapi OR a 16K reset-vector into $E000-$FFFF → boot ultimax; else 8K game.
    boot_ultimax: bool,
    /// The EAPI signature is present at bank-0 ROMH $1800 — the EasyFlash tiebreak.
    eapi_present: bool,
    // ── pre-lock generic banking ──
    /// ROML bank low byte = the last $DE00-family ($DExx, bit1 clear) write value.
    bank_low: u16,
    /// The last $DE00-family write value (the GMOD2 EEPROM CS/CLK/DI line state).
    last_de00_write: u8,
    /// Count of GMOD2-shaped EEPROM clock edges (CS held, CLK bit toggling) — the
    /// GMOD2 read discriminator requires ≥2 so it can never trip on a C64MegaCart
    /// high-bank number write followed by an incidental read.
    eeprom_clock_edges: u32,
    /// $DE00-family bank-select write count (the Magic Desk / Ocean fallback timer).
    de00_write_count: u32,
    /// A generic AMD flash serving ROML reads; the concrete mapper owns the flash
    /// post-lock (flash programming only ever happens in ultimax = post-lock).
    flash: Flash040,
    // ── lock ──
    /// The concrete mapper once the type is locked; None while still detecting.
    resolved: Option<Box<dyn CartMapper>>,
    /// The locked concrete type (mirrors `resolved`), for `mapper_type()`.
    resolved_type: Option<MapperType>,
}

impl Clone for SelfConfigCartMapper {
    fn clone(&self) -> Self {
        SelfConfigCartMapper {
            raw: self.raw.clone(),
            name: self.name.clone(),
            boot_ultimax: self.boot_ultimax,
            eapi_present: self.eapi_present,
            bank_low: self.bank_low,
            last_de00_write: self.last_de00_write,
            eeprom_clock_edges: self.eeprom_clock_edges,
            de00_write_count: self.de00_write_count,
            flash: self.flash.clone(),
            // Box<dyn CartMapper> clones via clone_box (the blanket impl above).
            resolved: self.resolved.clone(),
            resolved_type: self.resolved_type,
        }
    }
}

/// Compute the minimal structural boot-config from the raw bytes: enough to BOOT
/// the image correctly (right GAME/EXROM) before the runtime discriminators fire.
fn selfconfig_boot_config(raw: &[u8]) -> (bool /*ultimax*/, bool /*eapi*/) {
    // eapi at bank-0 ROMH $1800 (16K-interleaved file offset $3800) → EasyFlash,
    // which boots ultimax.
    let eapi = raw.len() >= 0x3804 && &raw[0x3800..0x3804] == b"eapi";
    if eapi {
        return (true, true);
    }
    // A 16K image with no CBM80 whose reset vector ($3FFC/$3FFD) points into
    // $E000-$FFFF → ultimax (the machine reboots into the cart ROMH).
    if raw.len() == 0x4000 {
        let reset = (raw[0x3ffc] as u16) | ((raw[0x3ffd] as u16) << 8);
        if (0xe000..=0xffff).contains(&reset) {
            return (true, false);
        }
    }
    // else boot the common banked-flash config: 8K game (EXROM low, GAME high), so
    // bank-0 ROML is at $8000 and its CBM80 autostart triggers the loader.
    (false, false)
}

impl SelfConfigCartMapper {
    /// Construct the harness for a raw `.bin` (its concrete type is unknown until
    /// the loader runs and touches a type-specific register).
    pub fn new(raw: &[u8], name: &str) -> Self {
        let (boot_ultimax, eapi_present) = selfconfig_boot_config(raw);
        SelfConfigCartMapper {
            raw: raw.to_vec(),
            name: name.to_string(),
            boot_ultimax,
            eapi_present,
            bank_low: 0,
            last_de00_write: 0,
            eeprom_clock_edges: 0,
            de00_write_count: 0,
            // A generic 2 MiB AM29F-class row covers every candidate image; the row
            // is only load-bearing post-lock (autoselect/program), which the
            // concrete mapper owns, so pre-lock it just serves ROML array reads.
            flash: Flash040::new(raw.to_vec(), "self-config", FLASH040_160),
            resolved: None,
            resolved_type: None,
        }
    }

    /// Whether a concrete family has been locked.
    #[inline]
    pub fn is_resolved(&self) -> bool {
        self.resolved.is_some()
    }

    /// The pre-lock boot EXROM/GAME lines from the structural boot-config.
    #[inline]
    fn boot_lines(&self) -> CartLines {
        if self.boot_ultimax {
            CartLines { exrom: 1, game: 0 } // ultimax (eapi / reset-vector cart)
        } else {
            CartLines { exrom: 0, game: 1 } // 8K game (bank-0 ROML autostart)
        }
    }

    /// The linear ROML flash offset for `address` in the current pre-lock bank.
    #[inline]
    fn roml_offset(&self, address: u16) -> u32 {
        ((self.bank_low as u32) << 13) | ((address & 0x1fff) as u32)
    }

    /// Lock the concrete family: re-parse the raw image with `t`'s geometry, build
    /// the concrete mapper, and transfer the tracked bank-low into it (via a $DE00
    /// bank-select write — every candidate maps a $DE00 write to its bank register).
    /// The TRIGGERING register write is re-applied by the caller after this returns.
    fn lock(&mut self, t: MapperType, bank_info: &BankInfo, clk: u64) {
        if self.resolved.is_some() {
            return;
        }
        // Geometry mismatch (e.g. size exceeds the concrete family's capacity) keeps
        // the harness detecting generically (mapper_type stays SelfConfig) rather than
        // attaching a wrong-geometry mapper — practically unreachable for the families
        // this harness locks.
        if let Ok((_img, mut mapper)) = load_cartridge_from_bin(&self.raw, &self.name, t) {
            if self.bank_low != 0 {
                mapper.write(0xde00, self.bank_low as u8, bank_info, clk);
            }
            self.resolved = Some(mapper);
            self.resolved_type = Some(t);
        }
    }
}

impl CartMapper for SelfConfigCartMapper {
    /// Delegates to the locked family. Until a register write locks one, the image is
    /// not yet interpreted as banks, so there is nothing to address.
    fn overlay_bank_write(&mut self, space: &str, bank: u16, addr: u16, byte: u8) -> Result<(), String> {
        match self.resolved.as_mut() {
            Some(m) => m.overlay_bank_write(space, bank, addr, byte),
            None => Err(SELFCONFIG_OVERLAY_UNLOCKED.into()),
        }
    }
    fn overlay_bank_read(&self, space: &str, bank: u16, addr: u16) -> Result<u8, String> {
        match self.resolved.as_ref() {
            Some(m) => m.overlay_bank_read(space, bank, addr),
            None => Err(SELFCONFIG_OVERLAY_UNLOCKED.into()),
        }
    }
    fn mapper_type(&self) -> MapperType {
        self.resolved_type.unwrap_or(MapperType::SelfConfig)
    }

    fn get_lines(&self) -> CartLines {
        match &self.resolved {
            Some(m) => m.get_lines(),
            None => self.boot_lines(),
        }
    }

    fn read(&mut self, address: u16, bank_info: &BankInfo, clk: u64) -> Option<u8> {
        if let Some(m) = self.resolved.as_mut() {
            return m.read(address, bank_info, clk);
        }
        // ── pre-lock generic read ──
        if (0xde00..=0xdeff).contains(&address) {
            // A meaningful IO1 read is GMOD2's M93C86 DO poll — but only once we've
            // seen the EEPROM being clocked (CS held while CLK toggles), so an
            // incidental read on a $DE00-banked cart can't trip it.
            if self.eeprom_clock_edges >= 2 && (self.last_de00_write & 0x40) != 0 {
                self.lock(MapperType::Gmod2, bank_info, clk);
                if let Some(m) = self.resolved.as_mut() {
                    return m.read(address, bank_info, clk);
                }
            }
            return None; // open bus (no cart IO1 read pre-lock)
        }
        if (0xdf00..=0xdfff).contains(&address) {
            return None; // IO2 read → open bus pre-lock
        }
        if (0x8000..=0x9fff).contains(&address) {
            return Some(self.flash.read(self.roml_offset(address), clk));
        }
        // ROMH windows only for an ultimax boot (best-effort ROML-bank serving; the
        // interleaved-EF case is caught structurally before the harness).
        if self.boot_ultimax
            && ((0xa000..=0xbfff).contains(&address) || (0xe000..=0xffff).contains(&address))
        {
            return Some(self.flash.read(self.roml_offset(address), clk));
        }
        None
    }

    fn peek(&self, address: u16, bank_info: &BankInfo) -> Option<u8> {
        if let Some(m) = self.resolved.as_ref() {
            return m.peek(address, bank_info);
        }
        if (0x8000..=0x9fff).contains(&address) {
            return Some(self.flash.peek(self.roml_offset(address)));
        }
        if self.boot_ultimax
            && ((0xa000..=0xbfff).contains(&address) || (0xe000..=0xffff).contains(&address))
        {
            return Some(self.flash.peek(self.roml_offset(address)));
        }
        None
    }

    fn write(&mut self, address: u16, value: u8, bank_info: &BankInfo, clk: u64) -> bool {
        if let Some(m) = self.resolved.as_mut() {
            return m.write(address, value, bank_info, clk);
        }
        // ── pre-lock discriminator watch (SPECIFIC-FIRST) ──
        // IO2 ($DF00) write → C64MegaCart control register (unless eapi ⇒ EF IO2-RAM).
        if (0xdf00..=0xdfff).contains(&address) {
            let t = if self.eapi_present {
                MapperType::EasyFlash
            } else {
                MapperType::C64MegaCart
            };
            self.lock(t, bank_info, clk);
            if let Some(m) = self.resolved.as_mut() {
                return m.write(address, value, bank_info, clk);
            }
            return true;
        }
        if (0xde00..=0xdeff).contains(&address) {
            // $DExx with bit1 set = the EasyFlash / Megabyter MODE register.
            if address & 2 != 0 {
                let t = if self.eapi_present {
                    MapperType::EasyFlash
                } else {
                    MapperType::MegaByter
                };
                self.lock(t, bank_info, clk);
                if let Some(m) = self.resolved.as_mut() {
                    return m.write(address, value, bank_info, clk);
                }
                return true;
            }
            // $DExx bit1 clear = the generic ROML bank-low select (every candidate).
            // Track the GMOD2 EEPROM clocking pattern: CS (bit6) held while the CLK
            // (bit5) bit toggles between successive writes.
            if (value & 0x40) != 0 && (self.last_de00_write & 0x40) != 0 && ((value ^ self.last_de00_write) & 0x20) != 0 {
                self.eeprom_clock_edges = self.eeprom_clock_edges.saturating_add(1);
            }
            self.last_de00_write = value;
            self.bank_low = value as u16;
            self.de00_write_count = self.de00_write_count.saturating_add(1);
            // Residual $DE00-only fallback → Magic Desk (Ocean if 512 KiB).
            if self.de00_write_count >= SELFCONFIG_MAGICDESK_FALLBACK_WRITES {
                let t = if self.raw.len() == 0x80000 {
                    MapperType::Ocean
                } else {
                    MapperType::MagicDesk
                };
                self.lock(t, bank_info, clk);
                if let Some(m) = self.resolved.as_mut() {
                    return m.write(address, value, bank_info, clk);
                }
            }
            return true;
        }
        // ROML/ROMH writes: program the flash only in an ultimax boot (faithful to
        // "flash program only in ultimax"); else non-consumed (falls to RAM).
        if self.boot_ultimax
            && ((0x8000..=0x9fff).contains(&address) || (0xe000..=0xffff).contains(&address))
        {
            self.flash.store(self.roml_offset(address), value, clk);
            return true;
        }
        false
    }

    fn reset(&mut self) {
        if let Some(m) = self.resolved.as_mut() {
            m.reset();
            return;
        }
        // Pre-lock reset → boot config: bank 0, cleared detection counters. The
        // pre-lock flash array is never programmed (programming is post-lock in
        // ultimax), so it needs no re-init.
        self.bank_low = 0;
        self.last_de00_write = 0;
        self.eeprom_clock_edges = 0;
        self.de00_write_count = 0;
    }

    /// Post-lock the concrete family answers; pre-lock the generic $DE00-family
    /// bank latch is the best available truth (the harness serves every window
    /// out of the ROML image at that bank).
    fn active_bank(&self, addr: u16) -> u16 {
        match self.resolved.as_ref() {
            Some(m) => m.active_bank(addr),
            None => self.bank_low,
        }
    }

    fn get_state(&self) -> CartState {
        match &self.resolved {
            Some(m) => m.get_state(),
            None => CartState { current_bank: self.bank_low, control_register: None, flash: None, freezer: None },
        }
    }

    fn set_state(&mut self, state: CartState) {
        match self.resolved.as_mut() {
            Some(m) => m.set_state(state),
            None => self.bank_low = state.current_bank & 0xff,
        }
    }

    fn clone_box(&self) -> Box<dyn CartMapper> {
        Box::new(self.clone())
    }

    // ── writable tier: delegate to the concrete mapper once locked ──
    fn is_writable_dirty(&self) -> bool {
        self.resolved.as_ref().map(|m| m.is_writable_dirty()).unwrap_or(false)
    }
    fn writable_generation(&self) -> u64 {
        self.resolved.as_ref().map(|m| m.writable_generation()).unwrap_or(0)
    }
    fn persists_writable_state(&self) -> bool {
        self.resolved.as_ref().map(|m| m.persists_writable_state()).unwrap_or(false)
    }
    fn writable_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        self.resolved.as_mut().and_then(|m| m.writable_image(clk))
    }
    fn set_writable_image(&mut self, bytes: &[u8]) {
        if let Some(m) = self.resolved.as_mut() {
            m.set_writable_image(bytes);
        }
    }
    fn crt_image(&mut self, clk: u64) -> Option<Vec<u8>> {
        self.resolved.as_mut().and_then(|m| m.crt_image(clk))
    }
}

const SELFCONFIG_OVERLAY_UNLOCKED: &str =
    "banked overlay refused: the self-configuring cartridge has not locked a mapper family yet";

/// Spec 790 S2 — build the self-configuring harness for a raw `.bin` whose type S1
/// could not settle. Returns a `SelfConfig`-typed image record (raw bytes + name,
/// 8K-game boot lines) alongside the harness. The concrete type is resolved at
/// runtime (query `mapper_type()` after the loader banks).
pub fn load_self_config_from_bin(
    data: &[u8],
    name: &str,
) -> Result<(ParsedCartridgeImage, Box<dyn CartMapper>), CrtError> {
    let image = ParsedCartridgeImage {
        name: name.to_string(),
        mapper_type: MapperType::SelfConfig,
        exrom: 0,
        game: 1, // 8K-game boot default; the harness's get_lines() is authoritative
        banks: BTreeMap::new(),
        profiles: std::collections::BTreeSet::new(),
        raw_bytes: data.to_vec(),
    };
    let mapper: Box<dyn CartMapper> = Box::new(SelfConfigCartMapper::new(data, name));
    Ok((image, mapper))
}

#[cfg(test)]
mod overlay795_tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn image(mapper_type: MapperType, bank_fills: &[(u16, u8)]) -> ParsedCartridgeImage {
        let mut banks: BTreeMap<u16, CrtBank> = BTreeMap::new();
        for &(bank, fill) in bank_fills {
            let mut b = CrtBank::default();
            b.roml = Some([fill; 0x2000]);
            banks.insert(bank, b);
        }
        ParsedCartridgeImage {
            name: "test".into(),
            mapper_type,
            exrom: 0,
            game: 1,
            banks,
            profiles: BTreeSet::new(),
            raw_bytes: Vec::new(),
        }
    }

    #[test]
    fn ef_overlay_write_read_and_bank_isolation() {
        let img = image(MapperType::EasyFlash, &[(0, 0x00), (3, 0xaa)]);
        let mut ef = EasyFlashMapper::new(&img);
        // bank 3 roml $8010 starts as its fill (0xaa).
        assert_eq!(ef.overlay_bank_read("roml", 3, 0x8010).unwrap(), 0xaa);
        ef.overlay_bank_write("roml", 3, 0x8010, 0x42).unwrap();
        assert_eq!(ef.overlay_bank_read("roml", 3, 0x8010).unwrap(), 0x42);
        // bank 0 at the same window offset is untouched (isolation): bank-0 fill 0x00.
        assert_eq!(ef.overlay_bank_read("roml", 0, 0x8010).unwrap(), 0x00);
    }

    #[test]
    fn ef_overlay_rejects_bad_space_and_addr() {
        let img = image(MapperType::EasyFlash, &[(0, 0x00)]);
        let mut ef = EasyFlashMapper::new(&img);
        assert!(ef.overlay_bank_write("bogus", 0, 0x8000, 1).is_err());
        // $A000 is not in the roml window.
        assert!(ef.overlay_bank_write("roml", 0, 0xa000, 1).is_err());
    }

    #[test]
    fn normal_mapper_overlay_is_a_banked_image_patch() {
        let img = image(MapperType::Normal8k, &[(0, 0x00)]);
        let mut nm = NormalMapper::new(&img);
        nm.overlay_bank_write("roml", 0, 0x8000, 1).unwrap();
        assert_eq!(nm.overlay_bank_read("roml", 0, 0x8000).unwrap(), 1);
        assert!(nm.overlay_bank_write("roml", 1, 0x8000, 1).is_err());
    }

    fn dummy_bank_info() -> BankInfo {
        BankInfo {
            cpu_port_direction: 0x2f,
            cpu_port_value: 0x37,
            basic_visible: false,
            kernal_visible: false,
            io_visible: true,
            char_visible: false,
            cartridge_attached: true,
            cartridge_exrom: Some(0),
            cartridge_game: Some(1),
            phi1: 0xff,
            ram_under: 0,
        }
    }

    #[test]
    fn ef_overlay_is_served_by_cpu_read() {
        let img = image(MapperType::EasyFlash, &[(0, 0x00), (3, 0xaa)]);
        let mut ef = EasyFlashMapper::new(&img);
        let bi = dummy_bank_info();
        // Overlay into bank 3, select bank 3, read via the mapper read path (what the
        // CPU fetches at $8010) → sees the overlay 0x42, not the original 0xaa.
        ef.overlay_bank_write("roml", 3, 0x8010, 0x42).unwrap();
        ef.write(0xde00, 3, &bi, 0); // EF bank select → current_bank = 3
        assert_eq!(ef.read(0x8010, &bi, 0), Some(0x42));
        // Select bank 0 → the overlay is not visible (read-path bank isolation).
        ef.write(0xde00, 0, &bi, 0);
        assert_eq!(ef.read(0x8010, &bi, 0), Some(0x00));
    }
}

#[cfg(test)]
mod cart_read_set_785_tests {
    //! Spec 785 C1 — the read-set's residency semantics. The real-cartridge proof
    //! lives in `tests/cart_read_set.rs`; these pin the shape.
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn image(mapper_type: MapperType, banks_lo: &[(u16, u8)]) -> ParsedCartridgeImage {
        let mut banks: BTreeMap<u16, CrtBank> = BTreeMap::new();
        for &(bank, fill) in banks_lo {
            let mut b = CrtBank::default();
            b.roml = Some([fill; 0x2000]);
            b.romh_a000 = Some([fill ^ 0xff; 0x2000]);
            banks.insert(bank, b);
        }
        ParsedCartridgeImage {
            name: "test".into(),
            mapper_type,
            exrom: 0,
            game: 0,
            banks,
            profiles: BTreeSet::new(),
            raw_bytes: Vec::new(),
        }
    }

    #[test]
    fn slot_is_the_rom_window_and_io_is_not_one() {
        assert_eq!(CartSlot::for_address(0x8000), Some(CartSlot::Roml));
        assert_eq!(CartSlot::for_address(0x9fff), Some(CartSlot::Roml));
        assert_eq!(CartSlot::for_address(0xa000), Some(CartSlot::Romh));
        assert_eq!(CartSlot::for_address(0xe000), Some(CartSlot::Romh));
        // IO1/IO2 reaches the mapper too (EasyFlash IO2 RAM, GMOD2 EEPROM), but it
        // is never cart ROM payload.
        assert_eq!(CartSlot::for_address(0xde00), None);
        assert_eq!(CartSlot::for_address(0xdf80), None);
        assert_eq!(CartSlot::for_address(0x1000), None);
    }

    // The AC in one test: read bank 3, switch to 7, read, switch back to 3, read
    // ⇒ THREE records, not two.
    #[test]
    fn bank_switch_and_back_yields_three_records() {
        let mut rs = CartReadSet::default();
        rs.on_read(CartSlot::Roml, 3, 0x0000, 100);
        rs.on_read(CartSlot::Roml, 3, 0x0001, 101);
        rs.on_read(CartSlot::Roml, 7, 0x0100, 200);
        rs.on_read(CartSlot::Roml, 3, 0x0002, 300);
        let recs = rs.drain();
        assert_eq!(recs.len(), 3, "bank 3 → 7 → 3 is three residencies");
        assert_eq!((recs[0].bank, recs[0].bytes, recs[0].cycle), (3, 2, 100));
        assert_eq!((recs[1].bank, recs[1].bytes, recs[1].cycle), (7, 1, 200));
        assert_eq!((recs[2].bank, recs[2].bytes, recs[2].cycle), (3, 1, 300));
        // Drained empty.
        assert!(rs.drain().is_empty());
        assert!(rs.is_empty());
    }

    #[test]
    fn offsets_are_the_touched_range_and_bytes_count_every_read() {
        let mut rs = CartReadSet::default();
        for off in [0x1000u16, 0x0040, 0x1fff, 0x0040] {
            rs.on_read(CartSlot::Roml, 1, off, 10);
        }
        let recs = rs.drain();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].off_lo, 0x0040);
        assert_eq!(recs[0].off_hi, 0x1fff);
        assert_eq!(recs[0].bytes, 4, "a re-read counts again (bytes, not distinct addrs)");
        assert_eq!(recs[0].slot, CartSlot::Roml as u8);
    }

    // Interleaved ROML/ROMH reads inside one bank must NOT ping-pong: one live
    // residency per slot.
    #[test]
    fn slots_have_independent_residencies() {
        let mut rs = CartReadSet::default();
        for i in 0..4u16 {
            rs.on_read(CartSlot::Roml, 5, i, 10 + i as u64);
            rs.on_read(CartSlot::Romh, 5, 0x1000 + i, 10 + i as u64);
        }
        let recs = rs.drain();
        assert_eq!(recs.len(), 2, "one record per slot, not eight");
        let roml = recs.iter().find(|r| r.slot == CartSlot::Roml as u8).unwrap();
        let romh = recs.iter().find(|r| r.slot == CartSlot::Romh as u8).unwrap();
        assert_eq!((roml.bytes, roml.off_lo, roml.off_hi), (4, 0x0000, 0x0003));
        assert_eq!((romh.bytes, romh.off_lo, romh.off_hi), (4, 0x1000, 0x1003));
        // A ROMH bank switch closes ONLY the ROMH residency.
        rs.on_read(CartSlot::Roml, 5, 0, 100);
        rs.on_read(CartSlot::Romh, 6, 0, 101);
        rs.on_read(CartSlot::Romh, 6, 1, 102);
        assert_eq!(rs.drain().len(), 2);
    }

    // The tail residency is never lost: drain closes what is still live.
    #[test]
    fn drain_closes_the_live_residency() {
        let mut rs = CartReadSet::default();
        rs.on_read(CartSlot::Roml, 46, 0x0010, 999);
        let recs = rs.drain();
        assert_eq!(recs.len(), 1, "the last bank a title reads must still be reported");
        assert_eq!(recs[0].bank, 46);
        // Continuing after a drain re-opens a residency (records split, totals keep).
        rs.on_read(CartSlot::Roml, 46, 0x0011, 1000);
        assert_eq!(rs.drain()[0].bank, 46);
    }

    #[test]
    fn records_come_out_cycle_ordered() {
        let mut rs = CartReadSet::default();
        rs.on_read(CartSlot::Roml, 1, 0, 10); // long ROML residency, starts first
        rs.on_read(CartSlot::Romh, 2, 0, 20); // short ROMH residency
        rs.on_read(CartSlot::Romh, 3, 0, 30); // closes ROMH(2) before ROML(1) closes
        let recs = rs.drain();
        let cycles: Vec<u64> = recs.iter().map(|r| r.cycle).collect();
        assert_eq!(cycles, vec![10, 20, 30], "close order is not start order — sort by cycle");
    }

    #[test]
    fn arming_clears_live_residencies_too() {
        let mut rs = CartReadSet::default();
        rs.on_read(CartSlot::Roml, 9, 0, 1);
        rs.clear();
        assert!(rs.is_empty());
        assert!(rs.drain().is_empty());
    }

    // active_bank is a FIELD read, and each family answers for the window the way
    // its own read() resolves it.
    #[test]
    fn active_bank_per_family() {
        let bi = BankInfo {
            cpu_port_direction: 0x2f,
            cpu_port_value: 0x37,
            basic_visible: false,
            kernal_visible: false,
            io_visible: true,
            char_visible: false,
            cartridge_attached: true,
            cartridge_exrom: Some(0),
            cartridge_game: Some(0),
            phi1: 0xff,
            ram_under: 0,
        };

        // EasyFlash: ONE $DE00 register, both windows.
        let img = image(MapperType::EasyFlash, &[(0, 0x11), (5, 0x55)]);
        let mut ef = EasyFlashMapper::new(&img);
        assert_eq!(ef.active_bank(0x8000), 0);
        ef.write(0xde00, 5, &bi, 0);
        assert_eq!(ef.active_bank(0x8000), 5);
        assert_eq!(ef.active_bank(0xa000), 5, "hi flash follows the same bank register");
        assert_eq!(ef.active_bank(0xe000), 5, "ultimax ROMH is the same chip + bank");

        // MegaByter: the bank is register00, NOT a `current_bank` field, and the
        // register is $DE00 with A1 CLEAR ($DE02 is the mode register).
        let img = image(MapperType::MegaByter, &[(0, 0x11), (0x42, 0x22)]);
        let mut mb = MegabyterMapper::new(&img);
        assert_eq!(mb.active_bank(0x8000), 0);
        mb.write(0xde02, 0x01, &bi, 0); // mode register — NOT the bank
        assert_eq!(mb.active_bank(0x8000), 0, "$DE02 is the mode register, not the bank");
        mb.write(0xde00, 0x42, &bi, 0);
        assert_eq!(mb.active_bank(0x8000), 0x42);
        // ...and reading it must not have cost a flash clone.
        assert_eq!(mb.active_bank(0x8000), 0x42);
    }
}
