//! Spec 927 part A2 gate: the Kawari's two SPI devices, bit-banged the way Randy Rossi's
//! updater (`disks/util/common/flash.c`) does it: SPI mode 3, DI set while the clock is low,
//! rising edge latches, DO sampled after the rising edge (it was shifted on the falling one).

use trx64_core::m95160::{M95160, M95160_WRITE_BUSY_CYCLES};
use trx64_core::spi_flash::{
    SpiFlash, SpiFlashType, W25_PROGRAM_BUSY_CYCLES, W25_SECTOR_ERASE_BUSY_CYCLES,
};

trait Spi {
    fn lines(&mut self, cs: u8, clk: u8, di: u8);
    fn dout(&self) -> u8;
    fn tick(&mut self, cycles: u64);
}
impl Spi for SpiFlash {
    fn lines(&mut self, cs: u8, clk: u8, di: u8) {
        self.set_lines(cs, clk, di)
    }
    fn dout(&self) -> u8 {
        self.read_data()
    }
    fn tick(&mut self, c: u64) {
        self.advance(c)
    }
}
impl Spi for M95160 {
    fn lines(&mut self, cs: u8, clk: u8, di: u8) {
        self.set_lines(cs, clk, di)
    }
    fn dout(&self) -> u8 {
        self.read_data()
    }
    fn tick(&mut self, c: u64) {
        self.advance(c)
    }
}

fn select(d: &mut impl Spi) {
    d.lines(1, 1, 1);
    d.lines(0, 1, 0);
}
fn close(d: &mut impl Spi) {
    d.lines(0, 1, 0); // clock high before S high, as the updater
    d.lines(1, 1, 0);
}
fn xfer(d: &mut impl Spi, byte: u8) -> u8 {
    let mut out = 0;
    for i in (0..8).rev() {
        let bit = (byte >> i) & 1;
        d.lines(0, 0, bit);
        d.lines(0, 1, bit);
        out = (out << 1) | d.dout();
    }
    out
}
/// instr, optional address bytes, write bytes, read count; closes.
fn talk(d: &mut impl Spi, instr: u8, addr: &[u8], wr: &[u8], rd: usize) -> Vec<u8> {
    select(d);
    xfer(d, instr);
    for &a in addr {
        xfer(d, a);
    }
    for &w in wr {
        xfer(d, w);
    }
    let r = (0..rd).map(|_| xfer(d, 0)).collect();
    close(d);
    r
}
fn status(d: &mut impl Spi) -> u8 {
    talk(d, 0x05, &[], &[], 1)[0]
}

fn flash() -> SpiFlash {
    SpiFlash::new(vec![0xff; 2 << 20], SpiFlashType::W25q16jv)
}

// ───────────────────────────────── W25Q16JV ─────────────────────────────────

#[test]
fn w25_jedec_and_device_id() {
    let mut f = flash();
    assert_eq!(talk(&mut f, 0x9f, &[], &[], 4), [0xef, 0x40, 0x15, 0x00], "no dummy bytes");
    // updater: $90 + 24-bit 0, read 2
    assert_eq!(talk(&mut f, 0x90, &[0, 0, 0], &[], 2), [0xef, 0x14]);
    assert_eq!(talk(&mut f, 0x90, &[0, 0, 1], &[], 2), [0x14, 0xef], "odd address swaps");
    assert_eq!(f.flash_type().size(), 2 << 20);
}

#[test]
fn w25_read_streams_and_wraps_at_the_end() {
    let mut img = vec![0xff; 2 << 20];
    img[0x1234] = 0xa5;
    img[0x1235] = 0x5a;
    img[0x1f_ffff] = 0x11;
    img[0] = 0x22;
    let mut f = SpiFlash::new(img, SpiFlashType::W25q16jv);
    assert_eq!(talk(&mut f, 0x03, &[0, 0x12, 0x34], &[], 2), [0xa5, 0x5a]);
    assert_eq!(talk(&mut f, 0x03, &[0x1f, 0xff, 0xff], &[], 2), [0x11, 0x22]);
    assert!(!f.is_dirty());
}

#[test]
fn w25_program_is_gated_by_write_enable_and_ands() {
    let mut f = flash();
    // no WREN: ignored
    talk(&mut f, 0x02, &[0, 0, 0x40], &[0x0f], 0);
    assert_eq!(talk(&mut f, 0x03, &[0, 0, 0x40], &[], 1), [0xff]);
    assert!(!f.is_dirty());
    // WREN: WEL set (status bit 1), program
    talk(&mut f, 0x06, &[], &[], 0);
    assert_eq!(status(&mut f), 0x02);
    talk(&mut f, 0x02, &[0, 0, 0x40], &[0x0f], 0);
    assert!(f.is_dirty());
    assert_eq!(status(&mut f), 0x03, "busy + WEL");
    f.advance(W25_PROGRAM_BUSY_CYCLES as u64 - 1);
    assert_eq!(status(&mut f) & 1, 1, "still busy one cycle early");
    f.advance(1);
    assert_eq!(status(&mut f), 0x00, "done: busy and WEL both drop");
    // second program ANDs; erased bits cannot come back
    talk(&mut f, 0x06, &[], &[], 0);
    talk(&mut f, 0x02, &[0, 0, 0x40], &[0xf3], 0);
    f.advance(1000);
    assert_eq!(talk(&mut f, 0x03, &[0, 0, 0x40], &[], 1), [0x03]);
}

#[test]
fn w25_page_program_wraps_inside_the_256_byte_page() {
    let mut f = flash();
    talk(&mut f, 0x06, &[], &[], 0);
    talk(&mut f, 0x02, &[0, 1, 0xfe], &[1, 2, 3, 4], 0);
    f.advance(1000);
    assert_eq!(talk(&mut f, 0x03, &[0, 1, 0xfe], &[], 2), [1, 2]);
    assert_eq!(talk(&mut f, 0x03, &[0, 1, 0x00], &[], 2), [3, 4], "wrapped to the page start");
    assert_eq!(talk(&mut f, 0x03, &[0, 2, 0x00], &[], 1), [0xff], "next page untouched");
}

#[test]
fn w25_ignores_everything_but_status_and_reset_while_busy() {
    let mut f = flash();
    talk(&mut f, 0x06, &[], &[], 0);
    talk(&mut f, 0x02, &[0, 0, 0], &[0x00], 0);
    assert!(f.is_busy());
    assert_eq!(talk(&mut f, 0x9f, &[], &[], 1), [0x00], "ID not answered while busy");
    talk(&mut f, 0x04, &[], &[], 0);
    assert_eq!(status(&mut f), 0x03, "WRDI ignored: WEL (set by the running op) stays until it ends");
    f.advance(400);
    assert_eq!(talk(&mut f, 0x9f, &[], &[], 1), [0xef]);
}

#[test]
fn w25_sector_erase_4k_gated_aligned_and_busy_45000() {
    let mut img = vec![0u8; 2 << 20];
    img[0x2fff] = 0x00;
    let mut f = SpiFlash::new(img, SpiFlashType::W25q16jv);
    talk(&mut f, 0x20, &[0, 0x10, 0x00], &[], 0);
    assert_eq!(talk(&mut f, 0x03, &[0, 0x10, 0x00], &[], 1), [0x00], "no WREN: no erase");
    talk(&mut f, 0x06, &[], &[], 0);
    talk(&mut f, 0x20, &[0, 0x10, 0x80], &[], 0); // any address inside the sector
    assert!(f.is_busy());
    assert_eq!(talk(&mut f, 0x03, &[0, 0x10, 0x00], &[], 1), [0x00], "busy: READ ignored");
    f.advance(W25_SECTOR_ERASE_BUSY_CYCLES as u64);
    assert_eq!(talk(&mut f, 0x03, &[0, 0x10, 0x00], &[], 1), [0xff]);
    assert_eq!(talk(&mut f, 0x03, &[0, 0x1f, 0xff], &[], 1), [0xff], "last byte of the sector");
    assert_eq!(talk(&mut f, 0x03, &[0, 0x0f, 0xff], &[], 1), [0x00], "sector below survives");
    assert_eq!(talk(&mut f, 0x03, &[0, 0x20, 0x00], &[], 1), [0x00], "sector above survives");
}

#[test]
fn w25_write_disable_reset_pair_and_unknown_commands() {
    let mut f = flash();
    talk(&mut f, 0x06, &[], &[], 0);
    talk(&mut f, 0x04, &[], &[], 0);
    assert_eq!(status(&mut f), 0x00, "WRDI clears WEL");
    // $99 alone does nothing; $66,$99 ends a busy state
    talk(&mut f, 0x06, &[], &[], 0);
    talk(&mut f, 0x02, &[0, 0, 0], &[0], 0);
    talk(&mut f, 0x99, &[], &[], 0);
    assert!(f.is_busy());
    talk(&mut f, 0x66, &[], &[], 0);
    talk(&mut f, 0x99, &[], &[], 0);
    assert!(!f.is_busy());
    assert_eq!(status(&mut f), 0x00);
    // not implemented: ignored and counted (chip erase, 32K/64K block erase)
    for c in [0xc7u8, 0x52, 0xd8] {
        talk(&mut f, c, &[0, 0, 0], &[], 0);
    }
    assert_eq!(f.unknown_commands, 3);
    assert_eq!(talk(&mut f, 0x03, &[0, 0, 0], &[], 1), [0x00], "nothing erased");
}

#[test]
fn w25_deselect_off_a_byte_boundary_aborts() {
    let mut f = flash();
    talk(&mut f, 0x06, &[], &[], 0);
    select(&mut f);
    for b in [0x02u8, 0, 0, 0, 0x00] {
        xfer(&mut f, b);
    }
    for _ in 0..3 {
        f.lines(0, 0, 0);
        f.lines(0, 1, 0);
    }
    close(&mut f);
    assert!(!f.is_dirty(), "3 stray bits: the program does not run");
}

#[test]
fn w25_snapshot_mid_command_resumes_exactly() {
    let mut img = vec![0xff; 2 << 20];
    for i in 0..8 {
        img[0x500 + i] = 0x10 + i as u8;
    }
    let mut f = SpiFlash::new(img.clone(), SpiFlashType::W25q16jv);
    // READ mid-stream: two bytes out, snapshot, continue
    select(&mut f);
    for b in [0x03u8, 0, 5, 0] {
        xfer(&mut f, b);
    }
    assert_eq!([xfer(&mut f, 0), xfer(&mut f, 0)], [0x10, 0x11]);
    let snap = f.w25_snapshot();
    let want = [xfer(&mut f, 0), xfer(&mut f, 0)];
    let mut g = SpiFlash::new(img.clone(), SpiFlashType::W25q16jv);
    g.w25_restore(&snap);
    assert_eq!([xfer(&mut g, 0), xfer(&mut g, 0)], want);
    assert_eq!(want, [0x12, 0x13]);

    // program mid-data with a busy-free state, snapshot between data bytes
    let mut f = SpiFlash::new(img.clone(), SpiFlashType::W25q16jv);
    talk(&mut f, 0x06, &[], &[], 0);
    select(&mut f);
    for b in [0x02u8, 0, 0, 0x10, 0xaa] {
        xfer(&mut f, b);
    }
    let snap = f.w25_snapshot();
    let mut g = SpiFlash::new(img, SpiFlashType::W25q16jv);
    g.w25_restore(&snap);
    xfer(&mut g, 0x55);
    close(&mut g);
    assert!(g.is_busy());
    g.advance(400);
    assert_eq!(talk(&mut g, 0x03, &[0, 0, 0x10], &[], 2), [0xaa, 0x55]);

    // busy countdown rides in the snapshot
    let mut h = flash();
    talk(&mut h, 0x06, &[], &[], 0);
    talk(&mut h, 0x20, &[0, 0, 0], &[], 0);
    h.advance(1000);
    let s = h.w25_snapshot();
    let mut k = flash();
    k.w25_restore(&s);
    k.advance(W25_SECTOR_ERASE_BUSY_CYCLES as u64 - 1000 - 1);
    assert!(k.is_busy());
    k.advance(1);
    assert!(!k.is_busy());
}

#[test]
fn w25_image_round_trip_and_dirty_flag() {
    let mut f = flash();
    talk(&mut f, 0x06, &[], &[], 0);
    talk(&mut f, 0x02, &[0x12, 0x34, 0x56], &[0xde, 0xad], 0);
    assert!(f.is_dirty());
    let saved = f.image().to_vec();
    f.clear_dirty();
    assert!(!f.is_dirty());
    let mut g = flash();
    g.load_image(&saved);
    assert!(!g.is_dirty());
    assert_eq!(talk(&mut g, 0x03, &[0x12, 0x34, 0x56], &[], 2), [0xde, 0xad]);
    // a short image is padded with $FF
    g.load_image(&[1, 2, 3]);
    assert_eq!(g.image().len(), 2 << 20);
    assert_eq!(g.image()[3], 0xff);
}

// ───────────────────────────────── M95160 ─────────────────────────────────

fn wren(e: &mut M95160) {
    talk(e, 0x06, &[], &[], 0);
}

#[test]
fn eeprom_factory_state_is_erased() {
    let mut e = M95160::new();
    assert!(e.image().iter().all(|&b| b == 0xff));
    assert_eq!(talk(&mut e, 0x03, &[0, 0], &[], 4), [0xff; 4], "no magic V I C 2");
    assert_eq!(talk(&mut e, 0x83, &[0, 0], &[], 4), [0x20, 0x00, 0x0b, 0xff]);
    assert_eq!(talk(&mut e, 0x83, &[0x04, 0], &[], 1), [0], "ID page not locked");
}

#[test]
fn eeprom_write_enable_status_and_write_gating() {
    let mut e = M95160::new();
    assert_eq!(status(&mut e), 0x00);
    // the updater's write_byte: WREN, WRITE, poll
    talk(&mut e, 0x02, &[0, 5], &[0x42], 0);
    assert_eq!(talk(&mut e, 0x03, &[0, 5], &[], 1), [0xff], "no WREN: ignored");
    wren(&mut e);
    assert_eq!(status(&mut e), 0x02);
    talk(&mut e, 0x02, &[0, 5], &[0x42], 0);
    assert!(e.is_dirty());
    assert_eq!(status(&mut e), 0x03);
    e.advance(M95160_WRITE_BUSY_CYCLES as u64 - 1);
    assert_eq!(status(&mut e) & 1, 1);
    e.advance(1);
    assert_eq!(status(&mut e), 0x00, "WIP and WEL drop");
    assert_eq!(talk(&mut e, 0x03, &[0, 5], &[], 1), [0x42]);
    wren(&mut e);
    talk(&mut e, 0x04, &[], &[], 0);
    assert_eq!(status(&mut e), 0x00, "WRDI");
}

#[test]
fn eeprom_busy_answers_only_status() {
    let mut e = M95160::new();
    wren(&mut e);
    talk(&mut e, 0x02, &[0, 0], &[1], 0);
    assert_eq!(talk(&mut e, 0x03, &[0, 0], &[], 1), [0x00], "READ ignored while busy");
    talk(&mut e, 0x04, &[], &[], 0);
    assert_eq!(status(&mut e), 0x03, "WRDI ignored while busy");
    e.advance(4000);
    assert_eq!(talk(&mut e, 0x03, &[0, 0], &[], 1), [0x01]);
}

#[test]
fn eeprom_page_write_wraps_at_32_and_leaves_other_bytes() {
    let mut e = M95160::new();
    wren(&mut e);
    talk(&mut e, 0x02, &[0, 0x1e], &[1, 2, 3, 4], 0); // 1E 1F wrap to 00 01 of the same page
    e.advance(4000);
    assert_eq!(talk(&mut e, 0x03, &[0, 0x1e], &[], 2), [1, 2]);
    assert_eq!(talk(&mut e, 0x03, &[0, 0x00], &[], 3), [3, 4, 0xff], "wrapped into page start");
    assert_eq!(talk(&mut e, 0x03, &[0, 0x20], &[], 1), [0xff], "next page untouched");
    // a write replaces, it does not AND (EEPROM)
    wren(&mut e);
    talk(&mut e, 0x02, &[0, 0x00], &[0xf0], 0);
    e.advance(4000);
    wren(&mut e);
    talk(&mut e, 0x02, &[0, 0x00], &[0x0f], 0);
    e.advance(4000);
    assert_eq!(talk(&mut e, 0x03, &[0, 0x00], &[], 1), [0x0f]);
}

#[test]
fn eeprom_read_crosses_pages_and_wraps_at_2k() {
    let mut e = M95160::new();
    let mut img = vec![0xff; 2048];
    img[0x7ff] = 0x77;
    img[0] = 0x88;
    img[0x20] = 0x99;
    e.load_image(&img);
    assert_eq!(talk(&mut e, 0x03, &[0x07, 0xff], &[], 2), [0x77, 0x88]);
    assert_eq!(talk(&mut e, 0x03, &[0x00, 0x1f], &[], 2), [0xff, 0x99]);
    assert!(!e.is_dirty());
}

#[test]
fn eeprom_status_register_block_protect() {
    let mut e = M95160::new();
    wren(&mut e);
    talk(&mut e, 0x01, &[], &[0xff], 0); // WRSR: only SRWD, BP1, BP0 stick
    e.advance(4000);
    assert_eq!(status(&mut e), 0x8c);
    // BP=11: everything protected, the write is refused and WEL falls
    wren(&mut e);
    assert_eq!(status(&mut e), 0x8e);
    talk(&mut e, 0x02, &[0, 0], &[0x11], 0);
    assert_eq!(status(&mut e), 0x8c, "WEL cleared, no busy");
    assert_eq!(talk(&mut e, 0x03, &[0, 0], &[], 1), [0xff]);
    // BP=01: upper quarter ($600..) only
    wren(&mut e);
    talk(&mut e, 0x01, &[], &[0x04], 0);
    e.advance(4000);
    wren(&mut e);
    talk(&mut e, 0x02, &[0x06, 0x00], &[0x22], 0);
    assert_eq!(talk(&mut e, 0x03, &[0x06, 0x00], &[], 1), [0xff]);
    wren(&mut e);
    talk(&mut e, 0x02, &[0x05, 0xe0], &[0x33], 0);
    e.advance(4000);
    assert_eq!(talk(&mut e, 0x03, &[0x05, 0xe0], &[], 1), [0x33]);
}

#[test]
fn eeprom_identification_page_write_and_lock() {
    let mut e = M95160::new();
    wren(&mut e);
    talk(&mut e, 0x82, &[0, 3], &[0xab], 0);
    e.advance(4000);
    assert_eq!(talk(&mut e, 0x83, &[0, 0], &[], 4), [0x20, 0x00, 0x0b, 0xab]);
    assert!(!e.is_dirty(), "the ID page is not part of the persisted image");
    wren(&mut e);
    talk(&mut e, 0x82, &[0x04, 0], &[0x02], 0); // lock (A10 set, bit 1)
    e.advance(4000);
    assert_eq!(talk(&mut e, 0x83, &[0x04, 0], &[], 1), [1]);
    wren(&mut e);
    talk(&mut e, 0x82, &[0, 3], &[0xcd], 0);
    assert_eq!(talk(&mut e, 0x83, &[0, 3], &[], 1), [0xab], "locked: write refused");
}

#[test]
fn eeprom_unknown_command_and_misaligned_deselect() {
    let mut e = M95160::new();
    talk(&mut e, 0xc7, &[], &[], 0);
    assert_eq!(e.unknown_commands, 1);
    wren(&mut e);
    select(&mut e);
    for b in [0x02u8, 0, 0, 0x55] {
        xfer(&mut e, b);
    }
    e.lines(0, 0, 0);
    e.lines(0, 1, 0); // one stray bit
    close(&mut e);
    assert!(!e.is_dirty());
}

#[test]
fn eeprom_snapshot_mid_command_and_image_round_trip() {
    let mut e = M95160::new();
    wren(&mut e);
    select(&mut e);
    for b in [0x02u8, 0, 0x40, 0x11] {
        xfer(&mut e, b);
    }
    let snap = e.snapshot_state();
    let mut g = M95160::new();
    g.restore_state(&snap);
    xfer(&mut g, 0x22);
    close(&mut g);
    g.advance(4000);
    assert_eq!(talk(&mut g, 0x03, &[0, 0x40], &[], 3), [0x11, 0x22, 0xff]);
    assert!(g.is_dirty());

    // mid-READ and mid-busy
    let mut e = M95160::new();
    let mut img = vec![0xff; 2048];
    img[0x100] = 1;
    img[0x101] = 2;
    img[0x102] = 3;
    e.load_image(&img);
    select(&mut e);
    for b in [0x03u8, 0x01, 0x00] {
        xfer(&mut e, b);
    }
    assert_eq!(xfer(&mut e, 0), 1);
    let s = e.snapshot_state();
    let mut f = M95160::new();
    f.restore_state(&s);
    assert_eq!([xfer(&mut f, 0), xfer(&mut f, 0)], [2, 3]);

    let mut b = M95160::new();
    wren(&mut b);
    talk(&mut b, 0x02, &[0, 0], &[9], 0);
    b.advance(1500);
    let mut c = M95160::new();
    c.restore_state(&b.snapshot_state());
    assert_eq!(c.busy_cycles_left(), M95160_WRITE_BUSY_CYCLES - 1500);

    // image round trip through a "file"
    let saved = b.image().to_vec();
    let mut d = M95160::new();
    d.load_image(&saved);
    assert!(!d.is_dirty());
    assert_eq!(talk(&mut d, 0x03, &[0, 0], &[], 1), [9]);
}
