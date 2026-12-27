//! `trx64cli sandbox` — one-shot real-core execution sandbox (Spec 787 v1 + 788).
//!
//! Boot a FRESH machine (this process = one throwaway scratch instance, Spec 787
//! v1: the CLI already runs its own in-process machine, no daemon), load bytes,
//! run the title's OWN routine to a sentinel, and harvest a RAM slice. The routine
//! runs on the AUTHORITATIVE 6502 (`trx64-core`), not the TS `Cpu6502` shadow — so
//! a depacker that touches banking/IO executes for real.
//!
//! The harvest is the raw 64K `ram` field (banking ignored = the unpacked bytes as
//! written) with ONE overlay: a store the routine made to `$D000-$DFFF` while I/O was
//! banked in lands in a chip, never in `ram`, so the RAM view would show it as `$00`.
//! Those addresses return what the CPU wrote — the last value stored there, not a chip
//! read-back (a read has side effects) — and colour RAM (`$D800-$DBFF`) keeps only its
//! low nibble, as the hardware does. The core reports where each store landed
//! (`Observer::on_io_store`, fed from `FullBus::wr_land == LAND_IO`). Addresses never
//! stored to in I/O keep their raw-RAM byte, so RAM under I/O is untouched, and stores
//! made with I/O banked out are plain RAM and need no overlay. Each harvest range lists
//! the overlaid bytes as `ioWritten` runs in the JSON; `writtenRuns` is unchanged. When
//! a range has `ioWritten` runs it also carries `ramHex`: the same range with NO overlay,
//! i.e. what RAM actually holds there, for a caller that wants the RAM image.
//!
//! Two entry mechanisms:
//!
//!   * STUB (default): plant `sei; lda #io; sta $01; jsr entry; jmp self` and run.
//!     `jsr entry` pushes its own return address, so when `entry` RTSs the PC lands
//!     on the `jmp self` at `stub+8`, which we breakpoint. Banking ($01) is set via
//!     a real CPU store so the memconfig updates (a raw poke would not). NOTE: the
//!     `lda #io` CLOBBERS A, so this path cannot faithfully seed A at entry.
//!
//!   * DIRECT-ENTRY (`--direct-entry`, or auto-enabled by any `--reg-*`): the
//!     Spec-788 faithful match to the TS reference sandbox. Set PC = entry directly,
//!     seed A/X/Y/SP/P so the depacker ENTRY observes them, set banking by poking
//!     the CPU port + recomputing the PLA memconfig (no clobbering stub), and
//!     pre-stage the RTS sentinel on the stack EXACTLY like the TS runner
//!     (`sandbox-runner.ts:127-130`: $01FE=$FD, $01FF=$FF) so a top-level RTS pops
//!     $FFFD → $FFFE = the sentinel breakpoint. This reproduces the TS setup byte
//!     for byte: PC-set + reg-seed + stack-staged sentinel.
//!
//! Spec 788 Slice 1 piece A: this is the prerequisite for rerouting C64RE's
//! `sandbox_depack` off the flat-64K TS shadow onto the real core. The "match the
//! TS reference" here is a ONE-TIME migration cross-check (the TS shadow is being
//! replaced), not an eternal parity mandate.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::json;
use trx64_core::c64re_snapshot::restore_runtime_checkpoint;
use trx64_core::drive::{DiskImage, DiskKind};
use trx64_core::native_snapshot::read_native_snapshot_in;
use trx64_core::{BusKind, Machine, Observer, RunStop};

use crate::disasm_cmd::parse_addr;

const DEFAULT_STUB_ADDR: u16 = 0x02a7; // free RAM ($02a7-$02ff), untouched by our no-boot path
const DEFAULT_IO: u8 = 0x37; // KERNAL+BASIC+IO visible (standard post-reset config)
const DEFAULT_CYC_CAP: u64 = 100_000_000;
const DEFAULT_INSTR_CAP: u64 = 40_000_000;

/// The RTS-to-sentinel landing address, direct-entry mode. Matches the TS runner:
/// stack $01FE=$FD/$01FF=$FF ⇒ top-level RTS pops $FFFD, +1 → $FFFE.
const SENTINEL_PC: u16 = 0xfffe;
/// TS `Cpu6502` default flags when `initialFlags` is undefined (cpu6502.ts:46-51 →
/// getFlags()): N=V=D=I=C=0, Z=1, plus the unused bit ⇒ $22. Used as the direct-entry
/// P default so the entry P matches the TS reference when `--reg-p` is omitted.
const TS_DEFAULT_P: u8 = 0x22;

/// A `--load FILE@ADDR` spec. `addr = None` ⇒ FILE is a `.prg` whose 2-byte header
/// supplies the load address.
#[derive(Clone)]
pub struct SandboxLoad {
    pub file: PathBuf,
    pub addr: Option<u16>,
}

/// Parse `FILE@ADDR` (ADDR hex: `$c000` / `0xc000` / `c000`). No `@ADDR` ⇒ PRG header.
pub fn parse_load(s: &str) -> Result<SandboxLoad, String> {
    match s.rsplit_once('@') {
        Some((f, a)) => Ok(SandboxLoad { file: PathBuf::from(f), addr: Some(parse_addr(a)?) }),
        None => Ok(SandboxLoad { file: PathBuf::from(s), addr: None }),
    }
}

/// Parse `ADDR:LEN` — ADDR hex, LEN decimal or `0x`/`$` hex.
fn parse_harvest(s: &str) -> Result<(u16, usize), String> {
    let (a, l) = s
        .split_once(':')
        .ok_or_else(|| format!("bad --harvest '{s}' (want ADDR:LEN, e.g. $4000:0x800)"))?;
    let addr = parse_addr(a)?;
    let len = if let Some(h) = l.strip_prefix("0x").or_else(|| l.strip_prefix('$')) {
        usize::from_str_radix(h, 16)
    } else {
        l.parse::<usize>()
    }
    .map_err(|_| format!("bad --harvest length '{l}' (decimal or 0x-hex)"))?;
    Ok((addr, len))
}

/// Parse `ADDR=VAL` — a zero-page byte to seed before the run (ADDR 00-ff hex,
/// VAL hex). Depackers take their src/dst pointers here (e.g. `--zp $fb=$00`).
fn parse_zp(s: &str) -> Result<(u16, u8), String> {
    let (a, v) = s
        .split_once('=')
        .ok_or_else(|| format!("bad --zp '{s}' (want ADDR=VAL, e.g. $fb=$00)"))?;
    let addr = parse_addr(a)?;
    if addr > 0xff {
        return Err(format!("--zp address ${addr:04x} is not zero-page (00-ff)"));
    }
    // --zp values are always hex (unchanged from the original), e.g. `fd=40` = $40.
    let vh = v.strip_prefix('$').or_else(|| v.strip_prefix("0x")).unwrap_or(v);
    let val = u8::from_str_radix(vh, 16).map_err(|_| format!("bad --zp value '{v}' (hex byte)"))?;
    Ok((addr, val))
}

/// Parse a byte literal: `$xx` / `0xXX` hex, or decimal. Used by `--reg-*`.
fn parse_byte(s: &str) -> Result<u8, String> {
    if let Some(h) = s.strip_prefix('$').or_else(|| s.strip_prefix("0x")) {
        u8::from_str_radix(h, 16).map_err(|_| format!("bad byte '{s}' (hex)"))
    } else {
        s.parse::<u8>().map_err(|_| format!("bad byte '{s}' (decimal or $hex)"))
    }
}

/// Parse a run of hex bytes: `"a0b1c2"`, or space/comma-separated tokens each
/// optionally `$`/`0x`-prefixed (`"$a0 b1 0xc2"`). Whitespace and commas are
/// separators; the concatenated nibbles must be an even count. Used by
/// `--stream-hex` and `--load-hex` (mirrors the tool's inline `hex_bytes`).
fn parse_hex_bytes(s: &str) -> Result<Vec<u8>, String> {
    let mut hexstr = String::new();
    for tok in s.split(|c: char| c.is_whitespace() || c == ',') {
        if tok.is_empty() {
            continue;
        }
        let t = tok.strip_prefix("0x").or_else(|| tok.strip_prefix('$')).unwrap_or(tok);
        hexstr.push_str(t);
    }
    if hexstr.len() % 2 != 0 {
        return Err(format!("bad hex bytes '{s}' (odd nibble count)"));
    }
    let mut out = Vec::with_capacity(hexstr.len() / 2);
    let mut i = 0;
    while i < hexstr.len() {
        let pair = &hexstr[i..i + 2];
        out.push(u8::from_str_radix(pair, 16).map_err(|_| format!("bad hex byte '{pair}' in '{s}'"))?);
        i += 2;
    }
    Ok(out)
}

/// Parse `ADDR=<hexbytes>` for `--load-hex` — an inline byte load at ADDR (ADDR
/// hex). Same target/semantics as `--load` but without a temp file.
fn parse_load_hex(s: &str) -> Result<(u16, Vec<u8>), String> {
    let (a, v) = s
        .split_once('=')
        .ok_or_else(|| format!("bad --load-hex '{s}' (want ADDR=<hexbytes>, e.g. $4000=a2ff8d)"))?;
    let addr = parse_addr(a)?;
    let bytes = parse_hex_bytes(v)?;
    if bytes.is_empty() {
        return Err(format!("--load-hex '{s}': empty byte list"));
    }
    Ok((addr, bytes))
}

/// The RTS a stream-hook synthesises: pull the 16-bit return address off the stack
/// (LIFO: PCL then PCH), bump SP by 2, return `addr + 1` = the resume PC. Matches
/// `cpu6502.ts` pop()/step() (lines 110-113, 163-164): `sp+=1; lo=stack[sp];
/// sp+=1; hi=stack[sp]; ret=((hi<<8)|lo)+1`. The stack page ($0100-$01FF) is
/// always RAM regardless of banking, so we read `m.ram` directly.
fn rts_pop(m: &mut Machine) -> u16 {
    let mut sp = m.c64_core.reg_sp;
    sp = sp.wrapping_add(1);
    let lo = m.ram[0x0100 | sp as usize] as u16;
    sp = sp.wrapping_add(1);
    let hi = m.ram[0x0100 | sp as usize] as u16;
    m.c64_core.reg_sp = sp;
    ((hi << 8) | lo).wrapping_add(1)
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Collapse a sorted-unique set of written addresses into contiguous runs
/// `[(lo,hi)]`. This is what the TS depack harvest needs: `genericSandboxDepack`
/// (`sandbox-depack-generic.ts:117-141`) either slices the run starting at a given
/// `dest`, or picks the LARGEST contiguous run in the write set. Emitting every run
/// lets the C64RE caller reproduce that selection from the JSON alone.
fn contiguous_runs(addrs: &[u16]) -> Vec<(u16, u16)> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < addrs.len() {
        let lo = addrs[i];
        let mut hi = lo;
        while i + 1 < addrs.len() && hi.checked_add(1) == Some(addrs[i + 1]) {
            hi = addrs[i + 1];
            i += 1;
        }
        runs.push((lo, hi));
        i += 1;
    }
    runs
}

/// The parsed, defaulted sandbox request.
pub struct SandboxArgs {
    pub rom_dir: PathBuf,
    /// Optional `.c64re` snapshot to restore into the fresh machine before running
    /// (loader-resident seed) — the routine then runs on top of that state.
    pub seed: Option<String>,
    /// Optional cart to attach on the cold machine (a cart-resident depacker's ROM).
    pub cart: Option<String>,
    /// Spec 790 — the cart type for a raw `.bin` (`--cart-type <id|mnemonic>`).
    /// For a `.crt` it is an optional header override; for a raw `.bin` it is the
    /// forced geometry. Absent ⇒ `CartType::Auto` (a raw `.bin` then runs the S1
    /// structural detect, which may be ambiguous and demand an explicit type).
    pub cart_type: Option<String>,
    /// Optional disk to attach on the cold machine (for a drive-reading routine).
    pub disk: Option<String>,
    pub loads: Vec<SandboxLoad>,
    /// Inline hex loads (`--load-hex $ADDR=<hex>`), applied like `--load` but from
    /// literal bytes (mirrors the tool's `hex_bytes` load option).
    pub load_hex: Vec<(u16, Vec<u8>)>,
    pub entry: u16,
    /// Harvest ranges (repeatable `--harvest ADDR:LEN`). The FIRST is the primary
    /// range echoed in the text output + the back-compat `harvest` JSON field; all
    /// are returned in `harvests`.
    pub harvests: Vec<(u16, usize)>,
    pub zp: Vec<(u16, u8)>,
    pub sentinel: Option<u16>,
    pub io: u8,
    pub stub_addr: u16,
    pub cyc_cap: u64,
    pub instr_cap: u64,
    /// Spec 815 — which machine this claims to be (`c64` | `128` | `u64`), so a
    /// routine that PROBES for a turbo machine can be exercised here instead of
    /// only through a full boot. `None` = c64.
    pub turbo: Option<String>,
    /// Spec 863 — which C64 (a `models.toml` row); `None` = the default (`c64-pal`). A
    /// `--seed` snapshot puts the machine on the row it was taken on.
    pub model: Option<String>,
    /// Direct-entry mode (TS-faithful): PC=entry + reg-seed + staged RTS sentinel,
    /// instead of the `jsr entry` stub. Auto-enabled when any `reg_*` is set.
    pub direct_entry: bool,
    /// Registers observed at ENTRY (direct-entry only). `None` ⇒ TS defaults
    /// (A/X/Y=0, SP=$FD, P=$22).
    pub reg_a: Option<u8>,
    pub reg_x: Option<u8>,
    pub reg_y: Option<u8>,
    pub reg_sp: Option<u8>,
    pub reg_p: Option<u8>,
    /// Byte stream fed to `--stream-hook` PCs (ported from `sandbox-runner.ts`
    /// `inputStream`, line 51/132). The concatenation of `--stream <file>` then
    /// `--stream-hex`.
    pub stream: Vec<u8>,
    /// PCs that, when reached, synthesise "A = next stream byte; C = 0; RTS"
    /// instead of executing (ported from `cpu6502.ts` step() hook, lines 148-168,
    /// + `sandbox-runner.ts` `streamHookPcs`, line 52/133).
    pub stream_hooks: Vec<u16>,
    pub json: bool,
}

impl SandboxArgs {
    /// True when the run should use the direct-entry mechanism (explicit flag or any
    /// register seed requested).
    fn wants_direct_entry(&self) -> bool {
        self.direct_entry
            || self.reg_a.is_some()
            || self.reg_x.is_some()
            || self.reg_y.is_some()
            || self.reg_sp.is_some()
            || self.reg_p.is_some()
    }
}

/// Thin CLI adapter: parse the raw clap fields, apply defaults, run.
#[allow(clippy::too_many_arguments)]
pub fn run_sandbox_cli(
    rom_dir: &Path,
    seed: Option<&str>,
    cart: Option<&str>,
    cart_type: Option<&str>,
    disk: Option<&str>,
    load: &[String],
    load_hex: &[String],
    entry: u16,
    harvest: &[String],
    zp: &[String],
    sentinel: Option<u16>,
    io: Option<&str>,
    stub_addr: Option<u16>,
    cyc_cap: Option<u64>,
    instr_cap: Option<u64>,
    turbo: Option<&str>,
    model: Option<&str>,
    direct_entry: bool,
    reg_a: Option<&str>,
    reg_x: Option<&str>,
    reg_y: Option<&str>,
    reg_sp: Option<&str>,
    reg_p: Option<&str>,
    stream_file: Option<&str>,
    stream_hex: Option<&str>,
    stream_hook: &[String],
    json: bool,
) -> Result<String, String> {
    let loads = load.iter().map(|s| parse_load(s)).collect::<Result<Vec<_>, _>>()?;
    let load_hex = load_hex.iter().map(|s| parse_load_hex(s)).collect::<Result<Vec<_>, _>>()?;
    let harvests = harvest.iter().map(|s| parse_harvest(s)).collect::<Result<Vec<_>, _>>()?;
    if harvests.is_empty() {
        return Err("at least one --harvest ADDR:LEN is required".to_string());
    }
    let stream_hooks = stream_hook.iter().map(|s| parse_addr(s)).collect::<Result<Vec<_>, _>>()?;
    // Byte stream feed: `--stream <file>` bytes first, then `--stream-hex` bytes.
    let mut stream: Vec<u8> = Vec::new();
    if let Some(path) = stream_file {
        let b = std::fs::read(path).map_err(|e| format!("read --stream {path}: {e}"))?;
        stream.extend_from_slice(&b);
    }
    if let Some(hx) = stream_hex {
        stream.extend_from_slice(&parse_hex_bytes(hx)?);
    }
    let zp = zp.iter().map(|s| parse_zp(s)).collect::<Result<Vec<_>, _>>()?;
    let io = match io {
        // --io is always hex (unchanged from the original), e.g. `$37` / `37`.
        Some(s) => {
            let h = s.strip_prefix('$').or_else(|| s.strip_prefix("0x")).unwrap_or(s);
            u8::from_str_radix(h, 16).map_err(|_| format!("bad --io '{s}' (hex byte, e.g. $37)"))?
        }
        None => DEFAULT_IO,
    };
    let opt_byte = |o: Option<&str>, name: &str| -> Result<Option<u8>, String> {
        o.map(|s| parse_byte(s).map_err(|_| format!("bad --{name} '{s}' (hex byte, e.g. $ff)")))
            .transpose()
    };
    run_sandbox(&SandboxArgs {
        turbo: turbo.map(|s| s.to_string()),
        model: model.map(|s| s.to_string()),
        rom_dir: rom_dir.to_path_buf(),
        seed: seed.map(|s| s.to_string()),
        cart: cart.map(|s| s.to_string()),
        cart_type: cart_type.map(|s| s.to_string()),
        disk: disk.map(|s| s.to_string()),
        loads,
        load_hex,
        entry,
        harvests,
        zp,
        sentinel,
        io,
        stub_addr: stub_addr.unwrap_or(DEFAULT_STUB_ADDR),
        cyc_cap: cyc_cap.unwrap_or(DEFAULT_CYC_CAP),
        instr_cap: instr_cap.unwrap_or(DEFAULT_INSTR_CAP),
        direct_entry,
        reg_a: opt_byte(reg_a, "reg-a")?,
        reg_x: opt_byte(reg_x, "reg-x")?,
        reg_y: opt_byte(reg_y, "reg-y")?,
        reg_sp: opt_byte(reg_sp, "reg-sp")?,
        reg_p: opt_byte(reg_p, "reg-p")?,
        stream,
        stream_hooks,
        json,
    })
}

/// Counts retired instructions and records the set of addresses written during the
/// run. Real writes only (not the 6502 dummy-write cycle) — **every** real write,
/// including the zero page and the stack.
///
/// It used to exclude `$0000-$01ff`, on the reasoning that the CPU port and the stack
/// churn of `jsr`/`rts` are machinery rather than the routine's output. The reasoning
/// held for the stack and was wrong about the zero page, which is exactly where 6502
/// code keeps its working state: an autonomous session watched a run execute
/// `INC $011C` and `STY $2D` and then be told the run "stored nothing", and had to
/// infer the truth by diffing two images from a second process — which cannot see a
/// store that writes a byte's existing value back. A write set that stays silent is
/// worse than one with known noise in it.
///
/// The harness's own writes do not appear here, and with the floor gone that has to be
/// said by construction rather than by an address range. On the direct-entry path the
/// sentinel is staged into RAM before the run, so the CPU never performs it. On the stub
/// path it IS performed: the stub executes `sta $01` and a `jsr` whose push lands on
/// `$01FE`/`$01FF`. So the observer ARMS when the PC first reaches `entry` — everything
/// the harness does to get there is setup, everything from there on is the routine. What
/// does appear from the stack page is the routine's own pushes, which are its writes.
struct SandboxObs {
    steps: u64,
    write_lo: Option<u16>,
    write_hi: Option<u16>,
    /// The routine's first address. Nothing is recorded until the PC reaches it.
    entry: u16,
    /// Set the first time a bus event carries `entry` as its PC.
    armed: bool,
    /// One bit per 16-bit address; true = the routine wrote there. Scanned at the end
    /// into contiguous runs for the JSON write-map.
    written: Box<[bool]>,
    /// `$D000-$DFFF` only: the last value the CPU stored to each address while the
    /// store landed in I/O, and whether it ever did. Armed like `written`.
    io_last: Box<[u8]>,
    io_seen: Box<[bool]>,
    /// Bus writes per address vs. stores that landed in I/O: a surplus of bus writes means
    /// at least one store hit RAM (an I/O store is also a bus write, so it cannot be told
    /// apart from `written` alone). Armed like `written`.
    bus_writes: Box<[u32]>,
    io_stores: Box<[u32]>,
    /// The previous Write record (addr, clk). A chip side-effect write (the CIA2 port-A
    /// re-push to `$DD00` after a store to `$DD00/$DD02`) is reported at the SAME clk as
    /// the store that caused it, just before it; two CPU stores never share a cycle. Such
    /// a record lands in no RAM byte and gets no `on_io_store`, so it is taken back out
    /// of `bus_writes`.
    last_write: Option<(u16, u64)>,
}

impl SandboxObs {
    fn new(entry: u16) -> Self {
        Self {
            steps: 0,
            write_lo: None,
            write_hi: None,
            entry,
            armed: false,
            written: vec![false; 0x1_0000].into_boxed_slice(),
            io_last: vec![0; 0x1000].into_boxed_slice(),
            io_seen: vec![false; 0x1000].into_boxed_slice(),
            bus_writes: vec![0; 0x1_0000].into_boxed_slice(),
            io_stores: vec![0; 0x1000].into_boxed_slice(),
            last_write: None,
        }
    }

    /// The harvest of `[addr, addr+len)` with the I/O overlay applied: the raw RAM
    /// bytes, except where the routine stored into I/O space (value = what it wrote,
    /// low nibble for colour RAM). Returns the bytes and the overlaid runs.
    fn harvest(&self, ram: &[u8], addr: u16, len: usize) -> (Vec<u8>, Vec<(u16, u16)>) {
        let start = addr as usize;
        let end = (start + len).min(0x1_0000);
        let mut bytes = ram[start..end].to_vec();
        let mut hit: Vec<u16> = Vec::new();
        for a in start.max(0xd000)..end.min(0xe000) {
            let i = a - 0xd000;
            if self.io_seen[i] {
                bytes[a - start] =
                    if (0xd800..0xdc00).contains(&a) { self.io_last[i] & 0x0f } else { self.io_last[i] };
                hit.push(a as u16);
            }
        }
        (bytes, contiguous_runs(&hit))
    }

    /// Sorted contiguous runs of the addresses the routine stored to in RAM — `runs()` minus
    /// the addresses it only ever stored to in I/O space.
    fn ram_runs(&self) -> Vec<(u16, u16)> {
        let addrs: Vec<u16> = (0..0x1_0000usize)
            .filter(|&a| {
                self.written[a]
                    && (!(0xd000..0xe000).contains(&a)
                        || self.bus_writes[a] > self.io_stores[a - 0xd000])
            })
            .map(|a| a as u16)
            .collect();
        contiguous_runs(&addrs)
    }

    /// Sorted contiguous runs of the written address set.
    fn runs(&self) -> Vec<(u16, u16)> {
        let addrs: Vec<u16> = (0..0x1_0000usize)
            .filter(|&a| self.written[a])
            .map(|a| a as u16)
            .collect();
        contiguous_runs(&addrs)
    }
}

impl Observer for SandboxObs {
    #[allow(clippy::too_many_arguments)]
    fn on_instruction(
        &mut self,
        _pc: u16,
        _opcode: u8,
        _b1: u8,
        _b2: u8,
        _a: u8,
        _x: u8,
        _y: u8,
        _sp: u8,
        _p: u8,
        _clk: u64,
    ) {
        self.steps += 1;
    }
    fn on_bus(&mut self, kind: BusKind, addr: u16, _value: u8, pc: u16, clk: u64, _old: u8) {
        if pc == self.entry {
            self.armed = true;
        }
        if self.armed && matches!(kind, BusKind::Write) {
            self.write_lo = Some(self.write_lo.map_or(addr, |lo| lo.min(addr)));
            self.write_hi = Some(self.write_hi.map_or(addr, |hi| hi.max(addr)));
            self.written[addr as usize] = true;
            if let Some((prev, prev_clk)) = self.last_write {
                if prev_clk == clk {
                    let n = &mut self.bus_writes[prev as usize];
                    *n = n.saturating_sub(1);
                }
            }
            self.last_write = Some((addr, clk));
            let n = &mut self.bus_writes[addr as usize];
            *n = n.saturating_add(1);
        }
    }
    fn on_io_store(&mut self, addr: u16, value: u8, pc: u16) {
        if pc == self.entry {
            self.armed = true;
        }
        if self.armed {
            let i = (addr as usize).wrapping_sub(0xd000);
            if i < 0x1000 {
                self.io_last[i] = value;
                self.io_seen[i] = true;
                self.io_stores[i] = self.io_stores[i].saturating_add(1);
            }
        }
    }
    fn on_interrupt(&mut self, _vector: u16, _clk: u64) {}
}

/// The structured result of a sandbox run — formatted into text/JSON by
/// `run_sandbox`, asserted directly by the tests.
struct SandboxOutcome {
    /// `true` when the run stopped on a breakpoint (sentinel_rts / stop_pc), not a
    /// cap-out.
    ok: bool,
    /// TS `StopReason` vocab (see the mapping comment in `execute_sandbox`):
    /// `sentinel_rts` | `stop_pc` | `max_steps`.
    stop_reason: &'static str,
    pc: u16,
    cycles: u64,
    steps: u64,
    written_span: Option<(u16, u16)>,
    runs: Vec<(u16, u16)>,
    /// `runs` without the addresses that were only ever stored to in I/O space.
    ram_runs: Vec<(u16, u16)>,
    final_a: u8,
    final_x: u8,
    final_y: u8,
    final_sp: u8,
    final_p: u8,
    /// The FIRST harvest range's addr + bytes (back-compat: the single `harvest`).
    harvest_addr: u16,
    harvest: Vec<u8>,
    /// ALL harvest ranges (`--harvest` repeatable): (addr, bytes).
    harvests: Vec<(u16, Vec<u8>)>,
    /// Per harvest range (same order): the runs whose bytes are the CPU's I/O stores
    /// rather than RAM.
    harvest_io: Vec<Vec<(u16, u16)>>,
    /// Per harvest range (same order): the RAM bytes of the range WITHOUT the I/O overlay —
    /// what RAM actually holds under `$D000-$DFFF`. `None` when no store landed in I/O
    /// there (the overlaid bytes then equal raw RAM, so nothing is repeated).
    harvest_ram: Vec<Option<Vec<u8>>>,
    /// Stream bytes consumed by `--stream-hook` fires (TS `SandboxRunResult.streamPos`).
    stream_pos: usize,
}

pub fn run_sandbox(args: &SandboxArgs) -> Result<String, String> {
    // Spec 863 — the machine is built on the model before anything runs.
    let row = match args.model.as_deref() {
        Some(n) => trx64_core::model::resolve(n).map_err(|e| format!("--model: {e}"))?,
        None => trx64_core::model::default_model(),
    };
    let mut m = Machine::new_with_model(row);
    crate::boot_machine(&mut m, &args.rom_dir)
        .map_err(|e| format!("boot ROMs from {}: {e:?}", args.rom_dir.display()))?;
    // Spec 815 — set BEFORE the seed is restored and before anything runs: a routine
    // that probes does it on its first pass, and a scratch machine has no second one.
    if let Some(t) = args.turbo.as_deref() {
        match trx64_core::vic::SpeedProfile::parse(t) {
            Some(p) => m.set_speed_profile(p),
            None => return Err(format!("--turbo: unknown '{t}' (use c64 | 128 | u64)")),
        }
    }

    // Optional seed: restore a .c64re snapshot into the booted machine (a loader-
    // resident state), then run the routine on top of it. Mirrors the daemon undump:
    // re-attach drive8 media FIRST, then restore_runtime_checkpoint.
    if let Some(seed) = &args.seed {
        let bytes = std::fs::read(seed).map_err(|e| format!("read seed {seed}: {e}"))?;
        let read = read_native_snapshot_in(&bytes, std::path::Path::new(seed).parent())
            .map_err(|e| format!("seed {seed}: {e}"))?;
        if let Some(rep) = &read.report {
            // a file the board wrote (Spec 919 D12): say what came in and what did not
            eprintln!(
                "seed {seed}: written by another machine, fidelity={} loaded=[{}] coarse=[{}] absent=[{}]",
                rep.fidelity.as_str(),
                rep.loaded.join(", "),
                rep.coarse.join(", "),
                rep.absent.join(", ")
            );
        }
        // The board first (a D71 fits only a 1571, a D81 only a 1581), as the daemon's undump does.
        trx64_core::c64re_snapshot::prepare_drive_types(&mut m, &read.checkpoint);
        for rm in &read.media {
            if rm.reference.role != "drive8" {
                continue;
            }
            let Some(mbytes) = rm.bytes.clone() else { continue };
            let kind = DiskKind::from_name(&rm.reference.format).unwrap_or(DiskKind::G64);
            m.drive8.attach_disk(DiskImage {
                kind,
                bytes: mbytes,
                backing_path: rm.reference.source_name.clone(),
                read_only: rm.read_only,
            });
        }
        restore_runtime_checkpoint(&mut m, &read.checkpoint)
            .map_err(|e| format!("seed restore: {e}"))?;
    }

    // Optional cold media attach (a cart-resident depacker's ROM / a drive-read
    // routine's disk). Banking is the caller's job (--io / the routine).
    if let Some(cart) = &args.cart {
        let bytes = std::fs::read(cart).map_err(|e| format!("read cart {cart}: {e}"))?;
        let name = std::path::Path::new(cart)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("cart");
        // Spec 790 — resolve `--cart-type` → CartType (Auto when absent). A `.crt` is
        // header-driven with an optional override; a raw `.bin` is forced to the
        // named geometry, or (Auto) runs the S1 structural detect (may demand a type).
        let ty = match &args.cart_type {
            Some(s) => trx64_core::cart::resolve_cart_type(s)
                .map_err(|e| format!("--cart-type '{s}': {e}"))?,
            None => trx64_core::cart::CartType::Auto,
        };
        m.attach_cart_typed(&bytes, name, ty)
            .map_err(|e| format!("attach cart {cart}: {e}"))?;
    }
    if let Some(disk) = &args.disk {
        let bytes = std::fs::read(disk).map_err(|e| format!("read disk {disk}: {e}"))?;
        let lower = disk.to_ascii_lowercase();
        let kind = if lower.ends_with(".g64") {
            DiskKind::G64
        } else if lower.ends_with(".g71") {
            DiskKind::G71
        } else if lower.ends_with(".d71") {
            DiskKind::D71
        } else if lower.ends_with(".d81") {
            DiskKind::D81
        } else {
            DiskKind::D64
        };
        // The sandbox's drive is a 1541: a medium that needs another board is refused, naming it.
        m.drive8
            .mount(DiskImage {
                kind,
                bytes,
                backing_path: Some(disk.clone()),
                read_only: true,
            })
            .map_err(|e| format!("--disk {disk}: {e}"))?;
    }

    let direct = args.wants_direct_entry();

    // Apply --load blobs (the PRG header supplies the address when @ADDR is omitted).
    for ld in &args.loads {
        let data = std::fs::read(&ld.file).map_err(|e| format!("read {}: {e}", ld.file.display()))?;
        let (addr, body): (u16, &[u8]) = match ld.addr {
            Some(a) => (a, &data[..]),
            None => {
                if data.len() < 2 {
                    return Err(format!(
                        "{}: too short for a PRG (2-byte load-address header); use FILE@ADDR",
                        ld.file.display()
                    ));
                }
                ((data[0] as u16) | ((data[1] as u16) << 8), &data[2..])
            }
        };
        // A load that overlaps the entry stub would clobber it (stub mode only —
        // direct-entry plants no stub).
        if !direct {
            let s = args.stub_addr as u32;
            let (l0, l1) = (addr as u32, addr as u32 + body.len() as u32);
            if l0 < s + 11 && s < l1 {
                eprintln!(
                    "warning: load ${:04x}..+{} overlaps the entry stub ${:04x}..+11 — move it with --stub-addr",
                    addr,
                    body.len(),
                    args.stub_addr
                );
            }
        }
        m.poke(addr, body);
    }

    // Inline hex loads (`--load-hex $ADDR=<hex>`): same target/semantics as --load,
    // from literal bytes (no temp file).
    for (addr, body) in &args.load_hex {
        m.poke(*addr, body);
    }

    let outcome = execute_sandbox(&mut m, args);

    if args.json {
        let out = json!({
            "ok": outcome.ok,
            // Spec 863 — the model the routine ran on (a seed's, if one was restored).
            "model": m.model().name,
            "stopReason": outcome.stop_reason,
            "pc": outcome.pc,
            "cycles": outcome.cycles,
            "steps": outcome.steps,
            "writtenSpan": outcome.written_span.map(|(lo, hi)| json!({ "lo": lo, "hi": hi })),
            // Compact write-map: the contiguous written runs (>$01ff), sorted. The
            // C64RE depack harvest slices `dest` OR the largest run from these.
            "writtenRuns": outcome
                .runs
                .iter()
                .map(|(lo, hi)| json!({ "lo": lo, "hi": hi }))
                .collect::<Vec<_>>(),
            // The same write-map without the addresses the routine stored to ONLY in I/O
            // space ($D000-$DFFF with I/O banked in): the RAM the routine wrote. An address
            // stored to both ways stays in. A reader that wants the RAM image takes these runs
            // and each harvest's `ramHex`.
            "ramWrittenRuns": outcome
                .ram_runs
                .iter()
                .map(|(lo, hi)| json!({ "lo": lo, "hi": hi }))
                .collect::<Vec<_>>(),
            // Registers at stop (TS SandboxRunResult.finalState).
            "finalRegs": {
                "a": outcome.final_a,
                "x": outcome.final_x,
                "y": outcome.final_y,
                "sp": outcome.final_sp,
                "p": outcome.final_p,
            },
            // Stream-hook progress (TS SandboxRunResult.streamPos) — bytes fed to
            // the --stream-hook PCs.
            "streamPos": outcome.stream_pos,
            // Back-compat: the FIRST harvest range as a single object.
            "harvest": {
                "addr": outcome.harvest_addr,
                "len": outcome.harvest.len(),
                "hex": hex(&outcome.harvest),
                "ioWritten": outcome.harvest_io.first().cloned().unwrap_or_default(),
                "ramHex": outcome.harvest_ram.first().and_then(|r| r.as_ref()).map(|b| hex(b)),
            },
            // ALL harvest ranges (--harvest repeatable).
            // `ioWritten`: [[lo,hi],..] runs inside the range whose bytes are what the
            // CPU stored into I/O space (not RAM); empty when none. `ramHex`: the same
            // range as RAM holds it, without that overlay — present only when `ioWritten`
            // is non-empty, null otherwise.
            "harvests": outcome
                .harvests
                .iter()
                .zip(&outcome.harvest_io)
                .zip(&outcome.harvest_ram)
                .map(|(((addr, bytes), io), ram)| {
                    json!({ "addr": addr, "len": bytes.len(), "hex": hex(bytes), "ioWritten": io,
                            "ramHex": ram.as_ref().map(|b| hex(b)) })
                })
                .collect::<Vec<_>>(),
        });
        serde_json::to_string(&out).map_err(|e| e.to_string())
    } else {
        let span = outcome
            .written_span
            .map(|(lo, hi)| format!(" writes=${lo:04x}..${hi:04x}"))
            .unwrap_or_default();
        let runs = if outcome.runs.is_empty() {
            String::new()
        } else {
            let parts: Vec<String> =
                outcome.runs.iter().map(|(lo, hi)| format!("${lo:04x}..${hi:04x}")).collect();
            format!(" runs=[{}]", parts.join(","))
        };
        // Show streamPos when stream-hooks were in play (either bytes fed or an
        // exhausted stop).
        let stream = if outcome.stream_pos > 0 || outcome.stop_reason == "stream_exhausted" {
            format!(" streamPos={}", outcome.stream_pos)
        } else {
            String::new()
        };
        // Show every harvest range when more than one was requested.
        let harvests = if outcome.harvests.len() > 1 {
            let parts: Vec<String> = outcome
                .harvests
                .iter()
                .map(|(addr, bytes)| format!("${:04x}..+{}={}", addr, bytes.len(), hex(bytes)))
                .collect();
            format!("  harvests=[{}]", parts.join(", "))
        } else {
            String::new()
        };
        let io_note = if outcome.harvest_io.iter().any(|r| !r.is_empty()) {
            let parts: Vec<String> = outcome
                .harvest_io
                .iter()
                .flatten()
                .map(|(lo, hi)| format!("${lo:04x}..${hi:04x}"))
                .collect();
            format!("  ioWritten=[{}] (CPU's I/O stores, not RAM)", parts.join(","))
        } else {
            String::new()
        };
        Ok(format!(
            "sandbox: stop={} pc=${:04x} cycles={} steps={} a=${:02x} x=${:02x} y=${:02x} sp=${:02x} p=${:02x}{span}{runs}{stream}  harvest ${:04x}..+{} = {}{harvests}{io_note}",
            outcome.stop_reason,
            outcome.pc,
            outcome.cycles,
            outcome.steps,
            outcome.final_a,
            outcome.final_x,
            outcome.final_y,
            outcome.final_sp,
            outcome.final_p,
            outcome.harvest_addr,
            outcome.harvest.len(),
            hex(&outcome.harvest)
        ))
    }
}

/// Set up the entry mechanism on an already-booted + loaded machine, run to the
/// sentinel/cap, and harvest. Split out of `run_sandbox` so the register/sentinel/
/// write-map behaviour is testable without file I/O.
fn execute_sandbox(m: &mut Machine, args: &SandboxArgs) -> SandboxOutcome {
    // Seed zero-page bytes (depacker src/dst pointers etc.).
    for (addr, val) in &args.zp {
        m.poke(*addr, &[*val]);
    }
    // $00/$01 are not RAM to the CPU: they are the 6510 port. A `--zp $00` / `--zp $01`
    // seed is the caller naming the port's direction / data, so it goes to the port —
    // and `--zp $01` wins over `--io`, which is only the default banking. Poking the
    // RAM byte alone left the port at `--io`: a routine seeded with $01=$35 ran at $34,
    // and its own `dec $01` went to $33 with the char ROM at $D000.
    let io = args.zp.iter().rev().find(|(a, _)| *a == 0x0001).map_or(args.io, |&(_, v)| v);
    if let Some(&(_, ddr)) = args.zp.iter().rev().find(|(a, _)| *a == 0x0000) {
        m.port_dir = ddr;
        m.ram[0x0000] = ddr;
    }

    let mut bp: HashSet<u16> = HashSet::new();
    let sentinel_landing: u16;

    if args.wants_direct_entry() {
        // ── DIRECT-ENTRY: TS-faithful (sandbox-runner.ts runSandbox). ────────────
        // Banking without a stub: poke the CPU port AND recompute the live PLA
        // memconfig (a raw poke of $01 alone would not update the memconfig; this
        // reproduces the stub's `sta $01` effect). The PLA sees the port through its
        // direction register (boot $2f unless `--zp $00` set it). --io $34 ⇒
        // loram=hiram=0 ⇒ RAM under $A000-$FFFF and $D000-$DFFF (all-RAM), matching
        // the TS flat-64K shadow.
        m.port_data = io;
        m.ram[0x0001] = io;
        m.memconfig = m.memconfig_table[m.pla_index()];

        // Seed the registers the depacker ENTRY observes (TS: cpu.pc/a/x/y/sp set
        // directly; setFlags only if initialFlags given ⇒ default P $22).
        m.c64_core.reg_a = args.reg_a.unwrap_or(0);
        m.c64_core.reg_x = args.reg_x.unwrap_or(0);
        m.c64_core.reg_y = args.reg_y.unwrap_or(0);
        m.c64_core.reg_sp = args.reg_sp.unwrap_or(0xfd);
        m.c64_core.set_status_composite(args.reg_p.unwrap_or(TS_DEFAULT_P));

        // Pre-stage the sentinel return on the stack EXACTLY like the TS runner
        // (sandbox-runner.ts:127-130): $01FE=$FD, $01FF=$FF ⇒ a top-level RTS pops
        // $FFFD, +1 → $FFFE = SENTINEL_PC (breakpointed below). The CPU never
        // executes $FFFE (the breakpoint fires at the boundary before it).
        m.ram[0x01fe] = 0xfd;
        m.ram[0x01ff] = 0xff;

        // PC = entry directly. The full run reads c64_core.reg_pc; set the legacy
        // core's too for consistency (Spec 788 §6 PC gotcha).
        m.c64_core.reg_pc = args.entry;
        m.cpu6510.reg_pc = args.entry;

        sentinel_landing = SENTINEL_PC;
    } else {
        // ── STUB (default, unchanged): sei; lda #io; sta $01; jsr entry; jmp self. ─
        // `entry`'s RTS returns to the jmp-self at stub+8 (jsr pushed it), which we
        // breakpoint. Banking ($01) is set by the real store inside the stub.
        let s = args.stub_addr;
        let ret = s.wrapping_add(8);
        let stub = [
            0x78, // sei
            0xa9, io, // lda #io
            0x85, 0x01, // sta $01
            0x20, (args.entry & 0xff) as u8, (args.entry >> 8) as u8, // jsr entry
            0x4c, (ret & 0xff) as u8, (ret >> 8) as u8, // jmp ret (self-loop)
        ];
        m.poke(s, &stub);

        // PC gotcha (Spec 788 §6): set BOTH cores' PC to the stub.
        m.c64_core.reg_pc = s;
        m.cpu6510.reg_pc = s;

        sentinel_landing = ret;
    }

    bp.insert(sentinel_landing); // routine finished (RTS'd back to the sentinel)
    if let Some(extra) = args.sentinel {
        bp.insert(extra);
    }
    // Stream-hook PCs also break at the boundary BEFORE execute — the same
    // "small set lookup per step" the breakpoint gate already performs
    // (run_for_full_capped_dbg checks the bp set per instruction). When one fires
    // we synthesise the get_byte return instead of running the routine there.
    let hook_pcs: HashSet<u16> = args.stream_hooks.iter().copied().collect();
    for &h in &hook_pcs {
        bp.insert(h);
    }

    let clk0 = m.c64_core.clk;
    let mut obs = SandboxObs::new(args.entry);

    // Drive the run loop, servicing stream-hooks between segments. The caps
    // (cyc_cap / instr_cap) are tracked cumulatively so many hook re-entries still
    // honour them. With no hooks this loop makes exactly one run call and the
    // behaviour is byte-identical to the pre-stream-hook single-call path.
    let mut cyc_remaining = args.cyc_cap;
    let mut instr_remaining = args.instr_cap;
    let mut prev_steps = 0u64;
    let mut stream_pos = 0usize;

    // Stop-reason vocab → the TS `StopReason` the C64RE depack harvest expects
    // (sandbox-runner.ts:138 / sandbox-depack-generic.ts:109):
    //   * RunStop::Breakpoint at the RTS-sentinel landing  → "sentinel_rts"
    //     (top-level RTS: stub `jmp self`, or direct-entry $FFFE).
    //   * RunStop::Breakpoint at any OTHER bp (--sentinel / explicit stop-PC)
    //                                                       → "stop_pc"
    //   * a stream-hook fire with no bytes left             → "stream_exhausted"
    //     (cpu6502.ts:157).
    //   * RunStop::CycleBudget (cycle cap) OR ::Completed (instruction cap) OR
    //     ::Observer                                        → "max_steps" (cap-out).
    let stop_reason: &'static str;
    let ok: bool;
    loop {
        let seg_clk0 = m.c64_core.clk;
        let stop = m.run_for_full_capped_dbg(
            cyc_remaining,
            instr_remaining,
            Some(&bp),
            None,
            None,
            &mut obs,
            |_, _, _, _, _, _, _| {},
        );
        cyc_remaining = cyc_remaining.saturating_sub(m.c64_core.clk.wrapping_sub(seg_clk0));
        instr_remaining = instr_remaining.saturating_sub(obs.steps - prev_steps);
        prev_steps = obs.steps;

        match stop {
            RunStop::Breakpoint(pc) if hook_pcs.contains(&pc) => {
                // Stream-hook fire — reproduce cpu6502.ts step() (lines 148-168):
                //   * bytes left → A = next stream byte, N/Z per A, C = 0
                //     ("byte OK"), then RTS; keep running.
                //   * exhausted  → A = 0, C = 0 (no N/Z update), then RTS; stop
                //     with `stream_exhausted`.
                // In BOTH branches an RTS that lands on the staged sentinel ends as
                // `sentinel_rts` (the TS `ret === 0xfffe` guard, lines 155/165).
                if stream_pos >= args.stream.len() {
                    m.c64_core.reg_a = 0;
                    m.c64_core.reg_p &= !0x01; // clear carry (P bit 0)
                    let ret = rts_pop(m);
                    m.c64_core.reg_pc = ret;
                    m.cpu6510.reg_pc = ret;
                    if ret == sentinel_landing {
                        stop_reason = "sentinel_rts";
                        ok = true;
                    } else {
                        stop_reason = "stream_exhausted";
                        ok = false;
                    }
                    break;
                }
                let b = args.stream[stream_pos];
                stream_pos += 1;
                m.c64_core.reg_a = b;
                m.c64_core.flag_n = b & 0x80; // setNZ: N = bit 7
                m.c64_core.flag_z = if b == 0 { 0 } else { 1 }; // setNZ: Z (0 iff set)
                m.c64_core.reg_p &= !0x01; // C = 0 ("byte OK")
                let ret = rts_pop(m);
                m.c64_core.reg_pc = ret;
                m.cpu6510.reg_pc = ret;
                if ret == sentinel_landing {
                    stop_reason = "sentinel_rts";
                    ok = true;
                    break;
                }
                // else: keep running from `ret` (next loop iteration).
            }
            RunStop::Breakpoint(pc) if pc == sentinel_landing => {
                stop_reason = "sentinel_rts";
                ok = true;
                break;
            }
            RunStop::Breakpoint(_) => {
                stop_reason = "stop_pc";
                ok = true;
                break;
            }
            RunStop::Device => {
                stop_reason = "device";
                ok = false;
                break;
            }
            RunStop::CycleBudget | RunStop::Completed | RunStop::Observer | RunStop::Coproc => {
                stop_reason = "max_steps";
                ok = false;
                break;
            }
        }
    }

    let cycles = m.c64_core.clk.wrapping_sub(clk0);
    let steps = obs.steps;
    let written_span = match (obs.write_lo, obs.write_hi) {
        (Some(lo), Some(hi)) => Some((lo, hi)),
        _ => None,
    };
    let runs = obs.runs();
    let ram_runs = obs.ram_runs();

    // Harvest every requested range: the raw RAM slice (banking ignored) with the
    // routine's I/O stores overlaid (`SandboxObs::harvest`). The first range is the
    // back-compat single `harvest`.
    let mut harvests: Vec<(u16, Vec<u8>)> = Vec::new();
    let mut harvest_io: Vec<Vec<(u16, u16)>> = Vec::new();
    let mut harvest_ram: Vec<Option<Vec<u8>>> = Vec::new();
    for &(addr, len) in &args.harvests {
        let (bytes, io) = obs.harvest(&m.ram[..], addr, len);
        let start = addr as usize;
        let end = (start + len).min(0x1_0000);
        harvest_ram.push(if io.is_empty() { None } else { Some(m.ram[start..end].to_vec()) });
        harvests.push((addr, bytes));
        harvest_io.push(io);
    }
    let (harvest_addr, harvest) = harvests.first().cloned().unwrap_or((0, Vec::new()));

    SandboxOutcome {
        ok,
        stop_reason,
        pc: m.c64_core.reg_pc,
        cycles,
        steps,
        written_span,
        runs,
        ram_runs,
        final_a: m.c64_core.reg_a,
        final_x: m.c64_core.reg_x,
        final_y: m.c64_core.reg_y,
        final_sp: m.c64_core.reg_sp,
        final_p: m.c64_core.status(),
        harvest_addr,
        harvest,
        harvests,
        harvest_io,
        harvest_ram,
        stream_pos,
    }
}

// ── Spec 805 — batch: one process start, N runs ───────────────────────────────
//
// WHY. `trx64cli` costs ~740 ms to start (measured 2026-08-11; ~650 ms of it is
// eager machine init, before argument parsing — a tiny binary from the same
// workspace starts in 86 ms). A caller with N payloads to depack paid that N
// times: one proof project ran 101 chunks through the C64RE bridge, which spawns
// a process per call, for ~75 seconds of pure startup and milliseconds of work.
//
// WHAT THIS IS NOT. It is not a scratch machine inside the daemon — that is two
// machines in one process, which doctrine forbids. The scratch instance stays
// exactly what Spec 787 defined; it simply serves more than one run before it is
// disposed. Each run still gets its own `Machine::new()` (see `run_sandbox`).
//
// ISOLATION. Each item runs on a FRESH THREAD. `Machine::new()` gives fresh
// chips, but the core carries one thread-local — the IEC bus status arrays,
// mirroring VICE's static arrays — which no machine constructor resets. A batch
// whose item N attaches a disk would otherwise see item N-1's device flags. A
// thread costs microseconds and resets it by construction, which is cheaper than
// a reset API that someone must remember to call.

/// One item of a `--batch` spec: the SAME string forms the single-run flags take,
/// so `run_sandbox_cli` does the parsing and batch semantics cannot drift from
/// single-run semantics.
fn batch_item_args(item: &serde_json::Value, index: usize) -> Result<Vec<String>, String> {
    // Returned as a flat "arg list" only for the error message; the real call
    // below reads the fields directly. Kept separate so a malformed item names
    // itself instead of failing anonymously.
    let obj = item
        .as_object()
        .ok_or_else(|| format!("runs[{index}]: expected an object"))?;
    Ok(obj.keys().cloned().collect())
}

fn str_field<'a>(item: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    item.get(key).and_then(|v| v.as_str())
}

fn str_list(item: &serde_json::Value, key: &str) -> Vec<String> {
    item.get(key)
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

/// Run every item of a batch spec in THIS process, one fresh machine each.
/// Returns a JSON object `{ "runs": [ { index, ok, result | error }, … ] }`.
/// A failing item is reported and does not abort the batch — a depack campaign
/// wants the 100 that worked plus the name of the one that did not.
/// `default_model` (the command line's `--model`) applies to every item that does not
/// name its own `model`.
pub fn run_sandbox_batch(rom_dir: &Path, spec_path: &str, default_model: Option<&str>) -> Result<String, String> {
    let text = std::fs::read_to_string(spec_path)
        .map_err(|e| format!("read --batch {spec_path}: {e}"))?;
    let spec: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("--batch {spec_path}: not JSON: {e}"))?;
    // Accept either a bare array or `{ "runs": [...] }`.
    let items = spec
        .get("runs")
        .and_then(|v| v.as_array())
        .or_else(|| spec.as_array())
        .ok_or_else(|| format!("--batch {spec_path}: expected an array, or an object with a `runs` array"))?
        .clone();
    if items.is_empty() {
        return Err(format!("--batch {spec_path}: no runs"));
    }

    let mut out: Vec<serde_json::Value> = Vec::with_capacity(items.len());
    for (index, item) in items.into_iter().enumerate() {
        if let Err(e) = batch_item_args(&item, index) {
            out.push(serde_json::json!({ "index": index, "ok": false, "error": e }));
            continue;
        }
        let rom_dir = rom_dir.to_path_buf();
        let default_model = default_model.map(String::from);
        // Fresh thread per item — see ISOLATION above.
        let handle = std::thread::Builder::new()
            .name(format!("sandbox-batch-{index}"))
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let entry = match str_field(&item, "entry") {
                    Some(s) => match parse_addr(s) {
                        Ok(a) => a,
                        Err(e) => return Err(format!("entry: {e}")),
                    },
                    None => return Err("entry is required".to_string()),
                };
                let sentinel = match str_field(&item, "sentinel") {
                    Some(s) => Some(parse_addr(s).map_err(|e| format!("sentinel: {e}"))?),
                    None => None,
                };
                let stub_addr = match str_field(&item, "stubAddr") {
                    Some(s) => Some(parse_addr(s).map_err(|e| format!("stubAddr: {e}"))?),
                    None => None,
                };
                run_sandbox_cli(
                    &rom_dir,
                    str_field(&item, "seed"),
                    str_field(&item, "cart"),
                    str_field(&item, "cartType"),
                    str_field(&item, "disk"),
                    &str_list(&item, "load"),
                    &str_list(&item, "loadHex"),
                    entry,
                    &str_list(&item, "harvest"),
                    &str_list(&item, "zp"),
                    sentinel,
                    str_field(&item, "io"),
                    stub_addr,
                    item.get("cycCap").and_then(|v| v.as_u64()),
                    item.get("instrCap").and_then(|v| v.as_u64()),
                    // Spec 815 — a batch item may claim its own machine.
                    item.get("turbo").and_then(|v| v.as_str()),
                    // Spec 863 — and its own model.
                    item.get("model").and_then(|v| v.as_str()).or(default_model.as_deref()),
                    item.get("directEntry").and_then(|v| v.as_bool()).unwrap_or(false),
                    str_field(&item, "regA"),
                    str_field(&item, "regX"),
                    str_field(&item, "regY"),
                    str_field(&item, "regSp"),
                    str_field(&item, "regP"),
                    str_field(&item, "stream"),
                    str_field(&item, "streamHex"),
                    &str_list(&item, "streamHook"),
                    true, // batch output is always JSON
                )
            })
            .map_err(|e| format!("runs[{index}]: spawn: {e}"))?;

        let joined = handle.join();
        match joined {
            Ok(Ok(json_text)) => {
                let value: serde_json::Value = serde_json::from_str(&json_text)
                    .unwrap_or_else(|_| serde_json::json!({ "raw": json_text }));
                out.push(serde_json::json!({ "index": index, "ok": true, "result": value }));
            }
            Ok(Err(e)) => out.push(serde_json::json!({ "index": index, "ok": false, "error": e })),
            // A panicking run is a defect, not a batch failure: name it and carry on,
            // so 100 good results are not lost to one bad routine.
            Err(_) => out.push(serde_json::json!({
                "index": index, "ok": false, "error": "run panicked"
            })),
        }
    }

    let ok = out.iter().filter(|r| r["ok"] == serde_json::json!(true)).count();
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "runs": out,
        "count": out.len(),
        "ok": ok,
        "failed": out.len() - ok,
    }))
    .unwrap_or_else(|e| format!("{{\"error\":\"serialize: {e}\"}}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BUG-056 — the write map used to start at $0200, so the zero page and the stack
    /// were invisible. A run that demonstrably executed `INC $011C` and `STY $2D` was
    /// reported as having stored nothing, and the only way to see the truth was to diff
    /// two images from a second process — which misses a store that writes a byte's
    /// existing value back.
    ///
    /// The observer is the whole mechanism, so it is what this pins: a write anywhere is
    /// a write, and the staged sentinel is not a write at all because the CPU never
    /// performs it.
    #[test]
    fn the_write_map_records_the_zero_page_and_the_stack() {
        let mut obs = SandboxObs::new(0x1000);
        // STY $2D — the working state a depacker keeps in the zero page.
        obs.on_bus(BusKind::Write, 0x002d, 0x11, 0x1000, 1, 0x00);
        // INC $011C — read-modify-write inside the stack page.
        obs.on_bus(BusKind::Write, 0x011c, 0x02, 0x1003, 2, 0x01);
        // And the one the old floor was actually built for: main RAM.
        obs.on_bus(BusKind::Write, 0x2000, 0xaa, 0x1006, 3, 0x00);

        assert!(obs.written[0x002d], "a zero-page store is a store");
        assert!(obs.written[0x011c], "a stack-page store is a store");
        assert!(obs.written[0x2000]);
        assert_eq!(obs.write_lo, Some(0x002d), "the span starts at the lowest real write");
        assert_eq!(obs.write_hi, Some(0x2000));
        assert_eq!(obs.runs(), vec![(0x002d, 0x002d), (0x011c, 0x011c), (0x2000, 0x2000)]);
    }

    /// The stub is not the routine. It executes `sta $01` to set banking and a `jsr`
    /// whose push lands on the stack, and neither is the routine's output — which is why
    /// the observer arms at `entry` instead of filtering by address. Before the floor
    /// came out this was hidden behind it; now it has to be true by construction.
    #[test]
    fn the_harness_stubs_own_writes_are_not_the_routines() {
        let mut obs = SandboxObs::new(0xc000);
        // The stub, running at $0800: sta $01, then the jsr's return-address push.
        obs.on_bus(BusKind::Write, 0x0001, 0x34, 0x0803, 1, 0x37);
        obs.on_bus(BusKind::Write, 0x01ff, 0x08, 0x0805, 2, 0x00);
        obs.on_bus(BusKind::Write, 0x01fe, 0x08, 0x0805, 3, 0x00);
        assert!(obs.runs().is_empty(), "nothing the stub does is the routine's output");

        // The routine starts: its own zero-page store counts from here on.
        obs.on_bus(BusKind::Write, 0x00fb, 0x01, 0xc000, 4, 0x00);
        // And its own deeper push does too — that IS the routine writing.
        obs.on_bus(BusKind::Write, 0x01fd, 0xc0, 0xc003, 5, 0x00);
        assert_eq!(obs.runs(), vec![(0x00fb, 0x00fb), (0x01fd, 0x01fd)]);
    }

    /// A read is not a write, and the 6502's dummy-write cycle is not the routine's
    /// output either — both would turn the map into noise if they landed in it.
    #[test]
    fn only_real_writes_are_recorded() {
        let mut obs = SandboxObs::new(0x1000);
        obs.on_bus(BusKind::Read, 0x00fb, 0x00, 0x1000, 1, 0x00);
        assert!(!obs.written[0x00fb], "a read must not appear in a write map");
        assert_eq!(obs.write_lo, None);
        assert!(obs.runs().is_empty());
    }

    #[test]
    fn parse_load_with_and_without_addr() {
        let a = parse_load("foo.bin@$2000").unwrap();
        assert_eq!(a.addr, Some(0x2000));
        let b = parse_load("game.prg").unwrap();
        assert_eq!(b.addr, None);
    }

    #[test]
    fn parse_harvest_dec_and_hex() {
        assert_eq!(parse_harvest("$4000:0x800").unwrap(), (0x4000, 0x800));
        assert_eq!(parse_harvest("c000:16").unwrap(), (0xc000, 16));
        assert!(parse_harvest("nope").is_err());
    }

    #[test]
    fn parse_zp_ok_and_bounds() {
        assert_eq!(parse_zp("$fb=$00").unwrap(), (0xfb, 0x00));
        assert_eq!(parse_zp("fd=40").unwrap(), (0xfd, 0x40));
        assert!(parse_zp("$1000=$00").is_err()); // not zero-page
        assert!(parse_zp("nope").is_err());
    }

    #[test]
    fn parse_byte_hex_and_decimal() {
        assert_eq!(parse_byte("$ff").unwrap(), 0xff);
        assert_eq!(parse_byte("0x37").unwrap(), 0x37);
        assert_eq!(parse_byte("16").unwrap(), 16);
        assert!(parse_byte("$1ff").is_err()); // > u8
        assert!(parse_byte("nope").is_err());
    }

    #[test]
    fn parse_hex_bytes_variants() {
        assert_eq!(parse_hex_bytes("a0b1c2").unwrap(), vec![0xa0, 0xb1, 0xc2]);
        assert_eq!(parse_hex_bytes("$a0 b1 0xc2").unwrap(), vec![0xa0, 0xb1, 0xc2]);
        assert_eq!(parse_hex_bytes("de,ad,be,ef").unwrap(), vec![0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(parse_hex_bytes("").unwrap(), Vec::<u8>::new());
        assert!(parse_hex_bytes("abc").is_err(), "odd nibble count");
        assert!(parse_hex_bytes("zz").is_err(), "not hex");
    }

    #[test]
    fn parse_load_hex_ok_and_err() {
        assert_eq!(parse_load_hex("$4000=a2ff8d").unwrap(), (0x4000, vec![0xa2, 0xff, 0x8d]));
        assert_eq!(parse_load_hex("c000=60").unwrap(), (0xc000, vec![0x60]));
        assert!(parse_load_hex("$4000=").is_err(), "empty byte list");
        assert!(parse_load_hex("nope").is_err(), "no '='");
    }

    #[test]
    fn contiguous_runs_splits_on_gaps() {
        // Two runs + a singleton, sorted.
        let addrs = [0x4000u16, 0xe000, 0xe001, 0xe002, 0xe004, 0xe005];
        assert_eq!(
            contiguous_runs(&addrs),
            vec![(0x4000, 0x4000), (0xe000, 0xe002), (0xe004, 0xe005)]
        );
        assert!(contiguous_runs(&[]).is_empty());
        assert_eq!(contiguous_runs(&[0xffff]), vec![(0xffff, 0xffff)]);
    }

    // ── Integration tests: run a hand-written routine on the real core. ──────────
    // These need the C64 ROMs (boot_from_dir). On this dev machine `default_rom_dir`
    // resolves the in-tree C64RE `resources/roms`; elsewhere the test soft-skips
    // (there is no CI — see MEMORY: no GitHub CI/CD).

    fn rom_dir_or_skip() -> Option<PathBuf> {
        let d = crate::default_rom_dir();
        if d.join("kernal-901227-03.bin").exists() {
            Some(d)
        } else {
            eprintln!("[skip] no C64 ROMs at {} — integration test skipped", d.display());
            None
        }
    }

    fn base_args(rom_dir: PathBuf) -> SandboxArgs {
        SandboxArgs {
            turbo: None,
            model: None,
            rom_dir,
            seed: None,
            cart: None,
            cart_type: None,
            disk: None,
            loads: Vec::new(),
            load_hex: Vec::new(),
            entry: 0xc000,
            harvests: Vec::new(),
            zp: Vec::new(),
            sentinel: None,
            io: DEFAULT_IO,
            stub_addr: DEFAULT_STUB_ADDR,
            cyc_cap: 10_000_000,
            instr_cap: 1_000_000,
            direct_entry: false,
            reg_a: None,
            reg_x: None,
            reg_y: None,
            reg_sp: None,
            reg_p: None,
            stream: Vec::new(),
            stream_hooks: Vec::new(),
            json: false,
        }
    }

    fn booted(rom_dir: &Path) -> Machine {
        let mut m = Machine::new();
        m.boot_from_dir(rom_dir).expect("boot ROMs");
        m
    }

    /// Direct-entry seeds A/X/Y/SP/P so the depacker ENTRY observes them, and an
    /// explicit --sentinel hit maps to the TS "stop_pc" vocab. The routine copies
    /// each seeded register to RAM at entry (before touching the stack), then JMPs
    /// to a stop label.
    #[test]
    fn direct_entry_seeds_all_regs_observed_at_entry() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let mut m = booted(&rom_dir);
        // c000: STA $4000  (entry A)
        // c003: STX $4001  (entry X)
        // c006: STY $4002  (entry Y)
        // c009: PHP        (entry P → stack)
        // c00a: PLA        (P → A)
        // c00b: STA $4003  (entry P)
        // c00e: TSX        (X = SP)
        // c00f: STX $4005  (entry SP)
        // c012: JMP $c015  (to stop label)
        // c015: NOP        (--sentinel breakpoints here)
        let routine = [
            0x8d, 0x00, 0x40, // STA $4000
            0x8e, 0x01, 0x40, // STX $4001
            0x8c, 0x02, 0x40, // STY $4002
            0x08, // PHP
            0x68, // PLA
            0x8d, 0x03, 0x40, // STA $4003
            0xba, // TSX
            0x8e, 0x05, 0x40, // STX $4005
            0x4c, 0x15, 0xc0, // JMP $c015
            0xea, // NOP (stop)
        ];
        m.poke(0xc000, &routine);

        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.io = 0x34; // all-RAM
        args.reg_a = Some(0x11);
        args.reg_x = Some(0x22);
        args.reg_y = Some(0x33);
        args.reg_sp = Some(0x80);
        args.reg_p = Some(0x25); // I set ⇒ IRQ-safe; unused+I+C = $25
        args.sentinel = Some(0xc015);
        args.harvests = vec![(0x4000, 6)];

        let out = execute_sandbox(&mut m, &args);
        assert_eq!(out.stop_reason, "stop_pc", "explicit --sentinel ⇒ stop_pc");
        assert!(out.ok);
        // Harvest $4000..$4005 = [A, X, Y, P, <untouched>, SP].
        assert_eq!(out.harvest[0], 0x11, "entry A");
        assert_eq!(out.harvest[1], 0x22, "entry X");
        assert_eq!(out.harvest[2], 0x33, "entry Y");
        // PHP forces the B bit (0x10) set in the pushed copy — mask it to compare
        // against the seeded P ($25).
        assert_eq!(out.harvest[3] & 0xef, 0x25, "entry P (B bit from PHP masked)");
        assert_eq!(out.harvest[5], 0x80, "entry SP");
    }

    /// A `--zp $01` seed is the CPU port, not RAM: it overrides `--io`, in both entry
    /// modes. The routine lowers the port by one and reads $D1C2 — RAM ($10) at $34,
    /// the char ROM at $33. Seeded $35 must end at $34 and read RAM.
    #[test]
    fn zp_seed_of_01_sets_the_cpu_port() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        for direct in [true, false] {
            let mut m = booted(&rom_dir);
            // c000: DEC $01 / LDA $01 / STA $4001 / LDA $D1C2 / STA $4000 / RTS
            m.poke(0xc000, &[0xc6, 0x01, 0xa5, 0x01, 0x8d, 0x01, 0x40, 0xad, 0xc2, 0xd1, 0x8d, 0x00, 0x40, 0x60]);
            m.poke(0xd1c2, &[0x10]);
            let mut args = base_args(rom_dir.clone());
            args.entry = 0xc000;
            args.direct_entry = direct;
            args.io = 0x34;
            args.zp = vec![(0x0001, 0x35)];
            args.harvests = vec![(0x4000, 2)];
            let out = execute_sandbox(&mut m, &args);
            assert!(out.ok, "direct={direct}");
            assert_eq!(out.harvest[1], 0x34, "port after DEC from the seeded $35 (direct={direct})");
            assert_eq!(out.harvest[0], 0x10, "$D1C2 is RAM at $34 (direct={direct})");
        }
    }

    /// `--zp $00` sets the port's direction register: with bit 0 an input, the PLA
    /// sees LORAM pulled high whatever the data bit says — $34 acts as $35, so $D020
    /// reads the VIC (upper nibble $F) instead of the RAM byte beneath.
    #[test]
    fn zp_seed_of_00_sets_the_port_direction() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let mut m = booted(&rom_dir);
        // c000: LDA $D020 / STA $4000 / RTS
        m.poke(0xc000, &[0xad, 0x20, 0xd0, 0x8d, 0x00, 0x40, 0x60]);
        m.poke(0xd020, &[0x00]);
        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.direct_entry = true;
        args.io = 0x34;
        args.zp = vec![(0x0000, 0x2e)];
        args.harvests = vec![(0x4000, 1)];
        let out = execute_sandbox(&mut m, &args);
        assert!(out.ok);
        assert_eq!(m.port_dir, 0x2e);
        assert_eq!(out.harvest[0] & 0xf0, 0xf0, "$D020 is the VIC, not RAM");
    }

    /// All-RAM ($34) depack: a routine writing to $E000 (under the KERNAL window) is
    /// harvestable, the write-map carries the contiguous runs + writtenSpan, the
    /// final registers are reported, and a top-level RTS maps to "sentinel_rts".
    #[test]
    fn direct_entry_all_ram_harvest_and_write_map() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let mut m = booted(&rom_dir);
        // c000: SEI
        // c001: LDX #$00
        // c003: TXA            (A = X)
        // c004: STA $e000,X    (dest run 1: $e000..$e00f = 00..0f)
        // c007: INX
        // c008: CPX #$10
        // c00a: BNE $c003
        // c00c: LDA #$aa
        // c00e: STA $4000      (dest run 2: single byte)
        // c011: RTS            (top-level ⇒ sentinel_rts)
        let routine = [
            0x78, // SEI
            0xa2, 0x00, // LDX #$00
            0x8a, // TXA
            0x9d, 0x00, 0xe0, // STA $e000,X
            0xe8, // INX
            0xe0, 0x10, // CPX #$10
            0xd0, 0xf7, // BNE $c003
            0xa9, 0xaa, // LDA #$aa
            0x8d, 0x00, 0x40, // STA $4000
            0x60, // RTS
        ];
        m.poke(0xc000, &routine);

        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.io = 0x34; // all-RAM: $E000 is RAM, so the STA lands + is harvestable
        args.direct_entry = true; // no reg seeds; use TS defaults (A/X/Y=0, SP=$fd)
        args.harvests = vec![(0xe000, 16)];

        let out = execute_sandbox(&mut m, &args);
        assert_eq!(out.stop_reason, "sentinel_rts");
        assert!(out.ok);
        // Harvest under all-RAM: the 16 dest bytes as written.
        let expected: Vec<u8> = (0u8..16).collect();
        assert_eq!(out.harvest, expected, "$E000 dest harvestable under all-RAM");
        // Write-map: two contiguous runs, sorted.
        assert_eq!(out.runs, vec![(0x4000, 0x4000), (0xe000, 0xe00f)]);
        // writtenSpan = (min written addr, max written addr) = ($4000, $e00f).
        assert_eq!(out.written_span, Some((0x4000, 0xe00f)));
        // Final registers at stop.
        assert_eq!(out.final_a, 0xaa, "final A");
        assert_eq!(out.final_x, 0x10, "final X");
        assert_eq!(out.final_sp, 0xff, "SP after RTS popped the 2-byte sentinel");
    }

    /// Run a routine that stores into I/O space and return the outcome. `io` is the
    /// `$01` seed; the routine stores `$0E`->$D020/$D021/$D018, `$0E`->$D800 and `$F5`->$D801,
    /// then `$77`->$D400 (never harvested) and `$99`->$D000 under RAM.
    fn io_store_run(rom_dir: PathBuf, io: u8, harvests: Vec<(u16, usize)>) -> SandboxOutcome {
        let mut m = booted(&rom_dir);
        let routine = [
            0xa9, 0x0e, // LDA #$0e
            0x8d, 0x20, 0xd0, // STA $d020
            0x8d, 0x21, 0xd0, // STA $d021
            0x8d, 0x18, 0xd0, // STA $d018
            0x8d, 0x00, 0xd8, // STA $d800
            0xa9, 0xf5, // LDA #$f5
            0x8d, 0x01, 0xd8, // STA $d801
            0xa9, 0x77, // LDA #$77
            0x8d, 0x00, 0xd4, // STA $d400
            0x60, // RTS
        ];
        m.poke(0xc000, &routine);
        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.zp = vec![(0x0001, io)];
        args.direct_entry = true;
        args.harvests = harvests;
        execute_sandbox(&mut m, &args)
    }

    #[test]
    fn io_stores_are_harvested_as_the_cpu_wrote_them() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let out = io_store_run(rom_dir, 0x37, vec![(0xd018, 1), (0xd020, 2), (0xd800, 2)]);
        assert_eq!(out.stop_reason, "sentinel_rts");
        assert_eq!(out.harvests[0].1, vec![0x0e], "$D018");
        assert_eq!(out.harvests[1].1, vec![0x0e, 0x0e], "$D020/$D021");
        assert_eq!(out.harvests[2].1, vec![0x0e, 0x05], "$D800 and the low nibble of $D801");
        assert_eq!(out.harvest_io[0], vec![(0xd018, 0xd018)]);
        assert_eq!(out.harvest_io[1], vec![(0xd020, 0xd021)]);
        assert_eq!(out.harvest_io[2], vec![(0xd800, 0xd801)]);
        assert!(out.runs.contains(&(0xd800, 0xd801)), "writtenRuns still names them");
    }

    #[test]
    fn io_off_stores_come_from_ram_with_no_overlay() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let out = io_store_run(rom_dir, 0x34, vec![(0xd018, 1), (0xd020, 2), (0xd800, 2)]);
        assert_eq!(out.harvests[0].1, vec![0x0e]);
        assert_eq!(out.harvests[1].1, vec![0x0e, 0x0e]);
        assert_eq!(out.harvests[2].1, vec![0x0e, 0xf5], "RAM keeps the full byte");
        assert!(out.harvest_io.iter().all(|r| r.is_empty()));
    }

    #[test]
    fn an_io_store_outside_every_range_changes_no_harvest() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let mut m = booted(&rom_dir);
        // $D400 is stored ($77) under $01=$37 but lies in no range; neighbours stay raw RAM.
        let before_a = m.ram[0xd3fe..0xd402].to_vec();
        let before_b = m.ram[0xd402..0xd404].to_vec();
        m.poke(0xc000, &[0xa9, 0x77, 0x8d, 0x00, 0xd4, 0x60]);
        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.zp = vec![(0x0001, 0x37)];
        args.direct_entry = true;
        args.harvests = vec![(0xd3fe, 2), (0xd401, 1), (0xd402, 2)];
        let out = execute_sandbox(&mut m, &args);
        assert_eq!(out.harvests[0].1, before_a[..2].to_vec());
        assert_eq!(out.harvests[1].1, before_a[3..].to_vec());
        assert_eq!(out.harvests[2].1, before_b);
        assert!(out.harvest_io.iter().all(|r| r.is_empty()));
        assert!(out.runs.contains(&(0xd400, 0xd400)), "the store is still in writtenRuns");
    }

    #[test]
    fn a_range_over_all_of_io_space_keeps_raw_ram_for_the_rest() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let mut m = booted(&rom_dir);
        m.ram[0xd021] = 0x00;
        m.ram[0xd020] = 0x06; // RAM under I/O that the routine then hides behind an I/O store
        m.ram[0xd019] = 0xab; // RAM under I/O, never stored to in I/O
        m.ram[0xd802] = 0xcd;
        let routine = [
            0xa9, 0x0e, 0x8d, 0x20, 0xd0, // LDA #$0e / STA $d020
            0xa9, 0xf5, 0x8d, 0x01, 0xd8, // LDA #$f5 / STA $d801
            0x60,
        ];
        m.poke(0xc000, &routine);
        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.zp = vec![(0x0001, 0x37)];
        args.direct_entry = true;
        args.harvests = vec![(0xd000, 0x1000)];
        let out = execute_sandbox(&mut m, &args);
        let h = &out.harvests[0].1;
        assert_eq!(h.len(), 0x1000);
        assert_eq!(h[0x020], 0x0e);
        assert_eq!(h[0x801], 0x05);
        assert_eq!(h[0x019], 0xab, "RAM under I/O keeps its raw byte");
        assert_eq!(h[0x802], 0xcd);
        assert_eq!(out.harvest_io[0], vec![(0xd020, 0xd020), (0xd801, 0xd801)]);
        assert!(
            !out.ram_runs.iter().any(|&(lo, hi)| lo <= 0xd020 && 0xd020 <= hi),
            "an address stored to only in I/O is not a RAM run"
        );
        // The un-overlaid RAM image is carried alongside: RAM under the I/O stores is intact.
        let ram = out.harvest_ram[0].as_ref().expect("ioWritten non-empty => raw RAM carried");
        assert_eq!(ram[0x020], 0x06, "RAM under $D020 is what RAM held, not the I/O store");
        assert_eq!(ram[0x801], 0x00, "RAM under $D801 is untouched by the I/O store");
        assert_eq!(ram[0x019], 0xab);
    }

    /// A store to RAM with I/O banked out, then an I/O store to the same address: the RAM
    /// image keeps the RAM value, the address is in `ramWrittenRuns`, and the harvest
    /// overlay still shows the I/O value.
    #[test]
    fn ram_store_then_io_store_keeps_the_ram_byte_in_the_ram_image() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let mut m = booted(&rom_dir);
        let routine = [
            0xa9, 0x34, 0x85, 0x01, // LDA #$34 / STA $01   (all RAM)
            0xa9, 0x06, 0x8d, 0x20, 0xd0, // LDA #$06 / STA $d020 (RAM)
            0xa9, 0x37, 0x85, 0x01, // LDA #$37 / STA $01   (I/O in)
            0xa9, 0x0e, 0x8d, 0x20, 0xd0, // LDA #$0e / STA $d020 (I/O)
            0x8d, 0x21, 0xd0, // STA $d021 (I/O only)
            0x60,
        ];
        m.poke(0xc000, &routine);
        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.zp = vec![(0x0001, 0x37)];
        args.direct_entry = true;
        args.harvests = vec![(0xd000, 0x1000)];
        let out = execute_sandbox(&mut m, &args);
        assert_eq!(out.harvests[0].1[0x020], 0x0e, "the overlay shows the CPU's I/O store");
        let ram = out.harvest_ram[0].as_ref().expect("raw RAM carried");
        assert_eq!(ram[0x020], 0x06, "the RAM image keeps the value stored to RAM");
        let in_ram = |a: u16| out.ram_runs.iter().any(|&(lo, hi)| lo <= a && a <= hi);
        assert!(in_ram(0xd020), "$D020 was stored to in RAM too");
        assert!(!in_ram(0xd021), "$D021 was only ever stored to in I/O");
        assert!(out.runs.iter().any(|&(lo, hi)| lo <= 0xd021 && 0xd021 <= hi), "writtenRuns is unchanged");
    }

    /// A store to CIA2 that changes the port-A output also reports the `$DD00` re-push as
    /// a bus write at the same cycle. Neither lands in RAM, so `$DD00` and `$DD02` stay
    /// out of `ramWrittenRuns`.
    #[test]
    fn cia2_port_repush_is_not_a_ram_store() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let mut m = booted(&rom_dir);
        let routine = [
            0xa9, 0x94, 0x8d, 0x00, 0xdd, // LDA #$94 / STA $dd00 (VIC bank change)
            0xa9, 0x3c, 0x8d, 0x02, 0xdd, // LDA #$3c / STA $dd02 (DDR change)
            0x60,
        ];
        m.poke(0xc000, &routine);
        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.zp = vec![(0x0001, 0x37)];
        args.direct_entry = true;
        let out = execute_sandbox(&mut m, &args);
        let in_ram = |a: u16| out.ram_runs.iter().any(|&(lo, hi)| lo <= a && a <= hi);
        assert!(!in_ram(0xdd00), "the port-A re-push is not a RAM store");
        assert!(!in_ram(0xdd02), "a DDR store in I/O is not a RAM store");
        assert!(out.runs.iter().any(|&(lo, hi)| lo <= 0xdd00 && 0xdd00 <= hi), "writtenRuns is unchanged");
    }

    /// The DEFAULT stub path is unchanged: no direct-entry/regs ⇒ `jsr entry` stub,
    /// entry RTS lands on the jmp-self and maps to "sentinel_rts", harvest works.
    #[test]
    fn stub_path_default_unchanged() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let mut m = booted(&rom_dir);
        // A routine reached via `jsr entry`: fill $4000..$4003 with $ee, then RTS.
        // c000: LDX #$00
        // c002: LDA #$ee
        // c004: STA $4000,X
        // c007: INX
        // c008: CPX #$04
        // c00a: BNE $c004
        // c00c: RTS
        let routine = [
            0xa2, 0x00, // LDX #$00
            0xa9, 0xee, // LDA #$ee
            0x9d, 0x00, 0x40, // STA $4000,X
            0xe8, // INX
            0xe0, 0x04, // CPX #$04
            0xd0, 0xf8, // BNE $c004
            0x60, // RTS
        ];
        m.poke(0xc000, &routine);

        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.io = 0x34;
        // direct_entry stays false, no reg seeds ⇒ stub path.
        args.harvests = vec![(0x4000, 4)];

        assert!(!args.wants_direct_entry(), "must take the stub path");
        let out = execute_sandbox(&mut m, &args);
        assert_eq!(out.stop_reason, "sentinel_rts", "jsr/rts ⇒ jmp-self bp");
        assert!(out.ok);
        assert_eq!(out.harvest, vec![0xee; 4]);
        assert_eq!(out.runs, vec![(0x4000, 0x4003)]);
    }

    /// The routine that JSRs a hooked get_byte PC N times, storing each returned A
    /// to $4000+i. The `--stream-hook` mechanism (ported from cpu6502.ts step()
    /// hook + sandbox-runner.ts streamHookPcs) feeds `--stream-hex` bytes: the
    /// harvested bytes == the stream input, streamPos advances by N, and multi-range
    /// `--harvest` returns each slice.
    #[test]
    fn stream_hook_feeds_bytes_and_advances_stream_pos() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let mut m = booted(&rom_dir);
        // get_byte is at $c100 — it is HOOKED, so its body is never executed; the
        // hook synthesises A = next stream byte + RTS. We still poke a real RTS
        // there so a fresh-RAM/no-hook run would at least not JAM (defensive).
        // c000: LDX #$00        A2 00
        // c002: JSR $c100       20 00 C1   ; get_byte (hooked)
        // c005: STA $4000,X     9D 00 40
        // c008: INX             E8
        // c009: CPX #$04        E0 04
        // c00b: BNE $c002       D0 F5
        // c00d: RTS             60          ; top-level ⇒ sentinel_rts
        let routine = [
            0xa2, 0x00, // LDX #$00
            0x20, 0x00, 0xc1, // JSR $c100
            0x9d, 0x00, 0x40, // STA $4000,X
            0xe8, // INX
            0xe0, 0x04, // CPX #$04
            0xd0, 0xf5, // BNE $c002
            0x60, // RTS
        ];
        m.poke(0xc000, &routine);
        m.poke(0xc100, &[0x60]); // RTS body (never reached — hooked)

        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.io = 0x34;
        args.direct_entry = true;
        args.stream_hooks = vec![0xc100];
        args.stream = vec![0x11, 0x22, 0x33, 0x44];
        // Two harvest ranges: the whole run + a sub-slice (multi-range --harvest).
        args.harvests = vec![(0x4000, 4), (0x4002, 2)];

        let out = execute_sandbox(&mut m, &args);
        assert_eq!(out.stop_reason, "sentinel_rts", "top-level RTS after the loop");
        assert!(out.ok);
        // Harvested bytes == the --stream input, in order.
        assert_eq!(out.harvest, vec![0x11, 0x22, 0x33, 0x44], "stored stream bytes");
        // streamPos advanced by the 4 fed bytes.
        assert_eq!(out.stream_pos, 4, "streamPos == bytes consumed");
        // Multi-range harvest: both slices returned.
        assert_eq!(out.harvests.len(), 2);
        assert_eq!(out.harvests[0], (0x4000, vec![0x11, 0x22, 0x33, 0x44]));
        assert_eq!(out.harvests[1], (0x4002, vec![0x33, 0x44]));
        // Final A = last byte fed (get_byte set A, STA didn't change it).
        assert_eq!(out.final_a, 0x44, "A holds the last streamed byte");
    }

    /// When a stream-hook fires with no bytes left, the run stops with
    /// `stream_exhausted` (cpu6502.ts:157). Feed fewer bytes than get_byte calls.
    #[test]
    fn stream_hook_exhausted_stops() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let mut m = booted(&rom_dir);
        // Same 4-iteration loop, but only 2 stream bytes → the 3rd get_byte
        // exhausts the stream.
        let routine = [
            0xa2, 0x00, // LDX #$00
            0x20, 0x00, 0xc1, // JSR $c100 (hooked)
            0x9d, 0x00, 0x40, // STA $4000,X
            0xe8, // INX
            0xe0, 0x04, // CPX #$04
            0xd0, 0xf5, // BNE $c002
            0x60, // RTS
        ];
        m.poke(0xc000, &routine);
        m.poke(0xc100, &[0x60]);

        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.io = 0x34;
        args.direct_entry = true;
        args.stream_hooks = vec![0xc100];
        args.stream = vec![0xaa, 0xbb]; // only 2 bytes for 4 calls
        args.harvests = vec![(0x4000, 4)];

        let out = execute_sandbox(&mut m, &args);
        assert_eq!(out.stop_reason, "stream_exhausted", "3rd get_byte has no byte");
        assert!(!out.ok);
        assert_eq!(out.stream_pos, 2, "only the 2 available bytes were consumed");
        // The two available bytes were stored before exhaustion; the 3rd store
        // never ran (the hook stopped at the RTS boundary).
        assert_eq!(out.harvest[0], 0xaa);
        assert_eq!(out.harvest[1], 0xbb);
    }

    /// `--load-hex` inline load applies bytes exactly like `--load` (via run_sandbox,
    /// the full file-I/O path), and multi-range `--harvest` shows in the JSON.
    #[test]
    fn load_hex_inline_and_multi_harvest_json() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        // Routine loaded ONLY via --load-hex (no --load file): fill $4000..$4003
        // with $cc, then RTS.
        // c000: LDX #$00 / LDA #$cc / STA $4000,X / INX / CPX #$04 / BNE / RTS
        let mut args = base_args(rom_dir);
        args.entry = 0xc000;
        args.io = 0x34;
        args.direct_entry = true;
        args.load_hex = vec![(
            0xc000,
            vec![0xa2, 0x00, 0xa9, 0xcc, 0x9d, 0x00, 0x40, 0xe8, 0xe0, 0x04, 0xd0, 0xf8, 0x60],
        )];
        args.harvests = vec![(0x4000, 2), (0x4002, 2)];
        args.json = true;

        let out = run_sandbox(&args).expect("run_sandbox");
        let v: serde_json::Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v["stopReason"], "sentinel_rts");
        assert_eq!(v["streamPos"], 0, "no stream hooks used");
        // Back-compat single harvest = first range.
        assert_eq!(v["harvest"]["hex"], "cccc");
        // All ranges present.
        let harvests = v["harvests"].as_array().expect("harvests array");
        assert_eq!(harvests.len(), 2);
        assert_eq!(harvests[0]["addr"], 0x4000);
        assert_eq!(harvests[0]["hex"], "cccc");
        assert_eq!(harvests[1]["addr"], 0x4002);
        assert_eq!(harvests[1]["hex"], "cccc");
    }

    /// Spec 863 — a batch item runs on its own model, the command line's `--model` is the
    /// default for the rest, and a row that cannot run is that item's error, by name.
    #[test]
    fn a_batch_item_runs_on_its_own_model() {
        let Some(rom_dir) = rom_dir_or_skip() else { return };
        let dir = std::env::temp_dir().join(format!("trx64-863-sbx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let spec = dir.join("batch.json");
        let item = |model: Option<&str>| {
            let mut v = serde_json::json!({ "entry": "$c000", "directEntry": true, "io": "$34",
                "loadHex": ["$c000=60"], "harvest": ["$c000:1"] });
            if let Some(m) = model {
                v["model"] = serde_json::json!(m);
            }
            v
        };
        let runs = serde_json::json!({ "runs": [item(None), item(Some("ntsc")), item(Some("c64-old-pal"))] });
        std::fs::write(&spec, runs.to_string()).unwrap();
        let out = run_sandbox_batch(&rom_dir, spec.to_str().unwrap(), Some("c64-paln")).expect("batch");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["runs"][0]["result"]["model"], "c64-paln", "the command line's model");
        assert_eq!(v["runs"][1]["result"]["model"], "c64-ntsc", "the item's own");
        assert_eq!(v["runs"][2]["ok"], false);
        assert!(v["runs"][2]["error"].as_str().unwrap().contains("KERNAL rev2"), "{}", v["runs"][2]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
