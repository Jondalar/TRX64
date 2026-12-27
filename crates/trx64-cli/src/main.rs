//! trx64-cli — a cross-platform CLI cockpit + on-demand emulator window that drives
//! the TRX64 runtime IN-PROCESS.
//!
//! Spec: `docs/internal/spec-trx64-cli.md`. This binary links `trx64-daemon` (the `[lib]`
//! target) and calls `dispatch()` + the A/V-pull helpers directly — no daemon, no
//! WebSocket, no FFI. One machine per process (`Arc<Mutex<State>>`), shared by:
//!   - the ratatui TUI cockpit (a worker thread),
//!   - the per-frame emulation pump (its own thread),
//!   - the optional winit/cpal emulator window (Part 2, on the MAIN thread).
//!
//! THREADING MODEL (macOS constraint): winit's `EventLoop` MUST run on the main
//! thread, so the main thread owns it; the TUI + pump run on worker threads, all
//! sharing the `Engine` (a cloneable handle around the `SharedState`). The `window`
//! verb signals the main thread (over an mpsc channel) to create the window.
//!
//! Modes:
//!   trx64-cli mon "d c000"   one-shot: run one command, print, exit (scripting/CI)
//!   trx64-cli                the TUI cockpit (default)
//!   trx64-cli --window       (Part 2) open the emulator window alongside the cockpit
//!   trx64-cli --kawari       start with a Kawari VIC-II on (spec 927; cockpit, mon, boot)

use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use clap::{Parser, Subcommand};

use trx64_cli::boot_cmd;
use trx64_cli::convert_cmd;
use trx64_cli::diff_cmd;
use trx64_cli::disasm_cmd::{self, DisasmArgs};
use trx64_cli::sandbox_cmd;
use trx64_cli::engine::Engine;
use trx64_cli::tui::{self, UiToMain};
use trx64_cli::window;
use trx64_cli::{boot_engine_with_model, default_rom_dir, persist_kawari_on_exit, start_kawari, KawariStart};

#[derive(Parser, Debug)]
#[command(name = "trx64-cli", version, about = "Cross-platform CLI cockpit + emulator window for the TRX64 runtime (in-process).")]
struct Cli {
    /// Open the native emulator window at launch (alongside the cockpit). Without this
    /// the window is spawned on demand via the cockpit's `window` verb.
    #[arg(long, default_value_t = false)]
    window: bool,

    /// ROM directory (KERNAL/BASIC/CHARGEN + 1541). Defaults to
    /// $C64RE_ROOT/resources/roms (matching the daemon's resolution).
    #[arg(long)]
    rom_dir: Option<PathBuf>,

    /// Which C64 this is — a `models.toml` row (`c64-pal` default, `c64-ntsc`,
    /// `c64-paln`, …), applied before anything runs: the cockpit, `mon`, `boot` and
    /// `sandbox` all build their machine on it. A row that needs a building block this
    /// build lacks is refused with the block's name.
    #[arg(long, global = true)]
    model: Option<String>,

    /// Shorthand for the two base models: `pal` (c64-pal) or `ntsc` (c64-ntsc).
    /// Overrides `--model`.
    #[arg(long, global = true, value_parser = ["pal", "ntsc"])]
    video: Option<String>,

    /// Start with a Kawari VIC-II on: the machine switches to it at the first frame
    /// boundary, as `/kawari on` does. Its EEPROM and flash come from
    /// `~/.trx64/kawari/eeprom.bin` and `flash.bin` unless bound below; a missing file is
    /// created, and the images are written back to their files while it runs and on exit.
    /// For the cockpit, `mon` and `boot`.
    #[arg(long, global = true, default_value_t = false)]
    kawari: bool,

    /// Bind Kawari's EEPROM (2 KiB) to this file instead of the default location. Without
    /// `--kawari` the bind holds for a later `/kawari on`.
    #[arg(long, global = true, value_name = "FILE")]
    kawari_eeprom: Option<PathBuf>,

    /// Bind Kawari's flash (2 MiB) to this file instead of the default location.
    #[arg(long, global = true, value_name = "FILE")]
    kawari_flash: Option<PathBuf>,

    #[command(subcommand)]
    cmd: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// One-shot: run a single cockpit command (high-level verb OR monitor syntax),
    /// print its output, and exit. Pipeable / headless — no TUI. E.g.
    ///   trx64-cli mon "d c000"
    ///   trx64-cli mon "power on"
    Mon {
        /// The command to run (quote multi-word commands).
        #[arg(trailing_var_arg = true, required = true)]
        command: Vec<String>,
    },

    /// Static disassembly of a PRG or raw memory image — machine-free (no ROMs,
    /// no boot). Capability-cut step 1: the shared `trx64-static` decoder (the
    /// same disassembler as the monitor `d` verb). PRG by default (2-byte
    /// load-address header); `--load-address` switches to raw-image mode. E.g.
    ///   trx64cli disasm game.prg
    ///   trx64cli disasm dump.bin --load-address $c000 --count 32 --json
    Disasm {
        /// Input file (.prg by default; any raw image with --load-address).
        file: PathBuf,
        /// Treat FILE as a raw image loaded at this address (hex: $c000 / 0xc000 / c000).
        #[arg(long, value_parser = trx64_cli::disasm_cmd::parse_addr)]
        load_address: Option<u16>,
        /// First address to disassemble (default: the load address).
        #[arg(long, value_parser = trx64_cli::disasm_cmd::parse_addr)]
        start: Option<u16>,
        /// Maximum number of instructions to emit (default: to end of image).
        #[arg(long)]
        count: Option<usize>,
        /// Emit JSON (array of {addr, bytes, mnemonic, operand, text}) instead of text.
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// One-shot real-core execution sandbox: boot a fresh
    /// machine (this process = one throwaway scratch instance), load bytes, run the
    /// title's OWN routine to a sentinel, harvest a RAM slice. Runs on the
    /// AUTHORITATIVE 6502 — not the TS shadow — so a banking/IO depacker executes
    /// for real. E.g.
    ///   trx64cli sandbox --load depacker.prg --load packed.bin@$2000 \
    ///                    --entry '$0334' --harvest '$4000:0x800' --json
    Sandbox {
        /// Optional .c64re snapshot to restore before running (loader-resident seed);
        /// the routine then runs on top of that state. Generate one with `boot`.
        #[arg(long)]
        seed: Option<String>,
        /// Attach a cart on the cold machine. NOTE: an EF/ultimax cart REMAPS memory
        /// ($8000/$E000 = cart ROM, $4000 = open bus), so a naive RAM stub+routine may
        /// not run cleanly — for a cart-resident depacker prefer --seed (a .c64re of
        /// the cart already running in its banked state).
        #[arg(long)]
        cart: Option<String>,
        /// Cart type for a raw `.bin` `--cart`: a VICE id (1, 32, 86, …) or a shared id (88, 89, 90, 91)
        /// or mnemonic (ar/action-replay, ef/easyflash, gmod2, gmod4, gmod4-rev1, megabyter/mb, twomegabyter/tmb, c64megacart/c64mc,
        /// magicdesk/md, md16, ocean, 8k, 16k, ultimax). REQUIRED for a raw `.bin`
        /// unless its type auto-detects structurally; an OPTIONAL header override for
        /// a `.crt`. Omit (or `auto`/`crt`) to auto-detect.
        #[arg(long = "cart-type")]
        cart_type: Option<String>,
        /// Which machine this is (`c64` | `128` | `u64`), so a routine
        /// that PROBES for a turbo machine can be exercised here instead of only through
        /// a full boot. `--machine` is the same flag.
        #[arg(long, visible_alias = "machine")]
        turbo: Option<String>,
        /// Attach a disk on the cold machine (.d64/.g64; for a drive-reading routine).
        #[arg(long)]
        disk: Option<String>,
        /// A blob to load: FILE@ADDR (ADDR hex), or FILE alone for a .prg (2-byte
        /// load-address header). Repeatable. Optional when --seed supplies the code.
        #[arg(long = "load")]
        load: Vec<String>,
        /// Inline byte load: $ADDR=<hexbytes> (e.g. --load-hex '$4000=a2ff8d').
        /// Repeatable. Like --load but from literal bytes (no temp file).
        #[arg(long = "load-hex")]
        load_hex: Vec<String>,
        /// Entry PC of the routine to call (hex). Required unless `--batch` is given.
        #[arg(long, value_parser = trx64_cli::disasm_cmd::parse_addr)]
        entry: Option<u16>,
        /// Run N sandbox runs in THIS process instead of one, from a JSON
        /// spec: an array (or `{"runs":[…]}`) whose items carry the SAME fields the
        /// single-run flags take (`entry`, `load`, `harvest`, `zp`, `seed`, …, camelCase
        /// for the two-word ones: `loadHex`, `cartType`, `stubAddr`, `cycCap`, `instrCap`,
        /// `directEntry`, `regA`…, `streamHex`, `streamHook`). Each run still gets its own
        /// fresh machine; the process start — ~740 ms, of which ~650 ms is machine init —
        /// is paid ONCE for the whole batch instead of once per run. Emits
        /// `{runs:[{index,ok,result|error}],count,ok,failed}`; a failing run is reported
        /// and does not abort the rest.
        #[arg(long)]
        batch: Option<String>,
        /// RAM range to harvest after the run: ADDR:LEN (LEN decimal or 0x-hex).
        /// Bytes in $D000-$DFFF that the routine stored to while I/O was banked in are
        /// the CPU's last written value (colour RAM $D800-$DBFF: low nibble), listed
        /// per range as `ioWritten` runs in --json; all other bytes are raw RAM.
        /// Repeatable — the first is the primary range echoed in text + the
        /// back-compat `harvest` JSON field; all are returned in `harvests`.
        #[arg(long)]
        harvest: Vec<String>,
        /// Seed a zero-page byte before the run: ADDR=VAL (both hex). Repeatable —
        /// depackers take their src/dst pointers here (e.g. --zp $fb=$00 --zp $fc=$20).
        #[arg(long = "zp")]
        zp: Vec<String>,
        /// Extra sentinel breakpoint besides the routine's RTS-return (hex).
        #[arg(long, value_parser = trx64_cli::disasm_cmd::parse_addr)]
        sentinel: Option<u16>,
        /// $01 memory-config the entry stub sets before calling (hex byte, default $37).
        #[arg(long)]
        io: Option<String>,
        /// Address of the 11-byte entry stub (hex, default $02a7 free RAM). Stub mode only.
        #[arg(long, value_parser = trx64_cli::disasm_cmd::parse_addr)]
        stub_addr: Option<u16>,
        /// Cycle budget cap (default 100_000_000).
        #[arg(long)]
        cyc_cap: Option<u64>,
        /// Instruction cap (default 40_000_000).
        #[arg(long)]
        instr_cap: Option<u64>,
        /// Direct-entry mode (TS-faithful): set PC=entry, seed registers, and pre-stage
        /// the RTS sentinel on the stack ($01FE=$FD/$01FF=$FF ⇒ RTS → $FFFE) instead of
        /// the `jsr entry` stub — so A/X/Y are observed unclobbered at entry. Auto-enabled
        /// by any --reg-*.
        #[arg(long, default_value_t = false)]
        direct_entry: bool,
        /// Seed A observed at entry (hex $xx / 0x / decimal). Implies --direct-entry.
        #[arg(long = "reg-a")]
        reg_a: Option<String>,
        /// Seed X observed at entry (hex/decimal). Implies --direct-entry.
        #[arg(long = "reg-x")]
        reg_x: Option<String>,
        /// Seed Y observed at entry (hex/decimal). Implies --direct-entry.
        #[arg(long = "reg-y")]
        reg_y: Option<String>,
        /// Seed SP observed at entry (hex/decimal, default $FD). Implies --direct-entry.
        #[arg(long = "reg-sp")]
        reg_sp: Option<String>,
        /// Seed the P status register observed at entry (hex/decimal, default $22 =
        /// TS Cpu6502 power-on flags). Implies --direct-entry.
        #[arg(long = "reg-p")]
        reg_p: Option<String>,
        /// Stream-hook PC (hex): when the routine reaches this PC, DON'T execute it —
        /// inject A = next stream byte, clear carry, and RTS (ported from the TS
        /// sandbox get_byte hook). Repeatable. Feed bytes with --stream / --stream-hex.
        /// Works with both the stub path and --direct-entry.
        #[arg(long = "stream-hook")]
        stream_hook: Vec<String>,
        /// File whose bytes feed the --stream-hook PCs, consumed in order.
        #[arg(long)]
        stream: Option<String>,
        /// Inline hex bytes appended to the --stream-hook feed (e.g. --stream-hex
        /// 'de ad be ef'). Applied after --stream.
        #[arg(long = "stream-hex")]
        stream_hex: Option<String>,
        /// Emit JSON instead of text.
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// Convert a VICE (or c64re-own) `.vsf` snapshot into a `.c64re`:
    /// load the VSF into a fresh machine (isolated process, no daemon), dump a
    /// `.c64re` the runtime already reads (`sandbox --seed` / `undump`). Prints a
    /// fidelity report (loaded/coarse/absent + `faithful|partial|inspection-only`),
    /// NOT a silent `errors=[]`. E.g.
    ///   trx64cli convert-vsf boris_ef.vsf boris_ef.c64re --json
    ConvertVsf {
        /// Input `.vsf` (real VICE x64sc snapshot, or a c64re-own VSF).
        input: String,
        /// Output `.c64re` native snapshot path.
        output: String,
        /// Emit JSON ({input,output,source,fidelity,loaded,coarse,absent,...})
        /// instead of text.
        #[arg(long, default_value_t = false)]
        json: bool,
        /// Also write a PNG screenshot of the restored screen (undump the .c64re,
        /// draw a few frames, render) — see what the converted VSF resumes to.
        #[arg(long)]
        render: Option<String>,
    },

    /// Convert a `.c64re` snapshot into a VICE-x64sc-loadable `.vsf` (the
    /// return trip): load the `.c64re` into an isolated machine, emit a `.vsf`
    /// with VICE-exact module layouts (MAINCPU/C64MEM/CIA1/CIA2/SID/VIC-IISC). The
    /// un-modelled VIC draw-buffer is zeroed (VICE re-derives). E.g.
    ///   trx64cli convert-c64re wl.c64re wl.vsf
    ConvertC64re {
        /// Input `.c64re` native snapshot.
        input: String,
        /// Output `.vsf` (VICE x64sc snapshot).
        output: String,
    },

    /// Whitebox component-diff of two `.c64re` snapshots: a per-component
    /// equivalence verdict (cpu/ram/colorram/cia/vic/sid/drive incl. Floppy RAM) with
    /// a caller exclusion mask. Reads the two checkpoints only — no machine, no
    /// daemon. The scoring step of the sandbox fan-out. E.g.
    ///   trx64cli diff base.c64re cand.c64re --preset equivalence \
    ///           --exclude driveram:0x0000-0x07FF --component sid
    Diff {
        /// Baseline `.c64re`.
        a: String,
        /// Candidate `.c64re`.
        b: String,
        /// Exclude an address window `space:from-to`
        /// (space = c64ram|colorram|driveram|drivezp). Repeatable.
        #[arg(long = "exclude")]
        exclude: Vec<String>,
        /// Exclude a whole component (e.g. sid, drive.ram, vic). Repeatable.
        #[arg(long = "component")]
        component: Vec<String>,
        /// Exclude a volatile lane (cycles|raster|sid_noise|open_bus|framebuffer). Repeatable.
        #[arg(long = "lane")]
        lane: Vec<String>,
        /// Apply a named preset (equivalence = mask all volatile lanes). Repeatable.
        #[arg(long = "preset")]
        preset: Vec<String>,
        /// Emit the full diff JSON instead of the text verdict summary.
        #[arg(long)]
        json: bool,
    },

    /// Boot a disk/cart in an isolated process (own machine, no daemon, no shared
    /// session) to a state, then dump a .c64re snapshot — mints seeds/fixtures for
    /// `sandbox --seed`. E.g.
    ///   trx64cli boot --disk scramble.d64 --type 'LOAD"*",8,1\rRUN\r' \
    ///                 --cycles 90000000 --dump scramble.c64re
    Boot {
        /// Disk/cart to mount (.d64/.g64/.crt).
        #[arg(long)]
        disk: String,
        /// Cycles to run to the READY prompt before typing (default 3_000_000).
        #[arg(long, default_value_t = 3_000_000)]
        warmup: u64,
        /// Keystrokes to queue (\r = RETURN). Repeatable — put LOAD and RUN in
        /// SEPARATE --type flags. E.g. --type 'LOAD"*",8,1\r' --type 'RUN\r'.
        #[arg(long = "type")]
        type_text: Vec<String>,
        /// Cycles to run after EACH --type so its command completes (default 40_000_000).
        #[arg(long, default_value_t = 40_000_000)]
        type_gap: u64,
        /// Final settle cycles after the last --type (~985248/s PAL, ~1022730/s NTSC). Default 90_000_000.
        #[arg(long, default_value_t = 90_000_000)]
        cycles: u64,
        /// Per session/run-call cycle chunk (default 10_000_000).
        #[arg(long, default_value_t = 10_000_000)]
        chunk: u64,
        /// Output .c64re snapshot path.
        #[arg(long)]
        dump: String,
        /// Also write a PNG screenshot of the final screen (verify what booted).
        #[arg(long)]
        render: Option<String>,
        /// Capture a `.c64retrace` over the whole boot, finalized on exit. Pass the
        /// output path; the lanes come from --trace-domains.
        #[arg(long)]
        trace: Option<String>,
        /// Comma-separated trace domains for --trace (default `cart-read`). The
        /// armed-only lanes are `cart-read` (CART_READ 0x36) and
        /// `drive-mechanism` (DRIVE_HEAD/BLOCK_READ); `c64-cpu` / `memory`
        /// are the firehose, and on a full boot they are enormous.
        #[arg(long, default_value = "cart-read")]
        trace_domains: String,
        /// Which machine this claims to be, for a release that PROBES
        /// before taking a turbo code path: `c64` (default), `128` (the VIC-IIe
        /// $D02F/$D030 pair), `u64` (an extended $D031). On a plain C64 those reads
        /// are $FF, the probe fails, and the whole turbo half of the release is
        /// never reached. `--machine` is the same flag.
        #[arg(long, default_value = "c64", visible_alias = "machine")]
        turbo: String,
        /// Set the speed bit right after mounting, as the release would. Needs
        /// --turbo 128 or u64. On u64 the CPU really runs faster (4 MHz);
        /// on 128 the bit is stored only.
        #[arg(long, default_value_t = false)]
        turbo_on: bool,
    },

}

impl Cli {
    /// Spec 927 — the Kawari options, as the machine verbs take them.
    fn kawari_start(&self) -> KawariStart {
        KawariStart { on: self.kawari, eeprom: self.kawari_eeprom.clone(), flash: self.kawari_flash.clone() }
    }
}

/// Spec 927 — whether a command builds the machine the Kawari options apply to: the cockpit
/// (no subcommand), `mon` and `boot`. The others either have no machine (`disasm`, `diff`),
/// drive a bare core (`sandbox`) or convert a snapshot whose VIC is the snapshot's
/// (`convert-vsf`, `convert-c64re`); for them the options are refused, not ignored.
fn kawari_applies(cmd: &Option<Command>) -> bool {
    matches!(cmd, None | Some(Command::Mon { .. }) | Some(Command::Boot { .. }))
}

/// Apply the Kawari options to a booted engine, or exit 2 with the reason.
fn start_kawari_or_exit(engine: &Engine, k: &KawariStart, quiet: bool) {
    if k.is_empty() {
        return;
    }
    match start_kawari(engine, k) {
        Ok(log) => {
            if !quiet {
                for l in log {
                    eprintln!("{l}");
                }
            }
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
}

fn main() {
    let cli = Cli::parse();
    let rom_dir = cli.rom_dir.clone().unwrap_or_else(default_rom_dir);
    let kawari = cli.kawari_start();
    if !kawari.is_empty() && !kawari_applies(&cli.cmd) {
        eprintln!("--kawari, --kawari-eeprom and --kawari-flash apply to the cockpit, `mon` and `boot` only");
        std::process::exit(2);
    }
    // Spec 863 — the model first: every machine this process builds is built on it.
    let model_name = cli.video.as_deref().or(cli.model.as_deref());
    let model = match model_name.map(trx64_core::model::resolve) {
        None => trx64_core::model::default_model(),
        Some(Ok(m)) => m,
        Some(Err(e)) => {
            eprintln!("--model: {e}");
            std::process::exit(2);
        }
    };

    // ── Static one-shot: disasm (no machine, no ROMs, no TUI) ──────────────────
    if let Some(Command::Disasm { file, load_address, start, count, json }) = &cli.cmd {
        match disasm_cmd::run_disasm(&DisasmArgs {
            file,
            load_address: *load_address,
            start: *start,
            count: *count,
            json: *json,
        }) {
            Ok(out) => println!("{out}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        }
        return;
    }

    // ── Real-core sandbox one-shot (Spec 787 v1 + 788; own machine, no TUI) ─────
    if let Some(Command::Sandbox {
        seed, cart, cart_type, disk, load, load_hex, entry, harvest, zp, sentinel, io, stub_addr,
        cyc_cap, instr_cap, direct_entry, reg_a, reg_x, reg_y, reg_sp, reg_p, stream_hook, stream,
        stream_hex, json, batch, turbo,
    }) = &cli.cmd
    {
        // Spec 805 — batch mode: N runs, one process start. Mutually exclusive with the
        // single-run flags, which the spec file carries per item instead.
        if let Some(spec_path) = batch {
            match sandbox_cmd::run_sandbox_batch(&rom_dir, spec_path, model_name) {
                Ok(out) => println!("{out}"),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(2);
                }
            }
            return;
        }
        let Some(entry) = entry else {
            eprintln!("--entry is required (or pass --batch <spec.json>)");
            std::process::exit(2);
        };
        match sandbox_cmd::run_sandbox_cli(
            &rom_dir, seed.as_deref(), cart.as_deref(), cart_type.as_deref(), disk.as_deref(), load,
            load_hex, *entry, harvest, zp, *sentinel, io.as_deref(), *stub_addr, *cyc_cap,
            *instr_cap, turbo.as_deref(), model_name, *direct_entry, reg_a.as_deref(), reg_x.as_deref(), reg_y.as_deref(),
            reg_sp.as_deref(), reg_p.as_deref(), stream.as_deref(), stream_hex.as_deref(),
            stream_hook, *json,
        ) {
            Ok(out) => println!("{out}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        }
        return;
    }

    // ── VSF → .c64re convert one-shot (Spec 791.2; own machine, no daemon) ──────
    if let Some(Command::ConvertVsf { input, output, json, render }) = &cli.cmd {
        match convert_cmd::run_convert(&rom_dir, input, output, *json, render.as_deref()) {
            Ok(out) => println!("{out}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        }
        return;
    }

    // ── .c64re → VSF export one-shot (Spec 791.5; own machine, no daemon) ───────
    if let Some(Command::ConvertC64re { input, output }) = &cli.cmd {
        let run = || -> Result<String, String> {
            let bytes = std::fs::read(input).map_err(|e| format!("read {input}: {e}"))?;
            let read = trx64_core::native_snapshot::read_native_snapshot_in(&bytes, std::path::Path::new(input).parent())
                .map_err(|e| format!("parse {input}: {e}"))?;
            let mut m = trx64_core::Machine::new();
            trx64_cli::boot_machine(&mut m, &rom_dir)
                .map_err(|e| format!("boot ROMs: {e:?}"))?;
            trx64_core::c64re_snapshot::restore_runtime_checkpoint(&mut m, &read.checkpoint)
                .map_err(|e| format!("restore: {e}"))?;
            let vsf = trx64_core::vsf_export::save_vice_vsf(&mut m);
            std::fs::write(output, &vsf).map_err(|e| format!("write {output}: {e}"))?;
            Ok(format!(
                "convert-c64re: {input} → {output}\n  pc=${:04x} cycle={} bytes={} machine=C64SC",
                m.c64_core.reg_pc, m.c64_core.clk, vsf.len()
            ))
        };
        match run() {
            Ok(out) => println!("{out}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        }
        return;
    }

    // ── Whitebox component-diff of two .c64re snapshots (Spec 794; no machine) ──
    if let Some(Command::Diff { a, b, exclude, component, lane, preset, json }) = &cli.cmd {
        match diff_cmd::run_diff(a, b, exclude, component, lane, preset, *json) {
            Ok(out) => println!("{out}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        }
        return;
    }

    // ── Boot-and-dump one-shot (isolated scratch instance → .c64re fixture) ─────
    if let Some(Command::Boot {
        disk, warmup, type_text, type_gap, cycles, chunk, dump, render, trace, trace_domains,
        turbo, turbo_on,
    }) = &cli.cmd
    {
        match boot_cmd::run_boot(
            &rom_dir, model, disk, *warmup, type_text, *type_gap, *cycles, *chunk, dump,
            render.as_deref(), trace.as_deref(), trace_domains, turbo, *turbo_on, &kawari,
        ) {
            Ok(out) => println!("{out}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        }
        return;
    }

    // ── One-shot mode (no TUI, no window) ──────────────────────────────────────
    if let Some(Command::Mon { command }) = &cli.cmd {
        let line = command.join(" ");
        let engine = match boot_engine_with_model(&rom_dir, model) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        };
        start_kawari_or_exit(&engine, &kawari, false);
        let r = engine.exec_line(&line);
        if !r.output.is_empty() {
            println!("{}", r.output);
        }
        if let Err(e) = persist_kawari_on_exit(&engine) {
            eprintln!("{e}");
        }
        return;
    }

    // ── Interactive: cockpit (+ optional window) ────────────────────────────────
    let engine = match boot_engine_with_model(&rom_dir, model) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    // Before the cockpit owns the terminal, so a refusal can still be read. Quiet: the
    // cockpit's own `/kawari` reports the state.
    start_kawari_or_exit(&engine, &kawari, true);
    // Power-on semantics: a real C64 boots + runs when switched on. boot_engine
    // cold-boots to the reset vector; set the host run flag so the pump drives it
    // straight to READY instead of sitting frozen. (`/pause` to freeze.)
    let _ = engine.exec_line("/run");

    // The per-frame emulation pump: advances the machine one frame at a time while the
    // host run flag is set. Runs on its own thread, shares the Engine.
    let pump_engine = engine.clone();
    let pump = thread::spawn(move || {
        // Pace by WALL-CLOCK, like the SwiftUI AppModel pump: each tick advances the
        // cycles for the REAL time elapsed (`elapsed × the model's clock` — 985 248 Hz PAL,
        // 1 022 730 Hz NTSC), so the machine runs at true real time and SID output matches
        // 44100 Hz exactly. A fixed 50 fps budget (19656 × 50 = 982800 cyc/s) ran slightly
        // slow vs PAL's 985248 cyc/s → SID production ≈ 43990/s < the 44100 output rate →
        // the audio ring slowly drained → constant underrun = crackle. A catch-up cap (two
        // frames) avoids a huge jump after a stall; the ~5 ms tick also matches the audio
        // drain cadence (steady, not bursty). `pump_frame` no-ops while paused (host run
        // flag clear). The clock is read every tick, so a model switch changes the pace.
        let tick = Duration::from_millis(5);
        let mut last = std::time::Instant::now();
        loop {
            if pump_engine.should_quit() {
                break;
            }
            let now = std::time::Instant::now();
            let elapsed = now.duration_since(last).as_secs_f64();
            last = now;
            let t = trx64_daemon::machine_model(pump_engine.shared_state()).timing;
            let cycles = ((elapsed * t.cpu_hz as f64) as u64).min(2 * t.cycles_per_frame);
            pump_engine.pump_frame(cycles);
            thread::sleep(tick);
        }
    });

    // The cockpit runs on a worker thread; the MAIN thread stays free to own the
    // winit EventLoop (Part 2 macOS constraint).
    let (to_main_tx, to_main_rx) = mpsc::channel::<UiToMain>();
    let tui_engine = engine.clone();
    let tui = thread::spawn(move || {
        if let Err(e) = tui::run(tui_engine, to_main_tx) {
            eprintln!("cockpit error: {e}");
        }
    });

    // Main-thread loop: owns the winit EventLoop (macOS requires the main thread).
    // The cockpit's `window` verb opens the emulator window on demand; `--window`
    // opens it at launch. Both run alongside the cockpit on the SAME machine.
    window::main_thread_loop(&engine, to_main_rx, cli.window);

    engine_quit(&engine);
    let _ = tui.join();
    let _ = pump.join();
    // After the cockpit gave the terminal back, so a failed write can be read.
    if let Err(e) = persist_kawari_on_exit(&engine) {
        eprintln!("{e}");
    }
}

/// Ensure the quit flag is set so the pump + any window observe shutdown.
fn engine_quit(engine: &Engine) {
    let _ = engine.exec_line("/quit");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("trx64cli").chain(args.iter().copied())).expect("parse")
    }

    /// Spec 927 — the Kawari flags parse at the top and after a subcommand (they are
    /// global), and say where they apply.
    #[test]
    fn the_kawari_flags_parse_and_say_where_they_apply() {
        let c = parse(&[]);
        assert!(c.kawari_start().is_empty());
        assert!(kawari_applies(&c.cmd), "the cockpit");

        let c = parse(&["--kawari", "--kawari-eeprom", "k.eeprom", "--kawari-flash", "/tmp/k.flash"]);
        assert_eq!(
            c.kawari_start(),
            KawariStart {
                on: true,
                eeprom: Some(PathBuf::from("k.eeprom")),
                flash: Some(PathBuf::from("/tmp/k.flash")),
            }
        );

        let c = parse(&["--kawari-eeprom", "k.eeprom", "mon", "kawari"]);
        assert_eq!(c.kawari_start(), KawariStart { on: false, eeprom: Some(PathBuf::from("k.eeprom")), flash: None });
        assert!(!c.kawari_start().is_empty(), "a bind alone is an option");
        assert!(kawari_applies(&c.cmd));
        assert!(matches!(&c.cmd, Some(Command::Mon { command }) if command == &["kawari".to_string()]));

        let c = parse(&["boot", "--kawari", "--disk", "x.d64", "--dump", "x.c64re"]);
        assert!(c.kawari && kawari_applies(&c.cmd), "global: after the subcommand too");

        for args in [
            &["--kawari", "disasm", "x.prg"][..],
            &["--kawari", "diff", "a.c64re", "b.c64re"][..],
        ] {
            let c = parse(args);
            assert!(!kawari_applies(&c.cmd), "{args:?}");
        }
        assert!(Cli::try_parse_from(["trx64cli", "--kawari-eeprom"]).is_err(), "a bind needs its file");
    }
}
