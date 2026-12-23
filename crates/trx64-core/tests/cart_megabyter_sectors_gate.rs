//! MegaByter (CRT type 86, MX29F800CB): the sector erase follows the chip's bottom-boot
//! layout. Source: Macronix MX29F800CB "Bottom Boot Sector Address Table", byte mode:
//! SA0 $00000-$03FFF 16K, SA1 $04000-$05FFF 8K, SA2 $06000-$07FFF 8K,
//! SA3 $08000-$0FFFF 32K, SA4-SA18 64K each.

use trx64_core::cart::{mapper_from_image, parse_bin, BankInfo, CartMapper, MapperType};

const BANK: usize = 0x2000;
const BANKS: usize = 128;
/// One whole erase: time-out + erase, with room to spare.
const ERASE_DONE: u64 = 2_000_000;

fn bi() -> BankInfo {
    BankInfo {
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
    }
}

fn megabyter() -> Box<dyn CartMapper> {
    let img = parse_bin(&vec![0u8; BANKS * BANK], "mb.bin", "mb", MapperType::MegaByter).expect("bin");
    mapper_from_image(&img).expect("mapper")
}

/// Arm one sector: bank to $DE00, Ultimax to $DE02, the AMD unlock, $30 at `addr`.
fn arm_erase(m: &mut Box<dyn CartMapper>, bank: u8, addr: u16, clk: u64) {
    m.write(0xde00, bank, &bi(), clk);
    m.write(0xde02, 0x03, &bi(), clk);
    for (a, v) in [(0x8aaa, 0xaa), (0x8555, 0x55), (0x8aaa, 0x80), (0x8aaa, 0xaa), (0x8555, 0x55)] {
        m.write(a, v, &bi(), clk);
    }
    m.write(addr, 0x30, &bi(), clk);
    m.write(0xde02, 0x00, &bi(), clk);
}

/// The banks that are completely $FF; every other bank must still be all zero.
fn erased_banks(m: &mut Box<dyn CartMapper>, clk: u64) -> Vec<usize> {
    let img = m.writable_image(clk).expect("flash image");
    assert_eq!(img.len(), BANKS * BANK);
    (0..BANKS)
        .filter(|b| {
            let d = &img[b * BANK..(b + 1) * BANK];
            let ff = d.iter().all(|&x| x == 0xff);
            assert!(ff || d.iter().all(|&x| x == 0x00), "bank {b} is only partly erased");
            ff
        })
        .collect()
}

#[test]
fn every_bank_erases_exactly_its_own_sector() {
    for bank in 0..BANKS {
        let expected: Vec<usize> = match bank {
            0..=1 => (0..2).collect(),
            2 => vec![2],
            3 => vec![3],
            4..=7 => (4..8).collect(),
            _ => (bank & !7..(bank & !7) + 8).collect(),
        };
        // The first and the last byte of the bank address the same sector.
        for addr in [0x8000u16, 0x9fff] {
            let mut m = megabyter();
            arm_erase(&mut m, bank as u8, addr, 0);
            assert_eq!(erased_banks(&mut m, ERASE_DONE), expected, "bank {bank} at ${addr:04X}");
        }
    }
}

#[test]
fn chip_erase_still_clears_all_sectors() {
    let mut m = megabyter();
    m.write(0xde02, 0x03, &bi(), 0);
    for (a, v) in [(0x8aaa, 0xaa), (0x8555, 0x55), (0x8aaa, 0x80), (0x8aaa, 0xaa), (0x8555, 0x55), (0x8aaa, 0x10)] {
        m.write(a, v, &bi(), 0);
    }
    assert_eq!(erased_banks(&mut m, 10_000_000).len(), BANKS);
}

#[test]
fn erased_boot_sector_can_be_programmed_again() {
    let mut m = megabyter();
    arm_erase(&mut m, 2, 0x8000, 0);
    assert_eq!(m.read(0x8000, &bi(), ERASE_DONE), Some(0xff));
    m.write(0xde02, 0x03, &bi(), ERASE_DONE);
    for (a, v) in [(0x8aaa, 0xaa), (0x8555, 0x55), (0x8aaa, 0xa0), (0x9234, 0x5a)] {
        m.write(a, v, &bi(), ERASE_DONE);
    }
    m.write(0xde02, 0x00, &bi(), ERASE_DONE);
    assert_eq!(m.read(0x9234, &bi(), ERASE_DONE + 100), Some(0x5a));
    assert_eq!(m.read(0x9235, &bi(), ERASE_DONE + 100), Some(0xff));
}

/// Autoselect in byte mode: manufacturer at X00, device id at X02 (Macronix MX29F800C T/B,
/// PM1493 rev. 1.3, command table; X01 is the word-mode address).
#[test]
fn autoselect_reports_c2_and_58_at_the_byte_mode_addresses() {
    let mut m = megabyter();
    m.write(0xde00, 0, &bi(), 0);
    m.write(0xde02, 0x03, &bi(), 0);
    for (a, v) in [(0x8aaa, 0xaa), (0x8555, 0x55), (0x8aaa, 0x90)] {
        m.write(a, v, &bi(), 0);
    }
    m.write(0xde02, 0x00, &bi(), 0);
    assert_eq!(m.read(0x8000, &bi(), 0), Some(0xc2), "manufacturer");
    assert_eq!(m.read(0x8002, &bi(), 0), Some(0x58), "device");
    m.write(0xde02, 0x03, &bi(), 0);
    m.write(0x8000, 0xf0, &bi(), 0); // reset to read
    m.write(0xde02, 0x00, &bi(), 0);
    assert_eq!(m.read(0x8000, &bi(), 0), Some(0x00), "array byte after the reset");
}
