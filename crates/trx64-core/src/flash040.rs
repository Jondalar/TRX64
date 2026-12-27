//! flash040.rs — STRICT 1:1 port of the (AM)29F0[14]0(B) flash command state
//! machine. Source of truth (port VERBATIM, `ts:`/`vice:` line tags):
//!
//!   C64ReverseEngineeringMCP/src/runtime/headless/cartridge.ts
//!     Flash040Type rows (ts:537-580), Flash040StateName (ts:582-586),
//!     FLASH040_STATES (ts:588-592), class Flash040 (ts:594-818).
//!   cross-checked verbatim against VICE src/core/flash040core.c:
//!     flash_types[] (vice:70-107), flash_magic_1/2 (vice:111-119),
//!     flash_program_byte (vice:171-182), flash_write/erase_operation_status
//!     (vice:184-209), erase_alarm_handler (vice:213-259),
//!     flash040core_store_internal (vice:263-394), flash040core_read (vice:409+).
//!
//! The erase "alarm" is modelled LAZILY (no tick): `erase_alarm_clk` is the
//! absolute maincpu_clk at which the next erase step completes; it is applied on
//! the next flash access at-or-after that clk (visible behaviour identical to
//! VICE's alarm — software only observes the flash via reads, and each read
//! catches the alarm up). The live `clk` is passed into read()/store() by the
//! bus (the c64re TS wired a `()->clk` closure; the Rust port threads the value
//! through the call instead — the FullBus already has `self.clk` at every
//! access, so no stored closure is needed).

// Verbatim 1:1 port: the `& 0xff` / `(1 << x) & 0xff` masks document the VICE
// uint8_t semantics and are kept even where Rust's u8 makes them redundant.
#![allow(clippy::identity_op)]
#![allow(clippy::needless_range_loop)]
#![allow(clippy::collapsible_if)]
#![allow(clippy::collapsible_else_if)]

/// ts:537-543 / vice:51-67 — flash_types_s row. One of these parametrizes the
/// core so EasyFlash (TYPE_B), GMOD2 (TYPE_NORMAL), C64MegaCart (TYPE_160) and
/// MegaByter (MX29F800CB) and TwoMegabyter (MX29F016) share one faithful implementation.
#[derive(Clone, Copy)]
pub struct Flash040Type {
    pub manufacturer_id: u8,
    pub device_id: u8,
    pub device_id_addr: u32,
    pub size: u32,
    pub sector_mask: u32,
    pub sector_size: u32,
    pub sector_shift: u32,
    pub magic1_addr: u32,
    pub magic2_addr: u32,
    pub magic1_mask: u32,
    pub magic2_mask: u32,
    pub status_toggle_bits: u8,
    pub erase_sector_timeout_cycles: u64,
    pub erase_sector_cycles: u64,
    pub erase_chip_cycles: u64,
    /// Non-uniform sectors (bottom-boot parts): the size in bytes of each boot sector
    /// from the start of the array, then uniform `sector_size` sectors. Empty = a
    /// uniform part. The sizes need not be equal, but together they must fill whole
    /// `sector_size` sectors exactly.
    pub boot_sectors: &'static [u32],
    /// Non-uniform sectors of a top-boot part: the size in bytes of each boot sector up
    /// to the end of the array, in address order, after the uniform sectors. Empty = no
    /// boot sectors at the top. The same filling rule as `boot_sectors`.
    pub top_boot_sectors: &'static [u32],
    /// PHI2 cycles a byte program stays busy (reads return DQ7 complement + DQ6
    /// toggle meanwhile). 0 = the program completes at once, as the AMD rows model it.
    pub program_cycles: u64,
}

/// ts:545-551 / vice:71-77 — AM29F040 (FLASH040_TYPE_NORMAL) — GMOD2.
pub const FLASH040_NORMAL: Flash040Type = Flash040Type {
    manufacturer_id: 0x01,
    device_id: 0xa4,
    device_id_addr: 1,
    size: 0x80000,
    sector_mask: 0x70000,
    sector_size: 0x10000,
    sector_shift: 16,
    magic1_addr: 0x5555,
    magic2_addr: 0x2aaa,
    magic1_mask: 0x7fff,
    magic2_mask: 0x7fff,
    status_toggle_bits: 0x40,
    erase_sector_timeout_cycles: 80,
    erase_sector_cycles: 2_000_000,
    erase_chip_cycles: 14_000_000,
    boot_sectors: &[],
    top_boot_sectors: &[],
    program_cycles: 0,
};

/// ts:553-559 / vice:78-84 — AM29F040B (FLASH040_TYPE_B) — EasyFlash.
pub const FLASH040B: Flash040Type = Flash040Type {
    manufacturer_id: 0x01,
    device_id: 0xa4,
    device_id_addr: 1,
    size: 0x80000,
    sector_mask: 0x70000,
    sector_size: 0x10000,
    sector_shift: 16,
    magic1_addr: 0x555,
    magic2_addr: 0x2aa,
    magic1_mask: 0x7ff,
    magic2_mask: 0x7ff,
    status_toggle_bits: 0x40,
    erase_sector_timeout_cycles: 50,
    erase_sector_cycles: 1_000_000,
    erase_chip_cycles: 8_000_000,
    boot_sectors: &[],
    top_boot_sectors: &[],
    program_cycles: 0,
};

/// EasyFlash XL (TRX64 cart type 232) — an AM29F040B widened to 2 MB per chip.
///
/// Internal development vehicle for 4 MB CRT simulation — not a real part. The XL
/// mapper is an EasyFlash with a wider bank register, so its chips hold 256 banks
/// of 8 KB instead of 64. Everything the chip reports about itself is left as the
/// B type reports it, so EAPI and hand-written flash routines behave unchanged.
///
/// The sector decode has to move with the size. `sector_mask: 0x70000` is three
/// bits: eight 64 KB sectors, 512 KB. On a 2 MB array that drops every address
/// bit above A18, so an erase in bank 200 lands on bank 8's sector. Five bits
/// (`0x1f0000`) give the 32 sectors a 2 MB part has.
pub const FLASH040B_XL: Flash040Type = Flash040Type {
    manufacturer_id: 0x01,
    device_id: 0xa4,
    device_id_addr: 1,
    size: 0x200000,
    sector_mask: 0x1f0000,
    sector_size: 0x10000,
    sector_shift: 16,
    magic1_addr: 0x555,
    magic2_addr: 0x2aa,
    magic1_mask: 0x7ff,
    magic2_mask: 0x7ff,
    status_toggle_bits: 0x40,
    erase_sector_timeout_cycles: 50,
    erase_sector_cycles: 1_000_000,
    erase_chip_cycles: 8_000_000,
    boot_sectors: &[],
    top_boot_sectors: &[],
    program_cycles: 0,
};

/// MX29F016 (Macronix, 2 MiB, uniform 32 x 64 KiB sectors) — the Protovision
/// TwoMegabyter. Manufacturer $C2, device $AD. Unlock cycles $555/$2AA compared on
/// their low 11 bits, so the bank in the upper address bits does not matter. The AMD
/// command state machine is the same as every other row here; program completes at
/// once.
pub const FLASH_MX29F016: Flash040Type = Flash040Type {
    manufacturer_id: 0xc2,
    device_id: 0xad,
    device_id_addr: 1,
    size: 0x200000,
    sector_mask: 0x1f0000,
    sector_size: 0x10000,
    sector_shift: 16,
    magic1_addr: 0x555,
    magic2_addr: 0x2aa,
    magic1_mask: 0x7ff,
    magic2_mask: 0x7ff,
    status_toggle_bits: 0x40,
    erase_sector_timeout_cycles: 50,
    erase_sector_cycles: 1_000_000,
    erase_chip_cycles: 8_000_000,
    boot_sectors: &[],
    top_boot_sectors: &[],
    program_cycles: 0,
};

/// ts:563-569 — M29F160FT (FLASH040_TYPE_160, martinpiper fork) — C64MegaCart.
/// 2MB, device id 0xd2 at addr 2, magic 0xaaa/0x555 mask 0xfff.
/// Sectors: the Micron M29FxxxFT/B data sheet (Rev. C 5/18), Figure 2, top boot (byte mode):
/// 31 blocks of 64K, then 32K at $1F0000, 8K at $1F8000, 8K at $1FA000, 16K at $1FC000.
pub const FLASH040_160: Flash040Type = Flash040Type {
    manufacturer_id: 0x01,
    device_id: 0xd2,
    device_id_addr: 2,
    size: 0x200000,
    sector_mask: 0x7f0000,
    sector_size: 0x10000,
    sector_shift: 16,
    magic1_addr: 0xaaa,
    magic2_addr: 0x555,
    magic1_mask: 0xfff,
    magic2_mask: 0xfff,
    status_toggle_bits: 0x40,
    erase_sector_timeout_cycles: 50,
    erase_sector_cycles: 1_000_000,
    erase_chip_cycles: 8_000_000,
    boot_sectors: &[],
    top_boot_sectors: &[0x8000, 0x2000, 0x2000, 0x4000],
    program_cycles: 0,
};

/// ts:574-580 — MX29F800CB (FLASH800_TYPE_CB) — MegaByter. The same AMD command
/// state machine as flash040core (identical states + `old & byte` program), just
/// a different device row. 1MB, mfg 0xc2 / dev 0x58, magic 0xaaa/0x555 mask 0xfff.
/// Sectors: the Macronix MX29F800CB "Bottom Boot Sector Address Table" (byte mode) has
/// SA0 16K, SA1 8K, SA2 8K, SA3 32K, then SA4-SA18 of 64K.
/// Device id at X02: the byte-mode address in the MX29F800C T/B command table (PM1493 rev. 1.3).
/// VICE flash800core.c has 1 here, which is the word-mode address.
pub const FLASH800_CB: Flash040Type = Flash040Type {
    manufacturer_id: 0xc2,
    device_id: 0x58,
    device_id_addr: 2,
    size: 0x100000,
    sector_mask: 0x0f0000,
    sector_size: 0x10000,
    sector_shift: 16,
    magic1_addr: 0xaaa,
    magic2_addr: 0x555,
    magic1_mask: 0xfff,
    magic2_mask: 0xfff,
    status_toggle_bits: 0x40,
    erase_sector_timeout_cycles: 40,
    erase_sector_cycles: 700_000,
    erase_chip_cycles: 8_000_000,
    boot_sectors: &[0x4000, 0x2000, 0x2000, 0x8000],
    top_boot_sectors: &[],
    program_cycles: 0,
};

/// MX29LV640EB (Macronix MX29LV640E T/B, bottom boot) — the EasyFlash 3's one 8 MB chip,
/// byte mode. Values are from the Macronix datasheet MX29LV640E T/B, P/N PM1328 REV. 1.7
/// (DEC. 27, 2011), https://www.macronix.com/Lists/Datasheet/Attachments/8514/
/// MX29LV640E%20T-B,%203V,%2064Mb,%20v1.7.pdf — not from the EF3 sources:
///   - commands (Table 3, byte mode): unlock `$AA`→`$AAA`, `$55`→`$555`, then the command
///     at `$AAA` (autoselect `$90`, program `$A0`, erase `$80`+`$AA`/`$55`, sector `$30`,
///     chip `$10`); autoselect byte mode reads `$C2` at X00 and `$CB` (bottom boot) at X02;
///   - sectors (Block Structure): eight 8 KB boot sectors, then 127 × 64 KB;
///   - "Erase and programming performance": byte program 9 us typ (300 us max), sector
///     erase 0.5 s typ (2 s max; rev 1.7 changed this from 0.7 s), chip erase 45 s typ
///     (65 s max). The typical values are used, at 1 MHz of PHI2 (1 us = 1 cycle);
///   - sector-erase time-out 50 us ("SECTOR ERASE");
///   - status (Automatic Programming / Chip Erase / Sector Erase tables): program in
///     progress Q7#, Q6 toggling, Q5 = 0; erase in progress Q7 = 0, Q6 toggling, Q3 = 0
///     during the time-out and 1 after. Q5 (exceed time limit) and Q2 are not modelled.
/// The unlock addresses are compared on their low 12 bits, as `FLASH040_160` does; the
/// datasheet table lists full addresses and whether the chip decodes the high ones in the
/// unlock cycles is not stated (the EAPI issues them at slot 0 / bank 0, which satisfies
/// both readings).
pub const FLASH_MX29LV640EB: Flash040Type = Flash040Type {
    manufacturer_id: 0xc2,
    device_id: 0xcb,
    device_id_addr: 2,
    size: 0x80_0000,
    sector_mask: 0x7f_0000,
    sector_size: 0x1_0000,
    sector_shift: 16,
    magic1_addr: 0xaaa,
    magic2_addr: 0x555,
    magic1_mask: 0xfff,
    magic2_mask: 0xfff,
    status_toggle_bits: 0x40,
    erase_sector_timeout_cycles: 50,
    erase_sector_cycles: 500_000,
    erase_chip_cycles: 45_000_000,
    boot_sectors: &[0x2000; 8],
    top_boot_sectors: &[],
    program_cycles: 9,
};

/// vice:flash040.h FLASH040_ERASE_MASK_SIZE (8 bytes = 64 sectors, which is what VICE's
/// parts have). The MX29LV640EB has 135 sectors, so the mask is 24 bytes here: the first
/// 8 stay the VICE-shaped `erase_mask`, the rest ride in `erase_mask_hi` in a snapshot.
const FLASH040_ERASE_MASK_SIZE: usize = 24;
const FLASH040_ERASE_MASK_LEGACY: usize = 8;

/// ts:582-592 — Flash040 state. Index order = VICE flash040_state_s enum (for
/// snapshot serialization parity).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FlashState {
    Read = 0,
    Magic1 = 1,
    Magic2 = 2,
    Autoselect = 3,
    ByteProgram = 4,
    ByteProgramError = 5,
    EraseMagic1 = 6,
    EraseMagic2 = 7,
    EraseSelect = 8,
    ChipErase = 9,
    SectorErase = 10,
    SectorEraseTimeout = 11,
    SectorEraseSuspend = 12,
    /// A byte program in flight on a part with `program_cycles` (the MX29LV640EB).
    ProgramBusy = 13,
}

impl FlashState {
    fn from_index(i: u8) -> FlashState {
        match i {
            0 => FlashState::Read,
            1 => FlashState::Magic1,
            2 => FlashState::Magic2,
            3 => FlashState::Autoselect,
            4 => FlashState::ByteProgram,
            5 => FlashState::ByteProgramError,
            6 => FlashState::EraseMagic1,
            7 => FlashState::EraseMagic2,
            8 => FlashState::EraseSelect,
            9 => FlashState::ChipErase,
            10 => FlashState::SectorErase,
            11 => FlashState::SectorEraseTimeout,
            12 => FlashState::SectorEraseSuspend,
            13 => FlashState::ProgramBusy,
            _ => FlashState::Read,
        }
    }
}

/// Persistable Flash040 continuation (= Flash040SnapState, types.ts:86-93). The
/// flash DATA is NOT here — it rides in the separate writable image — only the
/// command-FSM continuation + the pending erase-alarm clock.
#[derive(Clone, Copy)]
pub struct Flash040SnapState {
    pub state: u8,
    pub base_state: u8,
    pub program_byte: u8,
    pub last_read: u8,
    pub dirty: bool,
    pub erase_mask: [u8; FLASH040_ERASE_MASK_LEGACY],
    pub erase_alarm_clk: i64,
    /// Sectors 64..191 of the erase mask — only a part with more than 64 sectors uses them.
    pub erase_mask_hi: [u8; FLASH040_ERASE_MASK_SIZE - FLASH040_ERASE_MASK_LEGACY],
    /// DQ6 toggle phase of a program in flight.
    pub dq6: bool,
}

/// ts:594-818 / vice:flash040core.c — the AMD Am29F0[14]0(B) flash chip.
#[derive(Clone)]
pub struct Flash040 {
    /// The flash array. `pub` so the mapper can slice it for the writable image /
    /// CRT re-pack (= getData() with a catch_up first).
    pub data: Vec<u8>,
    label: &'static str,
    t: Flash040Type,
    state: FlashState,
    base_state: FlashState,
    program_byte: u8,
    last_read: u8,
    dirty: bool,
    generation: u64,
    erase_mask: [u8; FLASH040_ERASE_MASK_SIZE],
    /// Absolute maincpu_clk of the next erase step; -1 = unset (= alarm_unset).
    erase_alarm_clk: i64,
    /// DQ6 toggle phase while a program is busy (flips on every status read).
    dq6: bool,
}

impl Flash040 {
    /// ts:604 — constructor: `data` is the linear chip array, `t` the device row.
    pub fn new(data: Vec<u8>, label: &'static str, t: Flash040Type) -> Self {
        Flash040 {
            data,
            label,
            t,
            state: FlashState::Read,
            base_state: FlashState::Read,
            program_byte: 0,
            last_read: 0,
            dirty: false,
            generation: 0,
            erase_mask: [0; FLASH040_ERASE_MASK_SIZE],
            erase_alarm_clk: -1,
            dq6: false,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
    /// Monotonic mutation counter for an auto-persist debounce (ts:608-609).
    pub fn writable_generation(&self) -> u64 {
        self.generation
    }
    /// "operation active" status (command sequence / erase busy). Exposed for
    /// UI/debug (ts:610-612).
    pub fn is_busy(&self) -> bool {
        self.state != FlashState::Read
    }
    /// ts:621 — debug label:state string.
    pub fn mode(&self) -> String {
        format!("{}:{:?}", self.label, self.state)
    }

    /// ts:613-619 — apply any erase steps due at the live `clk`, then hand back
    /// the array (caller serializes post-alarm data, not stale lazy data).
    pub fn get_data(&mut self, clk: u64) -> &[u8] {
        self.catch_up_erase(clk as i64);
        &self.data
    }
    /// ts:620 — load a writable image back into the array (DATA only).
    pub fn load_data(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(self.data.len());
        self.data[..n].copy_from_slice(&bytes[..n]);
    }

    // ts:623-625 / vice:111-119,137-143 — address predicates.
    fn magic1(&self, addr: u32) -> bool {
        (addr & self.t.magic1_mask) == self.t.magic1_addr
    }
    fn magic2(&self, addr: u32) -> bool {
        (addr & self.t.magic2_mask) == self.t.magic2_addr
    }
    /// Address of the first top boot sector; the array size on a part without them.
    fn top_boot_start(&self) -> u32 {
        self.t.size - self.t.top_boot_sectors.iter().sum::<u32>()
    }
    /// Number of `sector_size` sectors between the bottom and the top boot sectors.
    fn uniform_sectors(&self) -> u32 {
        (self.top_boot_start() - self.t.boot_sectors.iter().sum::<u32>()) / self.t.sector_size
    }
    fn sector_num(&self, addr: u32) -> u32 {
        let mut end = 0;
        for (i, size) in self.t.boot_sectors.iter().enumerate() {
            end += size;
            if addr < end {
                return i as u32;
            }
        }
        // Uniform sectors follow the boot sectors, which fill whole uniform sectors.
        let first = self.t.boot_sectors.len() as u32;
        let top = self.top_boot_start();
        if addr >= top {
            let mut end = top;
            for (i, size) in self.t.top_boot_sectors.iter().enumerate() {
                end += size;
                if addr < end {
                    return first + self.uniform_sectors() + i as u32;
                }
            }
        }
        first + ((addr & self.t.sector_mask) >> self.t.sector_shift) - (end >> self.t.sector_shift)
    }

    /// ts:627-658 / vice:213-259 — erase_alarm_handler applied LAZILY for every
    /// elapsed step. Each step chains the next alarm off the FIRED alarm's
    /// scheduled clk (`fire_clk`), not the current clk, so the multi-step erase
    /// timeline matches VICE's real alarm exactly regardless of when a read
    /// happens to catch it up.
    fn catch_up_erase(&mut self, clk: i64) {
        let mut guard = 0;
        while self.erase_alarm_clk >= 0 && clk >= self.erase_alarm_clk && guard < 256 {
            guard += 1;
            let fire_clk = self.erase_alarm_clk;
            self.erase_alarm_clk = -1; // alarm_unset
            match self.state {
                FlashState::SectorEraseTimeout => {
                    self.erase_alarm_clk = fire_clk + self.t.erase_sector_cycles as i64;
                    self.state = FlashState::SectorErase;
                }
                FlashState::SectorErase => {
                    for i in 0..(8 * FLASH040_ERASE_MASK_SIZE) {
                        let j = i >> 3;
                        let m = (1u8 << (i & 7)) & 0xff;
                        if self.erase_mask[j] & m != 0 {
                            self.erase_sector(i as u32);
                            self.erase_mask[j] &= !m & 0xff;
                            break;
                        }
                    }
                    let mut any = 0u8;
                    for i in 0..FLASH040_ERASE_MASK_SIZE {
                        any |= self.erase_mask[i];
                    }
                    if any != 0 {
                        self.erase_alarm_clk = fire_clk + self.t.erase_sector_cycles as i64;
                    } else {
                        self.state = self.base_state;
                    }
                }
                FlashState::ChipErase => {
                    self.erase_chip();
                    self.state = self.base_state;
                }
                FlashState::ProgramBusy => {
                    self.state = self.base_state;
                }
                _ => {}
            }
        }
    }

    /// ts:665-667 — side-effect-free flash array byte. Ignores the command-state
    /// machine + erase busy status (no DQ6/DQ3/DQ7 toggling, no catch-up, no
    /// last_read mutation): just the stored array byte the CPU sees in plain READ.
    pub fn peek(&self, addr: u32) -> u8 {
        *self.data.get(addr as usize).unwrap_or(&0xff)
    }

    /// ts:669-703 / vice:409+ — read: the command-FSM-aware byte. Hot path: in
    /// READ state with no pending erase (the overwhelming common case — the CPU
    /// fetching code/data from flash) just index the array.
    pub fn read(&mut self, addr: u32, clk: u64) -> u8 {
        if self.state == FlashState::Read && self.erase_alarm_clk < 0 {
            self.last_read = *self.data.get(addr as usize).unwrap_or(&0xff);
            return self.last_read;
        }
        self.catch_up_erase(clk as i64);
        let v: u8 = match self.state {
            FlashState::Autoselect => {
                let a = addr & 0xff;
                if a == 0 {
                    self.t.manufacturer_id
                } else if a == self.t.device_id_addr {
                    self.t.device_id
                } else if a == 2 {
                    0
                } else {
                    *self.data.get(addr as usize).unwrap_or(&0xff)
                }
            }
            FlashState::ByteProgramError => self.write_operation_status(clk),
            FlashState::ProgramBusy => self.program_busy_status(),
            FlashState::SectorEraseSuspend
            | FlashState::ChipErase
            | FlashState::SectorErase
            | FlashState::SectorEraseTimeout => self.erase_operation_status(),
            // read + any in-command state (a read does NOT reset the state).
            _ => *self.data.get(addr as usize).unwrap_or(&0xff),
        };
        self.last_read = v & 0xff;
        self.last_read
    }

    /// ts:706-708 / vice:184-190 — DQ7 inverse-of-data, DQ6 toggle, DQ5 timeout.
    fn write_operation_status(&self, clk: u64) -> u8 {
        ((((self.program_byte ^ 0x80) as u32 & 0x80)
            | (((clk & 2) as u32) << 5)
            | 0x20)
            & 0xff) as u8
    }
    /// MX29LV640E datasheet, "Automatic Programming" status table: in progress =
    /// Q7# (complement of the programmed bit 7), Q6 toggling on each read, Q5 = 0.
    fn program_busy_status(&mut self) -> u8 {
        self.dq6 = !self.dq6;
        ((self.program_byte ^ 0x80) & 0x80) | if self.dq6 { 0x40 } else { 0 }
    }
    /// ts:710-714 / vice:192-209 — DQ6 toggle (status_toggle_bits), DQ3 timer.
    fn erase_operation_status(&mut self) -> u8 {
        let v = self.program_byte;
        self.program_byte = (self.program_byte ^ self.t.status_toggle_bits) & 0xff;
        (if self.state != FlashState::SectorEraseTimeout {
            v | 0x08
        } else {
            v
        }) & 0xff
    }

    /// ts:717-777 / vice:263-394 — flash040core_store_internal. The 13-state AMD
    /// command machine.
    pub fn store(&mut self, addr: u32, byte: u8, clk: u64) {
        self.catch_up_erase(clk as i64);
        let b = byte & 0xff;
        match self.state {
            FlashState::Read => {
                if self.magic1(addr) && b == 0xaa {
                    self.state = FlashState::Magic1;
                }
            }
            FlashState::Magic1 => {
                self.state = if self.magic2(addr) && b == 0x55 {
                    FlashState::Magic2
                } else {
                    self.base_state
                };
            }
            FlashState::Magic2 => {
                if self.magic1(addr) {
                    match b {
                        0x90 => {
                            self.state = FlashState::Autoselect;
                            self.base_state = FlashState::Autoselect;
                        }
                        0xf0 => {
                            self.state = FlashState::Read;
                            self.base_state = FlashState::Read;
                        }
                        0xa0 => self.state = FlashState::ByteProgram,
                        0x80 => self.state = FlashState::EraseMagic1,
                        _ => self.state = self.base_state,
                    }
                } else {
                    self.state = self.base_state;
                }
            }
            FlashState::ByteProgram => {
                self.state = if self.program_byte_op(addr, b) {
                    if self.t.program_cycles > 0 {
                        // Commands are ignored while the program runs; the status
                        // reads below are what the driver polls.
                        self.erase_alarm_clk = clk as i64 + self.t.program_cycles as i64;
                        self.dq6 = false;
                        FlashState::ProgramBusy
                    } else {
                        self.base_state
                    }
                } else {
                    FlashState::ByteProgramError
                };
            }
            FlashState::ProgramBusy => {}
            FlashState::EraseMagic1 => {
                self.state = if self.magic1(addr) && b == 0xaa {
                    FlashState::EraseMagic2
                } else {
                    self.base_state
                };
            }
            FlashState::EraseMagic2 => {
                self.state = if self.magic2(addr) && b == 0x55 {
                    FlashState::EraseSelect
                } else {
                    self.base_state
                };
            }
            FlashState::EraseSelect => {
                if self.magic1(addr) && b == 0x10 {
                    self.state = FlashState::ChipErase;
                    self.program_byte = 0;
                    self.erase_alarm_clk = clk as i64 + self.t.erase_chip_cycles as i64;
                } else if b == 0x30 {
                    self.add_sector_to_erase_mask(addr);
                    self.program_byte = 0;
                    self.state = FlashState::SectorEraseTimeout;
                    self.erase_alarm_clk =
                        clk as i64 + self.t.erase_sector_timeout_cycles as i64;
                } else {
                    self.state = self.base_state;
                }
            }
            FlashState::SectorEraseTimeout => {
                if b == 0x30 {
                    self.add_sector_to_erase_mask(addr);
                } else {
                    self.state = self.base_state;
                    self.erase_mask.fill(0);
                    self.erase_alarm_clk = -1;
                }
            }
            FlashState::SectorErase => {
                if b == 0xb0 {
                    self.state = FlashState::SectorEraseSuspend;
                    self.erase_alarm_clk = -1;
                }
            }
            FlashState::SectorEraseSuspend => {
                if b == 0x30 {
                    self.state = FlashState::SectorErase;
                    self.erase_alarm_clk = clk as i64 + self.t.erase_sector_cycles as i64;
                }
            }
            FlashState::ByteProgramError | FlashState::Autoselect => {
                if self.magic1(addr) && b == 0xaa {
                    self.state = FlashState::Magic1;
                }
                if b == 0xf0 {
                    self.state = FlashState::Read;
                    self.base_state = FlashState::Read;
                }
            }
            FlashState::ChipErase => {}
        }
    }

    /// ts:779-787 / vice:171-182 — AM29F040: a program can only clear bits (1→0).
    /// Returns false → byte_program_error (a 0→1 was requested).
    fn program_byte_op(&mut self, addr: u32, byte: u8) -> bool {
        let old = *self.data.get(addr as usize).unwrap_or(&0xff);
        let next = old & byte;
        self.program_byte = byte;
        if let Some(slot) = self.data.get_mut(addr as usize) {
            *slot = next;
        }
        self.dirty = true;
        self.generation += 1;
        next == byte
    }
    /// ts:788-793 / vice:152-162 — erase one sector to 0xFF.
    fn erase_sector(&mut self, sector: u32) {
        let boot = self.t.boot_sectors;
        let top = self.t.top_boot_sectors;
        let n = sector as usize;
        let first_top = boot.len() + self.uniform_sectors() as usize;
        let (start, size) = if n < boot.len() {
            (boot[..n].iter().sum::<u32>(), boot[n])
        } else if n >= first_top && n - first_top < top.len() {
            let i = n - first_top;
            (self.top_boot_start() + top[..i].iter().sum::<u32>(), top[i])
        } else {
            (
                boot.iter().sum::<u32>() + (sector - boot.len() as u32) * self.t.sector_size,
                self.t.sector_size,
            )
        };
        let (start, size) = (start as usize, size as usize);
        let end = (start + size).min(self.data.len());
        if start < self.data.len() {
            self.data[start..end].fill(0xff);
        }
        self.dirty = true;
        self.generation += 1;
    }
    /// ts:794 / vice:164-169 — erase the whole chip to 0xFF.
    fn erase_chip(&mut self) {
        self.data.fill(0xff);
        self.dirty = true;
        self.generation += 1;
    }
    /// ts:795-798 / vice:145-150.
    fn add_sector_to_erase_mask(&mut self, addr: u32) {
        let s = self.sector_num(addr);
        self.erase_mask[(s >> 3) as usize] |= (1u8 << (s & 7)) & 0xff;
    }

    /// ts:800-808 — snapshot the command-FSM continuation (catches the alarm up
    /// first so the captured state is post-alarm, not stale).
    pub fn snapshot_state(&mut self, clk: u64) -> Flash040SnapState {
        self.catch_up_erase(clk as i64);
        Flash040SnapState {
            state: self.state as u8,
            base_state: self.base_state as u8,
            program_byte: self.program_byte,
            last_read: self.last_read,
            dirty: self.dirty,
            erase_mask: self.erase_mask[..FLASH040_ERASE_MASK_LEGACY].try_into().unwrap(),
            erase_alarm_clk: self.erase_alarm_clk,
            erase_mask_hi: self.erase_mask[FLASH040_ERASE_MASK_LEGACY..].try_into().unwrap(),
            dq6: self.dq6,
        }
    }
    /// The same snapshot WITHOUT catching the erase alarm up: a pure read for status
    /// and `get_state()`, which must not clone or mutate an 8 MB chip.
    pub fn snapshot_state_ro(&self) -> Flash040SnapState {
        Flash040SnapState {
            state: self.state as u8,
            base_state: self.base_state as u8,
            program_byte: self.program_byte,
            last_read: self.last_read,
            dirty: self.dirty,
            erase_mask: self.erase_mask[..FLASH040_ERASE_MASK_LEGACY].try_into().unwrap(),
            erase_alarm_clk: self.erase_alarm_clk,
            erase_mask_hi: self.erase_mask[FLASH040_ERASE_MASK_LEGACY..].try_into().unwrap(),
            dq6: self.dq6,
        }
    }
    /// ts:809-817 — restore the command-FSM continuation.
    pub fn restore_state(&mut self, s: &Flash040SnapState) {
        self.state = FlashState::from_index(s.state);
        self.base_state = FlashState::from_index(s.base_state);
        self.program_byte = s.program_byte & 0xff;
        self.last_read = s.last_read & 0xff;
        self.dirty = s.dirty;
        self.erase_mask[..FLASH040_ERASE_MASK_LEGACY].copy_from_slice(&s.erase_mask);
        self.erase_mask[FLASH040_ERASE_MASK_LEGACY..].copy_from_slice(&s.erase_mask_hi);
        self.erase_alarm_clk = s.erase_alarm_clk;
        self.dq6 = s.dq6;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AM29F040B autoselect: AA→55→90 enters autoselect; $00 reads manufacturer
    /// id, $01 reads device id; F0 returns to read.
    #[test]
    fn autoselect_ids() {
        let mut f = Flash040::new(vec![0u8; 0x80000], "t", FLASH040B);
        f.store(0x555, 0xaa, 0);
        f.store(0x2aa, 0x55, 0);
        f.store(0x555, 0x90, 0);
        assert_eq!(f.read(0x00, 0), 0x01); // manufacturer
        assert_eq!(f.read(0x01, 0), 0xa4); // device
        f.store(0x000, 0xf0, 0); // reset to read
        assert_eq!(f.read(0x00, 0), 0x00); // back to array data
    }

    /// Byte program: AA→55→A0→<addr,data> programs (clearing bits only).
    #[test]
    fn byte_program() {
        let mut f = Flash040::new(vec![0xffu8; 0x80000], "t", FLASH040B);
        f.store(0x555, 0xaa, 0);
        f.store(0x2aa, 0x55, 0);
        f.store(0x555, 0xa0, 0);
        f.store(0x1234, 0x3c, 0); // program 0x3c into 0x1234
        assert_eq!(f.peek(0x1234), 0x3c);
        assert!(f.is_dirty());
    }

    /// Program can only clear bits: programming 0x0f over 0x3c yields 0x0c
    /// (0x3c & 0x0f), and requesting a 1→0... a 0→1 sets the error flag.
    #[test]
    fn program_clears_bits_only() {
        let mut f = Flash040::new(vec![0x3cu8; 0x80000], "t", FLASH040B);
        f.store(0x555, 0xaa, 0);
        f.store(0x2aa, 0x55, 0);
        f.store(0x555, 0xa0, 0);
        f.store(0x10, 0x0f, 0); // 0x3c & 0x0f = 0x0c
        assert_eq!(f.peek(0x10), 0x0c);
    }

    /// Sector erase: AA→55→80→AA→55→30 schedules an erase that the lazy clk
    /// applies once the timeout + erase cycles elapse. Sector 0 = $00000-$0FFFF.
    #[test]
    fn sector_erase_lazy_clk() {
        let mut f = Flash040::new(vec![0x00u8; 0x80000], "t", FLASH040B);
        // command sequence at clk 0
        f.store(0x555, 0xaa, 0);
        f.store(0x2aa, 0x55, 0);
        f.store(0x555, 0x80, 0);
        f.store(0x555, 0xaa, 0);
        f.store(0x2aa, 0x55, 0);
        f.store(0x0000, 0x30, 0); // sector 0 erase armed at clk 0
        // before timeout: still 0x00 (peek = raw array, unchanged)
        assert_eq!(f.peek(0x0000), 0x00);
        // advance well past timeout (50) + sector cycles (1_000_000): a read at
        // this clk catches the alarm up → sector 0 wiped to 0xff.
        let v = f.read(0x4000, 2_000_000);
        // after both alarm steps the chip is back in READ and the sector is FF
        assert_eq!(f.peek(0x0000), 0xff);
        assert_eq!(f.peek(0x0fff0), 0xff);
        // a byte just past the sector is untouched
        assert_eq!(f.peek(0x10000), 0x00);
        let _ = v;
    }

    /// Chip erase: AA→55→80→AA→55→10 wipes the whole array after erase_chip_cycles.
    #[test]
    fn chip_erase_lazy_clk() {
        let mut f = Flash040::new(vec![0x42u8; 0x80000], "t", FLASH040B);
        f.store(0x555, 0xaa, 0);
        f.store(0x2aa, 0x55, 0);
        f.store(0x555, 0x80, 0);
        f.store(0x555, 0xaa, 0);
        f.store(0x2aa, 0x55, 0);
        f.store(0x555, 0x10, 0); // chip erase armed at clk 0
        assert_eq!(f.peek(0x0), 0x42);
        f.read(0x0, 10_000_000); // past erase_chip_cycles (8_000_000)
        assert_eq!(f.peek(0x0), 0xff);
        assert_eq!(f.peek(0x7ffff), 0xff);
    }

    /// Program-then-readback round-trip via the FSM read path.
    #[test]
    fn program_then_readback() {
        let mut f = Flash040::new(vec![0xffu8; 0x80000], "t", FLASH040B);
        for (a, d) in [(0x100u32, 0xa9u8), (0x101, 0x00), (0x102, 0x60)] {
            f.store(0x555, 0xaa, 0);
            f.store(0x2aa, 0x55, 0);
            f.store(0x555, 0xa0, 0);
            f.store(a, d, 0);
        }
        f.store(0, 0xf0, 0); // ensure read state
        assert_eq!(f.read(0x100, 0), 0xa9);
        assert_eq!(f.read(0x101, 0), 0x00);
        assert_eq!(f.read(0x102, 0), 0x60);
    }
}
