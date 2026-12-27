//! `trx64cli convert-vsf` — one-way VSF → `.c64re` import onramp (Spec 791.2).
//!
//! Load a VICE (or c64re-own) `.vsf` into a FRESH machine (this process = one
//! isolated scratch instance, no daemon, no shared/live session), then dump a
//! `.c64re` native snapshot (Spec 707). The runtime is untouched: it already reads
//! `.c64re` (`sandbox --seed` / `snapshot/undump`). Boris does `convert-vsf` then
//! `sandbox --seed` / `undump`.
//!
//! The load returns a Spec 791.3 fidelity report — `loaded` / `coarse` / `absent`
//! module lists + an explicit `faithful | partial | inspection-only` verdict —
//! which this command surfaces (text + `--json`). That REPLACES the old `errors=[]`
//! signal so a caller can never again mistake an inspection-only import for a
//! resumable machine.
//!
//! Slice 1 scope: the machine-state core (full 64-bit clock, CPU, RAM, CIA, SID, the
//! VIC register head) is restored; the drive, cartridge, and VIC micro-pipeline are
//! NOT (later slices — 791.1a/b/c). A converted disk-game / EF-cart VSF therefore
//! reports `partial` with those modules in `absent`.

use std::path::Path;

use base64::Engine as _;
use serde_json::json;

use crate::boot_engine;
use trx64_core::c64re_snapshot::{capture_runtime_checkpoint, RUNTIME_CHECKPOINT_SCHEMA_VERSION};
use trx64_core::native_snapshot::{write_native_snapshot, WriteNativeSnapshotArgs};
use trx64_core::vsf::{load_vsf_report, VsfLoadReport};
use trx64_core::Machine;

/// Load `input` (.vsf) into a fresh machine booted from `rom_dir`, dump a `.c64re`
/// to `output`, and return the formatted report (text, or JSON when `json`).
pub fn run_convert(
    rom_dir: &Path,
    input: &str,
    output: &str,
    json: bool,
    render: Option<&str>,
) -> Result<String, String> {
    let bytes = std::fs::read(input).map_err(|e| format!("read {input}: {e}"))?;

    // Fresh isolated machine (ROMs needed so the resumed state can execute against
    // KERNAL/BASIC/CHARGEN; the VSF's RAM image + port latches drive banking).
    let mut m = Machine::new();
    crate::boot_machine(&mut m, rom_dir)
        .map_err(|e| format!("boot ROMs from {}: {e:?}", rom_dir.display()))?;

    // Load the VSF with the fidelity report (Spec 791.3).
    let report: VsfLoadReport =
        load_vsf_report(&mut m, &bytes).map_err(|e| format!("load {input}: {e}"))?;

    // Capture the restored cartridge (Spec 791 slice 2 — the EF-unblock): its `.crt`
    // bytes (for the EasyFlash cart, the synthesized EF `.crt` the loader attached) +
    // the live writable flash image, so the `.c64re` embeds the cart and `undump` /
    // `sandbox --seed` bring the EasyFlash cart back with its flash intact. Mirrors the
    // daemon's `capture_cart_blobs`. The `&mut` writable-image read (catches the flash
    // erase alarm up) is taken BEFORE the immutable `&m` checkpoint borrow below.
    let (cart_bytes, cart_flash) = if m.cartridge.is_some() {
        let clk = m.c64_core.clk;
        let cb = m.cartridge_image.as_ref().map(|img| img.raw_bytes.clone());
        let cf = m.cartridge.as_mut().and_then(|c| c.writable_image(clk));
        (cb, cf)
    } else {
        (None, None)
    };

    // Capture the RuntimeCheckpoint (Spec 707). The drive blobs stay None (drive
    // restore is a later slice); the cart blobs carry the restored EasyFlash.
    let checkpoint = capture_runtime_checkpoint(
        &m,
        "",
        "",
        None,
        None,
        cart_bytes.as_deref(),
        cart_flash.as_deref(),
    );
    let pc = m.c64_core.reg_pc as i64;
    let cycle = m.c64_core.clk as i64;

    let out_bytes = write_native_snapshot(WriteNativeSnapshotArgs {
        checkpoint,
        schema_version: RUNTIME_CHECKPOINT_SCHEMA_VERSION,
        media: Vec::new(),
        runtime_version: "trx64-runtime/2".to_string(),
        // Spec 863 — the VSF's VIC-II model put the machine on its row.
        machine_model: m.model().name.clone(),
        provenance: None,
        pc,
        cycle,
    });

    if let Some(parent) = Path::new(output).parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    std::fs::write(output, &out_bytes).map_err(|e| format!("write {output}: {e}"))?;

    // Optional screenshot: undump the just-written .c64re into a fresh isolated
    // engine, run a few frames so the literal-port VIC draws the restored screen,
    // then render to PNG (mirrors boot's render path — the reusable engine render).
    if let Some(png_path) = render {
        let engine = boot_engine(rom_dir).map_err(|e| format!("{e}"))?;
        engine.rpc("snapshot/undump", json!({ "path": output }))?;
        let _ = engine.rpc("debug/pause", json!({ "source": "cli-convert" }));
        let mut done: u64 = 0;
        while done < 25_000 {
            engine.rpc("session/run", json!({ "cycles": 20_000 }))?;
            done += 20_000;
        }
        // `display`: the picture at its shape, also when the snapshot carries a Kawari VIC-II
        // (spec 927), whose canvas is twice as wide.
        let r = engine.rpc("runtime/render_screen", json!({ "scale": 2, "display": true }))?;
        let url = r.get("dataUrl").and_then(|v| v.as_str()).unwrap_or("");
        let b64 = url.strip_prefix("data:image/png;base64,").unwrap_or(url);
        let png = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("render base64 decode: {e}"))?;
        std::fs::write(png_path, &png).map_err(|e| format!("write {png_path}: {e}"))?;
    }

    if json {
        let out = json!({
            "input": input,
            "output": output,
            "source": report.source,
            "fidelity": report.fidelity.as_str(),
            "loaded": report.loaded,
            "coarse": report.coarse,
            "absent": report.absent,
            "pc": pc,
            "cycle": cycle,
            "fileBytes": out_bytes.len(),
        });
        serde_json::to_string(&out).map_err(|e| e.to_string())
    } else {
        Ok(format!(
            "convert-vsf: {input} → {output}\n  source={} fidelity={} pc=${:04x} cycle={} bytes={}\n  loaded=[{}]\n  coarse=[{}]\n  absent=[{}]",
            report.source,
            report.fidelity.as_str(),
            pc,
            cycle,
            out_bytes.len(),
            report.loaded.join(", "),
            report.coarse.join(", "),
            report.absent.join(", "),
        ))
    }
}
