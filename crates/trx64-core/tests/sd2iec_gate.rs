//! The SD2IEC device (issue #5): its side of the serial bus, and D64/D81 images.
//!
//! The first half talks to the device on bare lines and measures it against the times of
//! sd2iec's `iec.c`. The second boots the real machine and goes through the KERNAL.
//!
//!   cargo test --release -p trx64-core --test sd2iec_gate -- --nocapture

#![allow(dead_code, unused_macros)]

include!("common/d81_kit.rs");

use std::sync::Arc;

use trx64_core::c64re_snapshot::{capture_runtime_checkpoint, restore_runtime_checkpoint};
use trx64_core::cbm_image::CardSource;
use trx64_core::drive_snapshot::{capture_drive1541, capture_drive_disk_image};
use trx64_core::folder_device::FolderDevice;
use trx64_core::iec_device::{IecDevice, IecLines};
use trx64_core::sd2iec::{Sd2iecOpts, Sd2iecTimes};

// ── a card, removed on drop ─────────────────────────────────────────────────────────

struct Card(PathBuf);

impl Card {
    fn new(tag: &str) -> Card {
        let p = std::env::temp_dir().join(format!("trx64-sd2iec-{tag}-{}", std::process::id()));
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

// ── the device on bare lines: 1 MHz, so a cycle is a microsecond ────────────────────

struct Bus {
    dev: FolderDevice,
    t: u64,
    c64: IecLines,
}

impl Bus {
    fn new(root: &Path, times: Sd2iecTimes) -> Bus {
        let src = Arc::new(CardSource::new(root).unwrap());
        let dev = FolderDevice::new_sd2iec(9, src, &Sd2iecOpts { times, ..Default::default() }, 1_000_000);
        Bus { dev, t: 0, c64: IecLines::RELEASED }
    }
    fn set(&mut self, f: impl FnOnce(&mut IecLines)) {
        f(&mut self.c64);
        self.dev.clock_to(self.t, self.c64);
    }
    fn wait(&mut self, us: u64) {
        for _ in 0..us {
            self.t += 1;
            self.dev.clock_to(self.t, self.c64);
        }
    }
    /// (CLK, DATA) on the wire.
    fn wire(&self) -> (bool, bool) {
        let l = self.c64.with(self.dev.outputs());
        (l.clk, l.data)
    }
    /// Microseconds until the wire satisfies `f`; panics after `max`.
    fn until(&mut self, what: &str, max: u64, f: impl Fn((bool, bool)) -> bool) -> u64 {
        for n in 0..=max {
            if f(self.wire()) {
                return n;
            }
            self.wait(1);
        }
        panic!("{what}: not within {max} us ({})", self.dev.describe());
    }
    fn atn(&mut self) {
        self.set(|l| {
            l.atn = false;
            l.clk = false;
            l.data = true;
        });
        self.wait(1000);
    }
    /// Send `b` as the KERNAL does. `gap7` stretches CLK low before bit 7.
    fn send(&mut self, b: u8, eoi: bool, gap7: u64) {
        self.set(|l| l.clk = true);
        self.until("ready for data", 100_000, |w| w.1);
        if eoi {
            self.until("EOI answered", 400, |w| !w.1);
            self.until("EOI pulse over", 100, |w| w.1);
        }
        self.wait(20);
        self.set(|l| l.clk = false);
        for i in 0..8 {
            self.wait(if i == 7 { 40 + gap7 } else { 40 });
            self.set(|l| l.data = b >> i & 1 != 0);
            self.wait(10);
            self.set(|l| l.clk = true);
            self.wait(20);
            self.set(|l| {
                l.clk = false;
                l.data = true;
            });
        }
        self.until("frame acknowledge", 1000, |w| !w.1);
        self.wait(100);
    }
    fn atn_up(&mut self) {
        self.set(|l| l.atn = true);
    }
    fn open(&mut self, name: &[u8]) {
        self.atn();
        self.send(0x29, false, 0);
        self.send(0xf0, false, 0);
        self.atn_up();
        self.wait(50);
        for (i, &b) in name.iter().enumerate() {
            self.send(b, i + 1 == name.len(), 0);
        }
        self.unlisten();
    }
    fn unlisten(&mut self) {
        self.atn();
        self.send(0x3f, false, 0);
        self.atn_up();
        self.set(|l| l.clk = true);
    }
    /// TALK 9 on channel 0 up to the device holding CLK.
    fn talk(&mut self) {
        self.atn();
        self.send(0x49, false, 0);
        self.send(0x60, false, 0);
        self.set(|l| l.data = false);
        self.atn_up();
        self.set(|l| l.clk = true);
        self.until("turnaround", 200, |w| !w.0);
    }
    /// Receive a byte: (byte, CLK-high times of its bits, whether EOI was signalled).
    fn receive(&mut self) -> (u8, Vec<u64>, bool) {
        self.until("ready to send", 20_000, |w| w.0);
        self.wait(10);
        self.set(|l| l.data = true);
        let mut eoi = false;
        let mut n = 0;
        while self.wire().0 {
            self.wait(1);
            n += 1;
            if n == 300 {
                eoi = true;
                self.set(|l| l.data = false);
                self.wait(60);
                self.set(|l| l.data = true);
            }
            assert!(n < 1000, "the talker never started ({})", self.dev.describe());
        }
        let (mut b, mut high) = (0, Vec::new());
        for i in 0..8 {
            self.until("bit", 500, |w| w.0);
            b |= (self.wire().1 as u8) << i;
            high.push(self.until("bit end", 500, |w| !w.0));
        }
        self.wait(40);
        self.set(|l| l.data = false);
        self.wait(30);
        (b, high, eoi)
    }
}

fn card_with_file(tag: &str) -> Card {
    let c = Card::new(tag);
    c.put("f.prg", &[0x00, 0xc0, 0xa5]);
    c
}

const QUICK: Sd2iecTimes = Sd2iecTimes { open_us: 1000, sector_us: 100 };

#[test]
fn bytes_both_ways_with_the_times_of_iec_c() {
    let c = card_with_file("bare");
    let mut b = Bus::new(&c.0, QUICK);
    b.open(b"F");
    b.wait(2000);
    assert_eq!(b.dev.status_text(), "00, OK,00,00");
    b.talk();
    let mut got = Vec::new();
    for i in 0..3 {
        let (v, high, eoi) = b.receive();
        got.push(v);
        assert_eq!(high, vec![75; 8], "a bit is valid for 75 us");
        assert_eq!(eoi, i == 2, "EOI on the last byte only");
    }
    assert_eq!(got, [0x00, 0xc0, 0xa5]);
    // All sent: both lines go up by themselves.
    b.set(|l| l.data = true);
    b.wait(300);
    assert_eq!(b.wire(), (true, true));
}

#[test]
fn eoi_is_taken_after_256_us_under_atn_too() {
    let c = card_with_file("eoi");
    let mut b = Bus::new(&c.0, QUICK);
    b.atn();
    b.set(|l| l.clk = true);
    b.until("ready for data", 100, |w| w.1);
    assert_eq!(b.until("EOI answered", 400, |w| !w.1), 256);
    assert_eq!(b.until("EOI pulse over", 200, |w| w.1), 73);
}

#[test]
fn the_waits_for_a_listener_have_no_timeout() {
    let c = card_with_file("wait");
    let mut b = Bus::new(&c.0, QUICK);
    b.open(b"F");
    b.wait(2000);
    b.talk();
    b.receive();
    b.receive();
    // The last byte: the listener is ready but never answers the EOI.
    b.until("ready to send", 2000, |w| w.0);
    b.set(|l| l.data = true);
    b.wait(1_000_000);
    assert_eq!(b.wire(), (true, true), "still waiting after a second");
    b.set(|l| l.data = false);
    b.wait(60);
    b.set(|l| l.data = true);
    b.until("the byte after all", 200, |w| !w.0);
}

#[test]
fn data_low_at_a_bit_start_aborts_the_talk() {
    let c = card_with_file("abort");
    let mut b = Bus::new(&c.0, QUICK);
    b.open(b"F");
    b.wait(2000);
    b.talk();
    b.until("ready to send", 2000, |w| w.0);
    b.set(|l| l.data = true);
    b.until("the byte starts", 200, |w| !w.0);
    b.until("bit 0", 300, |w| w.0);
    b.set(|l| l.data = false);
    b.wait(300);
    b.set(|l| l.data = true);
    b.wait(5);
    assert_eq!(b.wire(), (true, true), "lines released: {}", b.dev.describe());
    b.wait(5000);
    assert_eq!(b.wire(), (true, true));
}

/// The name is looked up after UNLISTEN. An ATN in that time is answered by the interrupt
/// (DATA low), but the first byte under it is taken only when the file is open.
#[test]
fn a_device_busy_with_open_answers_atn_but_takes_no_byte() {
    let c = card_with_file("busy");
    let mut b = Bus::new(&c.0, Sd2iecTimes { open_us: 50_000, sector_us: 100 });
    b.open(b"F");
    b.wait(1000);
    assert_eq!(b.wire(), (true, true), "nothing on the bus shows that it is busy");
    b.atn();
    assert!(!b.wire().1, "here");
    b.set(|l| l.clk = true);
    let n = b.until("ready for data", 100_000, |w| w.1);
    assert!((45_000..50_000).contains(&n), "{n} us");
}

#[test]
fn a_gap_before_bit_seven_is_a_jiffydos_probe() {
    let c = card_with_file("jiffy");
    let probed = |gap: u64, first: u8| {
        let mut b = Bus::new(&c.0, QUICK);
        b.atn();
        b.send(first, false, gap);
        b.send(0x6f, false, 0);
        b.atn_up();
        b.wait(300);
        b.dev.take_events().iter().any(|e| e.text.contains("JiffyDOS"))
    };
    assert!(!probed(0, 0x29) && !probed(120, 0x29), "a short gap is none");
    assert!(probed(400, 0x29), "400 us more is one");
}

#[test]
fn a_name_without_eoi_is_never_opened() {
    let c = card_with_file("noeoi");
    let mut b = Bus::new(&c.0, QUICK);
    b.atn();
    b.send(0x29, false, 0);
    b.send(0xf0, false, 0);
    b.atn_up();
    b.wait(50);
    b.send(b'F', false, 0);
    b.unlisten();
    b.wait(5000);
    assert!(b.dev.status_text().starts_with("73,SD2IEC"), "{}", b.dev.status_text());
}

// ── through the KERNAL ──────────────────────────────────────────────────────────────

fn roms() -> bool {
    let ok = Path::new(ROM_DIR).join("kernal-901227-03.bin").exists() && Path::new(ROM_DIR).join(DOS_1541).exists();
    if !ok {
        eprintln!("[skip] sd2iec_gate: ROMs absent at {ROM_DIR}");
    }
    ok
}

fn booted_at9(root: &Path, opts: Sd2iecOpts) -> Machine {
    let mut m = Machine::new();
    m.boot_from_dir(Path::new(ROM_DIR)).expect("boot ROMs");
    m.attach_sd2iec(9, Arc::new(CardSource::new(root).unwrap()), opts).expect("attach");
    frames(&mut m, 170);
    m
}

fn send_command(m: &mut Machine, cmd: &str) {
    command(m, b"NEW\r", 100);
    let out = command(m, format!("OPEN15,9,15,{cmd}:CLOSE15\r").as_bytes(), 600);
    assert!(!out.contains("ERROR"), "{out}");
}

#[test]
fn a_d81_at_the_root_loads_byte_for_byte() {
    if !roms() {
        return;
    }
    let c = Card::new("d81");
    let (img, prg) = load_image();
    let file = c.put("disk.d81", &img);
    let mut m = booted_at9(&file, Sd2iecOpts::default());
    let status = error_channel(&mut m, 9);
    assert!(status.contains("73") && status.contains("SD2IEC"), "{status}");
    let out = command(&mut m, b"LOAD\"FILE\",9\r", 3000);
    assert!(out.contains("LOADING") && !out.contains("ERROR"), "{out}");
    frames(&mut m, 5);
    // BASIC relinks the lines it loaded; they were linked for $0801 already.
    assert!(loaded(&m, &prg) == prg[2..], "byte for byte");
    command(&mut m, b"NEW\r", 100);
    let out = command(&mut m, b"LOAD\"NOPE\",9\r", 3000);
    assert!(out.contains("FILE NOT FOUND"), "{out}");
    assert_eq!(std::fs::read(&file).unwrap(), img, "the image is untouched");
}

#[test]
fn the_directory_of_a_d81_is_the_images_own() {
    if !roms() {
        return;
    }
    let c = Card::new("dir");
    let img = directory_image();
    let file = c.put("disk.d81", &img);
    let mut m = booted_at9(&file, Sd2iecOpts::default());
    let (header, files, free) = parse_listing(&load_dir(&mut m, 9));
    let want = static_dir(&img);
    let header = header.expect("a header line");
    assert!(header.starts_with(want.name.trim()) && header.contains("81 3D"), "{header}");
    let got: Vec<_> = files.iter().map(|f| (f.1.as_str(), f.0)).collect();
    let listed: Vec<_> = want.files.iter().map(|f| (f.0.trim(), f.2)).collect();
    assert_eq!(got, listed, "names and blocks, in disk order");
    assert_eq!(free, Some(want.blocks_free));
}

#[test]
fn a_card_with_images_in_it() {
    if !roms() {
        return;
    }
    let c = Card::new("card");
    let prg = basic_prg(20);
    c.put("game.d64", &d64_with(b"GAME DISK", &[(b"ZZZ", 0x82, basic_prg(2)), (b"MAIN", 0x82, prg.clone())]));
    c.put("plain.prg", &basic_prg(5));
    let mut m = booted_at9(&c.0, Sd2iecOpts::default());
    assert!(load_dir(&mut m, 9).contains("GAME.D64"), "the image is a file of the card");

    send_command(&mut m, "\"CD:GAME.D64\"");
    let dir = load_dir(&mut m, 9);
    assert!(dir.contains("GAME DISK") && dir.contains("MAIN"), "{dir}");
    assert!(dir.find("ZZZ") < dir.find("MAIN"), "disk order, not sorted:\n{dir}");
    command(&mut m, b"NEW\r", 100);
    let out = command(&mut m, b"LOAD\"MAIN\",9\r", 3000);
    assert!(!out.contains("ERROR"), "{out}");
    frames(&mut m, 5);
    assert!(loaded(&m, &prg) == prg[2..], "byte for byte");

    // An image is read-only.
    command(&mut m, b"SAVE\"NEW\",9\r", 1500);
    assert!(error_channel(&mut m, 9).contains("26"), "WRITE PROTECT ON");

    // Back on the card, where SAVE works.
    send_command(&mut m, "\"CD:\"+CHR$(95)");
    m.poke(0x0801, &prg[2..]);
    let end = 0x0801 + (prg.len() - 2) as u16;
    for zp in [0x2d, 0x2f, 0x31] {
        m.poke(zp, &end.to_le_bytes());
    }
    let out = command(&mut m, b"SAVE\"NEW\",9\r", 3000);
    assert!(!out.contains("ERROR"), "{out}");
    frames(&mut m, 10);
    assert_eq!(std::fs::read(c.0.join("new.prg")).unwrap(), prg);
}

#[test]
fn a_checkpoint_in_the_middle_of_a_load() {
    if !roms() {
        return;
    }
    let c = Card::new("cp");
    let (img, prg) = load_image();
    let file = c.put("disk.d81", &img);
    let mut m = booted_at9(&file, Sd2iecOpts::default());
    type_in(&mut m, b"\x93LOAD\"FILE\",9\r");
    frames(&mut m, 90);
    let half = m.folder(9).unwrap().describe();
    assert!(half.contains("read Prg"), "mid-load: {half}");

    let blob = capture_drive1541(&mut m.drive8);
    let overlay = capture_drive_disk_image(&m.drive8);
    let cp = capture_runtime_checkpoint(&mut m, "", "d64", Some(&blob), overlay.as_deref(), None, None);
    let mut r = Machine::new();
    r.boot_from_dir(Path::new(ROM_DIR)).expect("boot ROMs");
    restore_runtime_checkpoint(&mut r, &cp).expect("restore");
    assert_eq!(r.folder(9).unwrap().describe(), half);
    assert_eq!(r.folder(9).unwrap().profile_name(), "sd2iec");
    for m in [&mut m, &mut r] {
        frames(m, 600);
        assert!(screen(m).contains("READY."), "{}", screen(m));
        assert!(loaded(m, &prg) == prg[2..], "byte for byte");
    }
}
