// Spec 924 — the 1570/1571 in a position, on a booted machine with the real DOS ROMs.
//
// The test D71s are made by VICE's own `c1541` (no game data); a test that needs the ROMs or
// `c1541` says `SKIP:` on stderr — which the harness does not capture — and returns.

use std::path::{Path, PathBuf};
use std::process::Command;

use trx64_core::drive::{Board, DiskImage, DiskKind, DrivePart, DrivePosition};
use trx64_core::{Machine, NullSink};

const ROM_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../C64ReverseEngineeringMCP/resources/roms");
const VICE_DRIVES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../vice/vice/data/DRIVES");
const C1541: &str = "/Applications/vice-arm64-gtk3-3.10/bin/c1541";
const DOS_1541: &str = "dos1541-325302-01+901229-05.bin";
const DOS_1571: &str = "dos1571-310654-05.bin";
const DOS_1570: &str = "dos1570-315090-01.bin";
const FRAME: u64 = 19_656;

fn dos(name: &str) -> Option<Vec<u8>> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(d) = std::env::var("TRX64_1571_ROM_DIR") {
        dirs.push(d.into());
    }
    dirs.push(ROM_DIR.into());
    dirs.push(VICE_DRIVES.into());
    dirs.iter().find_map(|d| std::fs::read(d.join(name)).ok())
}

/// Why this gate cannot run here, or `None`.
fn missing() -> Option<String> {
    let d = Path::new(ROM_DIR);
    let mut missing = Vec::new();
    for f in ["kernal-901227-03.bin", DOS_1541] {
        if !d.join(f).exists() {
            missing.push(format!("{f} (in {ROM_DIR})"));
        }
    }
    for f in [DOS_1571, DOS_1570] {
        if dos(f).is_none() {
            missing.push(format!("{f} (in $TRX64_1571_ROM_DIR, {ROM_DIR}, {VICE_DRIVES})"));
        }
    }
    if !Path::new(C1541).exists() {
        missing.push(format!("c1541 ({C1541})"));
    }
    (!missing.is_empty()).then(|| missing.join(", "))
}

macro_rules! need {
    () => {
        if let Some(why) = missing() {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "SKIP: {} — no {why}", module_path!());
            return;
        }
    };
}

// ── images made by c1541 ────────────────────────────────────────────────────────

struct Scratch(PathBuf);
impl Scratch {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("trx64-924-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
    fn path(&self, n: &str) -> PathBuf {
        self.0.join(n)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run `c1541` over `args`, which name the image; the output is for the failure message.
fn c1541(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(C1541).current_dir(dir).args(args).output().expect("c1541 runs");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "c1541 {args:?}: {text}");
    text
}

/// A formatted, empty image of `ext` (`d64`/`d71`).
fn blank(s: &Scratch, ext: &str) -> Vec<u8> {
    let n = format!("blank.{ext}");
    c1541(&s.0, &["-format", "trx64,t7", ext, &n]);
    std::fs::read(s.path(&n)).unwrap()
}

fn image(kind: DiskKind, bytes: Vec<u8>) -> DiskImage {
    DiskImage { kind, bytes, backing_path: None, read_only: false }
}

// ── the machine through the keyboard ────────────────────────────────────────────

fn frames(m: &mut Machine, n: u32) {
    let mut sink = NullSink;
    for _ in 0..n {
        m.run_for_full(FRAME, &mut sink, |_, _, _, _, _, _, _| {});
    }
}

/// Booted to READY with `board` in position A at unit 8 holding `disk`.
fn booted(board: Board, disk: Option<DiskImage>) -> Machine {
    let mut m = Machine::new();
    m.boot_from_dir(Path::new(ROM_DIR)).expect("boot ROMs");
    m.set_drive_power(DrivePosition::A, false).unwrap();
    m.set_drive_board(DrivePosition::A, board).expect("A off: type change");
    match board {
        Board::B1571 => m.drive8.set_rom_1571(&dos(DOS_1571).unwrap(), false).unwrap(),
        Board::B1570 => m.drive8.set_rom_1571(&dos(DOS_1570).unwrap(), true).unwrap(),
        _ => {}
    }
    if let Some(d) = disk {
        m.drive8.mount(d).expect("the medium fits");
    }
    m.set_drive_power(DrivePosition::A, true).unwrap();
    frames(&mut m, 200);
    m
}

fn screen(m: &Machine) -> String {
    let mut s = String::new();
    for row in 0..25u16 {
        let mut line = String::new();
        for col in 0..40u16 {
            let v = m.read_full(0x0400 + row * 40 + col) & 0x7f;
            line.push(match v {
                1..=26 => (b'A' + (v - 1)) as char,
                48..=57 => (b'0' + (v - 48)) as char,
                0x2e => '.',
                0x24 => '$',
                0x22 => '"',
                0x3f => '?',
                0x2c => ',',
                _ => ' ',
            });
        }
        s.push_str(line.trim_end());
        s.push('\n');
    }
    s
}

fn type_in(m: &mut Machine, s: &[u8]) {
    for chunk in s.chunks(10) {
        let mut waited = 0;
        while m.read_full(0x00c6) != 0 && waited < 200 {
            frames(m, 1);
            waited += 1;
        }
        for (i, b) in chunk.iter().enumerate() {
            m.poke(0x0277 + i as u16, &[*b]);
        }
        m.poke(0x00c6, &[chunk.len() as u8]);
        frames(m, 2);
    }
}

fn command(m: &mut Machine, cmd: &[u8], max_frames: u32) -> String {
    type_in(m, b"\x93");
    frames(m, 3);
    type_in(m, cmd);
    for _ in 0..max_frames {
        frames(m, 1);
        if screen(m).contains("READY.") {
            break;
        }
    }
    screen(m)
}

/// The drive's status line, read through the command channel.
fn status(m: &mut Machine) -> String {
    command(m, b"10 OPEN15,8,15:INPUT#15,E,M$,T,S:PRINT E;M$;T;S:CLOSE15\r", 20);
    command(m, b"RUN\r", 600)
}

fn load_dir(m: &mut Machine, unit: u8) -> String {
    let out = command(m, format!("LOAD\"$\",{unit}\r").as_bytes(), 3000);
    if out.contains("ERROR") {
        return out;
    }
    let list = command(m, b"LIST\r", 300);
    format!("{out}{list}")
}

// ── step 8: the position ────────────────────────────────────────────────────────

/// A 1571 in a position runs its own DOS, and a 1570 its own: the power-up message differs.
#[test]
fn a_1571_and_a_1570_boot_to_their_own_dos() {
    need!();
    let mut m = booted(Board::B1571, None);
    assert_eq!(m.drive8.board(), Board::B1571);
    let st = status(&mut m);
    assert!(st.contains("CBM DOS V3.0 1571"), "{st}");
    let mut m = booted(Board::B1570, None);
    assert_eq!(m.drive8.board(), Board::B1570);
    let st = status(&mut m);
    assert!(st.contains("CBM DOS V3.0 1570"), "{st}");
}

/// A D64 goes into a 1571 and loads — the 1541 mode of the 1571 DOS.
#[test]
fn a_d64_in_a_1571_lists() {
    need!();
    let s = Scratch::new("d64list");
    let d64 = blank(&s, "d64");
    std::fs::write(s.path("hello.prg"), [0x01u8, 0x08, 0x00, 0x00, 0x00]).unwrap();
    let mut args = vec!["-attach", "blank.d64", "-write", "hello.prg", "hello"];
    std::fs::write(s.path("blank.d64"), &d64).unwrap();
    c1541(&s.0, &args);
    args.clear();
    let bytes = std::fs::read(s.path("blank.d64")).unwrap();
    let mut m = booted(Board::B1571, Some(image(DiskKind::D64, bytes)));
    let dir = load_dir(&mut m, 8);
    assert!(dir.contains("HELLO"), "{dir}");
}

/// The type is chosen with the drive off; a medium the new board does not take is written back,
/// ejected and returned; one it takes stays.
#[test]
fn a_type_change_keeps_a_fitting_medium_and_ejects_the_rest() {
    need!();
    let s = Scratch::new("typechange");
    let d71 = blank(&s, "d71");
    let d64 = blank(&s, "d64");
    let mut m = booted(Board::B1571, Some(image(DiskKind::D71, d71.clone())));
    assert!(m.set_drive_board(DrivePosition::A, Board::B1541).is_err(), "powered: refused");
    m.set_drive_power(DrivePosition::A, false).unwrap();
    // 1571 -> 1570: a D71 does not fit a 1570.
    let out = m.set_drive_board(DrivePosition::A, Board::B1570).unwrap().expect("the D71 is ejected");
    assert_eq!(out.kind, DiskKind::D71);
    assert_eq!(out.bytes.len(), d71.len());
    assert!(m.drive8.get_attached_disk().is_none());
    // A D64 fits a 1570, and every board but the 1581.
    m.drive8.mount(image(DiskKind::D64, d64.clone())).unwrap();
    assert!(m.drive8.mount(image(DiskKind::D71, d71.clone())).unwrap_err().contains("D71 does not fit a 1570"));
    assert!(m.set_drive_board(DrivePosition::A, Board::B1571).unwrap().is_none(), "the D64 stays");
    assert_eq!(m.drive8.get_attached_disk().unwrap().kind, DiskKind::D64);
    assert_eq!(m.drive8.board(), Board::B1571);
    assert_eq!(m.drive8.board_type(), trx64_core::iec::DriveType::Drive1541, "the IEC class of a 1571");
}

/// The board is a part of the checkpoint's `drivePart`: it is written for a 1570/1571 and a
/// 1541 still writes nothing, as before.
#[test]
fn the_part_carries_the_board() {
    need!();
    let m = booted(Board::B1571, None);
    let p = m.drive8.part();
    assert_eq!(p.board_type, 1571);
    let json = serde_json::to_value(p).unwrap();
    assert_eq!(json["boardType"], 1571);
    let back: DrivePart = serde_json::from_value(json).unwrap();
    assert_eq!(back, p);
    let m = booted(Board::B1570, None);
    assert_eq!(m.drive8.part().board_type, 1570);
    let m = booted(Board::B1541, None);
    assert!(serde_json::to_value(m.drive8.part()).unwrap().get("boardType").is_none(), "a 1541 is not written");
}
