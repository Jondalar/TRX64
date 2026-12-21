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
    assert!(st.contains("73") && st.contains("CBM DOS V3.0 1571"), "73,CBM DOS V3.0 1571: {st}");
    let mut m = booted(Board::B1570, None);
    assert_eq!(m.drive8.board(), Board::B1570);
    let st = status(&mut m);
    assert!(st.contains("73") && st.contains("CBM DOS V3.0 1570"), "73,CBM DOS V3.0 1570: {st}");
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

// ── D71 images and what is in them ──────────────────────────────────────────────

fn spt(t: u8) -> usize {
    match t {
        1..=17 => 21,
        18..=24 => 19,
        25..=30 => 18,
        _ => 17,
    }
}

/// Byte offset of (track, sector) in a D71: tracks 36-70 are side 2, from block 683.
fn d71_off(t: u8, s: u8) -> usize {
    let (t, base) = if t > 35 { (t - 35, 683) } else { (t, 0) };
    (base + (1..t).map(spt).sum::<usize>() + s as usize) * 256
}

/// A D71 made by `c1541` with `files` written in order (each a PRG, load address included).
fn d71_with(s: &Scratch, files: &[(&str, &[u8])]) -> Vec<u8> {
    c1541(&s.0, &["-format", "trx64,t7", "d71", "x.d71"]);
    for (i, (name, data)) in files.iter().enumerate() {
        let src = format!("f{i}.prg");
        std::fs::write(s.path(&src), data).unwrap();
        c1541(&s.0, &["-attach", "x.d71", "-write", &src, name]);
    }
    std::fs::read(s.path("x.d71")).unwrap()
}

/// The first track of the file `name` in a D71's directory, or `None`.
fn start_track(d71: &[u8], name: &str) -> Option<u8> {
    let mut at = (18u8, 1u8);
    for _ in 0..32 {
        let sec = &d71[d71_off(at.0, at.1)..d71_off(at.0, at.1) + 256];
        for e in 0..8 {
            let ent = &sec[e * 32..e * 32 + 32];
            if ent[2] & 0x07 == 2 && ent[5..21].iter().take_while(|&&b| b != 0xa0).copied().eq(name.to_uppercase().bytes()) {
                return Some(ent[3]);
            }
        }
        if sec[0] == 0 {
            break;
        }
        at = (sec[0], sec[1]);
    }
    None
}

/// Every (track, sector) of the file starting at `t/s`.
fn chain(d71: &[u8], mut t: u8, mut s: u8) -> Vec<(u8, u8)> {
    let mut v = Vec::new();
    while t != 0 && v.len() < 1400 {
        v.push((t, s));
        let o = d71_off(t, s);
        t = d71[o];
        s = d71[o + 1];
    }
    v
}

/// The file's bytes as the chain holds them.
fn read_chain(d71: &[u8], t: u8, s: u8) -> Vec<u8> {
    let mut out = Vec::new();
    let mut at = (t, s);
    loop {
        let o = d71_off(at.0, at.1);
        if d71[o] == 0 {
            out.extend_from_slice(&d71[o + 2..o + 2 + d71[o + 1] as usize - 1]);
            return out;
        }
        out.extend_from_slice(&d71[o + 2..o + 256]);
        at = (d71[o], d71[o + 1]);
    }
}

fn pattern(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed)).collect()
}

/// A PRG at `$C000` of `n` bytes of pattern.
fn prg_at_c000(n: usize, seed: u8) -> Vec<u8> {
    let mut v = vec![0x00, 0xc0];
    v.extend(pattern(n, seed));
    v
}

/// A side 1 filled to a few free blocks: one big file, then the rest is side 2.
fn fill_side_1(blocks: usize) -> Vec<u8> {
    let mut v = vec![0x01, 0x20];
    v.extend(pattern(blocks * 254 - 2, 0x33));
    v
}

fn memory(m: &Machine, at: u16, n: usize) -> Vec<u8> {
    (0..n).map(|i| m.read_full(at.wrapping_add(i as u16))).collect()
}

// ── the real flows ──────────────────────────────────────────────────────────────

/// `U0>M1` — the 1571's own mode: the directory counts both sides.
#[test]
fn a_directory_of_a_d71_counts_both_sides() {
    need!();
    let s = Scratch::new("dir");
    let d71 = d71_with(&s, &[("a", &prg_at_c000(300, 1))]);
    let mut m = booted(Board::B1571, Some(image(DiskKind::D71, d71)));
    command(&mut m, b"OPEN15,8,15:PRINT#15,\"U0>M1\":CLOSE15\r", 600);
    let dir = load_dir(&mut m, 8);
    assert!(dir.contains("TRX64") && dir.contains("\"A\""), "{dir}");
    // c1541 counts 1328 for the empty disk: 664 a side. One 2-block file less.
    assert!(dir.contains("1326 BLOCKS FREE"), "both sides' blocks, not side 1's 664: {dir}");
}

/// A file whose blocks are on side 2 (tracks 36 and up) loads byte for byte.
#[test]
fn a_file_on_side_2_loads_byte_exact() {
    need!();
    let s = Scratch::new("side2load");
    let want = prg_at_c000(3000, 0x5a);
    let d71 = d71_with(&s, &[("fill", &fill_side_1(664)), ("side2", &want)]);
    let t = start_track(&d71, "side2").expect("the file is in the directory");
    assert!(t >= 36, "the precondition: the file starts on side 2, track {t}");
    let mut m = booted(Board::B1571, Some(image(DiskKind::D71, d71)));
    command(&mut m, b"OPEN15,8,15:PRINT#15,\"U0>M1\":CLOSE15\r", 600);
    let out = command(&mut m, b"LOAD\"SIDE2\",8,1\r", 3000);
    assert!(out.contains("READY.") && !out.contains("ERROR"), "{out}");
    assert_eq!(memory(&m, 0xc000, 3000), want[2..].to_vec(), "byte for byte");
    let (side, ht) = (m.drive8.rotation().side, m.drive8.rotation().current_half_track);
    eprintln!("[side2] head ended on side {side}, half-track {ht}");
}

/// A SAVE that does not fit on side 1 continues on side 2; the host file holds it, and
/// VICE's own `c1541` reads the file back byte for byte.
#[test]
fn a_save_that_spills_onto_side_2_is_written_back_and_c1541_reads_it() {
    need!();
    let s = Scratch::new("spill");
    let d71 = d71_with(&s, &[("fill", &fill_side_1(657))]);
    let mut m = booted(Board::B1571, Some(image(DiskKind::D71, d71)));
    command(&mut m, b"OPEN15,8,15:PRINT#15,\"U0>M1\":CLOSE15\r", 600);
    // 20 blocks of patterned memory from $0801.
    let len = 20 * 254 - 2;
    let data = pattern(len, 0x11);
    m.poke(0x0801, &data);
    let end = 0x0801 + len as u16;
    m.poke(0x002d, &[end as u8, (end >> 8) as u8]);
    let out = command(&mut m, b"SAVE\"SPILL\",8\r", 4000);
    assert!(out.contains("READY.") && !out.contains("ERROR"), "{out}");
    frames(&mut m, 300);
    let d = m.drive_mut(DrivePosition::A);
    d.flush_disk_writeback();
    let bytes = d.get_attached_disk().unwrap().bytes.clone();
    assert_eq!(bytes.len(), 349_696, "the D71 is the size it was");
    let t = start_track(&bytes, "spill").expect("SPILL is in the directory");
    let (ft, fs_) = {
        // The first sector of the file, from its directory entry.
        let mut at = (18u8, 1u8);
        let mut found = None;
        'outer: for _ in 0..32 {
            let sec = &bytes[d71_off(at.0, at.1)..d71_off(at.0, at.1) + 256];
            for e in 0..8 {
                let ent = &sec[e * 32..e * 32 + 32];
                if ent[2] & 0x07 == 2 && ent[5..10] == *b"SPILL" {
                    found = Some((ent[3], ent[4]));
                    break 'outer;
                }
            }
            if sec[0] == 0 {
                break;
            }
            at = (sec[0], sec[1]);
        }
        found.unwrap()
    };
    let blocks = chain(&bytes, ft, fs_);
    assert_eq!(blocks.len(), 20, "20 blocks, first on track {t}");
    assert!(blocks.iter().any(|b| b.0 >= 36), "some blocks are on side 2: {blocks:?}");
    assert!(blocks.iter().any(|b| b.0 < 36), "and some on side 1, so it spilled: {blocks:?}");
    let mut want = vec![0x01, 0x08];
    want.extend_from_slice(&data);
    assert_eq!(read_chain(&bytes, ft, fs_), want, "the chain holds what was SAVEd");
    // c1541 reads it from the host file.
    std::fs::write(s.path("out.d71"), &bytes).unwrap();
    c1541(&s.0, &["-attach", "out.d71", "-read", "spill", "back.prg"]);
    assert_eq!(std::fs::read(s.path("back.prg")).unwrap(), want, "c1541 reads the file back byte for byte");
}

/// A D64 in a 1571 loads byte for byte (1541 mode: side 1 only).
#[test]
fn a_file_of_a_d64_in_a_1571_loads_byte_exact() {
    need!();
    let s = Scratch::new("d64load");
    let want = prg_at_c000(2000, 0x21);
    std::fs::write(s.path("p.prg"), &want).unwrap();
    c1541(&s.0, &["-format", "trx64,t7", "d64", "x.d64", "-write", "p.prg", "p"]);
    let d64 = std::fs::read(s.path("x.d64")).unwrap();
    let mut m = booted(Board::B1571, Some(image(DiskKind::D64, d64)));
    let out = command(&mut m, b"LOAD\"P\",8,1\r", 3000);
    assert!(out.contains("READY.") && !out.contains("ERROR"), "{out}");
    assert_eq!(memory(&m, 0xc000, 2000), want[2..].to_vec());
}

/// The drive clock follows VIA1 PA5: a routine in drive RAM switches 2 MHz on and off, and the
/// drive runs twice as many cycles per C64 cycle while it is on. The engine speed follows.
#[test]
fn the_clock_follows_pa5() {
    need!();
    let mut m = booted(Board::B1571, None);
    // SEI; LDA #$ff; STA $1803 (DDRA all out); LDA #$20; STA $1801 (PA5 high); JMP *
    let on: [u8; 15] = [0x78, 0xa9, 0xff, 0x8d, 0x03, 0x18, 0xa9, 0x20, 0x8d, 0x01, 0x18, 0x4c, 0x0b, 0x03, 0x00];
    // The same with PA5 low.
    let off: [u8; 15] = [0x78, 0xa9, 0xff, 0x8d, 0x03, 0x18, 0xa9, 0x00, 0x8d, 0x01, 0x18, 0x4c, 0x0b, 0x03, 0x00];
    let measure = |m: &mut Machine, code: &[u8; 15]| -> (u32, usize, f64) {
        for (i, b) in code.iter().enumerate() {
            m.drive8.drive_ram_write(0x0300 + i as u16, *b);
        }
        m.drive8.board_1571_mut().unwrap().core.reg_pc = 0x0300;
        frames(m, 2); // run the routine
        let d0 = m.drive8.drive_clk;
        let c0 = m.c64_core.clk;
        frames(m, 20);
        let (d1, c1) = (m.drive8.drive_clk, m.c64_core.clk);
        let b = m.drive8.board_1571().unwrap();
        (b.clock_frequency, m.drive8.rotation().frequency, (d1 - d0) as f64 / (c1 - c0) as f64)
    };
    let (f1, rf1, r1) = measure(&mut m, &off);
    assert_eq!((f1, rf1), (1, 0), "PA5 low: 1 MHz");
    let (f2, rf2, r2) = measure(&mut m, &on);
    assert_eq!((f2, rf2), (2, 1), "PA5 high: 2 MHz, and the read circuit's speed with it");
    assert!((r2 / r1 - 2.0).abs() < 0.05, "twice the drive cycles per C64 cycle: {r1:.4} -> {r2:.4}");
    let (f3, rf3, _) = measure(&mut m, &off);
    assert_eq!((f3, rf3), (1, 0), "and back");
}

/// A checkpoint in the middle of a LOAD from side 2 restores, in a freshly booted machine, and
/// finishes the load byte for byte; the restored side, clock and head are the captured ones.
#[test]
fn a_checkpoint_in_the_middle_of_a_load_from_side_2_restores_and_finishes() {
    need!();
    use trx64_core::c64re_snapshot::{capture_runtime_checkpoint, prepare_drive_types, restore_runtime_checkpoint};
    use trx64_core::drive_snapshot::{capture_drive1541, capture_drive_disk_image};
    use trx64_core::native_snapshot::{read_native_snapshot, write_native_snapshot, WriteNativeSnapshotArgs};
    let s = Scratch::new("cp");
    let want = prg_at_c000(4000, 0x6b);
    let d71 = d71_with(&s, &[("fill", &fill_side_1(664)), ("big", &want)]);
    assert!(start_track(&d71, "big").unwrap() >= 36);
    let mut m = booted(Board::B1571, Some(image(DiskKind::D71, d71)));
    command(&mut m, b"OPEN15,8,15:PRINT#15,\"U0>M1\":CLOSE15\r", 600);
    type_in(&mut m, b"LOAD\"BIG\",8,1\r");
    // Run until the drive's head is on side 2 and the load is under way.
    let mut ran = 0;
    let loaded = |m: &Machine, from: usize, n: usize| memory(m, 0xc000 + from as u16, n) == want[2 + from..2 + from + n];
    while !(m.drive8.rotation().side == 1 && loaded(&m, 0, 800) && !loaded(&m, 3000, 100)) {
        frames(&mut m, 1);
        ran += 1;
        assert!(ran < 6000, "the LOAD never reached side 2 (side {})", m.drive8.rotation().side);
    }
    let (side, ht, freq) = (m.drive8.rotation().side, m.drive8.rotation().current_half_track, m.drive8.board_1571().unwrap().clock_frequency);
    eprintln!("[cp] captured on side {side}, half-track {ht}, {freq} MHz, after {ran} frames");
    // Through a `.c64re`, as the daemon writes it.
    let blob = capture_drive1541(&mut m.drive8);
    let overlay = capture_drive_disk_image(&m.drive8);
    let a_disk = m.drive8.disk_as_written();
    let cp = capture_runtime_checkpoint(&m, "", "d71", Some(&blob), overlay.as_deref(), None, None);
    let bytes = write_native_snapshot(WriteNativeSnapshotArgs {
        checkpoint: cp,
        schema_version: 1,
        media: vec![],
        runtime_version: "trx64/drive1571-gate".into(),
        machine_model: "c64-pal".into(),
        provenance: None,
        pc: 0,
        cycle: 0,
    });
    let cp = read_native_snapshot(&bytes).expect("read .c64re").checkpoint;
    // A freshly booted machine; the board first (a D71 fits only a 1571), then the medium.
    let mut r = Machine::new();
    r.boot_from_dir(Path::new(ROM_DIR)).expect("boot ROMs");
    prepare_drive_types(&mut r, &cp);
    r.drive8.attach_disk(a_disk.unwrap());
    restore_runtime_checkpoint(&mut r, &cp).expect("restore");
    assert_eq!(r.drive8.board(), Board::B1571);
    let rb = r.drive8.board_1571().unwrap();
    assert_eq!((r.drive8.rotation().side, r.drive8.rotation().current_half_track, rb.clock_frequency), (side, ht, freq), "side, head and clock");
    // The straight run and the restored run both finish, and agree.
    for mm in [&mut m, &mut r] {
        for _ in 0..4000 {
            frames(mm, 1);
            if screen(mm).contains("READY.") && loaded(mm, 0, 4000) {
                break;
            }
        }
        assert_eq!(memory(mm, 0xc000, 4000), want[2..].to_vec(), "the load finished byte for byte");
    }
}

/// A G71 round-trips through a `.c64re` with all 168 slots: the second side's tracks, which
/// sit from slot 84, come back as they were captured.
#[test]
fn a_g71_round_trips_through_a_c64re_with_all_168_slots() {
    need!();
    use trx64_core::c64re_snapshot::{capture_runtime_checkpoint, prepare_drive_types, restore_runtime_checkpoint};
    use trx64_core::drive_snapshot::{capture_drive1541, capture_drive_disk_image, capture_drive_disk_image_slots};
    use trx64_core::native_snapshot::{read_native_snapshot, write_native_snapshot, WriteNativeSnapshotArgs};
    let s = Scratch::new("g71");
    c1541(&s.0, &["-format", "trx64,t7", "g71", "x.g71"]);
    let g71 = std::fs::read(s.path("x.g71")).unwrap();
    assert_eq!(&g71[..8], b"GCR-1571");
    let mut m = booted(Board::B1571, Some(image(DiskKind::G71, g71)));
    {
        let img = m.drive8.rotation_mut().image.as_mut().expect("the G71's GCR image");
        assert_eq!(img.tracks.len(), 168);
        assert!(img.tracks[100].size > 0, "side 2 has its tracks at slot 100");
        for (i, b) in img.tracks[100].data.iter_mut().enumerate().take(64) {
            *b = (i as u8) ^ 0xa7;
        }
    }
    let blob = capture_drive1541(&mut m.drive8);
    let overlay = capture_drive_disk_image(&m.drive8).expect("a GCR overlay");
    // The module's slot count: 168 for a 1570/1571; 140 where the VICE-format export cuts it.
    let count = |o: &[u8]| {
        let mut r = trx64_core::vice_snapshot_stream::SnapshotT::open_in_memory(o);
        r.module_open("GCRIMAGE0").unwrap();
        r.smr_dw().unwrap()
    };
    assert_eq!(count(&overlay), 168);
    assert_eq!(count(&capture_drive_disk_image_slots(&m.drive8, Some(140)).unwrap()), 140);
    let a_disk = m.drive8.disk_as_written().unwrap();
    let cp = capture_runtime_checkpoint(&m, "", "g71", Some(&blob), Some(&overlay), None, None);
    let bytes = write_native_snapshot(WriteNativeSnapshotArgs {
        checkpoint: cp,
        schema_version: 1,
        media: vec![],
        runtime_version: "trx64/drive1571-gate".into(),
        machine_model: "c64-pal".into(),
        provenance: None,
        pc: 0,
        cycle: 0,
    });
    let cp = read_native_snapshot(&bytes).unwrap().checkpoint;
    let mut r = Machine::new();
    r.boot_from_dir(Path::new(ROM_DIR)).unwrap();
    prepare_drive_types(&mut r, &cp);
    // The medium as the host re-mounts it: the file as it was, not the modified track.
    r.drive8.attach_disk(a_disk);
    assert_ne!(r.drive8.rotation().image.as_ref().unwrap().tracks[100].data[..64], m.drive8.rotation().image.as_ref().unwrap().tracks[100].data[..64]);
    restore_runtime_checkpoint(&mut r, &cp).unwrap();
    let (a, b) = (m.drive8.rotation().image.as_ref().unwrap(), r.drive8.rotation().image.as_ref().unwrap());
    assert_eq!(a.tracks.len(), b.tracks.len());
    for i in 0..168 {
        assert_eq!(a.tracks[i].size, b.tracks[i].size, "slot {i} size");
        assert!(a.tracks[i].data == b.tracks[i].data, "slot {i} data");
    }
    assert_eq!(r.drive8.board(), Board::B1571);
}

/// Format 2's board DRIVE section stays a 1541's, so a 1570/1571 is named as what the file
/// leaves out; the VICE-format `.vsf` carries the board's modules in VICE's order.
#[test]
fn format_2_names_the_board_and_the_vsf_carries_its_modules() {
    need!();
    use trx64_core::c64re_snapshot::capture_runtime_checkpoint;
    use trx64_core::drive_snapshot::capture_drive1541;
    use trx64_core::native_snapshot::{write_native_snapshot, WriteNativeSnapshotArgs};
    for (board, name) in [(Board::B1571, "1571"), (Board::B1570, "1570")] {
        let mut m = booted(board, None);
        let blob = capture_drive1541(&mut m.drive8);
        let cp = capture_runtime_checkpoint(&m, "", "", Some(&blob), None, None, None);
        let bytes = write_native_snapshot(WriteNativeSnapshotArgs {
            checkpoint: cp,
            schema_version: 1,
            media: vec![],
            runtime_version: "trx64/drive1571-gate".into(),
            machine_model: "c64-pal".into(),
            provenance: None,
            pc: 0,
            cycle: 0,
        });
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains(&format!("\"notOnBoard\":[\"{name}\"]")), "{name}: the file names what the board drops");
        // The VICE-format export: DRIVE8, DRIVECPU0, the VIAs and the 1570/1571's CIA.
        let vsf = trx64_core::vsf_export::save_vice_vsf(&mut m);
        let has = |n: &str| vsf.windows(n.len()).any(|w| w == n.as_bytes());
        for module in ["DRIVE8", "DRIVECPU0", "1541VIA1D0", "CIA1571D0", "VIA2D0"] {
            assert!(has(module), "{name}: the .vsf has {module}");
        }
        let order: Vec<usize> = ["1541VIA1D0", "CIA1571D0", "VIA2D0"]
            .iter()
            .map(|n| vsf.windows(n.len()).position(|w| w == n.as_bytes()).unwrap())
            .collect();
        assert!(order[0] < order[1] && order[1] < order[2], "VIA1, CIA, VIA2 in iec.c's order");
    }
}

/// The drive side of burst (D7): VIA1 PA1 is the fast-serial direction, and a byte the CIA's
/// serial port shifts out is handed to the fast-serial path only while the direction is out.
#[test]
fn the_fast_serial_path_counts_a_byte_only_when_the_direction_is_out() {
    need!();
    let mut m = booted(Board::B1571, None);
    let code = |pa: u8| -> Vec<u8> {
        vec![
            0x78, // SEI
            0xa9, 0xff, 0x8d, 0x03, 0x18, // DDRA all out
            0xa9, pa, 0x8d, 0x01, 0x18, // PA
            0xa9, 0x02, 0x8d, 0x04, 0x40, // CIA timer A latch lo = 2
            0xa9, 0x00, 0x8d, 0x05, 0x40, // hi = 0
            0xa9, 0x41, 0x8d, 0x0e, 0x40, // CRA: SP output, timer A running
            0xa9, 0xa5, 0x8d, 0x0c, 0x40, // SDR: shift a byte out
            0x4c, 0x21, 0x03, // JMP *
        ]
    };
    let mut run = |m: &mut Machine, pa: u8| -> (bool, u64) {
        for (i, b) in code(pa).iter().enumerate() {
            m.drive8.drive_ram_write(0x0300 + i as u16, *b);
        }
        m.drive8.board_1571_mut().unwrap().core.reg_pc = 0x0300;
        frames(m, 4);
        let b = m.drive8.board_1571().unwrap();
        (b.fast_dir(), b.fast_log.bytes_out)
    };
    // (The direction is written on a change of PA1 only, as via1d1541.c does, and starts out.)
    let (dir, out0) = run(&mut m, 0x02);
    assert!(dir, "PA1 high: the direction is out");
    let (dir, out1) = run(&mut m, 0x00);
    assert!(!dir, "PA1 low: the direction is in");
    assert_eq!(out1, out0, "a byte shifted out while it is in goes nowhere");
    let (dir, out2) = run(&mut m, 0x02);
    assert!(dir);
    assert_eq!(out2, out1 + 1, "and while it is out it reaches the fast-serial path");
}
