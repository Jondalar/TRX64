//! Spec 927 §5.10 — the VIC tools see Kawari: `vic_inspect` resolves a pixel of a hires
//! mode in the 768-wide frame to the VRAM bytes that drew it and the RGB the frame shows,
//! the line trace records Kawari's hires fetches and badline beside the VIC's accesses,
//! the frame map names the hires picture's VRAM ranges, and the origin join hashes VRAM.
//! With Kawari off every answer is the one it was.
//!
//! ROM-less: a fresh machine loops in RAM with interrupts off; the picture comes from
//! VRAM, which needs no ROM.

use serde_json::{json, Value};
use trx64_core::c64re_snapshot::capture_runtime_checkpoint;
use trx64_core::kawari::inspect::KawariRegs;
use trx64_core::vic_inspect as vi;
use trx64_core::vic_line_trace::{self as lt, FrameWhich};
use trx64_core::{Machine, NullSink};

/// The PAL frame (312 × 63).
const FRAME: u64 = 312 * 63;

/// A PAL machine looping at $1000 with interrupts off. VIC: DEN, 25 rows, 40 columns,
/// YSCROLL 3, XSCROLL 0, screen $0400, border 14, background 6.
fn machine(kawari: bool) -> Machine {
    let mut m = Machine::new();
    if kawari {
        m.set_kawari(true).unwrap();
    }
    m.poke(0x1000, &[0x78, 0x4c, 0x01, 0x10]);
    m.c64_core.reg_pc = 0x1000;
    m.poke_io(0xd011, &[0x1b]);
    m.poke_io(0xd016, &[0x08]);
    m.poke_io(0xd018, &[0x14]);
    m.poke_io(0xd020, &[14, 6]);
    m
}

fn run(m: &mut Machine, cycles: u64) {
    m.run_for_full(cycles, &mut NullSink, |_, _, _, _, _, _, _| {});
}

fn unlock(m: &mut Machine) {
    for &b in b"VIC2" {
        m.write_full(0xd03f, b);
    }
}

/// Kawari unlocked in the 80-column text mode: matrix at VRAM $0000, attributes at $0800,
/// glyphs at $1000 ($D018 bit 1 clear: the first half). Cell (5, 2) holds code 1 in colour
/// 7, and code 1's glyph has only its leftmost pixel set, in every row. Every other cell is
/// code 0 (a blank glyph) in colour 3. The cursor sits outside the matrix.
fn text80() -> Machine {
    let mut m = machine(true);
    unlock(&mut m);
    m.write_full(0xd037, 0x11); // mode 0, hires on, char pixel base 1
    m.write_full(0xd038, 0x10); // colour base 1, matrix base 0
    {
        let k = m.kawari.as_deref_mut().unwrap();
        k.hires_cursor_hi = 0x7f;
        k.hires_cursor_lo = 0xff;
    }
    m.kawari_write_vram(0x0800, &[3; 2000]).unwrap();
    m.kawari_write_vram(2 * 80 + 5, &[1]).unwrap();
    m.kawari_write_vram(0x0800 + 2 * 80 + 5, &[7]).unwrap();
    m.kawari_write_vram(0x1008, &[0x80; 8]).unwrap();
    run(&mut m, 3 * FRAME);
    m
}

fn checkpoint(m: &Machine) -> Value {
    capture_runtime_checkpoint(m, "", "", None, None, None, None)
}

fn palette(m: &Machine, i: u8) -> Value {
    json!(KawariRegs::from_kawari(m.kawari.as_deref().unwrap(), 0).palette_rgb(i))
}

fn find_ref<'a>(n: &'a Value, kind: &str) -> &'a Value {
    n["refs"].as_array().unwrap().iter().find(|r| r["kind"] == kind).unwrap_or_else(|| panic!("no {kind} ref in {n}"))
}

#[test]
fn a_hires_text_pixel_names_its_vram_bytes_and_its_rgb() {
    let m = text80();
    let cp = checkpoint(&m);
    // Display pixel (40, 16): hires column 5, pixel 0; line 16 = text row 2, glyph row 0.
    let n = vi::resolve_node_at_display(&cp, 40, 16, None).to_json();
    assert_eq!(n["type"], "kawari_text_cell", "{n}");
    assert_eq!(n["mode"], "kawari_text_80");
    assert_eq!(n["pixel"], json!({ "x": 40, "y": 16 }));
    assert_eq!(n["cell"], json!({ "col": 5, "row": 2, "index": 165 }));
    assert_eq!(n["colorIndex"], 7);
    let mx = find_ref(&n, "vram_matrix");
    assert_eq!((mx["addr"].clone(), mx["space"].clone(), mx["value"].clone()), (json!(165), json!("vram"), json!(1)));
    let at = find_ref(&n, "vram_attr");
    assert_eq!((at["addr"].clone(), at["value"].clone()), (json!(0x0800 + 165), json!(7)));
    let ch = find_ref(&n, "vram_charset");
    assert_eq!((ch["addr"].clone(), ch["length"].clone()), (json!(0x1008), json!(8)));
    assert_eq!(ch["bytes"], json!(vec![0x80u8; 8]));
    assert_eq!(find_ref(&n, "kawari_palette")["addr"], json!(0x40 + 4 * 7));
    // The RGB is the frame's at that pixel, and it is the palette's entry 7.
    assert_eq!(n["kawari"]["rgbSource"], "frame");
    assert_eq!(n["rgb"], palette(&m, 7));
    assert_eq!(n["kawari"]["data"], json!({ "kind": "charset", "space": "vram", "addr": 0x1000, "length": 0x800 }));
    // The pixel to its right is clear: the background, $D021.
    let n2 = vi::resolve_node_at_display(&cp, 41, 16, None).to_json();
    assert_eq!(n2["colorIndex"], 6);
    assert_eq!(n2["rgb"], palette(&m, 6));
    // The last glyph row of the cell, and the cell before it (code 0, colour 3, clear).
    let n3 = vi::resolve_node_at_display(&cp, 40, 23, None).to_json();
    assert_eq!(n3["colorIndex"], 7);
    assert_eq!(n3["rgb"], palette(&m, 7));
    let n4 = vi::resolve_node_at_display(&cp, 39, 16, None).to_json();
    assert_eq!(n4["cell"]["index"], 164);
    assert_eq!(n4["rgb"], palette(&m, 6));

    // The visible frame is 768 wide: the display starts at (64, 35) on PAL.
    let snap = vi::build_vic_inspect_snapshot(&cp).to_json();
    assert_eq!(snap["displayWidth"], 640);
    assert_eq!(snap["kawari"]["mode"], "kawari_text_80");
    assert_eq!(snap["kawari"]["charsetBase"], 0x1000);
    let (w, _h, ox, oy) = vi::visible_frame(&cp);
    assert_eq!((w, ox, oy), (768, 64, 35));
    let v = vi::resolve_visible_node_at(&cp, (64 + 40) as f64, (35 + 16) as f64, None).to_json();
    assert_eq!(v["type"], "kawari_text_cell");
    assert_eq!(v["pixel"], json!({ "x": 40, "y": 16 }), "a display node names its display pixel");
    assert_eq!(v["cell"]["index"], 165);
    assert_eq!(v["rgb"], palette(&m, 7));
    // The border, with its RGB.
    let b = vi::resolve_visible_node_at(&cp, 10.0, 10.0, None).to_json();
    assert_eq!(b["type"], "border");
    assert_eq!(b["rgb"], palette(&m, 14));

    // A region's ranges carry the VRAM space.
    let nodes = vi::resolve_visible_region(&cp, (104.0, 51.0, 16.0, 8.0), None);
    let ranges = vi::coalesce_region_ranges(&nodes);
    let mx = ranges.iter().find(|r| r["kind"] == "vram_matrix").expect("matrix range");
    assert_eq!(mx["space"], "vram");
    assert_eq!(mx["addr"], 165);
}

#[test]
fn a_hires_bitmap_pixel_names_its_bitmap_byte_and_colour_cell() {
    let mut m = machine(true);
    unlock(&mut m);
    m.write_full(0xd037, 0x30); // mode 1 (640 × 200), hires on
    m.write_full(0xd038, 0x11); // colour base 1 ($0800), matrix base 1 (bitmap at $4000)
    // Line 10, byte 3: the left four pixels set; its colour cell (row 1, column 3) red.
    m.kawari_write_vram(0x4000 + 10 * 80 + 3, &[0xf0]).unwrap();
    m.kawari_write_vram(0x0800 + 80 + 3, &[2]).unwrap();
    run(&mut m, 3 * FRAME);
    let cp = checkpoint(&m);
    let n = vi::resolve_node_at_display(&cp, 24, 10, None).to_json();
    assert_eq!(n["type"], "kawari_bitmap_cell", "{n}");
    assert_eq!(n["mode"], "kawari_640x200");
    assert_eq!(find_ref(&n, "vram_bitmap")["addr"], 0x4000 + 803);
    assert_eq!(find_ref(&n, "vram_colour")["addr"], 0x0800 + 83);
    assert_eq!(n["colorIndex"], 2);
    assert_eq!(n["rgb"], palette(&m, 2));
    assert_eq!(n["kawari"]["data"], json!({ "kind": "bitmap", "space": "vram", "addr": 0x4000, "length": 16000 }));
    let clear = vi::resolve_node_at_display(&cp, 28, 10, None).to_json();
    assert_eq!(clear["colorIndex"], 6);
    assert_eq!(clear["rgb"], palette(&m, 6));

    // The origin join hashes the VRAM range, not RAM.
    let node = vi::resolve_node_at_display(&cp, 24, 10, None);
    let (result, knowledge) = vi::resolve_visual_origin(&cp, &node, &[], "session");
    assert_eq!(result["classification"], "runtime_generated");
    assert_eq!(result["memoryRange"], json!({ "addr": 0x4000, "length": 16000, "space": "vram" }));
    let vram = m.kawari.as_deref().unwrap().vram[0x4000..0x4000 + 16000].to_vec();
    let want = {
        use sha2::{Digest, Sha256};
        Sha256::digest(&vram).iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    assert_eq!(result["ramHash"], json!(want));
    assert!(knowledge["finding"]["tags"].as_array().unwrap().contains(&json!("vram")));
    assert_eq!(knowledge["relations"][0]["to"]["ref"], "session:vram:$4000+16000");
    assert_eq!(knowledge["annotations"], json!([]));
}

#[test]
fn a_locked_kawari_answers_as_the_stock_vic_in_the_768_frame() {
    let mut m = machine(true);
    m.poke(0x0400 + 2 * 40 + 5, &[1]);
    run(&mut m, 3 * FRAME);
    let cp = checkpoint(&m);
    // Display x 80 is lores x 40: column 5.
    let n = vi::resolve_node_at_display(&cp, 80, 16, None).to_json();
    assert_eq!(n["type"], "text_cell");
    assert_eq!(n["mode"], "standard_text");
    assert_eq!(n["cell"]["index"], 85);
    assert_eq!(n["pixel"], json!({ "x": 80, "y": 16 }));
    assert_eq!(n["kawari"]["unlocked"], false);
    assert_eq!(n["kawari"]["hires"], false);
    assert!(n["rgb"].is_array());
    let snap = vi::build_vic_inspect_snapshot(&cp).to_json();
    assert_eq!(snap["kawari"]["mode"], Value::Null);
    assert_eq!(snap["kawari"]["matrixBase"], Value::Null);
}

#[test]
fn kawari_off_answers_exactly_as_before() {
    let mut m = machine(false);
    m.poke(0x0400 + 2 * 40 + 5, &[1]);
    run(&mut m, 3 * FRAME);
    let cp = checkpoint(&m);
    assert!(cp.get("kawari").is_none());
    let n = vi::resolve_node_at_display(&cp, 40, 16, None).to_json();
    let mut keys: Vec<&str> = n.as_object().unwrap().keys().map(|k| k.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["cell", "colorIndex", "mode", "pixel", "refs", "type", "value"].to_vec(), "{n}");
    assert_eq!(n["cell"]["index"], 85);
    for r in n["refs"].as_array().unwrap() {
        assert!(r.get("space").is_none(), "{r}");
    }
    let snap = vi::build_vic_inspect_snapshot(&cp).to_json();
    assert!(snap.get("kawari").is_none());
    assert_eq!(snap["displayWidth"], 320);
    assert_eq!(vi::visible_frame(&cp).0, 384);
    let v = vi::resolve_visible_node_at(&cp, 32.0 + 40.0, 35.0 + 16.0, None).to_json();
    assert_eq!(v, n);
    let ranges = vi::coalesce_region_ranges(&vi::resolve_visible_region(&cp, (72.0, 51.0, 8.0, 8.0), None));
    assert!(ranges.iter().all(|r| r.get("space").is_none()));
    // The line trace records nothing of Kawari, and the map keeps its stock shape.
    let mut s = m.clone();
    let f = lt::record_frame(&mut s, next_frame_start(&m), FrameWhich::Next, None).unwrap();
    assert!(f.kw_cycles.is_empty());
    assert!(f.header_json().get("kawari").is_none());
    let l = f.lines_json(51, 51, |_| String::new());
    assert!(l[0].get("hiresBadLine").is_none());
    assert!(l[0]["cycles"][20].get("kawari").is_none());
    let fm = f.frame_map_json(false);
    assert!(fm["cellBits"].get("hiresFetch").is_none());
    assert!(fm["objects"].as_array().unwrap().iter().all(|o| o["kind"] != "kawari" && o.get("hiddenByHires").is_none()));
}

fn next_frame_start(m: &Machine) -> u64 {
    m.c64_core.clk - lt::frame_position(m) + FRAME
}

#[test]
fn the_line_trace_records_the_hires_fetches_with_their_vram_addresses() {
    let m = text80();
    let mut s = m.clone();
    let f = lt::record_frame(&mut s, next_frame_start(&m), FrameWhich::Next, None).unwrap();
    assert!(f.kawari());
    assert_eq!(f.kw_cycles.len(), f.cycles.len(), "one Kawari record per cycle");
    // Line 51 is the first hires badline (48 + YSCROLL 3): its fetches read matrix cells
    // 0..80 once each, the attributes beside them, and glyph row 0; line 59 the next row.
    for (line, row) in [(51u16, 0u16), (59, 1), (250, 24)] {
        let mut matrix: Vec<u16> = Vec::new();
        let mut attrs: Vec<u16> = Vec::new();
        for c in f.cycles.iter().filter(|c| c.line == line) {
            let k = f.kw_at(c.clk).unwrap();
            for fe in k.fetch.iter().flatten() {
                matrix.push(fe.matrix.unwrap().0);
                attrs.push(fe.color.unwrap().0);
                let (pa, _) = fe.pixel.unwrap();
                assert_eq!(pa & !0x7ff, 0x1000, "glyphs in the first half of char pixel base 1");
                assert_eq!(pa & 7, (line - 51) % 8, "glyph row = line within the text row");
            }
        }
        matrix.sort_unstable();
        let want: Vec<u16> = (row * 80..row * 80 + 80).collect();
        assert_eq!(matrix, want, "line {line}");
        attrs.sort_unstable();
        assert_eq!(attrs, want.iter().map(|a| 0x0800 | a).collect::<Vec<_>>(), "line {line}");
    }
    let hb: Vec<u16> = (0..312u16)
        .filter(|&l| f.cycles.iter().filter(|c| c.line == l).any(|c| f.kw_at(c.clk).unwrap().hires_badline))
        .collect();
    assert_eq!(hb.first(), Some(&51));
    assert!(hb.iter().all(|l| (l - 51) % 8 == 0), "{hb:?}");
    assert_eq!(hb.len(), 25);

    // The wire shape: each cycle's `kawari` block, the line's hires badline, the 768 frame.
    let l = f.lines_json(51, 51, |_| String::new());
    assert_eq!(l[0]["hiresBadLine"], true);
    let cycles = l[0]["cycles"].as_array().unwrap();
    let fetching = cycles.iter().filter(|c| !c["kawari"]["phi2"].is_null()).count();
    assert_eq!(fetching, 40, "40 phi2 hires fetches a line");
    let first = cycles.iter().find(|c| !c["kawari"]["phi2"].is_null()).unwrap();
    assert_eq!(first["kawari"]["phi2"]["matrix"], json!({ "a": 0, "v": 0 }));
    assert_eq!(first["kawari"]["hires"], true);
    let h = f.header_json();
    assert_eq!(h["kawari"]["canvasScale"], 2);
    assert_eq!(h["displayWindow"]["width"], 768);

    // The frame map: the hires picture with its VRAM ranges, the VIC's display under it.
    let fm = f.frame_map_json(true);
    let kw: Vec<&Value> = fm["objects"].as_array().unwrap().iter().filter(|o| o["kind"] == "kawari").collect();
    assert_eq!(kw.len(), 1, "{:?}", fm["objects"]);
    let o = kw[0];
    assert_eq!(o["mode"], "kawari_text_80");
    assert_eq!(o["space"], "vram");
    assert_eq!(o["lines"], json!([51, 250]));
    assert_eq!(o["ranges"]["matrix"], json!([{ "addr": 0, "length": 2000 }]));
    assert_eq!(o["ranges"]["colour"], json!([{ "addr": 0x0800, "length": 2000 }]));
    assert_eq!(o["ranges"]["charset"], json!([{ "addr": 0x1000, "length": 16 }]));
    assert_eq!((o["x"].clone(), o["w"].clone()), (json!(64), json!(640)));
    // Badlines are off in hires unless `$D037` bit 3 allows them: the VIC fetched no
    // cells, so it shows no display object.
    assert!(fm["objects"].as_array().unwrap().iter().all(|o| o["kind"] != "display"), "{:?}", fm["objects"]);
    let bits = fm["cellBits"]["hiresFetch"].as_u64().unwrap();
    let row51 = fm["cells"][51].as_array().unwrap();
    assert_eq!(row51.iter().filter(|c| c.as_u64().unwrap() & bits != 0).count(), 41, "cycles 15..=55 fetch");
    assert_eq!(fm["lines"][51]["hiresBadLine"], true);

    // With badlines allowed the VIC fetches its cells under the hires picture: the
    // display object is there, marked as drawn over. (A glyph on the stock screen, from a
    // RAM charset at $2000 — `$D018` bit 1, Kawari's charset half, stays clear.)
    let mut m = text80();
    m.write_full(0xd037, 0x19);
    m.poke_io(0xd018, &[0x18]);
    m.poke(0x2008, &[0xff; 8]);
    m.poke(0x0400, &[1]);
    run(&mut m, FRAME);
    let f = lt::record_frame(&mut m.clone(), next_frame_start(&m), FrameWhich::Next, None).unwrap();
    let fm = f.frame_map_json(false);
    let display: Vec<&Value> = fm["objects"].as_array().unwrap().iter().filter(|o| o["kind"] == "display").collect();
    assert!(!display.is_empty(), "{:?}", fm["objects"]);
    assert!(display.iter().all(|o| o["hiddenByHires"] == true), "{display:?}");
    assert_eq!(display[0]["x"], 64, "lores x doubled");
}

#[test]
fn a_replay_with_kawari_verifies_against_its_rgb_frame() {
    let m = text80();
    let anchor = m.clone();
    let mut live = m.clone();
    run(&mut live, 3 * FRAME + 7_777);
    let start = lt::displayed_frame_start(&live);
    let rgb = live.vic.kw.as_deref().unwrap().displayed.clone();
    let f = lt::record_frame_kw(&mut anchor.clone(), start, FrameWhich::Displayed, Some(&live.vic.displayed[..]), Some(&rgb))
        .unwrap();
    assert_eq!(f.verified, Some(true));
    // A wrong RGB picture does not verify.
    let mut wrong = rgb.clone();
    let o = (100 * trx64_core::kawari::video::KW_FB_W + 300) * 3;
    wrong[o] ^= 0xff;
    let f = lt::record_frame_kw(&mut anchor.clone(), start, FrameWhich::Displayed, Some(&live.vic.displayed[..]), Some(&wrong))
        .unwrap();
    assert_eq!(f.verified, Some(false));
}

#[test]
fn a_dma_slot_shows_in_the_line_trace() {
    let mut m = machine(true);
    unlock(&mut m);
    m.poke(0x2000, &[0x5a; 64]);
    // The CPU arms a DRAM → VRAM copy of 64 bytes, $2000 → VRAM $3000, at raster $80 of
    // the second frame (it waits for $90 first): the frame the trace records.
    let mut prog: Vec<u8> = vec![0x78];
    for line in [0x90u8, 0x80] {
        let at = 0x1000 + prog.len() as u16;
        prog.extend_from_slice(&[0xad, 0x12, 0xd0, 0xc9, line, 0xd0, 0xf9]);
        assert_eq!(at + 7, 0x1000 + prog.len() as u16);
    }
    for (reg, v) in [(0x3f, 0x00), (0x3a, 0x30), (0x39, 0x00), (0x3d, 0x20), (0x3c, 0x00), (0x35, 64), (0x36, 0), (0x3f, 0x0f), (0x3b, 0x08)] {
        prog.extend_from_slice(&[0xa9, v, 0x8d, reg, 0xd0]);
    }
    let jmp = 0x1000 + prog.len() as u16;
    prog.extend_from_slice(&[0x4c, jmp as u8, (jmp >> 8) as u8]);
    m.poke(0x1000, &prog);
    m.c64_core.reg_pc = 0x1000;
    let mut s = m.clone();
    let f = lt::record_frame(&mut s, next_frame_start(&m), FrameWhich::Next, None).unwrap();
    let dma: Vec<_> = f.kw_cycles.iter().filter_map(|k| k.dma).collect();
    assert_eq!(dma.len(), 64, "one slot a byte");
    assert_eq!((dma[0].c64, dma[0].vram, dma[0].data, dma[0].to_dram), (0x2000, 0x3000, 0x5a, false));
    assert_eq!((dma[63].c64, dma[63].vram), (0x203f, 0x303f));
    let c = f.cycles.iter().find(|c| f.kw_at(c.clk).is_some_and(|k| k.dma.is_some())).unwrap();
    assert_eq!(c.phi1, lt::Phi1Kind::KawariDma);
    assert_eq!(c.phi1_addr, 0x2000);
    assert!(c.line >= 0x80, "armed at raster $80, slot on line {}", c.line);
    assert_eq!(s.kawari.as_deref().unwrap().vram[0x3000..0x3040], [0x5a; 64]);
    // The wire: the cycle's phi1 is `kdma`, its `kawari.dma` names both ends.
    let l = f.lines_json(c.line, c.line, |_| String::new());
    let cyc = l[0]["cycles"].as_array().unwrap().iter().find(|x| x["phi1"]["k"] == "kdma").unwrap().clone();
    assert_eq!(cyc["kawari"]["dma"], json!({ "dir": "c64_to_vram", "c64": 0x2000, "vram": 0x3000, "v": 0x5a, "ram": true }));
    let fm = f.frame_map_json(false);
    let n: u64 = fm["lines"].as_array().unwrap().iter().map(|l| l["kawariDma"].as_u64().unwrap()).sum();
    assert_eq!(n, 64);
}
