//! Spec 924 — a 1570/1571 is a device of its own: the C64's power cycle does not turn it back
//! into a 1541, and its medium, D71 or D64, stays in.
//!
//!   cargo test -p trx64-session --test drive1571_power_cycle

use std::path::Path;

use trx64_core::drive::{Board, DiskImage, DiskKind, DrivePosition};
use trx64_session::Session;

const ROM_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../C64ReverseEngineeringMCP/resources/roms");

#[test]
fn the_board_and_its_medium_survive_a_power_cycle() {
    for f in ["kernal-901227-03.bin", "dos1571-310654-05.bin", "dos1570-315090-01.bin"] {
        if !Path::new(ROM_DIR).join(f).exists() {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "SKIP: drive1571_power_cycle — no {f} in {ROM_DIR}");
            return;
        }
    }
    let rom = Path::new(ROM_DIR);
    let mut s = Session::new("t924");
    s.rom_dirs = vec![rom.to_path_buf()];
    s.power_on(rom).expect("power on");
    assert!(s.machine.drive8.has_rom_1571(false) && s.machine.drive_b.has_rom_1571(true), "both DOS found per file");
    for (a, b) in [(Board::B1571, Board::B1570), (Board::B1570, Board::B1571)] {
        let m = &mut s.machine;
        m.set_drive_power(DrivePosition::A, false).unwrap();
        m.set_drive_board(DrivePosition::A, a).unwrap();
        m.set_drive_board(DrivePosition::B, b).unwrap();
        let d71 = vec![0x5au8; trx64_core::gcr::D71_FILE_SIZE];
        if a == Board::B1571 {
            m.drive8.mount(DiskImage { kind: DiskKind::D71, bytes: d71.clone(), backing_path: None, read_only: false }).unwrap();
        } else {
            let d64 = vec![0xa5u8; 174_848];
            m.drive8.mount(DiskImage { kind: DiskKind::D64, bytes: d64, backing_path: None, read_only: false }).unwrap();
        }
        m.set_drive_power(DrivePosition::A, true).unwrap();
        s.power_off();
        s.power_on(rom).expect("power on");
        let m = &s.machine;
        assert_eq!(m.drive8.board(), a, "position A keeps its board");
        assert_eq!(m.drive_b.board(), b, "and B");
        assert!(m.drive8.powered(), "A comes back on");
        let kind = m.drive8.get_attached_disk().map(|d| d.kind.clone());
        assert_eq!(kind, Some(if a == Board::B1571 { DiskKind::D71 } else { DiskKind::D64 }));
    }
}
