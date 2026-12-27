//! `trx64cli boot` — boot a disk/cart in an ISOLATED process to a state, then dump
//! a `.c64re` snapshot.
//!
//! This is a Spec 787 scratch instance: its own in-process machine
//! (`create_embedded_state` via `boot_engine`), no daemon, no shared/live session —
//! so it never touches the human's `integrated-1`. Used to mint seeds/fixtures for
//! `trx64cli sandbox --seed`. Drives the SAME dispatch the daemon uses, in-process.
//!
//! Timing matters twice:
//!  - keys are scheduled from the CURRENT clock, so we run to READY (`--warmup`)
//!    BEFORE the first `--type`, else the keys are presented during the cold boot.
//!  - a `LOAD` and its `RUN` must be SEPARATE `--type`s: typing `RUN` while `LOAD`
//!    is still loading loses it (the editor is not reading the keyboard mid-LOAD).
//!    Each `--type` is therefore followed by a `--type-gap` run so its command
//!    completes before the next keys arrive.

use std::path::Path;

use base64::Engine as _;
use serde_json::json;

use crate::boot_engine_with_model;
use crate::engine::Engine;
use crate::{persist_kawari_on_exit, start_kawari, KawariStart};

fn compact(v: &serde_json::Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// Advance `total` cycles in `chunk`-sized session/run calls (the controller stays
/// paused across calls; session/run is a bounded drive, not a resume).
fn run_cycles(engine: &Engine, total: u64, chunk: u64) -> Result<(), String> {
    let mut done: u64 = 0;
    while done < total {
        let step = chunk.min(total - done);
        engine.rpc("session/run", json!({ "cycles": step }))?;
        done += step;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn run_boot(
    rom_dir: &Path,
    model: &'static trx64_core::model::C64Model,
    disk: &str,
    warmup: u64,
    types: &[String],
    type_gap: u64,
    cycles: u64,
    chunk: u64,
    dump: &str,
    render: Option<&str>,
    trace: Option<&str>,
    trace_domains: &str,
    turbo: &str,
    turbo_on: bool,
    kawari: &KawariStart,
) -> Result<String, String> {
    let engine = boot_engine_with_model(rom_dir, model)?;
    let hz = model.timing.cpu_hz as u64;
    let mut log: Vec<String> = Vec::new();

    // Spec 927 — the Kawari VIC-II before the mount: the switch is the session's setting and
    // survives the mount's power-cycle, so the medium boots on it from its first frame.
    if !kawari.is_empty() {
        log.extend(start_kawari(&engine, kawari)?);
    }

    // Spec 815 — BEFORE the mount. A cartridge probes for a turbo machine in its
    // boot stub, and `media/mount` power-cycles, and the machine starts running the moment
    // it returns: the stub asks in its first frames and must be told
    // "plain C64". The claim is the session's and survives the power-cycle, so
    // setting it first is both possible and the only order that works.
    if !turbo.eq_ignore_ascii_case("c64") || turbo_on {
        let t = engine.rpc("session/turbo", json!({ "mode": turbo }))?;
        log.push(format!("turbo mode {turbo}: {}", compact(&t)));
    }

    // Mount the medium — power-cycles THIS process's machine only (cold boot).
    let m = engine.rpc("media/mount", json!({ "path": disk }))?;
    log.push(format!("mount {disk}: {}", compact(&m)));

    // Pause the controller: a mount leaves the machine running (at the reset vector,
    // cycle 0), and the warm-up below is a bounded run of its own.
    let _ = engine.rpc("debug/pause", json!({ "source": "cli-boot" }));

    // The speed BIT, unlike the claim, is a register — and a power-cycle clears a
    // register, correctly. So it goes on after the mount. (A release sets it itself
    // when it decides to; this flag is for driving the path by hand.)
    if turbo_on {
        let o = engine.rpc("session/turbo", json!({ "on": true }))?;
        log.push(format!("turbo on: {}", compact(&o)));
    }

    // Optional capture over the WHOLE boot, started after the mount (a mount
    // power-cycles the machine, which would finalize an already-running trace).
    // Same `trace/start_domains` the daemon serves — the armed-only lanes
    // (`cart-read`, `drive-mechanism`) arm here exactly as they do live.
    if let Some(path) = trace {
        let domains: Vec<&str> =
            trace_domains.split(',').map(|d| d.trim()).filter(|d| !d.is_empty()).collect();
        let r = engine.rpc(
            "trace/start_domains",
            json!({ "output": path, "domains": domains }),
        )?;
        log.push(format!("trace start {domains:?} → {path}: {}", compact(&r)));
    }

    // Warm up to the READY prompt BEFORE typing (keys are scheduled from now on).
    run_cycles(&engine, warmup, chunk)?;
    log.push(format!("warmup {warmup} cycles (~{}s → READY)", warmup / hz));

    // Each --type: queue keys (raw control chars — session/type does NOT decode
    // escapes, so convert literal \r/\n → RETURN here), then run --type-gap so the
    // command finishes before the next keys arrive.
    for t in types {
        let decoded = t.replace("\\r", "\r").replace("\\n", "\r");
        let r = engine.rpc("session/type", json!({ "text": decoded }))?;
        log.push(format!("type {t:?}: {}", compact(&r)));
        run_cycles(&engine, type_gap, chunk)?;
        log.push(format!("  gap {type_gap} cycles"));
    }

    // Final settle (game boots / reaches an in-play state).
    run_cycles(&engine, cycles, chunk)?;
    log.push(format!("settle {cycles} cycles (~{}s {})", cycles / hz, model.name));

    // Optional screenshot (verify what actually booted) — decode the render_screen
    // data-URL PNG and write it. `display`: the picture at its shape, 768×544 PAL whether
    // the stock VIC-II or a Kawari (768 canvas pixels wide, spec 927) drew it.
    if let Some(png_path) = render {
        let r = engine.rpc("runtime/render_screen", json!({ "scale": 2, "display": true }))?;
        let url = r.get("dataUrl").and_then(|v| v.as_str()).unwrap_or("");
        let b64 = url.strip_prefix("data:image/png;base64,").unwrap_or(url);
        let png = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("render base64 decode: {e}"))?;
        std::fs::write(png_path, &png).map_err(|e| format!("write {png_path}: {e}"))?;
        log.push(format!("render → {png_path} ({} bytes)", png.len()));
    }

    // Finalize the capture BEFORE the snapshot dump, so the `.c64retrace` covers
    // exactly the run above and is immediately queryable (wait_index).
    if trace.is_some() {
        let r = engine.rpc("trace/run/stop", json!({ "wait_index": true }))?;
        log.push(format!("trace stop: {}", compact(&r)));
    }

    // Dump the .c64re snapshot (write_native_snapshot on this process's machine).
    let d = engine.rpc("snapshot/dump", json!({ "path": dump }))?;
    log.push(format!("dump {dump}: {}", compact(&d)));
    // The Kawari images to their files, as the cockpit does on exit.
    persist_kawari_on_exit(&engine)?;

    Ok(log.join("\n"))
}
