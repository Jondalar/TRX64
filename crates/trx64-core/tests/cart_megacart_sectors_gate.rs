//! C64MegaCart (CRT type 88, M29F160FT): the sector erase follows the chip's top-boot
//! layout. Source: Micron M29FxxxFT/B data sheet (Rev. C 5/18), Figure 2 "Block Addresses,
//! M29F160 (x8)", top boot: 31 blocks of 64K, then 32K at $1F0000, 8K at $1F8000,
//! 8K at $1FA000 and 16K at $1FC000.

use trx64_core::cart::{mapper_from_image, parse_bin, BankInfo, CartMapper, MapperType};

const BANK: usize = 0x2000;
const BANKS: usize = 256;
/// One whole erase: time-out + erase, with room to spare.
const ERASE_DONE: u64 = 2_000_000;
const FLASH_MODE: u8 = 0xc0;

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

fn megacart() -> Box<dyn CartMapper> {
    let img = parse_bin(&vec![0u8; BANKS * BANK], "mc.bin", "mc", MapperType::C64MegaCart).expect("bin");
    mapper_from_image(&img).expect("mapper")
}

/// Select a bank in flash mode and send the AMD unlock plus `tail` through $E000-$FFFF.
fn command(m: &mut Box<dyn CartMapper>, bank: u8, tail: &[(u16, u8)], clk: u64) {
    m.write(0xde00, bank, &bi(), clk);
    m.write(0xdf00, FLASH_MODE, &bi(), clk);
    for (a, v) in [(0xeaaa, 0xaa), (0xe555, 0x55)].iter().chain(tail) {
        m.write(*a, *v, &bi(), clk);
    }
    m.write(0xdf00, 0x00, &bi(), clk);
}

fn arm_erase(m: &mut Box<dyn CartMapper>, bank: u8, addr: u16, clk: u64) {
    command(m, bank, &[(0xeaaa, 0x80), (0xeaaa, 0xaa), (0xe555, 0x55), (addr, 0x30)], clk);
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
            248..=251 => (248..252).collect(),
            252 => vec![252],
            253 => vec![253],
            254..=255 => (254..256).collect(),
            _ => (bank & !7..(bank & !7) + 8).collect(),
        };
        // The first and the last byte of the bank address the same sector.
        for addr in [0xe000u16, 0xffff] {
            let mut m = megacart();
            arm_erase(&mut m, bank as u8, addr, 0);
            assert_eq!(erased_banks(&mut m, ERASE_DONE), expected, "bank {bank} at ${addr:04X}");
        }
    }
}

#[test]
fn chip_erase_still_clears_all_sectors() {
    let mut m = megacart();
    command(&mut m, 0, &[(0xeaaa, 0x80), (0xeaaa, 0xaa), (0xe555, 0x55), (0xeaaa, 0x10)], 0);
    assert_eq!(erased_banks(&mut m, 10_000_000).len(), BANKS);
}

#[test]
fn erased_boot_sector_can_be_programmed_again() {
    let mut m = megacart();
    arm_erase(&mut m, 253, 0xe000, 0);
    assert_eq!(m.read(0x8000, &bi(), ERASE_DONE), Some(0xff));
    command(&mut m, 253, &[(0xeaaa, 0xa0), (0xf234, 0x5a)], ERASE_DONE);
    assert_eq!(m.read(0x9234, &bi(), ERASE_DONE + 100), Some(0x5a));
    assert_eq!(m.read(0x9235, &bi(), ERASE_DONE + 100), Some(0xff));
}
