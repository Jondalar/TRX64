//! Spec 927 C3 — the FFI's Kawari surface: the frame carries its format both ways, the
//! screenshot says its format and size, the switch, the images and the video RAM.
//!
//! Both images are bound to files in a temp directory before the switch, so the test never
//! reads or writes the user's `~/.trx64/kawari`. Skipped (passes with a note) without ROMs,
//! as `smoke.rs` is.

use trx64_ffi::{FrameFormat, KawariImage, Runtime};

fn rom_dir() -> std::path::PathBuf {
    let root = std::env::var("C64RE_ROOT")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../../C64ReverseEngineeringMCP").to_string());
    std::path::PathBuf::from(root).join("resources").join("roms")
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("trx64_ffi_kawari_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn the_frame_carries_its_format_both_ways() {
    let roms = rom_dir();
    if !roms.join("kernal-901227-03.bin").exists() {
        eprintln!("[kawari] ROMs not found at {} — skipping", roms.display());
        return;
    }
    let dir = temp_dir("frame");
    let rt = Runtime::new(roms.to_string_lossy().to_string()).expect("Runtime::new");
    rt.create_session(true).expect("create_session");
    rt.reset(true).expect("cold reset");
    rt.run_cycles(200_000).expect("run a few frames");
    let ee = dir.join("k.eeprom");
    let fl = dir.join("k.flash");
    rt.kawari_bind_image(KawariImage::Eeprom, Some(ee.to_string_lossy().to_string())).expect("bind eeprom");
    let images = rt.kawari_bind_image(KawariImage::Flash, Some(fl.to_string_lossy().to_string())).expect("bind flash");
    assert!(!images.eeprom.is_default && !images.flash.is_default, "{images:?}");

    // Indexed: the stock VIC-II's frame, exactly as before spec 927.
    let fb = rt.frame_buffer();
    assert_eq!((fb.format, fb.xscale, fb.width, fb.height), (FrameFormat::Indexed, 1, 384, 272));
    assert!(fb.rgb.is_none());
    assert_eq!(fb.indices.len(), (fb.width * fb.height) as usize);
    assert_eq!(fb.palette.len(), 48);
    let shot = rt.screenshot_frame().expect("screenshot_frame");
    assert_eq!((shot.format, shot.width, shot.height), (FrameFormat::Indexed, 384, 272));
    assert_eq!(&shot.png[..4], b"\x89PNG");
    assert_eq!(rt.screenshot().expect("screenshot"), shot.png, "the same picture as the old call");
    let st = rt.kawari_status().expect("kawari_status");
    assert!(!st.enabled && st.frame_format == FrameFormat::Indexed && st.chip.is_none(), "{st:?}");

    // Kawari on: an RGB frame twice as wide, at the same height.
    let st = rt.set_kawari(true).expect("set_kawari on");
    assert!(st.enabled && st.installed, "{st:?}");
    assert_eq!(st.switched, Some(true));
    assert!(st.switched_at.is_some());
    assert_eq!(st.frame_format, FrameFormat::Rgb);
    assert!(st.chip_name.is_some() && st.version.is_some(), "the chip fields come with Kawari on: {st:?}");
    assert_eq!(std::fs::read(&ee).unwrap().len(), 2048, "the bound EEPROM file was created");
    rt.run_cycles(2 * 19_656).expect("two frames");
    let fb = rt.frame_buffer();
    assert_eq!((fb.format, fb.xscale, fb.width, fb.height), (FrameFormat::Rgb, 2, 768, 272));
    let rgb = fb.rgb.as_ref().expect("the RGB picture");
    assert_eq!(rgb.len(), (fb.width * fb.height * 3) as usize);
    assert!(fb.indices.is_empty());
    let shot = rt.screenshot_frame().expect("screenshot_frame");
    assert_eq!((shot.format, shot.width, shot.height), (FrameFormat::Rgb, 768, 272));

    // The video RAM, through the door, wrapping at $FFFF.
    rt.kawari_vram_write(0xfffe, vec![1, 2, 3, 4]).expect("vram write");
    assert_eq!(rt.kawari_vram_read(0xfffe, 4).expect("vram read"), vec![1, 2, 3, 4]);
    assert_eq!(rt.kawari_vram_read(0x0000, 2).expect("vram read"), vec![3, 4]);

    // The images: load, read back, write to the bound file.
    let img: Vec<u8> = (0..2048u32).map(|i| (i * 7) as u8).collect();
    rt.kawari_load_image(KawariImage::Eeprom, img.clone()).expect("load eeprom");
    assert_eq!(rt.kawari_read_image(KawariImage::Eeprom).expect("read eeprom"), img);
    rt.kawari_persist_images().expect("persist");
    assert_eq!(std::fs::read(&ee).unwrap(), img);

    // The filmstrip decodes with an RGB picture in it.
    rt.checkpoint_capture().expect("capture");
    for t in rt.thumbnails().expect("thumbnails decode under Kawari") {
        if t.format == Some(FrameFormat::Rgb) {
            assert!(t.rgb.is_some() && t.indices.is_empty(), "{t:?}");
        }
    }

    // Off: the indexed frame again.
    let st = rt.set_kawari(false).expect("set_kawari off");
    assert!(!st.enabled && st.frame_format == FrameFormat::Indexed, "{st:?}");
    rt.run_cycles(19_656).expect("a frame");
    let fb = rt.frame_buffer();
    assert_eq!((fb.format, fb.xscale, fb.width), (FrameFormat::Indexed, 1, 384));
    assert!(rt.kawari_vram_read(0, 1).is_err(), "no video RAM without a Kawari");
    let _ = std::fs::remove_dir_all(&dir);
}
