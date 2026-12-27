//! Spec 927 C3 — `--kawari` / `--kawari-eeprom` / `--kawari-flash` on an in-process machine:
//! the binds go through `session/kawari_images`, the switch through `session/kawari`, the
//! frame the window blits turns RGB and 768 wide, `/kawari` reports it, and the exit
//! persist writes the bound files.
//!
//! Both images are bound to files in a temp directory, so the test never touches the user's
//! `~/.trx64/kawari`. Skipped without ROMs, as `av_pull.rs` is.

use std::path::Path;

use trx64_cli::{boot_engine, default_rom_dir, persist_kawari_on_exit, start_kawari, Engine, KawariStart};

fn engine_or_skip() -> Option<Engine> {
    let rom_dir = default_rom_dir();
    if !Path::new(&rom_dir).join("kernal-901227-03.bin").exists() {
        eprintln!("[skip] kawari_start: ROMs absent at {}", rom_dir.display());
        return None;
    }
    boot_engine(&rom_dir).ok()
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("trx64_cli_kawari_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn the_start_options_bind_switch_and_persist() {
    let Some(engine) = engine_or_skip() else { return };
    let dir = temp_dir("start");
    let ee = dir.join("k.eeprom");
    let fl = dir.join("k.flash");
    std::fs::write(&ee, vec![0x5au8; 2048]).unwrap();

    let fb = trx64_daemon::pull_frame_buffer(engine.shared_state());
    assert_eq!((fb.fmt, fb.width), (trx64_daemon::streaming::VIC_FMT_INDEXED, 384));

    let log = start_kawari(
        &engine,
        &KawariStart { on: true, eeprom: Some(ee.clone()), flash: Some(fl.clone()) },
    )
    .expect("start_kawari");
    assert!(log.iter().any(|l| l.starts_with("kawari: on")), "{log:?}");
    assert!(log.iter().any(|l| l.starts_with("kawari eeprom: ") && l.ends_with("k.eeprom")), "{log:?}");

    // The machine has a Kawari, with the bound EEPROM loaded and the missing flash created.
    let s = engine.rpc("session/kawari", serde_json::json!({})).unwrap();
    assert_eq!(s["enabled"], true, "{s}");
    assert_eq!(s["images"]["eeprom"]["default"], false, "{s}");
    assert_eq!(std::fs::read(&fl).unwrap().len(), 2 * 1024 * 1024);
    let r = engine.exec_line("/kawari");
    assert!(r.output.contains("on"), "{}", r.output);

    // The frame the window blits: RGB, 768 wide, the same height.
    for _ in 0..3 {
        engine.pump_frame(19_656);
    }
    let fb = trx64_daemon::pull_frame_buffer(engine.shared_state());
    assert_eq!((fb.fmt, fb.width, fb.height), (trx64_daemon::streaming::VIC_FMT_RGB, 768, 272));
    assert_eq!(fb.rgb.as_ref().map(|v| v.len()), Some(768 * 272 * 3));

    // The exit persist writes the images to their files.
    let img: Vec<u8> = (0..2048u32).map(|i| (i * 5) as u8).collect();
    engine
        .rpc(
            "session/kawari_images",
            serde_json::json!({ "eeprom_data": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &img) }),
        )
        .unwrap();
    persist_kawari_on_exit(&engine).expect("persist on exit");
    assert_eq!(std::fs::read(&ee).unwrap(), img);

    // Switched off at runtime: the indexed frame again, and the exit persist writes nothing.
    engine.exec_line("/kawari off");
    let fb = trx64_daemon::pull_frame_buffer(engine.shared_state());
    assert_eq!((fb.fmt, fb.width), (trx64_daemon::streaming::VIC_FMT_INDEXED, 384));
    std::fs::write(&ee, [1u8, 2, 3]).unwrap();
    persist_kawari_on_exit(&engine).expect("nothing to persist");
    assert_eq!(std::fs::read(&ee).unwrap(), vec![1, 2, 3], "Kawari off: the file is left alone");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_bind_that_cannot_be_an_image_is_refused() {
    let Some(engine) = engine_or_skip() else { return };
    let dir = temp_dir("refuse");
    let big = dir.join("big.eeprom");
    std::fs::write(&big, vec![0u8; 4096]).unwrap();
    let e = start_kawari(&engine, &KawariStart { on: true, eeprom: Some(big), flash: None })
        .expect_err("a 4 KiB EEPROM is refused");
    assert!(e.starts_with("--kawari-eeprom/--kawari-flash: ") && e.contains("at most 2048"), "{e}");
    let s = engine.rpc("session/kawari", serde_json::json!({})).unwrap();
    assert_eq!(s["enabled"], false, "nothing was switched: {s}");
    let _ = std::fs::remove_dir_all(&dir);
}
