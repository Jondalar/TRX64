//! The native emulator window (Part 2) + the main-thread event-loop owner.
//!
//! THREADING MODEL (the macOS constraint, handled head-on):
//!   - The MAIN thread owns the winit `EventLoop` (created up front in
//!     [`main_thread_loop`], BEFORE any window exists). winit requires this on macOS.
//!   - The TUI cockpit + the emulation pump run on WORKER threads (spawned in
//!     `main`), all sharing the SAME machine via the cloneable [`Engine`]
//!     (`Arc<Mutex<State>>`). So you play in the window and debug in the TUI on the
//!     one machine.
//!   - Audio runs on cpal's own thread, fed by a producer thread (see `audio.rs`).
//!
//! ON-DEMAND SPAWN (the `window` verb — the goal, shipped): the cockpit sends
//! `UiToMain::OpenWindow` over an mpsc channel. A small bridge thread forwards that to
//! the EventLoop as a `UserEvent::Open` via an `EventLoopProxy` (the only thread-safe
//! way to poke a running winit loop). `ApplicationHandler::user_event` then creates the
//! window lazily. No window exists until `window` is invoked (or `--window` requests
//! one at launch). `UiToMain::Quit` → `UserEvent::Quit` exits the loop.
//!
//! VIDEO: per redraw, pull the frame (`pull_frame_buffer`): a palette+index frame at the
//! model's canvas (384×272 PAL, 384×247 NTSC), expanded through the 16-colour LUT, or with
//! a Kawari VIC-II on an RGB frame twice as wide (768×272 / 768×247, spec 927), taken as it
//! is → 0RGB u32 → softbuffer blit, scaled to the window, once per frame at the model's
//! rate (~50 Hz PAL, ~60 Hz NTSC) via `ControlFlow::WaitUntil`. The window holds the
//! picture's shape in both formats and follows a switch at runtime ([`frame_geometry`]).
//! INPUT: host keyboard → c64re matrix ids (`session/key_down`/`key_up`); arrows +
//! space/lalt → joystick port 2 (`session/joystick_*`).

use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use softbuffer::{Context, Surface};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::audio::AudioOutput;
use crate::engine::Engine;
use crate::keymap;
use crate::tui::UiToMain;

/// User events posted to the winit loop from the cockpit-bridge thread.
#[derive(Debug, Clone, Copy)]
enum UserEvent {
    /// Create + show the emulator window (the `window` verb / `--window`).
    Open,
    /// Tear the loop down (the `quit` verb / cockpit exit).
    Quit,
}

/// Run the main-thread loop. Owns the winit `EventLoop`; bridges the cockpit's
/// `UiToMain` signals into `UserEvent`s; blocks until quit. `open_at_launch` opens the
/// window immediately (the `--window` flag).
pub fn main_thread_loop(engine: &Engine, rx: Receiver<UiToMain>, open_at_launch: bool) {
    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(el) => el,
        Err(e) => {
            // No display / headless host: fall back to a plain wait so the cockpit
            // still runs (the window simply can't open here).
            eprintln!("[trx64-cli] no event loop ({e}); window disabled, cockpit only.");
            while let Ok(msg) = rx.recv() {
                if matches!(msg, UiToMain::Quit) {
                    break;
                }
                eprintln!("[trx64-cli] `window`: no display available on this host.");
            }
            return;
        }
    };
    event_loop.set_control_flow(ControlFlow::Wait);

    // Bridge thread: forward cockpit signals → winit user events via the proxy.
    let proxy = event_loop.create_proxy();
    std::thread::Builder::new()
        .name("trx64-cli-uibridge".into())
        .spawn(move || {
            while let Ok(msg) = rx.recv() {
                let ev = match msg {
                    UiToMain::OpenWindow => UserEvent::Open,
                    UiToMain::Quit => UserEvent::Quit,
                };
                if proxy.send_event(ev).is_err() {
                    break; // loop gone
                }
                if matches!(ev, UserEvent::Quit) {
                    break;
                }
            }
        })
        .ok();

    let mut app = App::new(engine.clone(), open_at_launch);
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("[trx64-cli] event loop ended: {e}");
    }
}

/// The canvas the machine's frames arrive at and how many canvas pixels make one lores pixel
/// across: the model's canvas (384×272 PAL, 384×247 NTSC) and 1, or with a Kawari VIC-II on
/// the 768-wide RGB canvas and 2 (spec 927). Read from the frame itself, so it is what
/// `render` will blit.
fn frame_canvas(engine: &Engine) -> ((u32, u32), u32) {
    let fb = trx64_daemon::pull_frame_buffer(engine.shared_state());
    ((fb.width.max(1), fb.height.max(1)), xscale_of(fb.fmt))
}

/// Canvas pixels per lores pixel across, from the frame's format: 2 for the Kawari's RGB
/// frame (it draws 16 pixels per cycle), 1 for the indexed one.
fn xscale_of(fmt: u8) -> u32 {
    if fmt == trx64_daemon::streaming::VIC_FMT_RGB {
        2
    } else {
        1
    }
}

/// How a frame sits in the window. Both sizes hold the picture's shape: the lores aspect,
/// `width / xscale` : `height`, the same for both formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameGeometry {
    /// The smallest window: every canvas pixel gets a window pixel. This is the canvas
    /// `aspect_snap` holds (its ratio and its minimum): 384×272 indexed, 768×544 RGB.
    min: (u32, u32),
    /// The size the window opens at: twice the lores picture, 768×544 PAL in both formats,
    /// so switching Kawari on does not change a window at its launch size.
    born: (u32, u32),
}

/// [`FrameGeometry`] for a `canvas` with `xscale` canvas pixels to a lores pixel across.
fn frame_geometry(canvas: (u32, u32), xscale: u32) -> FrameGeometry {
    let (w, h) = canvas;
    let xs = xscale.max(1);
    FrameGeometry { min: (w, h * xs), born: (2 * w / xs, 2 * h) }
}

/// The size this window should snap back to after a resize, or `None` when it is
/// already on the canvas's aspect ratio.
///
/// `prev` is the size before this resize, so the axis the user actually dragged
/// can be identified and kept: pull the window wider and it stays that wide while
/// the height follows; pull it taller and the width follows. Without that the
/// snap fights the drag, because correcting the "wrong" axis moves the corner the
/// mouse is holding.
///
/// One pixel of slack, because integer division cannot always land exactly and a
/// snap that is never satisfied would resize on every frame.
fn aspect_snap(w: u32, h: u32, prev: (u32, u32), canvas: (u32, u32)) -> Option<(u32, u32)> {
    let (canvas_w, canvas_h) = canvas;
    if w == 0 || h == 0 || canvas_w == 0 || canvas_h == 0 {
        return None;
    }
    let want_h = (w as u64 * canvas_h as u64 / canvas_w as u64) as u32;
    if want_h.abs_diff(h) <= 1 {
        return None; // already on the ratio
    }
    let dw = w.abs_diff(prev.0);
    let dh = h.abs_diff(prev.1);
    let (nw, nh) = if dw >= dh {
        (w, want_h)
    } else {
        ((h as u64 * canvas_w as u64 / canvas_h as u64) as u32, h)
    };
    // Below one whole canvas there is nothing sensible to keep, and clamping a
    // single axis would break the very ratio this exists to hold. The minimum is
    // itself on the ratio, so snap to it whole.
    if nw < canvas_w || nh < canvas_h {
        return Some((canvas_w, canvas_h));
    }
    Some((nw, nh))
}

/// The size a window of `win` should take after the frame's canvas changed (a model or
/// Kawari switch), or `None` to keep it: below the new minimum it grows to that minimum (a
/// small window on the ratio is still too small for the Kawari's 768-wide frame), else it
/// snaps to the new shape like a resize.
fn fit_after_switch(win: (u32, u32), min: (u32, u32)) -> Option<(u32, u32)> {
    if win.0 == 0 || win.1 == 0 {
        return None;
    }
    if win.0 < min.0 || win.1 < min.1 {
        return Some(min);
    }
    aspect_snap(win.0, win.1, win, min)
}

struct App {
    engine: Engine,
    open_pending: bool,
    window: Option<Rc<Window>>,
    surface: Option<Surface<Rc<Window>, Rc<Window>>>,
    audio: Option<AudioOutput>,
    next_frame: Instant,
    /// Joystick (port 2) edge state, so we only push on change.
    joy: JoyState,
    /// Whether a host Shift is held — drives the symbolic char mapping (Spec 310).
    shift_held: bool,
    /// Inner size before the last resize, so the aspect snap can tell WHICH edge
    /// the user dragged and keep that one. See `aspect_snap`.
    last_size: (u32, u32),
    /// The canvas the frames arrive at — followed when a model switch or a Kawari switch
    /// (spec 927) changes it.
    canvas: (u32, u32),
    /// How that canvas sits in the window; `geometry.min` is what the aspect snap holds.
    geometry: FrameGeometry,
}

#[derive(Default, Clone, Copy, PartialEq)]
struct JoyState {
    up: bool,
    down: bool,
    left: bool,
    right: bool,
    fire: bool,
}

impl App {
    fn new(engine: Engine, open_at_launch: bool) -> Self {
        let (canvas, xscale) = frame_canvas(&engine);
        let geometry = frame_geometry(canvas, xscale);
        Self {
            engine,
            open_pending: open_at_launch,
            window: None,
            surface: None,
            audio: None,
            next_frame: Instant::now(),
            joy: JoyState::default(),
            shift_held: false,
            last_size: geometry.born,
            canvas,
            geometry,
        }
    }

    fn create_window(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            // Already open — just focus it.
            if let Some(w) = &self.window {
                w.focus_window();
            }
            return;
        }
        let (canvas, xscale) = frame_canvas(&self.engine);
        self.canvas = canvas;
        self.geometry = frame_geometry(canvas, xscale);
        let (bw, bh) = self.geometry.born;
        let (mw, mh) = self.geometry.min;
        let attrs = Window::default_attributes()
            .with_title("TRX64 — C64")
            .with_inner_size(LogicalSize::new(bw as f64, bh as f64))
            .with_min_inner_size(LogicalSize::new(mw as f64, mh as f64));
        let window = match el.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                eprintln!("[trx64-cli] window: create failed: {e}");
                return;
            }
        };
        // softbuffer context + surface bound to the window.
        let context = match Context::new(window.clone()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[trx64-cli] window: softbuffer context failed: {e}");
                return;
            }
        };
        let surface = match Surface::new(&context, window.clone()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[trx64-cli] window: softbuffer surface failed: {e}");
                return;
            }
        };
        self.surface = Some(surface);
        self.window = Some(window);

        // Start audio (best-effort; muted on failure). The first audioDrain installs
        // the runtime's persistent reSID render thread.
        if self.audio.is_none() {
            self.audio = AudioOutput::start(self.engine.shared_state().clone());
        }

        self.next_frame = Instant::now();
        if let Some(w) = &self.window {
            w.request_redraw();
        }
        // SILENT. The emulator window shares a terminal with the TUI, and the TUI OWNS
        // that terminal — it draws boxes at absolute positions. Anything printed to
        // stderr from here lands inside those boxes and stays until a full repaint: the
        // "RUNNING[trx64-cli] emulator window clos..." smeared across the MACHINE panel
        // was exactly this. The cockpit already says the window is open.
    }

    fn render(&mut self) {
        let (Some(window), Some(surface)) = (self.window.as_ref(), self.surface.as_mut()) else {
            return;
        };
        let size = window.inner_size();
        let (win_w, win_h) = (size.width.max(1), size.height.max(1));
        if surface
            .resize(NonZeroU32::new(win_w).unwrap(), NonZeroU32::new(win_h).unwrap())
            .is_err()
        {
            return;
        }

        // Pull the live frame: palette + indices, or RGB with a Kawari VIC-II on.
        let fb = trx64_daemon::pull_frame_buffer(self.engine.shared_state());
        let src_w = fb.width.max(1);
        let src_h = fb.height.max(1);
        // A model switch or a Kawari switch changes the canvas: hold the new shape and
        // the new minimum from here on.
        if (src_w, src_h) != self.canvas {
            self.canvas = (src_w, src_h);
            self.geometry = frame_geometry(self.canvas, xscale_of(fb.fmt));
            let (mw, mh) = self.geometry.min;
            window.set_min_inner_size(Some(LogicalSize::new(mw as f64, mh as f64)));
            if let Some(want) = fit_after_switch((win_w, win_h), self.geometry.min) {
                let _ = window.request_inner_size(PhysicalSize::new(want.0, want.1));
            }
        }
        // 16-entry 0x00RGB LUT from the 48-byte palette.
        let mut lut = [0u32; 256];
        for i in 0..16usize {
            let r = fb.palette.get(i * 3).copied().unwrap_or(0) as u32;
            let g = fb.palette.get(i * 3 + 1).copied().unwrap_or(0) as u32;
            let b = fb.palette.get(i * 3 + 2).copied().unwrap_or(0) as u32;
            lut[i] = (r << 16) | (g << 8) | b;
        }

        let Ok(mut buffer) = surface.buffer_mut() else { return };
        // Nearest-neighbour scale src (src_w×src_h) → window (win_w×win_h).
        if let Some(rgb) = fb.rgb.as_deref() {
            // Spec 927 — the Kawari's RGB frame, one triplet per canvas pixel.
            for y in 0..win_h {
                let sy = (y as u64 * src_h as u64 / win_h as u64) as u32;
                let row = (sy.min(src_h - 1) * src_w) as usize;
                let dst_row = (y * win_w) as usize;
                for x in 0..win_w {
                    let sx = (x as u64 * src_w as u64 / win_w as u64) as u32;
                    let p = (row + sx.min(src_w - 1) as usize) * 3;
                    buffer[dst_row + x as usize] = match rgb.get(p..p + 3) {
                        Some(c) => ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32,
                        None => 0,
                    };
                }
            }
            let _ = buffer.present();
            return;
        }
        for y in 0..win_h {
            let sy = (y as u64 * src_h as u64 / win_h as u64) as u32;
            let row = (sy.min(src_h - 1) * src_w) as usize;
            let dst_row = (y * win_w) as usize;
            for x in 0..win_w {
                let sx = (x as u64 * src_w as u64 / win_w as u64) as u32;
                let idx = fb.indices.get(row + sx.min(src_w - 1) as usize).copied().unwrap_or(0);
                buffer[dst_row + x as usize] = lut[idx as usize];
            }
        }
        let _ = buffer.present();
    }

    // ── input ──────────────────────────────────────────────────────────────────

    /// Handle a key event. Returns true if it was consumed as joystick input (so it is
    /// not ALSO sent to the keyboard matrix).
    fn handle_key(&mut self, event: &winit::event::KeyEvent, is_synthetic: bool) {
        let pressed = event.state == ElementState::Pressed;

        // Diagnostics for a machine we do not have. Three desktop targets ship, two of
        // them are used by people who report back as a photograph of a screen, and this
        // is the one thing that cannot be inferred from a photograph: what the platform
        // actually delivered. Off by default, one `if` per event when it is.
        if keylog_enabled() {
            eprintln!(
                "[keylog] {:?} synthetic={is_synthetic} repeat={} phys={:?} logical={:?} text={:?}",
                event.state, event.repeat, event.physical_key, event.logical_key, event.text
            );
        }

        // Track host Shift for the symbolic char mapping — from EVERY event including the
        // synthetic ones, because a focus-change snapshot is exactly the authority on
        // which modifiers are held.
        if let PhysicalKey::Code(code) = event.physical_key {
            if matches!(code, KeyCode::ShiftLeft | KeyCode::ShiftRight) {
                self.shift_held = pressed;
            }
        }

        if !accepts(is_synthetic, pressed) {
            return;
        }

        // HOST HOTKEYS — F9..F12 are the rewind transport (Spec 808 §4). The C64
        // keyboard has F1..F8 only (F2/F4/F6/F8 being SHIFT+F1/F3/F5/F7), so these four
        // physical keys cannot collide with anything the emulated machine can see.
        //
        //   F9  ◀|   one frame back      F11 ⏸/▶  pause / play
        //   F10 ◀◀   play backwards      F12 |▶   one frame forward
        //
        // These are the controls you want without taking your hands off the game, which
        // is why they are keys at all and not only monitor verbs.
        //
        // The SAME mapping lives in `tui.rs` — deliberately, not by accident: the two
        // surfaces have separate key paths (winit here, crossterm there) and the whole
        // point of a host hotkey is that it does the same thing wherever the focus
        // happens to be. Changing one without the other is how F10 kept pausing after
        // 808 moved pause to F11.
        if let PhysicalKey::Code(code) = event.physical_key {
            if matches!(
                code,
                KeyCode::F9 | KeyCode::F10 | KeyCode::F11 | KeyCode::F12
            ) {
                if pressed {
                    let f = match code {
                        KeyCode::F9 => 9u8,
                        KeyCode::F10 => 10,
                        KeyCode::F11 => 11,
                        _ => 12,
                    };
                    // SILENT (the TUI owns this terminal). F11 is a decision the engine
                    // makes from the daemon's transport state; the others are fixed.
                    if f == 11 {
                        let _ = self.engine.transport_toggle();
                    } else if let Some(v) =
                        trx64_daemon::transport::key_verb(f, self.engine.is_running())
                    {
                        let _ = self.engine.transport_key(v);
                    }
                }
                return; // never reaches the C64 matrix
            }
        }

        // Joystick (C64RE Spec 310): WASD = directions, Space = fire — but ONLY when
        // joystick mode is enabled (`/joystick port1|port2`). When off (the default),
        // WASD/Space are normal keys, so typing into BASIC works. The arrow keys are
        // the CURSOR keys (handled by the keyboard mapping below), matching C64RE.
        let joy_port = self.engine.joystick_mode();
        if joy_port != 0 {
            if let PhysicalKey::Code(code) = event.physical_key {
                if let Some(bit) = keymap::joy_bit(code) {
                    let mut new = self.joy;
                    match bit {
                        keymap::JoyBit::Up => new.up = pressed,
                        keymap::JoyBit::Down => new.down = pressed,
                        keymap::JoyBit::Left => new.left = pressed,
                        keymap::JoyBit::Right => new.right = pressed,
                        keymap::JoyBit::Fire => new.fire = pressed,
                    }
                    if new != self.joy {
                        self.joy = new;
                        if new == JoyState::default() {
                            self.engine.joystick_clear(joy_port);
                        } else {
                            self.engine.joystick_set(
                                joy_port, new.up, new.down, new.left, new.right, new.fire,
                            );
                        }
                    }
                    return;
                }
            }
        }

        // Spec 310 symbolic mapping: SPECIAL keys by physical position (layout-
        // independent), then PRINTABLE keys by the LOGICAL character (host-layout +
        // shift resolved by the OS — correct on QWERTZ etc.).
        let ids: Option<Vec<&'static str>> = match event.physical_key {
            PhysicalKey::Code(code) => keymap::map_special(code)
                .or_else(|| char_for(event).and_then(|ch| keymap::map_char(ch, self.shift_held))),
            PhysicalKey::Unidentified(_) => {
                char_for(event).and_then(|ch| keymap::map_char(ch, self.shift_held))
            }
        };
        if let Some(ids) = ids {
            if pressed {
                for id in &ids {
                    self.engine.key_down(id);
                }
            } else {
                // Release in reverse so the base key lifts before its L_SHIFT.
                for id in ids.iter().rev() {
                    self.engine.key_up(id);
                }
            }
        }
    }
}

/// May this key event reach the emulated machine?
///
/// Winit's Windows backend answers `WM_SETFOCUS` and `WM_KILLFOCUS` by synthesising a
/// whole keyboard state — `Pressed` for everything `GetAsyncKeyState` reports as held on
/// focus gain, `Released` for everything on focus loss — and marks those `is_synthetic`.
/// The macOS backend synthesises nothing at all (every `is_synthetic` there is a literal
/// `false`), which is why this only ever mattered on one platform.
///
/// The two directions are worth opposite things, so a blanket filter would be wrong:
///
/// - synthetic **Released** must pass. It is the safety net: alt-tab away mid-keypress and
///   without it the key stays held in the matrix and the C64 repeats it forever.
/// - synthetic **Pressed** must not. It replays keys the user never struck into the
///   emulated machine, simply for putting the window back in front.
const fn accepts(is_synthetic: bool, pressed: bool) -> bool {
    !(is_synthetic && pressed)
}

/// Whether `TRX64_KEYLOG` asked for a trace of every key event. Read once — this is
/// consulted per keystroke.
fn keylog_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("TRX64_KEYLOG").map(|v| v != "0" && !v.is_empty()).unwrap_or(false)
    })
}

/// The host-layout + shift resolved character for a key event (winit `logical_key`),
/// for the Spec-310 symbolic printable mapping. `None` for non-character (named) keys.
fn char_for(event: &winit::event::KeyEvent) -> Option<char> {
    if let Key::Character(s) = &event.logical_key {
        s.chars().next()
    } else {
        None
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        // If a window was requested before the loop was ready (--window), open it now.
        if self.open_pending {
            self.open_pending = false;
            self.create_window(el);
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Open => self.create_window(el),
            UserEvent::Quit => el.exit(),
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                // Closing the window does NOT quit the app — the cockpit keeps running.
                // Drop the window + audio; release any held keys/joystick.
                self.engine.joystick_clear(2);
                self.audio = None;
                self.surface = None;
                self.window = None;
                el.set_control_flow(ControlFlow::Wait);
                // SILENT — the cockpit's own status already reflects the closed window.
            }
            WindowEvent::RedrawRequested => {
                self.render();
            }
            // `is_synthetic` is taken, not discarded: it is the whole difference between a
            // key the user struck and one Windows replayed on a focus change. See `accepts`.
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                self.handle_key(&event, is_synthetic);
            }
            WindowEvent::Resized(size) => {
                // Hold the picture's shape. The blit scales x and y independently
                // to fill the surface, so any drag that does not happen to land on
                // 384:272 stretches the C64 — a wider window gave wider sprites.
                //
                // Snapping the WINDOW is the fix rather than letterboxing inside
                // it: the window is born on the ratio (768x544; with a Kawari's
                // 768-wide frame the same, spec 927), the picture fills
                // it completely today, and it should keep doing both. No black
                // bars, nothing to decide.
                //
                // winit has no aspect constraint, so this corrects after the drag
                // instead of constraining it. The axis that moved more wins, so a
                // horizontal drag keeps its width and a vertical drag its height.
                if let Some(w) = &self.window {
                    if let Some(want) = aspect_snap(size.width, size.height, self.last_size, self.geometry.min) {
                        let _ = w.request_inner_size(PhysicalSize::new(want.0, want.1));
                    }
                    self.last_size = (size.width, size.height);
                    w.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.engine.should_quit() {
            el.exit();
            return;
        }
        if self.window.is_none() {
            el.set_control_flow(ControlFlow::Wait);
            return;
        }
        // One redraw per frame at the model's nominal rate (20 ms PAL, 16 ms NTSC).
        let now = Instant::now();
        if now >= self.next_frame {
            let ms = trx64_daemon::machine_model(self.engine.shared_state()).timing.nominal_frame_ms();
            self.next_frame = now + Duration::from_millis(ms);
            if let Some(w) = &self.window {
                w.request_redraw();
            }
        }
        el.set_control_flow(ControlFlow::WaitUntil(self.next_frame));
    }
}

#[cfg(test)]
mod tests {
    use super::{accepts, aspect_snap, fit_after_switch, frame_geometry, xscale_of, FrameGeometry};

    /// The PAL canvas these cases were written against.
    const CANVAS_W: u32 = 384;
    const CANVAS_H: u32 = 272;
    const PAL: (u32, u32) = (CANVAS_W, CANVAS_H);

    #[test]
    fn synthetic_presses_are_dropped_but_synthetic_releases_are_not() {
        // Real input is untouched in both directions.
        assert!(accepts(false, true), "a real press reaches the machine");
        assert!(accepts(false, false), "a real release reaches the machine");

        // Winit's Windows backend replays a whole keyboard state on WM_SETFOCUS. Letting
        // that through types into the emulated C64 for merely alt-tabbing back in.
        assert!(!accepts(true, true), "a synthetic press must NOT reach the machine");

        // ...but the WM_KILLFOCUS half is the safety net that lifts keys still held when
        // focus goes away. Dropping it would leave the C64 repeating that key forever.
        assert!(accepts(true, false), "a synthetic release MUST still reach the machine");
    }

    /// The window holds the picture's shape. The blit scales x and y separately,
    /// so a free-form drag stretched the C64 — wider window, wider sprites.
    #[test]
    fn resizing_holds_the_aspect_ratio() {
        let born = (CANVAS_W * 2, CANVAS_H * 2); // 768x544, the launch size

        // Already on the ratio: nothing to do, or the window would resize forever.
        assert_eq!(aspect_snap(768, 544, born, PAL), None);
        assert_eq!(aspect_snap(1152, 816, born, PAL), None, "3x is on the ratio too");

        // Dragged WIDER: the width is what the user is holding, so it stays and
        // the height follows.
        assert_eq!(aspect_snap(1000, 544, born, PAL), Some((1000, 708)));

        // Dragged TALLER: the height stays and the width follows. Correcting the
        // other axis here would move the corner under the mouse.
        assert_eq!(aspect_snap(768, 700, born, PAL), Some((988, 700)));

        // Never below one whole canvas, and never by clamping ONE axis — that
        // would break the ratio this exists to hold. Snap to the minimum whole.
        assert_eq!(
            aspect_snap(CANVAS_W, 40, (CANVAS_W, CANVAS_H), PAL),
            Some((CANVAS_W, CANVAS_H))
        );
        // The NTSC canvas (384×247) has its own shape.
        assert_eq!(aspect_snap(768, 494, (768, 494), (384, 247)), None);
        assert_eq!(aspect_snap(768, 544, (768, 494), (384, 247)), Some((845, 544)));

        // A degenerate size (minimise) is not something to correct.
        assert_eq!(aspect_snap(0, 0, born, PAL), None);
    }

    /// Spec 927 — the window's sizes for both picture formats. The indexed frame keeps the
    /// sizes the window always had; the Kawari's RGB frame (768 wide, a pixel half a lores
    /// pixel wide) opens at the same 768×544 and holds the same shape, but its minimum is
    /// the size that shows every one of its pixels.
    #[test]
    fn the_window_fits_both_picture_formats() {
        use trx64_daemon::streaming::{VIC_FMT_INDEXED, VIC_FMT_RGB};
        assert_eq!((xscale_of(VIC_FMT_INDEXED), xscale_of(VIC_FMT_RGB)), (1, 2));

        let indexed = frame_geometry(PAL, 1);
        assert_eq!(indexed, FrameGeometry { min: (384, 272), born: (768, 544) });
        let rgb = frame_geometry((768, 272), 2);
        assert_eq!(rgb, FrameGeometry { min: (768, 544), born: (768, 544) });
        assert_eq!(frame_geometry((384, 247), 1), FrameGeometry { min: (384, 247), born: (768, 494) });
        assert_eq!(frame_geometry((768, 247), 2), FrameGeometry { min: (768, 494), born: (768, 494) });

        // The same shape: a window on the ratio for one format is on it for the other.
        assert_eq!(aspect_snap(768, 544, rgb.born, rgb.min), None);
        assert_eq!(aspect_snap(1536, 1088, rgb.born, rgb.min), None);
        assert_eq!(aspect_snap(1000, 544, rgb.born, rgb.min), Some((1000, 708)));
        // Kawari switched on while the window is small: on the shape, but below the RGB
        // minimum, so it grows to it.
        assert_eq!(aspect_snap(400, 283, (400, 283), rgb.min), None, "the shape alone is kept");
        assert_eq!(fit_after_switch((400, 283), rgb.min), Some((768, 544)));
        assert_eq!(fit_after_switch((768, 544), rgb.min), None, "a window at its launch size stays");
        assert_eq!(fit_after_switch((1200, 800), rgb.min), Some((1200, 850)), "off the shape: snapped");
        // ...and it may stay large when Kawari is switched off again.
        assert_eq!(fit_after_switch((768, 544), indexed.min), None);
        // A model switch to NTSC: the new shape.
        assert_eq!(fit_after_switch((768, 544), (384, 247)), Some((768, 494)));
        assert_eq!(fit_after_switch((0, 0), rgb.min), None);
    }
}
