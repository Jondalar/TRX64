//! JiffyDOS through the SD2IEC device (issue #5): a C64 with a JiffyDOS KERNAL loads,
//! lists and saves through it.
//!
//! The JiffyDOS ROMs are commercial and not in the repo. `TRX64_JIFFYDOS_DIR` names a
//! directory holding `JiffyDOS_C64.bin` (the KERNAL) and `JiffyDOS_1541-II.bin` (a drive
//! ROM); without it the tests print `[skip]` and pass.
//!
//!   TRX64_JIFFYDOS_DIR=... cargo test --release -p trx64-core --test sd2iec_jiffydos_gate -- --nocapture

#![allow(dead_code, unused_macros)]

include!("common/d81_kit.rs");

use std::sync::Arc;

use trx64_core::c64re_snapshot::{capture_runtime_checkpoint, restore_runtime_checkpoint};
use trx64_core::cbm_image::CardSource;
use trx64_core::drive_snapshot::{capture_drive1541, capture_drive_disk_image};
use trx64_core::sd2iec::Sd2iecOpts;

// ── the ROMs ────────────────────────────────────────────────────────────────────────

/// A directory of ROMs the machine boots from: the standard BASIC and CHARGEN, and the
/// JiffyDOS KERNAL and 1541-II DOS under the names `boot_from_dir` looks for. Removed on drop.
struct JiffyRoms(PathBuf);

impl Drop for JiffyRoms {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn jiffy_roms(tag: &str) -> Option<JiffyRoms> {
    let Some(dir) = std::env::var_os("TRX64_JIFFYDOS_DIR").map(PathBuf::from) else {
        eprintln!("[skip] sd2iec_jiffydos_gate::{tag}: TRX64_JIFFYDOS_DIR is not set");
        return None;
    };
    let (kernal, dos) = (dir.join("JiffyDOS_C64.bin"), dir.join("JiffyDOS_1541-II.bin"));
    let Some((kernal, dos)) = std::fs::read(&kernal).ok().zip(std::fs::read(&dos).ok()) else {
        eprintln!("[skip] sd2iec_jiffydos_gate::{tag}: JiffyDOS_C64.bin / JiffyDOS_1541-II.bin missing in {}", dir.display());
        return None;
    };
    let std_dir = Path::new(ROM_DIR);
    if !std_dir.join("basic-901226-01.bin").exists() {
        eprintln!("[skip] sd2iec_jiffydos_gate::{tag}: standard ROMs absent at {ROM_DIR}");
        return None;
    }
    let p = std::env::temp_dir().join(format!("trx64-jiffyroms-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    for f in ["basic-901226-01.bin", "chargen-901225-01.bin"] {
        std::fs::copy(std_dir.join(f), p.join(f)).unwrap();
    }
    std::fs::write(p.join("kernal-901227-03.bin"), kernal).unwrap();
    std::fs::write(p.join(DOS_1541), dos).unwrap();
    Some(JiffyRoms(p))
}

fn std_roms() -> Option<()> {
    let ok = Path::new(ROM_DIR).join("kernal-901227-03.bin").exists() && Path::new(ROM_DIR).join(DOS_1541).exists();
    if !ok {
        eprintln!("[skip] sd2iec_jiffydos_gate: standard ROMs absent at {ROM_DIR}");
    }
    ok.then_some(())
}

struct Card(PathBuf);

impl Card {
    fn new(tag: &str) -> Card {
        let p = std::env::temp_dir().join(format!("trx64-sd2iec-jiffy-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Card(p)
    }
    fn put(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ── loading a file ──────────────────────────────────────────────────────────────────

const AT: u16 = 0x4000;

/// A PRG that loads to `AT`, `n` bytes of a pattern that tells every byte's place.
fn blob(n: usize) -> Vec<u8> {
    let mut v = AT.to_le_bytes().to_vec();
    v.extend((0..n).map(|i| (i as u8).wrapping_mul(7).wrapping_add((i >> 8) as u8 ^ 0x5a)));
    v
}

fn run_cycles(m: &mut Machine, n: u64) {
    let mut sink = NullSink;
    m.run_for_full(n, &mut sink, |_, _, _, _, _, _, _| {});
}

/// Type `LOAD"name",unit,1`, and run until READY again. Returns (screen, C64 cycles the
/// load took, counted from the RETURN key until BASIC prints READY.).
fn load_abs(m: &mut Machine, name: &str, unit: u8) -> (String, u64) {
    let (s, c, _) = load_abs_seen(m, name, unit);
    (s, c)
}

/// The device's states seen while the LOAD ran (sampled every 499 cycles), as the
/// monitor's `describe` names them.
fn load_abs_seen(m: &mut Machine, name: &str, unit: u8) -> (String, u64, std::collections::BTreeSet<String>) {
    type_in(m, b"\x93");
    frames(m, 3);
    type_in(m, format!("LOAD\"{name}\",{unit},1").as_bytes());
    type_in(m, b"\r");
    let start = m.clk;
    let mut seen = std::collections::BTreeSet::new();
    let mut done = None;
    for _ in 0..60_000_000u64 / 499 {
        run_cycles(m, 499);
        if let Some(f) = m.folder(unit) {
            let d = f.describe();
            let line = d.lines().find(|l| l.contains("line:")).unwrap_or("");
            seen.insert(line.split(',').nth(1).unwrap_or("").trim().split_whitespace().next().unwrap_or("").to_string());
        }
        // The screen is only read once per frame's worth of cycles.
        if (m.clk - start) % 19_656 < 499 {
            let s = screen(m);
            if (s.contains("READY.") && !s.trim_end().ends_with(&format!(",{unit},1"))) || s.contains("ERROR") {
                done = Some(m.clk);
                break;
            }
        }
    }
    let end = done.unwrap_or_else(|| panic!("LOAD {name} never finished:\n{}", screen(m)));
    (screen(m), end - start, seen)
}

fn ram(m: &Machine, at: u16, n: usize) -> Vec<u8> {
    (0..n).map(|i| m.read_full(at.wrapping_add(i as u16))).collect()
}

// ── 1. the oracle: a JiffyDOS KERNAL and a JiffyDOS 1541-II ─────────────────────────

fn booted_1541_with_jiffy(roms: &JiffyRoms, d64: Vec<u8>) -> Machine {
    let mut m = Machine::new();
    m.boot_from_dir(&roms.0).expect("boot ROMs");
    m.drive8
        .mount(trx64_core::drive::DiskImage { kind: DiskKind::D64, bytes: d64, backing_path: None, read_only: false })
        .expect("mount");
    frames(&mut m, 250);
    m
}

#[test]
fn oracle_a_jiffydos_kernal_loads_from_a_jiffydos_1541() {
    let Some(roms) = jiffy_roms("oracle") else { return };
    let prg = blob(1500);
    let d64 = d64_with(b"ORACLE", &[(b"BLOB", 0x82, prg.clone())]);
    let mut m = booted_1541_with_jiffy(&roms, d64);
    let s = screen(&m);
    assert!(s.contains("READY."), "{s}");
    let (out, cyc) = load_abs(&mut m, "BLOB", 8);
    assert!(!out.contains("ERROR"), "{out}");
    assert_eq!(ram(&m, AT, prg.len() - 2), prg[2..], "byte for byte");
    eprintln!("[oracle] JiffyDOS KERNAL + JiffyDOS 1541-II: LOAD of {} bytes took {cyc} cycles", prg.len() - 2);
}

/// The same file, the standard KERNAL and the standard 1541: the cycles to compare with.
#[test]
fn oracle_standard_kernal_and_1541_for_comparison() {
    if std_roms().is_none() {
        return;
    }
    let prg = blob(1500);
    let d64 = d64_with(b"ORACLE", &[(b"BLOB", 0x82, prg.clone())]);
    let mut m = Machine::new();
    m.boot_from_dir(Path::new(ROM_DIR)).expect("boot ROMs");
    m.drive8
        .mount(trx64_core::drive::DiskImage { kind: DiskKind::D64, bytes: d64, backing_path: None, read_only: false })
        .expect("mount");
    frames(&mut m, 250);
    let (out, cyc) = load_abs(&mut m, "BLOB", 8);
    assert!(!out.contains("ERROR"), "{out}");
    assert_eq!(ram(&m, AT, prg.len() - 2), prg[2..], "byte for byte");
    eprintln!("[oracle] standard KERNAL + standard 1541: LOAD of {} bytes took {cyc} cycles", prg.len() - 2);
}


// ── 2. JiffyDOS KERNAL + SD2IEC ─────────────────────────────────────────────────────

fn jiffy_at9(roms: &JiffyRoms, root: &Path, opts: Sd2iecOpts) -> Machine {
    let mut m = Machine::new();
    m.boot_from_dir(&roms.0).expect("boot ROMs");
    m.attach_sd2iec(9, Arc::new(CardSource::new(root).unwrap()), opts).expect("attach");
    frames(&mut m, 170);
    m
}

fn standard_at9(root: &Path, opts: Sd2iecOpts) -> Machine {
    let mut m = Machine::new();
    m.boot_from_dir(Path::new(ROM_DIR)).expect("boot ROMs");
    m.attach_sd2iec(9, Arc::new(CardSource::new(root).unwrap()), opts).expect("attach");
    frames(&mut m, 170);
    m
}

fn events(m: &mut Machine) -> Vec<String> {
    m.folder_mut(9).unwrap().take_events().into_iter().map(|e| e.text).collect()
}

/// A D64 with the file, and a D81 with it, each as the image file on a card.
fn images(c: &Card, prg: &[u8]) -> [(&'static str, PathBuf); 2] {
    let d64 = c.put("t.d64", &d64_with(b"JIFFY", &[(b"BLOB", 0x82, prg.to_vec())]));
    let d81 = c.put("t.d81", &D81::new(b"JIFFY", *b"JD").add(b"BLOB", 0x82, prg, (39, 5)).bytes);
    [("D64", d64), ("D81", d81)]
}

fn check_load(m: &mut Machine, prg: &[u8], what: &str) -> (u64, std::collections::BTreeSet<String>) {
    let (out, cyc, seen) = load_abs_seen(m, "BLOB", 9);
    assert!(!out.contains("ERROR"), "{what}: {out}");
    let n = prg.len() - 2;
    assert_eq!(ram(m, AT, n), prg[2..], "{what}: byte for byte");
    let end = AT as usize + n;
    assert_eq!((m.read_full(0xae), m.read_full(0xaf)), (end as u8, (end >> 8) as u8), "{what}: end address");
    (cyc, seen)
}

#[test]
fn a_jiffydos_kernal_loads_every_length_from_d64_and_d81() {
    let Some(roms) = jiffy_roms("loads") else { return };
    let c = Card::new("loads");
    // Around the block edges: a block holds 254 bytes of the file, the first two are the
    // address. 252 payload bytes is the first block exactly.
    let lens = [1usize, 2, 250, 251, 252, 253, 254, 255, 256, 505, 506, 507, 508, 509, 510, 5000];
    for len in lens {
        let prg = blob(len);
        for (kind, file) in images(&c, &prg) {
            let mut m = jiffy_at9(&roms, &file, Sd2iecOpts::default());
            let (cyc, seen) = check_load(&mut m, &prg, &format!("{kind}, {len} bytes"));
            let ev = events(&mut m);
            assert!(ev.iter().any(|e| e.contains("JiffyDOS")), "{kind} {len}: {ev:?}");
            assert!(seen.contains("JtPair"), "{kind} {len}: the Jiffy states were not seen: {seen:?}");
            eprintln!("[jiffy] {kind} {len:>5} bytes: {cyc} cycles");
        }
    }
}

#[test]
fn jiffydos_is_far_faster_than_the_standard_kernal() {
    let Some(roms) = jiffy_roms("speed") else { return };
    if std_roms().is_none() {
        return;
    }
    let c = Card::new("speed");
    let prg = blob(5000);
    let [(_, d64), (_, d81)] = images(&c, &prg);
    for (kind, file) in [("D64", d64), ("D81", d81)] {
        let mut j = jiffy_at9(&roms, &file, Sd2iecOpts::default());
        let (cj, seen) = check_load(&mut j, &prg, &format!("jiffy {kind}"));
        let mut s = standard_at9(&file, Sd2iecOpts::default());
        let (cs, seen_std) = check_load(&mut s, &prg, &format!("standard {kind}"));
        eprintln!("[speed] {kind} 5000 bytes: JiffyDOS KERNAL {cj} cycles, standard KERNAL {cs} cycles ({:.1}x)", cs as f64 / cj as f64);
        assert!(cj * 3 < cs, "{kind}: {cj} against {cs}");
        assert!(seen.contains("JtPair") && !seen_std.contains("JtPair"), "{seen:?} / {seen_std:?}");
        assert!(events(&mut s).iter().all(|e| !e.contains("JiffyDOS")), "a standard KERNAL is not probed");
    }
}

#[test]
fn the_directory_lists_and_a_missing_file_is_an_error() {
    let Some(roms) = jiffy_roms("dir") else { return };
    let c = Card::new("dir");
    let prg = blob(300);
    let file = images(&c, &prg)[0].1.clone();
    let mut m = jiffy_at9(&roms, &file, Sd2iecOpts::default());
    let (header, files, free) = parse_listing(&load_dir(&mut m, 9));
    assert!(header.expect("a header line").starts_with("JIFFY"));
    assert_eq!(files.iter().map(|f| (f.1.as_str(), f.0)).collect::<Vec<_>>(), [("BLOB", 2)]);
    assert!(free.is_some());
    assert!(events(&mut m).iter().any(|e| e.contains("JiffyDOS")));

    let (out, cyc) = load_abs(&mut m, "NOPE", 9);
    assert!(out.contains("FILE NOT FOUND"), "{out}");
    eprintln!("[jiffy] a missing file ended after {cyc} cycles");
    // The device is not stuck: the file loads after it.
    check_load(&mut m, &prg, "after the error");
    assert!(error_channel(&mut m, 9).contains("OK"), "status OK");
}

#[test]
fn save_to_a_card_folder_writes_the_exact_bytes() {
    let Some(roms) = jiffy_roms("save") else { return };
    let c = Card::new("save");
    c.put("keep.prg", &[1, 2, 3]);
    for lines in [1usize, 5, 20, 60] {
        let prg = basic_prg(lines);
        let mut m = jiffy_at9(&roms, &c.0, Sd2iecOpts::default());
        m.poke(0x0801, &prg[2..]);
        let end = 0x0801 + (prg.len() - 2) as u16;
        for zp in [0x2d, 0x2f, 0x31] {
            m.poke(zp, &end.to_le_bytes());
        }
        let out = command(&mut m, format!("SAVE\"NEW{lines}\",9\r").as_bytes(), 3000);
        assert!(!out.contains("ERROR"), "{out}");
        frames(&mut m, 10);
        assert!(events(&mut m).iter().any(|e| e.contains("JiffyDOS")));
        assert_eq!(std::fs::read(c.0.join(format!("new{lines}.prg"))).unwrap(), prg, "{lines} lines ({} bytes)", prg.len());
        assert!(error_channel(&mut m, 9).contains("OK"), "status OK after SAVE");
    }
    assert_eq!(std::fs::read(c.0.join("keep.prg")).unwrap(), [1, 2, 3]);
}

#[test]
fn commands_and_the_error_channel_go_over_the_jiffy_protocol_too() {
    let Some(roms) = jiffy_roms("cmd") else { return };
    let c = Card::new("cmd");
    c.put("old.prg", &[1, 2, 3, 4]);
    let mut m = jiffy_at9(&roms, &c.0, Sd2iecOpts::default());
    let out = command(&mut m, b"OPEN15,9,15,\"R:NEWNAME=OLD\":CLOSE15\r", 600);
    assert!(!out.contains("ERROR"), "{out}");
    frames(&mut m, 20);
    assert!(c.0.join("newname.prg").exists() && !c.0.join("old.prg").exists());
    let st = error_channel(&mut m, 9);
    assert!(st.contains("OK"), "{st}");
    assert!(events(&mut m).iter().any(|e| e.contains("JiffyDOS")));
}

#[test]
fn a_checkpoint_in_the_middle_of_a_jiffy_load() {
    let Some(roms) = jiffy_roms("cp") else { return };
    let c = Card::new("cp");
    let prg = blob(5000);
    let file = images(&c, &prg)[1].1.clone();
    let mut m = jiffy_at9(&roms, &file, Sd2iecOpts::default());
    type_in(&mut m, b"\x93LOAD\"BLOB\",9,1\r");
    // Into the block loop: some Jiffy byte state, not just the lines at rest.
    let mut half = String::new();
    for _ in 0..4000 {
        run_cycles(&mut m, 997);
        half = m.folder(9).unwrap().describe();
        if half.contains("JtPair") || half.contains("JtSpin") {
            break;
        }
    }
    assert!(half.contains("JtPair") || half.contains("JtSpin"), "mid-load: {half}");

    let blob_1541 = capture_drive1541(&mut m.drive8);
    let overlay = capture_drive_disk_image(&m.drive8);
    let cp = capture_runtime_checkpoint(&mut m, "", "d64", Some(&blob_1541), overlay.as_deref(), None, None);
    let mut r = Machine::new();
    r.boot_from_dir(&roms.0).expect("boot ROMs");
    restore_runtime_checkpoint(&mut r, &cp).expect("restore");
    assert_eq!(r.folder(9).unwrap().describe(), half);
    for m in [&mut m, &mut r] {
        frames(m, 600);
        assert!(screen(m).contains("READY."), "{}", screen(m));
        assert_eq!(ram(m, AT, prg.len() - 2), prg[2..], "byte for byte");
    }
}
