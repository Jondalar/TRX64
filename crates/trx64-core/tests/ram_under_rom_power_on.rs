//! After `boot_from_dir` the RAM under BASIC ($A000-$BFFF) and the KERNAL ($E000-$FFFF)
//! keeps the power-on DRAM fill, not a copy of the ROMs (the ROMs live in
//! `basic_rom` / `kernal_rom`). Needs the system ROMs; says `SKIP` without them.

use trx64_core::Machine;

const ROM_DIR: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../../C64ReverseEngineeringMCP/resources/roms");

fn rom_dir() -> std::path::PathBuf {
    std::env::var_os("TRX64_ROM_DIR").map(Into::into).unwrap_or_else(|| ROM_DIR.into())
}

fn fill(addr: usize) -> u8 {
    if addr & 0x40 != 0 { 0xFF } else { 0x00 }
}

#[test]
fn ram_under_basic_and_kernal_keeps_power_on_fill() {
    if !rom_dir().join("kernal-901227-03.bin").exists() {
        eprintln!("SKIP: ROMs absent ({})", rom_dir().display());
        return;
    }
    let mut m = Machine::new();
    m.boot_from_dir(&rom_dir()).expect("boot ROMs");
    for range in [0xA000usize..=0xBFFF, 0xE000..=0xFFFF] {
        for a in range {
            assert_eq!(
                m.ram[a],
                fill(a),
                "RAM under ROM at ${a:04X} is {:02X}, expected power-on fill {:02X}",
                m.ram[a],
                fill(a)
            );
        }
    }
    assert_eq!((m.ram[0xFFFE], m.ram[0xFFFF]), (0xFF, 0xFF));
}
