//! trx64-ffi — typed uniffi bindings for embedding TRX64 in a native Swift app.
//!
//! WHY THIS CRATE EXISTS (the repo cut, decided 2026-06-25, TRX64-App README §7):
//! the typed-binding DEFINITION lives HERE, in TRX64, so the typed Swift API is
//! versioned WITH the runtime and cannot drift. The TRX64-App repo only pins a
//! TRX64 commit, builds the XCFramework, and holds the Swift UI.
//!
//! WHAT IT IS: a TYPED FAÇADE over the daemon's `dispatch()` + `NotifyHub`. Every
//! typed method internally builds a JSON-RPC `Request`, calls the SAME synchronous,
//! socket-free `trx64_daemon::dispatch()` the WebSocket transport uses, and
//! deserializes the JSON `Response` into a typed Rust struct that uniffi exposes to
//! Swift. The typed methods do NOT reimplement any runtime logic — they are thin
//! typed wrappers over one shared handler set, which is exactly what keeps them
//! non-drifting against the daemon contract.
//!
//! - [`Runtime`] (uniffi object) holds the `SharedState` (one machine per process,
//!   per the Single-Path / One-Machine-Per-Process contract).
//! - Typed RESULT records mirror the `json!({...})` each handler returns, field for
//!   field (see `API.md` for the full surface).
//! - [`EventListener`] (uniffi callback interface) + [`Runtime::set_listener`] map
//!   each `NotifyHub` broadcast to a typed [`RuntimeEvent`], on a forwarder thread.
//! - [`Runtime::call`] is the raw-JSON escape hatch → 100 % method coverage for the
//!   long-tail methods not in the typed surface.
//! - [`Trx64Error`] is a typed uniffi error (not a JSON error blob).
//!
//! THREADING / LIFETIME NOTES (uniffi gotchas handled here):
//! - `dispatch` takes `&SharedState` (an `Arc<Mutex<State>>`), so `Runtime` is
//!   `Send + Sync` and all methods take `&self`. uniffi serializes nothing for us;
//!   the `Mutex` inside `SharedState` is the single lock.
//! - The event forwarder is a dedicated OS thread that BLOCK-drains a tokio mpsc
//!   `UnboundedReceiver` (`blocking_recv`, no async runtime needed) fed by a
//!   `NotifyHub` subscription, and calls `EventListener::on_event` per message. The
//!   subscription guard + a stop flag are held in the `Runtime`; `Drop` joins the
//!   thread so the callback object outlives every `on_event` call (no dangling
//!   Swift callback).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use serde_json::{json, Value};

use trx64_daemon::streaming::NotifySub;
use trx64_daemon::{
    create_embedded_state, dispatch, notify_hub, pull_audio_drain, pull_frame_buffer, Request,
    Response, SharedState, AUDIO_SAMPLE_RATE,
};

uniffi::setup_scaffolding!();

mod events;
mod records;

pub use events::{EventListener, RuntimeEvent};
pub use records::*;

// ── Errors ─────────────────────────────────────────────────────────────────────

/// A typed dispatch error — surfaced to Swift as a thrown error instead of the
/// JSON-RPC error blob. Each typed method returns `Result<_, Trx64Error>` →
/// uniffi maps it to a Swift `throws` function.
#[derive(Debug, uniffi::Error)]
pub enum Trx64Error {
    /// The runtime could not be constructed (e.g. ROMs not found at `rom_dir`).
    Boot { message: String },
    /// A JSON-RPC handler returned an error (`code`, `message`).
    Dispatch { code: i64, message: String },
    /// The handler's JSON response did not match the expected typed shape — a bug in
    /// the façade or a contract change. The raw JSON is included for diagnosis.
    Decode { message: String },
    /// Invalid argument supplied by the caller (e.g. un-decodable base64).
    InvalidArgument { message: String },
}

impl std::fmt::Display for Trx64Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Trx64Error::Boot { message } => write!(f, "boot error: {message}"),
            Trx64Error::Dispatch { code, message } => {
                write!(f, "dispatch error {code}: {message}")
            }
            Trx64Error::Decode { message } => write!(f, "decode error: {message}"),
            Trx64Error::InvalidArgument { message } => write!(f, "invalid argument: {message}"),
        }
    }
}
impl std::error::Error for Trx64Error {}

fn decode<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, Trx64Error> {
    serde_json::from_value(v.clone()).map_err(|e| Trx64Error::Decode {
        message: format!("{e}: {v}"),
    })
}

// ── The Runtime object ───────────────────────────────────────────────────────

/// The embedded TRX64 runtime — one machine, shared. Constructed with the ROM
/// directory; holds the `SharedState` and the event-forwarder thread.
#[derive(uniffi::Object)]
pub struct Runtime {
    state: SharedState,
    /// Event forwarder bookkeeping (subscription guard + stop flag + join handle).
    /// `Mutex<Option<...>>` so `set_listener` can replace an existing forwarder and
    /// `Drop` can take + join it.
    forwarder: Mutex<Option<Forwarder>>,
}

struct Forwarder {
    /// `Option` so `Drop` can explicitly drop the subscription (closing the hub's
    /// sender → the forwarder's `blocking_recv` wakes with `None`) BEFORE joining.
    /// Struct fields drop only AFTER the `Drop::drop` body, so without this the join
    /// would deadlock against a still-open channel.
    sub: Option<NotifySub>,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        // 1. Signal stop (in case a message is in flight). 2. Unsubscribe NOW — this
        // drops the hub's `tx`, closing the channel so `blocking_recv` returns `None`
        // and the loop exits. 3. Join the (now-terminating) thread.
        self.stop.store(true, Ordering::SeqCst);
        drop(self.sub.take());
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Runtime {
    /// Build + call `dispatch`, unwrapping the typed JSON `result` or mapping the
    /// JSON-RPC `error` to a typed [`Trx64Error`].
    fn rpc(&self, method: &str, params: Value) -> Result<Value, Trx64Error> {
        let req = Request {
            jsonrpc: "2.0".to_string(),
            id: json!(1),
            method: method.to_string(),
            params,
        };
        let Response { result, error, .. } = dispatch(req, &self.state);
        if let Some(err) = error {
            return Err(Trx64Error::Dispatch {
                code: err.code,
                message: err.message,
            });
        }
        Ok(result.unwrap_or(Value::Null))
    }

    /// Build + call `dispatch`, returning the raw response as a JSON STRING (the
    /// escape-hatch path) — preserves error blobs verbatim.
    fn rpc_raw(&self, method: &str, params: Value) -> String {
        let req = Request {
            jsonrpc: "2.0".to_string(),
            id: json!(1),
            method: method.to_string(),
            params,
        };
        let resp = dispatch(req, &self.state);
        serde_json::to_string(&resp).unwrap_or_else(|e| {
            format!(r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":-32603,"message":"serialize: {e}"}}}}"#)
        })
    }
}

#[uniffi::export]
impl Runtime {
    /// Construct the runtime: boot a fresh singleton machine from ROMs in `rom_dir`,
    /// cold-reset to READY, paused. One machine per process (the runtime core is
    /// single-machine-per-process by design).
    #[uniffi::constructor]
    pub fn new(rom_dir: String) -> Result<Arc<Self>, Trx64Error> {
        let state = create_embedded_state(std::path::Path::new(&rom_dir))
            .map_err(|e| Trx64Error::Boot { message: format!("{e:?}") })?;
        Ok(Arc::new(Runtime {
            state,
            forwarder: Mutex::new(None),
        }))
    }

    // ── session ──────────────────────────────────────────────────────────────

    /// Create (attach to) the singleton session. `pal` is accepted for the wire
    /// contract and ignored: the singleton machine is not reconstructed on attach (the
    /// model is `session/create {model}`'s field, and `session/model` switches it).
    pub fn create_session(&self, pal: bool) -> Result<SessionInfo, Trx64Error> {
        let v = self.rpc("session/create", json!({ "pal": pal }))?;
        decode(v)
    }

    /// Full machine state: CPU registers, cycles, run-state, VIC, flow, vectors, SID.
    pub fn state(&self) -> Result<MachineState, Trx64Error> {
        let v = self.rpc("session/state", json!({}))?;
        decode(v)
    }

    /// Reset the machine. `cold` = full power-cycle (fresh DRAM); else warm (RAM kept).
    pub fn reset(&self, cold: bool) -> Result<ResetResult, Trx64Error> {
        let mode = if cold { "cold" } else { "soft" };
        let v = self.rpc("session/reset", json!({ "mode": mode }))?;
        decode(v)
    }

    /// PNG bytes of the current displayed frame (decoded from the handler's data URL).
    pub fn screenshot(&self) -> Result<Vec<u8>, Trx64Error> {
        let v = self.rpc("session/screenshot", json!({}))?;
        let data_url = v
            .get("dataUrl")
            .and_then(|d| d.as_str())
            .ok_or_else(|| Trx64Error::Decode {
                message: format!("session/screenshot: no dataUrl in {v}"),
            })?;
        let b64 = data_url
            .split_once(',')
            .map(|(_, d)| d)
            .unwrap_or(data_url);
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| Trx64Error::Decode {
                message: format!("screenshot base64: {e}"),
            })
    }

    /// Spec 927 — [`Runtime::screenshot`] with the picture's format and size: 384 wide
    /// indexed, 768 wide while a Kawari VIC-II is on.
    pub fn screenshot_frame(&self) -> Result<Screenshot, Trx64Error> {
        let v = self.rpc("session/screenshot", json!({}))?;
        screenshot_from(&v)
    }

    // ── Kawari VIC-II (spec 927) ─────────────────────────────────────────────────
    //
    // Thin calls over `session/kawari`, `session/kawari_images` and `session/kawari_vram`.
    // The switch is the monitor's `kawari on|off`: at the frame boundary, never a power
    // cycle, recorded by an armed input journal.

    /// The Kawari switch, the chip and its images (`session/kawari {}`).
    pub fn kawari_status(&self) -> Result<KawariStatus, Trx64Error> {
        let v = self.rpc("session/kawari", json!({}))?;
        decode(v)
    }

    /// Switch the Kawari VIC-II in (`on`) or out at the next frame boundary. The machine
    /// pauses, runs to raster line 0, switches and runs on as it was. The images are
    /// loaded from their files at switch-on (a missing file is created) and a dirty image
    /// is written back at switch-off. From the next frame `frameBuffer()` delivers the
    /// other format.
    pub fn set_kawari(&self, on: bool) -> Result<KawariStatus, Trx64Error> {
        let v = self.rpc("session/kawari", json!({ "on": on, "source": "human" }))?;
        decode(v)
    }

    /// Bind `image` to the host file `path`, or with `None` write a dirty image back and
    /// return to the default file (`~/.trx64/kawari/eeprom.bin` / `flash.bin`). An existing
    /// file is loaded into a running Kawari now; a missing one is written with the image.
    pub fn kawari_bind_image(&self, image: KawariImage, path: Option<String>) -> Result<KawariImages, Trx64Error> {
        let key = match image {
            KawariImage::Eeprom => "eeprom_path",
            KawariImage::Flash => "flash_path",
        };
        let v = self.rpc("session/kawari_images", json!({ key: path }))?;
        decode(v.get("images").cloned().unwrap_or(v))
    }

    /// Load `bytes` into the running Kawari's `image` (at most 2 KiB EEPROM, 2 MiB flash).
    /// The file is not written by the load; [`Runtime::kawari_persist_images`] does that.
    pub fn kawari_load_image(&self, image: KawariImage, bytes: Vec<u8>) -> Result<KawariImages, Trx64Error> {
        let key = match image {
            KawariImage::Eeprom => "eeprom_data",
            KawariImage::Flash => "flash_data",
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let v = self.rpc("session/kawari_images", json!({ key: b64 }))?;
        decode(v.get("images").cloned().unwrap_or(v))
    }

    /// The running Kawari's `image`, as bytes. Refused with Kawari off.
    pub fn kawari_read_image(&self, image: KawariImage) -> Result<Vec<u8>, Trx64Error> {
        let which = match image {
            KawariImage::Eeprom => "eeprom",
            KawariImage::Flash => "flash",
        };
        let v = self.rpc("session/kawari_images", json!({ "read": which }))?;
        let b64 = v.get("data").and_then(|d| d.as_str()).ok_or_else(|| Trx64Error::Decode {
            message: format!("session/kawari_images: no data in {v}"),
        })?;
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| Trx64Error::Decode { message: format!("kawari image base64: {e}") })
    }

    /// Write both images to their files now (a sandbox writes only its scratch copies).
    pub fn kawari_persist_images(&self) -> Result<KawariImages, Trx64Error> {
        let v = self.rpc("session/kawari_images", json!({ "persist": true }))?;
        decode(v.get("images").cloned().unwrap_or(v))
    }

    /// `length` bytes of Kawari's 64 KiB video RAM from `addr` (at most 4096; the address
    /// wraps at $FFFF). Side-effect free. Refused with Kawari off.
    pub fn kawari_vram_read(&self, addr: u16, length: u32) -> Result<Vec<u8>, Trx64Error> {
        let v = self.rpc("session/kawari_vram", json!({ "addr": addr, "length": length }))?;
        decode(v.get("bytes").cloned().unwrap_or(v))
    }

    /// Write `bytes` into Kawari's video RAM from `addr` (the address wraps at $FFFF), from
    /// the door: no CPU cycle, no port auto-increment. Refused with Kawari off.
    pub fn kawari_vram_write(&self, addr: u16, bytes: Vec<u8>) -> Result<(), Trx64Error> {
        if bytes.len() > 0x10000 {
            return Err(Trx64Error::InvalidArgument {
                message: format!("kawari_vram_write: {} bytes; the video RAM has 65536", bytes.len()),
            });
        }
        self.rpc("session/kawari_vram", json!({ "addr": addr, "bytes": bytes }))?;
        Ok(())
    }

    // ── live A/V (pull) ──────────────────────────────────────────────────────────
    //
    // Two ADDITIVE typed PULL methods for the native app's render/audio loops. A/V is
    // BINARY and bypasses the JSON-RPC `dispatch`/event channel (JSON can't carry a
    // frame/PCM efficiently), so these reach the core DIRECTLY via the daemon's
    // `pull_*` helpers — the SAME `&SharedState` lock every handler uses. They do NOT
    // call `dispatch` or any existing method. The app pulls at its own cadence (per
    // video frame, per audio callback). `Vec<u8>`/`Vec<i16>` map to Swift `Data`/
    // `[Int16]`, so no base64 and no JSON on the hot path.

    /// The CURRENT displayed frame at FULL resolution: a palette + index image at the
    /// model's canvas (384×272 PAL, 384×247 NTSC), or, while a Kawari VIC-II is on, an RGB
    /// image twice as wide (`format`, `rgb`, `xscale`; spec 927). The SAME `displayed`
    /// buffer `screenshot()` and the scrub thumbnails come from, here full-res. Pull this
    /// once per video frame (~50 Hz PAL, ~60 Hz NTSC) and blit it at the `width`/`height`
    /// and in the `format` it carries. See [`FrameBuffer`] for the draw recipe.
    pub fn frame_buffer(&self) -> FrameBuffer {
        frame_buffer_from(pull_frame_buffer(&self.state))
    }

    /// Drain + return the SID PCM accumulated since the last `audioDrain()` — mono
    /// `Int16` at [`audioSampleRate`] (44100 Hz), ready to fill an `AVAudioPCMBuffer`
    /// (`int16ChannelData`). Draining EMPTIES the buffer, so repeated calls don't
    /// re-deliver. Pull this in the AVAudioEngine source callback. The first call
    /// installs the SID capture hook + spawns the audio render thread (which constructs
    /// reSID ONCE and primes it) and returns empty (no cycles have elapsed yet);
    /// thereafter each call returns the samples for exactly the cycles run since the
    /// previous drain. Rendering is a CONTINUOUS persistent-engine render drained from a
    /// PCM ring (mirrors the `--stream` loop / C64RE Spec 768): the render thread holds
    /// one reSID engine for the whole session, fed by a SID write-ring; `audioDrain()`
    /// just pops the PCM ring — no per-pull reconstruct, so the stream is continuous
    /// across drain boundaries (no clicks, no hum).
    pub fn audio_drain(&self) -> Vec<i16> {
        pull_audio_drain(&self.state).samples
    }

    /// The runtime's fixed SID sample rate (Hz) — 44100. Fetch once when configuring
    /// the AVAudioEngine format; every [`audioDrain`] sample is mono at this rate.
    pub fn audio_sample_rate(&self) -> u32 {
        AUDIO_SAMPLE_RATE
    }

    // ── run / step ─────────────────────────────────────────────────────────────

    /// Resume free-running. An embedded runtime has no run-loop thread (that is the
    /// daemon's): this flips run-state so the controller behaves as running, and the
    /// host's own clock advances the machine (`run_cycles`, or the host's pump). Returns
    /// debug state.
    pub fn run(&self) -> Result<DebugState, Trx64Error> {
        let v = self.rpc("debug/run", json!({ "source": "ffi" }))?;
        decode(v)
    }

    /// Pause the machine. Returns debug state (`stop.reason = "pause"`).
    pub fn pause(&self) -> Result<DebugState, Trx64Error> {
        let v = self.rpc("debug/pause", json!({ "source": "ffi" }))?;
        decode(v)
    }

    /// Single-step one instruction; returns the new full machine state.
    pub fn step(&self) -> Result<MachineState, Trx64Error> {
        // debug/step returns build_debug_state; session/state returns the richer
        // MachineState. Step then read state, so the typed return is the full state.
        self.rpc("debug/step", json!({ "source": "ffi" }))?;
        let v = self.rpc("session/state", json!({}))?;
        decode(v)
    }

    /// Run `n` C64 cycles — `debug/run { cycles: n, wait: true }` under its old name
    /// (`session/run`) — and pause on the first instruction boundary at or past them (or
    /// earlier, on a breakpoint, watchpoint or JAM). Works whether or not the machine is
    /// running.
    pub fn run_cycles(&self, n: u64) -> Result<RunResult, Trx64Error> {
        let v = self.rpc("session/run", json!({ "cycles": n }))?;
        decode(v)
    }

    /// Set the pacing mode + ratio (`pal` / `warp` / `fixed-ratio`).
    pub fn set_pacing(&self, pacing: Pacing) -> Result<DebugState, Trx64Error> {
        let v = self.rpc(
            "session/set_pacing",
            json!({ "mode": pacing.mode, "ratio": pacing.ratio }),
        )?;
        decode(v)
    }

    // ── input ──────────────────────────────────────────────────────────────────

    /// Press a key (c64re key id, e.g. "A", "RETURN", "RUN_STOP", "L_SHIFT").
    pub fn key_down(&self, key: String) -> Result<(), Trx64Error> {
        self.rpc("session/key_down", json!({ "key": key }))?;
        Ok(())
    }

    /// Release a key.
    pub fn key_up(&self, key: String) -> Result<(), Trx64Error> {
        self.rpc("session/key_up", json!({ "key": key }))?;
        Ok(())
    }

    /// Type a PETSCII string through the keyboard matrix (e.g. "LOAD\"*\",8,1\r").
    pub fn type_text(&self, text: String) -> Result<TypeResult, Trx64Error> {
        let v = self.rpc("session/type", json!({ "text": text }))?;
        decode(v)
    }

    /// Set the joystick state for a port (1 or 2).
    pub fn joystick(&self, port: u8, state: JoystickState) -> Result<(), Trx64Error> {
        if state.is_idle() {
            self.rpc("session/joystick_clear", json!({ "port": port }))?;
        } else {
            self.rpc(
                "session/joystick_set",
                json!({
                    "port": port,
                    "up": state.up, "down": state.down,
                    "left": state.left, "right": state.right,
                    "fire": state.fire,
                }),
            )?;
        }
        Ok(())
    }

    /// Load a PRG image into RAM (honours its 2-byte load-address header). Does not run.
    pub fn load_prg(&self, bytes: Vec<u8>) -> Result<LoadResult, Trx64Error> {
        // session/load_prg reads a file path; write the bytes to a temp file so the
        // typed bytes-API maps onto it without changing the handler.
        let path = write_temp_prg(&bytes)?;
        let v = self.rpc("session/load_prg", json!({ "prg_path": path }));
        let _ = std::fs::remove_file(&path);
        decode(v?)
    }

    /// Load + autostart a PRG (BASIC `RUN` for $0801 loads, else JMP to load address).
    pub fn run_prg(&self, bytes: Vec<u8>) -> Result<RunPrgResult, Trx64Error> {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let v = self.rpc("runtime/run_prg", json!({ "bytes_b64": b64 }))?;
        decode(v)
    }

    // ── monitor ──────────────────────────────────────────────────────────────

    /// Run one monitor-REPL command (the full VICE-style monitor: `d`, `m`, `r`,
    /// `g`, `bk`, `obs`, `flow`, …). Returns the monitor output text.
    pub fn monitor_exec(&self, command: String) -> Result<String, Trx64Error> {
        let v = self.rpc("monitor/exec", json!({ "command": command }))?;
        Ok(v.get("output")
            .and_then(|o| o.as_str())
            .unwrap_or("")
            .to_string())
    }

    // ── media ──────────────────────────────────────────────────────────────────

    /// Mount a disk (.d64/.g64) or cartridge (.crt) from a host path. `slot` is not
    /// sent: a disk goes to the drive at unit 8 (position A as it comes up). Use
    /// [`Runtime::mount_at`] to address a unit.
    pub fn mount(&self, path: String, slot: u8) -> Result<MediaResult, Trx64Error> {
        let _ = slot;
        let v = self.rpc("media/mount", json!({ "path": path }))?;
        decode(v)
    }

    /// Swap the disk in the drive at unit 8 for another ([`Runtime::swap_at`] takes
    /// a unit).
    pub fn swap(&self, path: String) -> Result<MediaResult, Trx64Error> {
        let v = self.rpc("media/swap", json!({ "path": path }))?;
        decode(v)
    }

    /// Eject the disk from the drive at unit 8. `slot` is not sent, so this never
    /// ejects the cartridge ([`Runtime::unmount_at`] takes a unit).
    pub fn unmount(&self, slot: u8) -> Result<UnmountResult, Trx64Error> {
        let _ = slot;
        let v = self.rpc("media/unmount", json!({}))?;
        decode(v)
    }

    /// The recent-media list (newest-first, mount timestamps).
    pub fn recent_media(&self) -> Result<Vec<MediaEntry>, Trx64Error> {
        let v = self.rpc("media/recent", json!({}))?;
        decode(v)
    }

    /// The attached cartridge's status, or `None` when no cart is mounted.
    pub fn cart_status(&self) -> Result<Option<CartStatus>, Trx64Error> {
        let v = self.rpc("session/cart_status", json!({}))?;
        if v.is_null() {
            return Ok(None);
        }
        Ok(Some(decode(v)?))
    }

    /// Press and release one of the cartridge's buttons — "menu", "reset" or "special" on
    /// an EasyFlash 3, "freeze" on an Action Replay. A reset the press asks for runs inside the call. A cartridge
    /// without buttons (or none) is refused by the daemon, naming itself.
    pub fn cart_button(&self, button: String) -> Result<CartButtonResult, Trx64Error> {
        let v = self.rpc("cart/button", json!({ "button": button }))?;
        decode(v)
    }

    // ── drives (Specs 870–872) ─────────────────────────────────────────────────
    //
    // Two drive positions, A and B. The wire addresses a drive by the UNIT it answers
    // to (8-11), as `LOAD"$",9` does: the powered drive at that unit, else a drive that
    // is off with its jumpers there. Every call below is the daemon's own verb, so the
    // refusals (a unit taken, a type change while powered, a medium that does not fit)
    // are the daemon's, raised as `Trx64Error::Dispatch` with its message.

    /// Both positions' panels, A first. Addressed by position, so a switched-off B
    /// shows up without knowing where its jumpers stand.
    pub fn drives(&self) -> Result<Vec<DriveStatus>, Trx64Error> {
        let v = self.rpc("session/drives", json!({}))?;
        decode(v)
    }

    /// The panel of the drive at `unit`.
    pub fn drive_status(&self, unit: u8) -> Result<DriveStatus, Trx64Error> {
        let v = self.rpc("session/drive_status", json!({ "unit": unit }))?;
        decode(v)
    }

    /// Switch the drive at `unit` on or off. On is refused while another device
    /// answers to the unit its jumpers would bring it up at.
    pub fn drive_power(&self, unit: u8, on: bool) -> Result<DrivePowerResult, Trx64Error> {
        let v = self.rpc("session/drive_power", json!({ "unit": unit, "on": on }))?;
        decode(v)
    }

    /// Press the power switch of the drive at `unit` off and on again: a power-on
    /// (RAM cleared, a ROM given since the last power-on in force), the disk kept.
    pub fn drive_power_cycle(&self, unit: u8) -> Result<(), Trx64Error> {
        self.rpc("session/drive_power", json!({ "unit": unit }))?;
        Ok(())
    }

    /// The drive's own RESET input. `held = None`: one pulse (RAM and disk kept; a
    /// drive without power ignores it). `Some(true)` holds it in reset (not clocked,
    /// nothing driven on the bus); `Some(false)` releases it, running the reset.
    pub fn drive_reset(&self, unit: u8, held: Option<bool>) -> Result<DriveResetResult, Trx64Error> {
        let params = match held {
            Some(h) => json!({ "unit": unit, "held": h }),
            None => json!({ "unit": unit }),
        };
        let v = self.rpc("session/drive_reset", params)?;
        decode(v)
    }

    /// Stop the clock of the drive at `unit` (`true`) or let it run on where it stood
    /// (`false`, no reset). Stopped is powered: its bus outputs stay as they were.
    pub fn drive_stop(&self, unit: u8, stopped: bool) -> Result<DriveStopResult, Trx64Error> {
        let v = self.rpc("session/drive_stop", json!({ "unit": unit, "stopped": stopped }))?;
        decode(v)
    }

    /// Set the jumpers of the drive at `unit` to `to` (8-11); in force at its next
    /// reset or power-on. Refused while the other position is at `to`, on or off.
    pub fn set_drive_unit(&self, unit: u8, to: u8) -> Result<DriveUnitResult, Trx64Error> {
        let v = self.rpc("session/drive_unit", json!({ "unit": unit, "to": to }))?;
        decode(v)
    }

    /// Choose the board of the drive at `unit`: `"1541"`, `"1570"`, `"1571"` or `"1581"`.
    /// Refused while it is powered. A medium that does not fit the new board is written
    /// back and ejected (`ejected`). A 1581 powers on with `dos1581-318045-02.bin` (or
    /// `1581.bin` / `1581.rom`), a 1571 with `dos1571-310654-05.bin`, a 1570 with
    /// `dos1570-315090-01.bin`, from the ROM directory the runtime was built with.
    pub fn set_drive_type(&self, unit: u8, drive_type: String) -> Result<DriveTypeResult, Trx64Error> {
        let v = self.rpc("session/drive_type", json!({ "unit": unit, "type": drive_type }))?;
        decode(v)
    }

    /// Mount a disk into the drive at `unit` (8-11): a D64/G64 into a 1541, 1570 or 1571,
    /// a D71/G71 into a 1571 (a 1570 refuses them), a D81 into a 1581 (the format is read
    /// from the file). A `.crt` path inserts the cartridge,
    /// as [`Runtime::mount`] does.
    pub fn mount_at(&self, path: String, unit: u8) -> Result<MediaResult, Trx64Error> {
        let v = self.rpc("media/mount", json!({ "path": path, "unit": unit }))?;
        decode(v)
    }

    /// Swap the disk in the drive at `unit` for another.
    pub fn swap_at(&self, path: String, unit: u8) -> Result<MediaResult, Trx64Error> {
        let v = self.rpc("media/swap", json!({ "path": path, "unit": unit }))?;
        decode(v)
    }

    /// Eject the disk from the drive at `unit` (written back to its host file first).
    pub fn unmount_at(&self, unit: u8) -> Result<UnmountResult, Trx64Error> {
        let v = self.rpc("media/unmount", json!({ "unit": unit }))?;
        decode(v)
    }

    // ── folder devices (Spec 873) ──────────────────────────────────────────────

    /// Put a folder device on the bus at `unit` (8-11), serving the host directory
    /// `path`. `read_only` answers every write with 26; `boot` names the file
    /// `LOAD"*"` loads (a path below the folder); `profile` is the timing profile,
    /// `"ultimate"` (default) or `"vice"`; `"sd2iec"` makes it an SD2IEC, whose `path` may
    /// be a `.d64`/`.d81` image too. Refused at a unit a drive or another folder device
    /// answers to.
    pub fn attach_folder(
        &self,
        unit: u8,
        path: String,
        read_only: bool,
        boot: Option<String>,
        profile: Option<String>,
    ) -> Result<FolderInfo, Trx64Error> {
        let mut params = json!({ "unit": unit, "path": path, "read_only": read_only });
        if let Some(b) = boot {
            params["boot"] = json!(b);
        }
        if let Some(p) = profile {
            params["profile"] = json!(p);
        }
        let v = self.rpc("device/folder_attach", params)?;
        decode(v)
    }

    /// Take the folder device at `unit` off the bus (open write channels are finished
    /// on the host first).
    pub fn detach_folder(&self, unit: u8) -> Result<(), Trx64Error> {
        self.rpc("device/folder_detach", json!({ "unit": unit }))?;
        Ok(())
    }

    /// The folder devices on the bus, in unit order.
    pub fn folders(&self) -> Result<Vec<FolderInfo>, Trx64Error> {
        let v = self.rpc("device/folders", json!({}))?;
        decode(v)
    }

    // ── trace ──────────────────────────────────────────────────────────────────

    /// Start a capture-all trace over the given domains (e.g. ["c64-cpu","memory"]).
    pub fn trace_start(&self, domains: Vec<String>) -> Result<TraceRun, Trx64Error> {
        let v = self.rpc("trace/start_domains", json!({ "domains": domains }))?;
        decode(v.get("run").cloned().unwrap_or(v))
    }

    /// Stop the active trace; returns the finalized run status.
    pub fn trace_stop(&self) -> Result<TraceStatus, Trx64Error> {
        let v = self.rpc("trace/run/stop", json!({}))?;
        decode(v)
    }

    /// Index a finalized `.c64retrace` into its sibling DuckDB. `path` defaults to the
    /// last finalized trace when `None`.
    pub fn trace_index(&self, path: Option<String>) -> Result<IndexResult, Trx64Error> {
        let params = match path {
            Some(p) => json!({ "retrace_path": p }),
            None => json!({}),
        };
        let v = self.rpc("trace/index", params)?;
        decode(v)
    }

    /// Build a `.c64retrace` (+ DuckDB) from the checkpoint ring's cycle window.
    pub fn build_trace_from_ring(&self, start: u64, end: u64) -> Result<TraceFile, Trx64Error> {
        let v = self.rpc(
            "trace/build_from_ring",
            json!({ "cycle_start": start, "cycle_end": end }),
        )?;
        decode(v)
    }

    // ── checkpoint / scrub ─────────────────────────────────────────────────────

    /// Capture a checkpoint into the in-memory ring (rewind / scrub).
    pub fn checkpoint_capture(&self) -> Result<Checkpoint, Trx64Error> {
        let v = self.rpc("checkpoint/capture", json!({}))?;
        decode(v.get("ref").cloned().unwrap_or(v))
    }

    /// Restore a checkpoint by id. `then` = "pause" | "run" | "keep"; `render`
    /// re-presents the rolled-back frame.
    pub fn checkpoint_restore(
        &self,
        id: String,
        then: String,
        render: bool,
    ) -> Result<(), Trx64Error> {
        self.rpc(
            "checkpoint/restore",
            json!({ "id": id, "then": then, "render": render }),
        )?;
        Ok(())
    }

    /// List the checkpoints currently in the ring.
    pub fn checkpoint_list(&self) -> Result<Vec<Checkpoint>, Trx64Error> {
        let v = self.rpc("checkpoint/list", json!({}))?;
        decode(v.get("checkpoints").cloned().unwrap_or(v))
    }

    /// Scrub-filmstrip thumbnails (downscaled, palette + indices) per checkpoint.
    pub fn thumbnails(&self) -> Result<Vec<Thumbnail>, Trx64Error> {
        let v = self.rpc("checkpoint/thumbnails", json!({}))?;
        decode(v.get("thumbnails").cloned().unwrap_or(v))
    }

    // ── reverse-debug ──────────────────────────────────────────────────────────

    /// Inspect-step backward `n` instructions over the reverse-debug history.
    pub fn reverse_step(&self, n: u64) -> Result<ReverseResult, Trx64Error> {
        let v = self.rpc("runtime/reverse_step", json!({ "n": n }))?;
        decode(v)
    }

    /// Who wrote `addr` recently (PC + cycle + old/new value), most recent first.
    pub fn who_wrote(&self, addr: u16, limit: u32) -> Result<Vec<Writer>, Trx64Error> {
        let v = self.rpc("runtime/who_wrote", json!({ "addr": addr, "limit": limit }))?;
        decode(v.get("writers").cloned().unwrap_or(v))
    }

    /// Typed, by-ID diff of two checkpoint anchors (Spec time-travel-tooling Piece 1).
    /// Resolves `id_a` / `id_b` from the in-memory ring, runs the snapshot-diff compute
    /// on their two machine states, and returns a typed [`SnapshotDiff`] (RAM grouped
    /// into contiguous runs + per-chip register-change lists). READ-ONLY — the live
    /// machine is byte-identical after the call. Pair with [`Runtime::checkpoint_list`]
    /// for the ids; works on a ring loaded via [`Runtime::ringbuffer_restore`] too.
    pub fn diff_checkpoints(
        &self,
        id_a: String,
        id_b: String,
    ) -> Result<SnapshotDiff, Trx64Error> {
        let v = self.rpc(
            "runtime/diff_checkpoints",
            json!({ "idA": id_a, "idB": id_b }),
        )?;
        decode(v)
    }

    /// Triage a crash: walk the cause chain from the (optional) PC, else the live PC.
    pub fn crash_triage(&self) -> Result<TriageChain, Trx64Error> {
        let v = self.rpc("runtime/crash_triage", json!({}))?;
        decode(v)
    }

    /// Set the reverse-debug history depth in seconds (resizes the delta buffers).
    pub fn set_reverse_depth(&self, seconds: u64) -> Result<ReverseDepth, Trx64Error> {
        let v = self.rpc("runtime/set_reverse_depth", json!({ "seconds": seconds }))?;
        decode(v)
    }

    // ── snapshot ───────────────────────────────────────────────────────────────

    /// Dump a full machine snapshot (.c64re) to `path`.
    pub fn dump(&self, path: String) -> Result<SnapshotInfo, Trx64Error> {
        let v = self.rpc("snapshot/dump", json!({ "path": path }))?;
        decode(v)
    }

    /// Undump (restore) a machine snapshot (.c64re) from `path`.
    pub fn undump(&self, path: String) -> Result<SnapshotInfo, Trx64Error> {
        let v = self.rpc("snapshot/undump", json!({ "path": path }))?;
        decode(v)
    }

    // ── ringbuffer dump/restore (Spec time-travel-tooling Piece 2) ──────────────

    /// Serialize the WHOLE reverse-debug buffer (checkpoint ring + delta ring +
    /// cpu-history ring + the "current" anchor) into one gzipped `.c64rering` file at
    /// `path` — the tester→dev hand-off. Returns a [`RingDumpInfo`] summary. READ-ONLY
    /// w.r.t. the machine.
    pub fn ringbuffer_dump(&self, path: String) -> Result<RingDumpInfo, Trx64Error> {
        let v = self.rpc("ringbuffer/dump", json!({ "path": path }))?;
        decode(v)
    }

    /// Load a `.c64rering` file from `path`, reconstruct the checkpoint / delta /
    /// cpu-history rings into the runtime, and restore the machine to the dump's
    /// "current" anchor. After this the scrub filmstrip ([`Runtime::checkpoint_list`] /
    /// [`Runtime::thumbnails`]), [`Runtime::reverse_step`], [`Runtime::who_wrote`],
    /// `chis` (via the monitor), and [`Runtime::diff_checkpoints`] all work on the
    /// loaded buffer. Returns a [`RingDumpInfo`] summary.
    pub fn ringbuffer_restore(&self, path: String) -> Result<RingDumpInfo, Trx64Error> {
        let v = self.rpc("ringbuffer/restore", json!({ "path": path }))?;
        decode(v)
    }

    // ── escape hatch ───────────────────────────────────────────────────────────

    /// Raw JSON-RPC escape hatch: send any `method` with `params_json` (a JSON object
    /// string) and get the full JSON-RPC response string back. Covers every method
    /// not in the typed façade — 100 % coverage. Errors are returned IN the JSON
    /// (not raised) so the long-tail surface is fully introspectable.
    pub fn call(&self, method: String, params_json: String) -> String {
        let params: Value = serde_json::from_str(&params_json).unwrap_or(Value::Null);
        self.rpc_raw(&method, params)
    }

    // ── events ─────────────────────────────────────────────────────────────────

    /// Register (or replace) the typed event listener. Subscribes a forwarder to the
    /// `NotifyHub`; each broadcast is mapped to a typed [`RuntimeEvent`] and delivered
    /// via [`EventListener::on_event`] on a dedicated thread. Pass-through `None` is
    /// not offered — call [`Runtime::clear_listener`] to detach.
    pub fn set_listener(&self, listener: Box<dyn EventListener>) {
        // uniffi delivers a callback-interface impl as a `Box<dyn ...>`; the forwarder
        // thread needs shared ownership, so wrap it in an `Arc`.
        let listener: Arc<dyn EventListener> = Arc::from(listener);
        let hub = notify_hub(&self.state);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let sub = hub.subscribe(tx);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let join = std::thread::Builder::new()
            .name("trx64-ffi-events".into())
            .spawn(move || events::forward_loop(rx, listener, stop_thread))
            .expect("spawn ffi event forwarder");
        // Replacing an existing forwarder drops it (joins its thread) first.
        let mut guard = self.forwarder.lock().unwrap();
        *guard = Some(Forwarder {
            sub: Some(sub),
            stop,
            join: Some(join),
        });
    }

    /// Detach the event listener (stops + joins the forwarder thread).
    pub fn clear_listener(&self) {
        let mut guard = self.forwarder.lock().unwrap();
        *guard = None;
    }
}

/// Spec 927 — the typed frame from the daemon's pull: the format the stream names
/// (`streaming::VIC_FMT_INDEXED` / `VIC_FMT_RGB`), and the RGB picture with Kawari on.
pub(crate) fn frame_buffer_from(fb: trx64_daemon::FrameBufferData) -> FrameBuffer {
    let rgb = fb.fmt == trx64_daemon::streaming::VIC_FMT_RGB;
    FrameBuffer {
        width: fb.width,
        height: fb.height,
        palette: fb.palette,
        indices: fb.indices,
        format: if rgb { FrameFormat::Rgb } else { FrameFormat::Indexed },
        xscale: if rgb { 2 } else { 1 },
        rgb: fb.rgb,
    }
}

/// Spec 927 — `session/screenshot`'s reply as a [`Screenshot`]: the PNG from the data URL,
/// `format: "rgb"` with Kawari on (absent = indexed), `width`/`height`.
pub(crate) fn screenshot_from(v: &Value) -> Result<Screenshot, Trx64Error> {
    let data_url = v.get("dataUrl").and_then(|d| d.as_str()).ok_or_else(|| Trx64Error::Decode {
        message: format!("session/screenshot: no dataUrl in {v}"),
    })?;
    let b64 = data_url.split_once(',').map(|(_, d)| d).unwrap_or(data_url);
    let png = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| Trx64Error::Decode { message: format!("screenshot base64: {e}") })?;
    let dim = |k: &str| {
        v.get(k).and_then(|x| x.as_u64()).map(|x| x as u32).ok_or_else(|| Trx64Error::Decode {
            message: format!("session/screenshot: no {k} in {v}"),
        })
    };
    let format = match v.get("format").and_then(|f| f.as_str()) {
        Some("rgb") => FrameFormat::Rgb,
        None | Some("indexed") => FrameFormat::Indexed,
        Some(other) => {
            return Err(Trx64Error::Decode { message: format!("session/screenshot: unknown format {other:?}") })
        }
    };
    Ok(Screenshot { png, format, width: dim("width")?, height: dim("height")? })
}

/// Write PRG bytes to a unique temp file; returns the path. The caller deletes it.
fn write_temp_prg(bytes: &[u8]) -> Result<String, Trx64Error> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("trx64-ffi-{nanos}.prg"));
    std::fs::write(&path, bytes).map_err(|e| Trx64Error::InvalidArgument {
        message: format!("write temp prg: {e}"),
    })?;
    Ok(path.to_string_lossy().to_string())
}
