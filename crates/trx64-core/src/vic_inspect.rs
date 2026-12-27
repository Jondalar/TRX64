//! vic_inspect.rs — Spec 710/721: checkpoint-bound VIC inspect resolver + asset
//! origin join.
//!
//! 1:1 PORT of the c64re TS engine:
//!   C64ReverseEngineeringMCP/src/runtime/headless/inspect/
//!     vic-inspect.ts        (buildVicInspectSnapshot / resolveNodeAt /
//!                            spriteBoundsAtVisible / resolveVisibleNodeAt /
//!                            resolveVisibleRegion / resolveRegion /
//!                            assembleInspectEvidence + geometry consts)
//!     vic-inspect-types.ts  (MemoryRef / VisualNode / VicInspectSnapshot /
//!                            VicFrameProvenance / FrozenInspectEvidence)
//!     asset-extract.ts      (extractAssetCandidates — sprite/charset/bitmap)
//!     asset-join.ts         (matchVisualNodeToAsset / hashRamRange / dataRefOf)
//!     asset-join-knowledge.ts (assetJoinToKnowledge)
//!     asset-origin.ts       (resolveVisualOrigin)
//!
//! PURE over a frozen RuntimeCheckpoint `serde_json::Value` (the ring's stored
//! payload tree, ADR-077/078). NEVER advances execution — it only reads the
//! checkpoint state (regs, RAM, color RAM, sprites). The literal `viciisc`
//! checkpoint is the visual authority; the `VicIIVice` model is NOT consulted
//! (Spec 710 §2.1). The TS reads typed `RuntimeCheckpoint` fields; here we read
//! the SAME fields off the JSON tree the checkpoint ring stores
//! (`cp.vic.regs[i]`, `cp.ram[addr]`, `cp.vic.color_ram[idx]`, `cp.cia2.c_cia[0]`).
//!
//! Coordinates: `resolveNodeAt`/`resolveRegion` are C64 DISPLAY-area pixels
//! (x in [0,320), y in [0,200)). The `vic/inspect/at|region|origin|promote`
//! WS methods send VISIBLE-frame coords (the 384x272 PAL window); the
//! `resolveVisible*` entry points own the border-aware conversion.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::kawari::inspect::{KawariFrozen, CANVAS_SCALE, HIRES_W};

// ── checkpoint field accessors (vic-inspect.ts:20-22, :60) ──────────────────────

/// vic-inspect.ts:20 — `reg(cp, i) = (cp.vic.regs[i] ?? 0) & 0xff`.
fn reg(cp: &Value, i: usize) -> i64 {
    cp.get("vic")
        .and_then(|v| v.get("regs"))
        .and_then(|r| r.get(i))
        .and_then(|n| n.as_i64())
        .unwrap_or(0)
        & 0xff
}

/// vic-inspect.ts:22 — `colorRam(cp, idx) = (cp.vic.color_ram[idx] ?? 0) & 0x0f`.
fn color_ram(cp: &Value, idx: usize) -> i64 {
    cp.get("vic")
        .and_then(|v| v.get("color_ram"))
        .and_then(|r| r.get(idx))
        .and_then(|n| n.as_i64())
        .unwrap_or(0)
        & 0x0f
}

/// The decoded RAM blob (the `{ $ta }` Uint8Array). Decoded once per resolve; the
/// TS holds `cp.ram` as a live Uint8Array. None when the checkpoint has no RAM.
pub fn decode_ram(cp: &Value) -> Option<Vec<u8>> {
    cp.get("ram").and_then(crate::native_snapshot::ta_u8_decode)
}

/// vic-inspect.ts:21 — `ram(cp, addr) = (cp.ram[addr & 0xffff] ?? 0) & 0xff`.
fn ram_at(ram: &[u8], addr: i64) -> i64 {
    (ram.get((addr as usize) & 0xffff).copied().unwrap_or(0)) as i64 & 0xff
}

/// Spec 843 D2 — the run of bytes a multi-byte ref names, read from the frozen RAM.
///
/// A charset ref may point into the char ROM shadow ($1000/$9000 as the VIC sees it),
/// which is not in this RAM image — there the run is left absent rather than filled
/// with whatever RAM happens to hold underneath, because a plausible wrong swatch is
/// worse than none.
fn byte_run(ram: &[u8], addr: i64, len: i64, from_rom_shadow: bool) -> Option<Vec<u8>> {
    if from_rom_shadow {
        return None;
    }
    Some((0..len).map(|i| ram_at(ram, addr + i) as u8).collect())
}


/// vic-inspect.ts:60 — `bankBaseOf`. The TS read the PRA latch alone; that is
/// wrong for the same reason `Machine::vic_bank_base` was (`core/ciacore.c:810`):
/// the byte on port A is `PRA | ~DDRA`, so a bank bit configured as an INPUT
/// contributes 1 (the pin floats high), not whatever the latch happens to hold.
fn bank_base_of(cp: &Value) -> i64 {
    let reg = |i: usize| {
        cp.get("cia2")
            .and_then(|v| v.get("c_cia"))
            .and_then(|a| a.get(i))
            .and_then(|n| n.as_i64())
            .unwrap_or(0)
    };
    let pra = reg(0) as u8;
    let ddra = reg(2) as u8;
    (3 - ((pra | !ddra) as i64 & 0x03)) * 0x4000
}

// ── types (vic-inspect-types.ts) ────────────────────────────────────────────────

/// vic-inspect-types.ts:37-42 — `VicInspectMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VicInspectMode {
    StandardText,
    MulticolorText,
    ExtendedBgText,
    HiresBitmap,
    MulticolorBitmap,
    /// Spec 927 — a picture Kawari draws (`KawariRegs::mode_name`): a hires mode or the
    /// enhanced multicolour chars.
    Kawari(&'static str),
}

impl VicInspectMode {
    fn as_str(self) -> &'static str {
        match self {
            VicInspectMode::StandardText => "standard_text",
            VicInspectMode::MulticolorText => "multicolor_text",
            VicInspectMode::ExtendedBgText => "extended_bg_text",
            VicInspectMode::HiresBitmap => "hires_bitmap",
            VicInspectMode::MulticolorBitmap => "multicolor_bitmap",
            VicInspectMode::Kawari(name) => name,
        }
    }
    fn is_bitmap(self) -> bool {
        matches!(self, VicInspectMode::HiresBitmap | VicInspectMode::MulticolorBitmap)
    }
}

/// vic-inspect-types.ts:16-35 — `MemoryRef`. `value`/`bank`/`note` optional.
#[derive(Debug, Clone)]
pub struct MemoryRef {
    pub kind: &'static str,
    pub addr: i64,
    pub length: i64,
    pub value: Option<i64>,
    /// Spec 843 D2 — the RUN of bytes this ref describes, when it is more than one.
    ///
    /// `value` is a single byte, so the 8-byte `bitmap` and `charset` refs carried
    /// `None`: the bytes that ARE the picture were named and never sent, and no
    /// consumer could draw the cell or extract the range from what came back.
    /// Single-byte refs keep using `value` alone, so the wire stays 1:1 for every
    /// existing reader.
    pub bytes: Option<Vec<u8>>,
    pub bank: Option<i64>,
    pub note: Option<String>,
    /// Spec 927 — the address space when it is not the C64's: `"vram"` (Kawari's video
    /// RAM) or `"overlay"` (its register overlay, `$00-$FF`). Absent for C64 memory, so a
    /// ref without Kawari is the one it was.
    pub space: Option<&'static str>,
}

impl MemoryRef {
    fn to_json(&self) -> Value {
        let mut o = serde_json::Map::new();
        o.insert("kind".into(), json!(self.kind));
        o.insert("addr".into(), json!(self.addr));
        o.insert("length".into(), json!(self.length));
        if let Some(sp) = self.space {
            o.insert("space".into(), json!(sp));
        }
        // Only emit value/bank/note when present (TS omits undefined keys).
        if let Some(v) = self.value {
            o.insert("value".into(), json!(v));
        }
        if let Some(bs) = &self.bytes {
            o.insert("bytes".into(), json!(bs));
        }
        if let Some(b) = self.bank {
            o.insert("bank".into(), json!(b));
        }
        if let Some(n) = &self.note {
            o.insert("note".into(), json!(n));
        }
        Value::Object(o)
    }
}

/// vic-inspect-types.ts:49-64 — `VisualNode`.
#[derive(Debug, Clone)]
pub struct VisualNode {
    pub node_type: &'static str,
    pub pixel: (i64, i64),
    pub cell: Option<(i64, i64, i64)>, // (col, row, index)
    pub raster: Option<(i64, Option<i64>)>, // (line, cycle?)
    pub mode: VicInspectMode,
    pub value: Option<i64>,
    pub color_index: Option<i64>,
    pub refs: Vec<MemoryRef>,
    /// Spec 927 — with Kawari on: the pixel's RGB as the frame holds it (the colour the
    /// draw resolved through the palette of that moment).
    pub rgb: Option<[u8; 3]>,
    /// Spec 927 — with Kawari on: the Kawari side of the answer (mode, registers, where
    /// the RGB came from).
    pub kawari: Option<Value>,
}

impl VisualNode {
    pub fn to_json(&self) -> Value {
        let mut o = serde_json::Map::new();
        o.insert("type".into(), json!(self.node_type));
        o.insert("pixel".into(), json!({ "x": self.pixel.0, "y": self.pixel.1 }));
        if let Some((col, row, index)) = self.cell {
            o.insert("cell".into(), json!({ "col": col, "row": row, "index": index }));
        }
        if let Some((line, cycle)) = self.raster {
            let mut r = serde_json::Map::new();
            r.insert("line".into(), json!(line));
            if let Some(c) = cycle {
                r.insert("cycle".into(), json!(c));
            }
            o.insert("raster".into(), Value::Object(r));
        }
        o.insert("mode".into(), json!(self.mode.as_str()));
        if let Some(v) = self.value {
            o.insert("value".into(), json!(v));
        }
        if let Some(ci) = self.color_index {
            o.insert("colorIndex".into(), json!(ci));
        }
        o.insert("refs".into(), Value::Array(self.refs.iter().map(|r| r.to_json()).collect()));
        if let Some(c) = self.rgb {
            o.insert("rgb".into(), json!(c));
        }
        if let Some(k) = &self.kawari {
            o.insert("kawari".into(), k.clone());
        }
        Value::Object(o)
    }
}

/// vic-inspect-types.ts:67-90 — `VicInspectSnapshot`.
#[derive(Debug, Clone)]
pub struct VicInspectSnapshot {
    pub mode: VicInspectMode,
    pub bank_base: i64,
    pub screen_base: i64,
    pub char_base: i64,
    pub char_rom_shadow: bool,
    pub bitmap_base: i64,
    pub regs: Vec<i64>,
    pub border: i64,
    pub background: i64,
    /// Spec 927 — with Kawari on: its registers and VRAM bases (`KawariRegs::
    /// snapshot_json`). The display area is then 640 canvas pixels wide.
    pub kawari: Option<Value>,
}

impl VicInspectSnapshot {
    pub fn to_json(&self) -> Value {
        let mut o = json!({
            "mode": self.mode.as_str(),
            "bankBase": self.bank_base,
            "screenBase": self.screen_base,
            "charBase": self.char_base,
            "charRomShadow": self.char_rom_shadow,
            "bitmapBase": self.bitmap_base,
            "colorBase": 0xd800,
            "regs": self.regs,
            "border": self.border,
            "background": self.background,
            "displayWidth": 320,
            "displayHeight": 200,
        });
        if let Some(k) = &self.kawari {
            o["displayWidth"] = json!(320 * crate::kawari::inspect::CANVAS_SCALE);
            o["kawari"] = k.clone();
        }
        o
    }
}

/// vic-inspect.ts:27-34 — `ModeBases`.
#[derive(Debug, Clone, Copy)]
struct ModeBases {
    mode: VicInspectMode,
    bank_base: i64,
    screen_base: i64,
    char_base: i64,
    char_rom_shadow: bool,
    bitmap_base: i64,
}

/// vic-inspect.ts:25 — `FIRST_DISPLAY_RASTER = 51`.
const FIRST_DISPLAY_RASTER: i64 = 51;

/// vic-inspect.ts:38-58 — derive display mode + memory bases from raw VIC regs +
/// bank (shared by the frame snapshot and per-line raster/FLI override).
fn derive_bases(d011: i64, d016: i64, d018: i64, bank_base: i64) -> ModeBases {
    let bmm = (d011 & 0x20) != 0;
    let ecm = (d011 & 0x40) != 0;
    let mcm = (d016 & 0x10) != 0;
    let mode = if bmm {
        if mcm {
            VicInspectMode::MulticolorBitmap
        } else {
            VicInspectMode::HiresBitmap
        }
    } else if ecm {
        VicInspectMode::ExtendedBgText
    } else if mcm {
        VicInspectMode::MulticolorText
    } else {
        VicInspectMode::StandardText
    };
    let screen_offset = ((d018 & 0xf0) >> 4) * 0x400;
    let char_offset = ((d018 & 0x0e) >> 1) * 0x800;
    let bitmap_offset = if (d018 & 0x08) != 0 { 0x2000 } else { 0 };
    // Char ROM is shadowed into the VIC at $1000-$1FFF only for banks based at
    // $0000 and $8000 (vic-inspect.ts:47-49).
    let char_rom_shadow = (bank_base == 0x0000 || bank_base == 0x8000)
        && char_offset >= 0x1000
        && char_offset < 0x2000;
    ModeBases {
        mode,
        bank_base,
        screen_base: bank_base + screen_offset,
        char_base: bank_base + char_offset,
        char_rom_shadow,
        bitmap_base: bank_base + bitmap_offset,
    }
}

/// vic-inspect.ts:63-74 — `buildVicInspectSnapshot(cp)`. Frame-wide VIC state.
pub fn build_vic_inspect_snapshot(cp: &Value) -> VicInspectSnapshot {
    let b = derive_bases(reg(cp, 0x11), reg(cp, 0x16), reg(cp, 0x18), bank_base_of(cp));
    VicInspectSnapshot {
        mode: b.mode,
        bank_base: b.bank_base,
        screen_base: b.screen_base,
        char_base: b.char_base,
        char_rom_shadow: b.char_rom_shadow,
        bitmap_base: b.bitmap_base,
        regs: (0..0x40).map(|i| reg(cp, i)).collect(),
        border: reg(cp, 0x20) & 0x0f,
        background: reg(cp, 0x21) & 0x0f,
        kawari: cp
            .get("kawari")
            .filter(|n| !n.is_null())
            .map(|n| crate::kawari::inspect::KawariRegs::from_node(n).snapshot_json()),
    }
}

// ── same-frame provenance sidecar (vic-inspect-types.ts:99-106) ─────────────────

/// vic-inspect-types.ts:99-101 — `SpriteLineRec`.
#[derive(Debug, Clone)]
struct SpriteLineRec {
    i: i64,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    ptr: i64,
    color: i64,
}

/// vic-inspect-types.ts:103-106 — one `VicFrameProvenance.lines[]` record.
#[derive(Debug, Clone)]
struct ProvenanceLine {
    line: i64,
    d011: i64,
    d016: i64,
    d018: i64,
    bank: i64,
    sprites: Vec<SpriteLineRec>,
}

/// Parse the optional `cp.vicProvenance` sidecar (null/absent in the 710.1/710.2
/// slice — TRX64 captures none yet, so this is `[]` and the resolver uses the
/// frozen 8 hardware regs). Kept so the wire path is 1:1 when provenance lands.
fn parse_provenance(provenance: Option<&Value>) -> Vec<ProvenanceLine> {
    let Some(p) = provenance else { return Vec::new() };
    if p.is_null() {
        return Vec::new();
    }
    let Some(lines) = p.get("lines").and_then(|l| l.as_array()) else {
        return Vec::new();
    };
    lines
        .iter()
        .map(|ln| {
            let g = |k: &str| ln.get(k).and_then(|n| n.as_i64()).unwrap_or(0);
            let sprites = ln
                .get("sprites")
                .and_then(|s| s.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|s| {
                            let sg = |k: &str| s.get(k).and_then(|n| n.as_i64()).unwrap_or(0);
                            SpriteLineRec {
                                i: sg("i"),
                                x: sg("x"),
                                y: sg("y"),
                                w: sg("w"),
                                h: sg("h"),
                                ptr: sg("ptr"),
                                color: sg("color"),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            ProvenanceLine {
                line: g("line"),
                d011: g("d011"),
                d016: g("d016"),
                d018: g("d018"),
                bank: g("bank"),
                sprites,
            }
        })
        .collect()
}

// ── display-area resolve (vic-inspect.ts:80-161) ────────────────────────────────

/// vic-inspect.ts:80-105 — display-area sprite bounding-box hit-test, front-to-back.
fn sprite_bounds_at(cp: &Value, ram: &[u8], snap: &VicInspectSnapshot, x: i64, y: i64) -> Option<VisualNode> {
    let enable = reg(cp, 0x15);
    if enable == 0 {
        return None;
    }
    let msbx = reg(cp, 0x10);
    let xexp = reg(cp, 0x1d);
    let yexp = reg(cp, 0x17);
    for i in 0..8i64 {
        if (enable & (1 << i)) == 0 {
            continue;
        }
        let sx = reg(cp, (i * 2) as usize) | if (msbx & (1 << i)) != 0 { 0x100 } else { 0 };
        let sy = reg(cp, (i * 2 + 1) as usize);
        let w = if (xexp & (1 << i)) != 0 { 48 } else { 24 };
        let h = if (yexp & (1 << i)) != 0 { 42 } else { 21 };
        let dx = sx - 24;
        let dy = sy - 50; // VIC sprite coords → display-area origin
        if x >= dx && x < dx + w && y >= dy && y < dy + h {
            let ptr_addr = snap.screen_base + 0x3f8 + i;
            let ptr = ram_at(ram, ptr_addr);
            let refs = vec![
                MemoryRef { space: None, kind: "sprite_ptr", addr: ptr_addr, length: 1, value: Some(ptr), bytes: None, bank: Some(snap.bank_base), note: None },
                MemoryRef { space: None, kind: "sprite_data", addr: snap.bank_base + ptr * 64, length: 63, value: None, bytes: None, bank: Some(snap.bank_base), note: Some("bounding-box hit; not pixel-exact (no transparency/priority)".into()) },
                MemoryRef { space: None, kind: "vic_reg", addr: 0xd000 + i * 2, length: 1, value: Some(sx & 0xff), bytes: None, bank: None, note: Some("sprite X".into()) },
                MemoryRef { space: None, kind: "vic_reg", addr: 0xd001 + i * 2, length: 1, value: Some(sy), bytes: None, bank: None, note: Some("sprite Y".into()) },
                MemoryRef { space: None, kind: "vic_reg", addr: 0xd027 + i, length: 1, value: Some(reg(cp, (0x27 + i) as usize) & 0x0f), bytes: None, bank: None, note: Some("sprite color".into()) },
            ];
            return Some(VisualNode {
                node_type: "sprite_bounds",
                pixel: (x, y),
                cell: None,
                raster: None,
                mode: snap.mode,
                value: Some(i),
                color_index: Some(reg(cp, (0x27 + i) as usize) & 0x0f),
                refs,
                rgb: None,
                kawari: None,
            });
        }
    }
    None
}

/// vic-inspect.ts:112-161 — `resolveNodeAt(cp, x, y, provenance?)` public entry.
/// DISPLAY-area coords (x in [0,320), y in [0,200)). Used by `vic/inspect/at_capture`
/// (which sends display-area pixels, unlike `at`/`region` which send visible-frame).
///
/// Spec 927 — with Kawari on (the checkpoint has a `"kawari"` node) the display area is
/// 640 wide in the frame the client sees: `x` in [0,640), a lores pixel two of them.
pub fn resolve_node_at_display(cp: &Value, x: i64, y: i64, provenance: Option<&Value>) -> VisualNode {
    let ram = decode_ram(cp).unwrap_or_default();
    let prov = parse_provenance(provenance);
    match KawariFrozen::from_checkpoint(cp) {
        None => resolve_node_at(cp, &ram, x, y, &prov),
        Some(k) => kawari_node_at_display(cp, &ram, &k, x, y, &prov),
    }
}

/// vic-inspect.ts:112-161 — `resolveNodeAt(cp, x, y, provenance?)`. Display-area.
fn resolve_node_at(cp: &Value, ram: &[u8], x: i64, y: i64, provenance: &[ProvenanceLine]) -> VisualNode {
    let snap = build_vic_inspect_snapshot(cp);

    if let Some(sprite) = sprite_bounds_at(cp, ram, &snap, x, y) {
        return sprite;
    }

    // Per-line raster/FLI override (710.4): map display y → raster line → record.
    let mut bases = ModeBases {
        mode: snap.mode,
        bank_base: snap.bank_base,
        screen_base: snap.screen_base,
        char_base: snap.char_base,
        char_rom_shadow: snap.char_rom_shadow,
        bitmap_base: snap.bitmap_base,
    };
    let mut raster: Option<(i64, Option<i64>)> = None;
    if !provenance.is_empty() {
        let line = FIRST_DISPLAY_RASTER + y;
        // Spec 843 D1 — the record is a list of CHANGES, not one entry per line (a
        // frame is 312 lines and a screen has two or three splits; writing them all
        // cost 20% of a checkpoint). So the state for a line is the last entry AT OR
        // BEFORE it — the split that was in force when the beam got there.
        if let Some(ln) = provenance.iter().filter(|l| l.line <= line).max_by_key(|l| l.line) {
            bases = derive_bases(ln.d011, ln.d016, ln.d018, ln.bank);
            raster = Some((line, None));
        }
    }

    let col = (x >> 3).clamp(0, 39);
    let row = (y >> 3).clamp(0, 24);
    let index = row * 40 + col;
    let mut refs: Vec<MemoryRef> = Vec::new();

    if bases.mode.is_bitmap() {
        let screen_addr = bases.screen_base + index;
        refs.push(MemoryRef { space: None, kind: "screen_ram", addr: screen_addr, length: 1, value: Some(ram_at(ram, screen_addr)), bytes: None, bank: Some(bases.bank_base), note: Some("fg/bg colour nibbles".into()) });
        let bitmap_addr = bases.bitmap_base + index * 8;
        refs.push(MemoryRef { space: None, kind: "bitmap", addr: bitmap_addr, length: 8, value: None, bytes: byte_run(ram, bitmap_addr, 8, false), bank: Some(bases.bank_base), note: None });
        if bases.mode == VicInspectMode::MulticolorBitmap {
            refs.push(MemoryRef { space: None, kind: "color_ram", addr: 0xd800 + index, length: 1, value: Some(color_ram(cp, index as usize)), bytes: None, bank: None, note: None });
        }
        refs.push(MemoryRef { space: None, kind: "vic_reg", addr: 0xd011, length: 1, value: Some(reg(cp, 0x11)), bytes: None, bank: None, note: None });
        refs.push(MemoryRef { space: None, kind: "vic_reg", addr: 0xd018, length: 1, value: Some(reg(cp, 0x18)), bytes: None, bank: None, note: None });
        return VisualNode {
            node_type: "bitmap_cell",
            pixel: (x, y),
            cell: Some((col, row, index)),
            raster,
            mode: bases.mode,
            value: None,
            color_index: None,
            refs,
            rgb: None,
            kawari: None,
        };
    }

    // text modes
    let screen_addr = bases.screen_base + index;
    let code = ram_at(ram, screen_addr);
    let color_index = color_ram(cp, index as usize);
    refs.push(MemoryRef { space: None, kind: "screen_ram", addr: screen_addr, length: 1, value: Some(code), bytes: None, bank: Some(bases.bank_base), note: None });
    refs.push(MemoryRef { space: None, kind: "color_ram", addr: 0xd800 + index, length: 1, value: Some(color_index), bytes: None, bank: None, note: None });
    let char_addr = bases.char_base + code * 8;
    refs.push(MemoryRef { space: None, kind: "charset", addr: char_addr, length: 8, value: None, bytes: byte_run(ram, char_addr, 8, bases.char_rom_shadow), bank: Some(bases.bank_base), note: if bases.char_rom_shadow { Some("char ROM shadow".into()) } else { None } });
    refs.push(MemoryRef { space: None, kind: "vic_reg", addr: 0xd018, length: 1, value: Some(reg(cp, 0x18)), bytes: None, bank: None, note: None });
    VisualNode {
        node_type: "text_cell",
        pixel: (x, y),
        cell: Some((col, row, index)),
        raster,
        mode: bases.mode,
        value: Some(code),
        color_index: Some(color_index),
        refs,
        rgb: None,
        kawari: None,
    }
}

// ── visible-frame → display-area geometry (vic-inspect.ts:209-211) ──────────────

// vic-inspect.ts:209-211 — the rendered visible window and the display origin in it.
// Spec 863: the window is the checkpoint's model's (its VIC snapshot names the chip, the
// chip names the row) — PAL 384 × 272 from line 16, display origin (32, 35); NTSC 384 × 247
// from line 28, origin (32, 23), its last twelve rows raster lines 0-11.

/// vic-inspect.ts:211 — DISPLAY_ORIGIN.x: the left border's width (32 on every model).
pub const DISPLAY_ORIGIN_X: i64 = 32;

/// The display window of the model a checkpoint was captured on (the default model's when
/// the checkpoint names none).
pub fn window_of(cp: &Value) -> crate::model::DisplayWindow {
    cp.get("vic")
        .and_then(|v| v.get("model"))
        .and_then(|m| m.as_u64())
        .and_then(|id| crate::model::by_vicii_id(id as u8))
        .unwrap_or_else(crate::model::default_model)
        .window
}

/// The visible frame a checkpoint's picture is: `(width, height, display origin x, y)`.
///
/// Spec 927 — with Kawari on the frame is twice as wide (768 on every model): the width
/// and the display origin's x are doubled, the rows stay.
pub fn visible_frame(cp: &Value) -> (i64, i64, i64, i64) {
    let w = window_of(cp);
    let s = if cp.get("kawari").is_some_and(|n| !n.is_null()) { CANVAS_SCALE } else { 1 };
    (s * w.width() as i64, w.height() as i64, s * w.border_left as i64, display_origin_y(&w))
}

/// vic-inspect.ts:211 — DISPLAY_ORIGIN.y: display row 0 (raster 51) on the canvas.
fn display_origin_y(w: &crate::model::DisplayWindow) -> i64 {
    FIRST_DISPLAY_RASTER - w.first_line as i64
}

/// The raster line a canvas row shows.
fn raster_of_row(w: &crate::model::DisplayWindow, vy: f64) -> i64 {
    let row = vy.round().max(0.0) as usize;
    w.line_of_canvas_row(row) as i64
}

/// The canvas row a raster line is drawn on (a wrapped window puts lines 0.. at the bottom).
fn row_of_raster(w: &crate::model::DisplayWindow, line: i64) -> i64 {
    let lines = w.raster_lines as i64;
    w.row_of_line(line.rem_euclid(lines) as u16) as i64 - w.first_line as i64
}

/// vic-inspect.ts:214-227 — build a `sprite_bounds` node (visible-frame variant).
#[allow(clippy::too_many_arguments)]
fn make_sprite_node(
    i: i64,
    sx: i64,
    sy: i64,
    ptr: i64,
    color: i64,
    ptr_addr: i64,
    bank_base: i64,
    mode: VicInspectMode,
    vx: f64,
    vy: f64,
    multiplexed: bool,
    win: &crate::model::DisplayWindow,
) -> VisualNode {
    let origin_y = display_origin_y(win);
    let in_border = vy < origin_y as f64 || vy >= (origin_y + 200) as f64;
    let data_note = format!(
        "bounding-box; not pixel-exact{}{}",
        if multiplexed { "; MULTIPLEXED (per-raster)" } else { "" },
        if in_border { "; OPEN BORDER" } else { "" }
    );
    let refs = vec![
        MemoryRef { space: None, kind: "sprite_ptr", addr: ptr_addr, length: 1, value: Some(ptr), bytes: None, bank: Some(bank_base), note: None },
        MemoryRef { space: None, kind: "sprite_data", addr: bank_base + ptr * 64, length: 63, value: None, bytes: None, bank: Some(bank_base), note: Some(data_note) },
        MemoryRef { space: None, kind: "vic_reg", addr: 0xd000 + i * 2, length: 1, value: Some(sx & 0xff), bytes: None, bank: None, note: Some("sprite X".into()) },
        MemoryRef { space: None, kind: "vic_reg", addr: 0xd001 + i * 2, length: 1, value: Some(sy), bytes: None, bank: None, note: Some("sprite Y (raster)".into()) },
        MemoryRef { space: None, kind: "vic_reg", addr: 0xd027 + i, length: 1, value: Some(color & 0x0f), bytes: None, bank: None, note: Some("sprite color".into()) },
    ];
    VisualNode {
        node_type: "sprite_bounds",
        pixel: (vx.round() as i64, vy.round() as i64),
        cell: None,
        raster: Some((raster_of_row(win, vy), None)),
        mode,
        value: Some(i),
        color_index: Some(color & 0x0f),
        refs,
        rgb: None,
        kawari: None,
    }
}

/// vic-inspect.ts:238-274 — visible-frame sprite hit-test across the WHOLE frame
/// (incl. the open border). Per-raster provenance sprites win when present.
fn sprite_bounds_at_visible(
    cp: &Value,
    ram: &[u8],
    snap: &VicInspectSnapshot,
    vx: f64,
    vy: f64,
    provenance: &[ProvenanceLine],
) -> Option<VisualNode> {
    let win = window_of(cp);
    let raster = raster_of_row(&win, vy);

    // Multiplexer: per-raster sprite state is authoritative for THIS line.
    if let Some(ln) = provenance.iter().find(|l| l.line == raster) {
        for s in &ln.sprites {
            let bx = (s.x - 24 + DISPLAY_ORIGIN_X) as f64;
            let by = row_of_raster(&win, s.y) as f64;
            if vx >= bx && vx < bx + s.w as f64 && vy >= by && vy < by + s.h as f64 {
                let lbank = ln.bank;
                let lscreen = lbank + ((ln.d018 & 0xf0) >> 4) * 0x400;
                return Some(make_sprite_node(
                    s.i, s.x, s.y, s.ptr, s.color, lscreen + 0x3f8 + s.i, lbank, snap.mode, vx, vy, true, &win,
                ));
            }
        }
        return None; // per-raster state known → no sprite covers this pixel
    }

    // No provenance for this raster → frozen 8 hardware sprite registers.
    let enable = reg(cp, 0x15);
    if enable == 0 {
        return None;
    }
    let msbx = reg(cp, 0x10);
    let xexp = reg(cp, 0x1d);
    let yexp = reg(cp, 0x17);
    for i in 0..8i64 {
        if (enable & (1 << i)) == 0 {
            continue;
        }
        let sx = reg(cp, (i * 2) as usize) | if (msbx & (1 << i)) != 0 { 0x100 } else { 0 };
        let sy = reg(cp, (i * 2 + 1) as usize);
        let w = if (xexp & (1 << i)) != 0 { 48 } else { 24 };
        let h = if (yexp & (1 << i)) != 0 { 42 } else { 21 };
        let bx = (sx - 24 + DISPLAY_ORIGIN_X) as f64;
        let by = row_of_raster(&win, sy + 1) as f64 - 1.0;
        if vx >= bx && vx < bx + w as f64 && vy >= by && vy < by + h as f64 {
            let ptr_addr = snap.screen_base + 0x3f8 + i;
            return Some(make_sprite_node(
                i, sx, sy, ram_at(ram, ptr_addr), reg(cp, (0x27 + i) as usize), ptr_addr, snap.bank_base, snap.mode, vx, vy, false, &win,
            ));
        }
    }
    None
}

/// vic-inspect.ts:277-282 — visible-frame pixel → display-area pixel (clamped).
fn visible_to_display(vx: f64, vy: f64, origin_y: i64) -> (i64, i64) {
    (
        (vx.round() as i64 - DISPLAY_ORIGIN_X).clamp(0, 319),
        (vy.round() as i64 - origin_y).clamp(0, 199),
    )
}

/// vic-inspect.ts:298-317 — `resolveVisibleNodeAt(cp, vx, vy, provenance?)`.
/// Sprite-first + border-aware. The public entry for the `vic/inspect/at` method.
///
/// Spec 927 — with Kawari on the visible frame is 768 wide ([`visible_frame`]); see
/// [`kawari_visible_node`].
pub fn resolve_visible_node_at(cp: &Value, vx: f64, vy: f64, provenance: Option<&Value>) -> VisualNode {
    let ram = decode_ram(cp).unwrap_or_default();
    let prov = parse_provenance(provenance);
    let kw = KawariFrozen::from_checkpoint(cp);
    resolve_visible_node_at_inner(cp, &ram, vx, vy, &prov, kw.as_ref())
}

fn resolve_visible_node_at_inner(
    cp: &Value,
    ram: &[u8],
    vx: f64,
    vy: f64,
    provenance: &[ProvenanceLine],
    kw: Option<&KawariFrozen>,
) -> VisualNode {
    match kw {
        None => resolve_visible_lores(cp, ram, vx, vy, provenance),
        Some(k) => kawari_visible_node(cp, ram, k, vx, vy, provenance),
    }
}

/// The stock VIC's visible-frame resolve (384 wide).
fn resolve_visible_lores(cp: &Value, ram: &[u8], vx: f64, vy: f64, provenance: &[ProvenanceLine]) -> VisualNode {
    let snap = build_vic_inspect_snapshot(cp);
    if let Some(sprite) = sprite_bounds_at_visible(cp, ram, &snap, vx, vy, provenance) {
        return sprite;
    }

    let origin_y = display_origin_y(&window_of(cp));
    let in_display = vx >= DISPLAY_ORIGIN_X as f64
        && vx < (DISPLAY_ORIGIN_X + 320) as f64
        && vy >= origin_y as f64
        && vy < (origin_y + 200) as f64;
    if in_display {
        let (dx, dy) = visible_to_display(vx, vy, origin_y);
        return resolve_node_at(cp, ram, dx, dy, provenance);
    }
    border_node(&snap, vx, vy)
}

/// Open border, no sprite → the border colour (`$D020`).
fn border_node(snap: &VicInspectSnapshot, vx: f64, vy: f64) -> VisualNode {
    VisualNode {
        node_type: "border",
        pixel: (vx.round() as i64, vy.round() as i64),
        cell: None,
        raster: None,
        mode: snap.mode,
        value: None,
        color_index: Some(snap.border),
        refs: vec![MemoryRef { space: None, kind: "vic_reg", addr: 0xd020, length: 1, value: Some(snap.border), bytes: None, bank: None, note: Some("border colour".into()) }],
        rgb: None,
        kawari: None,
    }
}

/// vic-inspect.ts:322-338 — `resolveVisibleRegion(cp, region, provenance?)`.
/// Spec 843 D6 — coalesce a region's node set into contiguous SOURCE RANGES.
///
/// A region resolves to one node per sampled point, and the UI used to render those
/// as glyph rows — which in bitmap mode is a column of empty strings, because a
/// bitmap node has no character value. The useful answer is not "these 48 points"
/// but "charset $2000+800, screen $cc00+1000, colour $d800+1000": the byte ranges
/// the rectangle is a view OF.
///
/// That is also the unit the rest of the chain speaks. A graph finding carries an
/// address range, an extract IS a range, and a patch targets one — so coalescing
/// here is what turns a rubber band into something that can be named, ripped and
/// injected.
///
/// Ranges are merged per `kind` when they touch or overlap; a gap leaves two
/// entries, because a gap is real (two sprites, two tile runs) and papering over it
/// would claim bytes the selection never covered.
pub fn coalesce_region_ranges(nodes: &[VisualNode]) -> Vec<Value> {
    use std::collections::BTreeMap;
    // kind -> sorted (start, end_inclusive), carrying the bank of the first ref. Spec 927:
    // and its address space (a VRAM kind is never a RAM kind, so one space per kind).
    type Spans = (Option<i64>, Option<&'static str>, Vec<(i64, i64)>);
    let mut spans: BTreeMap<&'static str, Spans> = BTreeMap::new();
    for n in nodes {
        for r in &n.refs {
            let e = spans.entry(r.kind).or_insert((r.bank, r.space, Vec::new()));
            if e.0.is_none() {
                e.0 = r.bank;
            }
            e.2.push((r.addr, r.addr + r.length.max(1) - 1));
        }
    }
    let mut out = Vec::new();
    for (kind, (bank, space, mut list)) in spans {
        list.sort_unstable();
        let mut merged: Vec<(i64, i64)> = Vec::new();
        for (s, e) in list {
            match merged.last_mut() {
                // `s <= last.1 + 1` merges touching ranges as well as overlapping
                // ones: cell N and cell N+1 of a charset are one run, not two.
                Some(last) if s <= last.1 + 1 => last.1 = last.1.max(e),
                _ => merged.push((s, e)),
            }
        }
        for (s, e) in merged {
            let mut o = serde_json::Map::new();
            o.insert("kind".into(), json!(kind));
            o.insert("addr".into(), json!(s));
            o.insert("length".into(), json!(e - s + 1));
            if let Some(b) = bank {
                o.insert("bank".into(), json!(b));
            }
            if let Some(sp) = space {
                o.insert("space".into(), json!(sp));
            }
            out.push(Value::Object(o));
        }
    }
    out
}

/// Samples in VISIBLE space (8px step), dedups by type:value:cellIndex:rasterLine.
pub fn resolve_visible_region(cp: &Value, region: (f64, f64, f64, f64), provenance: Option<&Value>) -> Vec<VisualNode> {
    let kw = KawariFrozen::from_checkpoint(cp);
    resolve_visible_region_kw(cp, region, provenance, kw.as_ref())
}

fn resolve_visible_region_kw(
    cp: &Value,
    region: (f64, f64, f64, f64),
    provenance: Option<&Value>,
    kw: Option<&KawariFrozen>,
) -> Vec<VisualNode> {
    let ram = decode_ram(cp).unwrap_or_default();
    let prov = parse_provenance(provenance);
    let (rx, ry, rw, rh) = region;
    let mut nodes: Vec<VisualNode> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let x1 = rx + rw;
    let y1 = ry + rh;
    let mut vy = ry;
    while vy < y1 {
        let mut vx = rx;
        while vx < x1 {
            let n = resolve_visible_node_at_inner(cp, &ram, vx, vy, &prov, kw);
            let key = node_dedup_key_visible(&n);
            if seen.insert(key) {
                nodes.push(n);
            }
            vx += 8.0;
        }
        vy += 8.0;
    }
    nodes
}

/// vic-inspect.ts:333 — `${type}:${value ?? ""}:${cell.index ?? ""}:${raster.line ?? ""}`.
fn node_dedup_key_visible(n: &VisualNode) -> String {
    let value = n.value.map(|v| v.to_string()).unwrap_or_default();
    let cell = n.cell.map(|c| c.2.to_string()).unwrap_or_default();
    let raster = n.raster.map(|r| r.0.to_string()).unwrap_or_default();
    format!("{}:{}:{}:{}", n.node_type, value, cell, raster)
}

/// vic-inspect.ts:343-359 — `resolveRegion(cp, region, provenance?)` (display-area).
/// Dedup key: `${type}:${cell.index ?? value}:${raster.line ?? ""}`.
pub fn resolve_region(cp: &Value, region: (i64, i64, i64, i64), provenance: Option<&Value>) -> Vec<VisualNode> {
    let ram = decode_ram(cp).unwrap_or_default();
    let prov = parse_provenance(provenance);
    let (rx, ry, rw, rh) = region;
    let mut nodes: Vec<VisualNode> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let x1 = rx + rw;
    let y1 = ry + rh;
    let mut cy = ry;
    while cy < y1 {
        let mut cx = rx;
        while cx < x1 {
            let n = resolve_node_at(cp, &ram, cx, cy, &prov);
            let cell_or_value = n.cell.map(|c| c.2).or(n.value).map(|v| v.to_string()).unwrap_or_default();
            let raster = n.raster.map(|r| r.0.to_string()).unwrap_or_default();
            let key = format!("{}:{}:{}", n.node_type, cell_or_value, raster);
            if seen.insert(key) {
                nodes.push(n);
            }
            cx += 8;
        }
        cy += 8;
    }
    nodes
}

// ── Spec 927 — Kawari ────────────────────────────────────────────────────────────
//
// With Kawari on the client sees the 768-wide frame (`kawari::inspect`): a lores pixel is
// two canvas pixels, the display area starts at x 64 and is 640 wide. Sprites stay in
// lores coordinates, so the sprite hit-test runs on x / 2. Inside the display a hires mode
// answers with the VRAM bytes that drew the pixel (`KawariFrozen::resolve_hires`); a
// locked Kawari or a lores mode answers as the stock VIC does, at x / 2. Every node gets
// the RGB the frame shows at the pixel.

/// The visible-frame resolve with Kawari on. `vx` in [0,768). As the stock resolve does,
/// a node of the display area names its display pixel (here in the 640-wide display), a
/// sprite or the border the visible pixel.
fn kawari_visible_node(
    cp: &Value,
    ram: &[u8],
    k: &KawariFrozen,
    vx: f64,
    vy: f64,
    provenance: &[ProvenanceLine],
) -> VisualNode {
    let cx = vx.round() as i64;
    let cy = vy.round() as i64;
    let lx = cx.div_euclid(CANVAS_SCALE) as f64;
    let snap = build_vic_inspect_snapshot(cp);
    let win = window_of(cp);
    let origin_y = display_origin_y(&win);
    let mut node = if let Some(mut n) = sprite_bounds_at_visible(cp, ram, &snap, lx, vy, provenance) {
        n.pixel = (cx, cy);
        kawari_sprite(cp, k, n)
    } else if lx >= DISPLAY_ORIGIN_X as f64
        && lx < (DISPLAY_ORIGIN_X + 320) as f64
        && vy >= origin_y as f64
        && vy < (origin_y + 200) as f64
    {
        let (dx, dy) = visible_to_display(lx, vy, origin_y);
        let hx = (cx - CANVAS_SCALE * DISPLAY_ORIGIN_X).clamp(0, HIRES_W - 1);
        let mut n = kawari_display_node(cp, ram, k, hx, dx, dy, provenance);
        n.pixel = (hx, dy);
        n
    } else {
        let mut n = border_node(&snap, lx, vy);
        n.pixel = (cx, cy);
        n
    };
    kawari_finish(&mut node, k, cx, cy, &win);
    node
}

/// The display-area resolve with Kawari on. `x` in [0,640).
fn kawari_node_at_display(
    cp: &Value,
    ram: &[u8],
    k: &KawariFrozen,
    x: i64,
    y: i64,
    provenance: &[ProvenanceLine],
) -> VisualNode {
    let lx = x.div_euclid(CANVAS_SCALE);
    let snap = build_vic_inspect_snapshot(cp);
    let mut node = match sprite_bounds_at(cp, ram, &snap, lx, y) {
        Some(n) => kawari_sprite(cp, k, n),
        None => kawari_display_node(cp, ram, k, x.clamp(0, HIRES_W - 1), lx.clamp(0, 319), y.clamp(0, 199), provenance),
    };
    kawari_finish_node(&mut node, k, x, y, &window_of(cp));
    node
}

/// A pixel inside the display area: `hx` the hires x (0..640), `(dx, dy)` the lores
/// display pixel. A hires mode resolves to VRAM; otherwise the stock answer.
#[allow(clippy::too_many_arguments)]
fn kawari_display_node(
    cp: &Value,
    ram: &[u8],
    k: &KawariFrozen,
    hx: i64,
    dx: i64,
    dy: i64,
    provenance: &[ProvenanceLine],
) -> VisualNode {
    let vic = [reg(cp, 0x11) as u8, reg(cp, 0x16) as u8, reg(cp, 0x18) as u8, reg(cp, 0x21) as u8];
    if let Some(n) = hires_node_at(k, hx, dy, vic) {
        return n;
    }
    let mut n = resolve_node_at(cp, ram, dx, dy, provenance);
    // The enhanced multicolour chars: the cell's colour bits 2:0 pick one of the eight
    // extended palettes, bit 3 two-bit or one-bit pixels; $D021-$D023 are not used
    // (`video::enhanced_mc_colour`).
    if k.regs.enhanced_mc_char() && n.mode == VicInspectMode::MulticolorText && n.node_type == "text_cell" {
        let c = n.color_index.unwrap_or(0) as u8;
        let p = c & 7;
        n.mode = VicInspectMode::Kawari("kawari_enhanced_mc_text");
        n.refs.push(MemoryRef {
            space: Some("overlay"),
            kind: "kawari_ext_palette",
            addr: 0xd0 + 2 * p as i64,
            length: 2,
            value: None,
            bytes: Some(vec![k.regs.extended_palettes[2 * p as usize], k.regs.extended_palettes[2 * p as usize + 1]]),
            bank: None,
            note: Some(format!(
                "extended palette {p}, {}",
                if c & 8 != 0 { "2-bit pixels: entries 0-3" } else { "1-bit pixels: entry 1 set, entry 0 clear" }
            )),
        });
    }
    n
}

/// Spec 927 — a pixel of the display area while a hires mode draws the picture: `hx` the
/// hires x (0..640), `dy` the display row (0..200, raster 51 = row 0), `vic` the stock
/// registers it depends on, `[$D011, $D016, $D018, $D021]`. `None` when no hires mode
/// draws. The checkpoint resolve and the live `vic/inspect` both answer from here; the
/// caller sets the pixel and the RGB ([`kawari_finish_node`]).
pub fn hires_node_at(k: &KawariFrozen, hx: i64, dy: i64, vic: [u8; 4]) -> Option<VisualNode> {
    if !k.regs.hires_active() {
        return None;
    }
    let [d011, d016, d018, d021] = vic;
    let raster = FIRST_DISPLAY_RASTER + dy;
    // Display line 0 is the first hires badline, raster 48 + YSCROLL (H/vicii.v:570).
    let line = raster - (48 + (d011 & 7) as i64);
    Some(match k.resolve_hires(hx, line, d016 & 7, d018, d021) {
        Some(h) => hires_node(k, h, raster),
        // Above the first hires badline (or past the 200th line) no row is fetched: the
        // counters stand, and every slot of the line reads the same bytes.
        None => VisualNode {
            node_type: "kawari_idle",
            pixel: (hx, dy),
            cell: None,
            raster: Some((raster, None)),
            mode: VicInspectMode::Kawari(k.regs.mode_name().unwrap_or("kawari")),
            value: None,
            color_index: None,
            refs: Vec::new(),
            rgb: None,
            kawari: Some(json!({
                "hiresMode": k.regs.hires_mode,
                "videoMode1": k.regs.video_mode1(),
                "videoMode2": k.regs.video_mode2(),
                "note": "no hires row is fetched on this line (before the first hires badline or after the 200th line): the counters stand",
            })),
        },
    })
}

/// Spec 927 — finish a node of a machine with Kawari: the pixel in the 768-wide frame's
/// display coordinates `(x, y)`, the RGB at that canvas pixel, the `kawari` block.
pub fn kawari_finish_node(n: &mut VisualNode, k: &KawariFrozen, x: i64, y: i64, win: &crate::model::DisplayWindow) {
    n.pixel = (x, y);
    kawari_finish(n, k, x + CANVAS_SCALE * DISPLAY_ORIGIN_X, y + display_origin_y(win), win);
}

/// A resolved hires pixel as a node.
fn hires_node(k: &KawariFrozen, h: crate::kawari::inspect::HiresHit, raster: i64) -> VisualNode {
    let r = &k.regs;
    let mut refs: Vec<MemoryRef> = h
        .refs
        .iter()
        .map(|x| MemoryRef {
            space: Some("vram"),
            kind: x.kind,
            addr: x.addr as i64,
            length: x.length as i64,
            value: x.value.map(|v| v as i64),
            bytes: x.bytes.clone(),
            bank: None,
            note: x.note.clone(),
        })
        .collect();
    refs.push(MemoryRef { space: None, kind: "kawari_reg", addr: 0xd037, length: 1, value: Some(r.video_mode1() as i64), bytes: None, bank: None, note: Some("video mode 1: hires mode, hires on, badlines allowed, char pixel base".into()) });
    refs.push(MemoryRef { space: None, kind: "kawari_reg", addr: 0xd038, length: 1, value: Some(r.video_mode2() as i64), bytes: None, bank: None, note: Some("video mode 2: colour base, matrix base".into()) });
    let idx = h.color_index & 0x0f;
    refs.push(MemoryRef {
        space: Some("overlay"),
        kind: "kawari_palette",
        addr: 0x40 + 4 * idx as i64,
        length: 4,
        value: None,
        bytes: Some(r.rgb[idx as usize].to_vec()),
        bank: None,
        note: Some(format!("palette entry {idx}: R, G, B (6 bits) and an unused byte, as the registers hold it now")),
    });
    let (dkind, daddr, dlen) = h.data;
    let mut kw = json!({
        "hiresMode": h.mode,
        "videoMode1": r.video_mode1(),
        "videoMode2": r.video_mode2(),
        "data": { "kind": dkind, "space": "vram", "addr": daddr, "length": dlen },
    });
    if let Some(n) = h.note {
        kw["note"] = json!(n);
    }
    VisualNode {
        node_type: h.node_type,
        pixel: (0, 0),
        cell: Some(h.cell),
        raster: Some((raster, None)),
        mode: VicInspectMode::Kawari(r.mode_name().unwrap_or("kawari")),
        value: Some(h.value as i64),
        color_index: Some(idx as i64),
        refs,
        rgb: None,
        kawari: Some(kw),
    }
}

/// A sprite hit with Kawari on: an enhanced sprite's planes 1 and 2 come from VRAM.
fn kawari_sprite(cp: &Value, k: &KawariFrozen, mut n: VisualNode) -> VisualNode {
    let i = n.value.unwrap_or(0) as usize & 7;
    let pointer = n.refs.iter().find(|r| r.kind == "sprite_ptr").and_then(|r| r.value).unwrap_or(0) as u8;
    let mc = reg(cp, 0x1c) & (1 << i) != 0;
    if let Some((p1, p2)) = k.regs.sprite_planes(i, pointer, mc) {
        for (a, plane) in [(p1, 1), (p2, 2)] {
            n.refs.push(MemoryRef {
                space: Some("vram"),
                kind: "vram_sprite_plane",
                addr: a as i64,
                length: 63,
                value: None,
                bytes: Some(k.vram_range(a, 63).to_vec()),
                bank: None,
                note: Some(format!("enhanced sprite plane {plane}")),
            });
        }
        let p = (reg(cp, 0x27 + i) & 7) as u8;
        n.kawari = Some(json!({
            "enhancedSprite": true,
            "palettes": [p, (p + 1) & 7],
            "note": "a pixel's 3-bit value picks entry {(colour[2:0] + v[2]) & 7, v[1:0]} of the extended palettes",
        }));
    }
    n
}

/// Every Kawari node: the RGB the frame shows at canvas `(cx, cy)` (the palette's, as it
/// stands, when the checkpoint carries no frame) and the `kawari` block.
fn kawari_finish(n: &mut VisualNode, k: &KawariFrozen, cx: i64, cy: i64, win: &crate::model::DisplayWindow) {
    let (rgb, source) = match k.frame_rgb(cx, cy, win) {
        Some(c) => (Some(c), "frame"),
        None => (n.color_index.map(|i| k.regs.palette_rgb(i as u8)), "palette"),
    };
    n.rgb = rgb;
    let mut kw = n.kawari.take().unwrap_or_else(|| {
        json!({ "videoMode1": k.regs.video_mode1(), "videoMode2": k.regs.video_mode2() })
    });
    kw["unlocked"] = json!(k.regs.activated);
    kw["hires"] = json!(k.regs.hires_active());
    kw["rgbSource"] = json!(source);
    n.kawari = Some(kw);
}

// ── frozen-inspect evidence (vic-inspect.ts:172-200) ────────────────────────────

/// vic-inspect.ts:172-200 — `assembleInspectEvidence(cp, checkpointId, opts)`.
/// Points/region are VISIBLE-frame coords → border-aware resolve.
#[allow(clippy::too_many_arguments)]
pub fn assemble_inspect_evidence(
    cp: &Value,
    checkpoint_id: &str,
    points: &[(f64, f64)],
    region: Option<(f64, f64, f64, f64)>,
    trace_mark_id: Option<&str>,
    snapshot_ref: Option<&str>,
    experiment_id: Option<&str>,
    provenance: Option<&Value>,
) -> Value {
    let ram = decode_ram(cp).unwrap_or_default();
    let prov = parse_provenance(provenance);
    let kw = KawariFrozen::from_checkpoint(cp);
    let mut selected: Vec<VisualNode> = Vec::new();
    for (x, y) in points {
        selected.push(resolve_visible_node_at_inner(cp, &ram, *x, *y, &prov, kw.as_ref()));
    }
    if let Some(r) = region {
        selected.extend(resolve_visible_region_kw(cp, r, provenance, kw.as_ref()));
    }
    let media_state = cp.get("media").cloned().unwrap_or(Value::Null);
    let provenance_out = provenance.filter(|p| !p.is_null()).cloned();
    let mut o = serde_json::Map::new();
    o.insert("checkpointId".into(), json!(checkpoint_id));
    if let Some(s) = snapshot_ref {
        o.insert("snapshotRef".into(), json!(s));
    }
    if let Some(e) = experiment_id {
        o.insert("experimentId".into(), json!(e));
    }
    o.insert("mediaState".into(), media_state);
    if let Some(t) = trace_mark_id {
        o.insert("traceMarkId".into(), json!(t));
    }
    o.insert("frame".into(), build_vic_inspect_snapshot(cp).to_json());
    if let Some(p) = provenance_out {
        o.insert("provenance".into(), p);
    }
    o.insert("selectedNodes".into(), Value::Array(selected.iter().map(|n| n.to_json()).collect()));
    Value::Object(o)
}

// ── asset extraction (asset-extract.ts) ─────────────────────────────────────────

/// asset-extract.ts:11-28 — `AssetCandidate`.
#[derive(Debug, Clone)]
pub struct AssetCandidate {
    pub id: String,
    pub artifact_id: String,
    pub kind: &'static str,
    pub file_ref: Option<String>,
    pub medium_ref: Option<String>,
    pub offset: i64,
    pub length: i64,
    pub format: &'static str,
    pub preview_hash: String,
    pub confidence: f64,
}

impl AssetCandidate {
    fn to_json(&self) -> Value {
        let mut src = serde_json::Map::new();
        if let Some(f) = &self.file_ref {
            src.insert("fileRef".into(), json!(f));
        }
        if let Some(m) = &self.medium_ref {
            src.insert("mediumRef".into(), json!(m));
        }
        src.insert("offset".into(), json!(self.offset));
        src.insert("length".into(), json!(self.length));
        json!({
            "id": self.id,
            "artifactId": self.artifact_id,
            "kind": self.kind,
            "source": Value::Object(src),
            "format": self.format,
            "preview": { "hash": self.preview_hash },
            "confidence": self.confidence,
        })
    }
}

const SPRITE_BLOCK: i64 = 64;
const CHARSET_2K: i64 = 0x800;
const BITMAP_HIRES: i64 = 8000;

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let digest = h.finalize();
    let mut s = String::with_capacity(64);
    for b in digest {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

/// asset-extract.ts:31-53 — `scanBlocks`: fixed-size, hashed candidate blocks.
fn scan_blocks(
    bytes: &[u8],
    artifact_id: &str,
    medium_ref: Option<&str>,
    base_offset: i64,
    min_distinct: usize,
    kind: &'static str,
    format: &'static str,
    block_len: i64,
    step: i64,
    id_prefix: &str,
) -> Vec<AssetCandidate> {
    let mut out = Vec::new();
    let block_len_u = block_len as usize;
    let step_u = step as usize;
    let mut off = 0usize;
    while off + block_len_u <= bytes.len() {
        let block = &bytes[off..off + block_len_u];
        let distinct = {
            let mut seen = [false; 256];
            let mut c = 0usize;
            for &b in block {
                if !seen[b as usize] {
                    seen[b as usize] = true;
                    c += 1;
                }
            }
            c
        };
        if distinct >= min_distinct {
            out.push(AssetCandidate {
                id: format!("{artifact_id}:{id_prefix}:{:x}", base_offset + off as i64),
                artifact_id: artifact_id.to_string(),
                kind,
                file_ref: None,
                medium_ref: medium_ref.map(|s| s.to_string()),
                offset: base_offset + off as i64,
                length: block_len,
                format,
                preview_hash: sha256_hex(block),
                confidence: (distinct as f64 / 32.0).min(1.0),
            });
        }
        off += step_u;
    }
    out
}

/// asset-extract.ts:71-76 — `extractAssetCandidates`: sprite + charset + bitmap.
pub fn extract_asset_candidates(bytes: &[u8], artifact_id: &str, medium_ref: Option<&str>) -> Vec<AssetCandidate> {
    let mut out = Vec::new();
    // asset-extract.ts:56-58 — 64-byte sprite blocks, 64-stepped.
    out.extend(scan_blocks(bytes, artifact_id, medium_ref, 0, 3, "sprite", "sprite-block", SPRITE_BLOCK, SPRITE_BLOCK, "spr"));
    // asset-extract.ts:61-63 — 2KB charset sets, 2KB-stepped.
    out.extend(scan_blocks(bytes, artifact_id, medium_ref, 0, 3, "charset", "charset-2k", CHARSET_2K, CHARSET_2K, "chr"));
    // asset-extract.ts:66-68 — 8KB hires bitmaps, 8KB-stepped.
    out.extend(scan_blocks(bytes, artifact_id, medium_ref, 0, 3, "bitmap", "bitmap-hires", BITMAP_HIRES, 0x2000, "bmp"));
    out
}

// ── asset-join (asset-join.ts) ──────────────────────────────────────────────────

/// asset-join.ts:36-40 — sha256 (hex) of `length` RAM bytes at `addr`.
fn hash_ram_range(ram: &[u8], addr: i64, length: i64) -> String {
    let start = (addr as usize) & 0xffff;
    let end = ((addr + length) as usize).min(0x10000);
    let slice = if start < end && start < ram.len() {
        &ram[start..end.min(ram.len())]
    } else {
        &[]
    };
    sha256_hex(slice)
}

/// asset-join.ts:43-64 — `dataRefOf(node)`: the data range + hash length to match.
fn data_ref_of(node: &VisualNode) -> Option<(i64, i64)> {
    match node.node_type {
        "sprite_bounds" => {
            let r = node.refs.iter().find(|r| r.kind == "sprite_data")?;
            Some((r.addr, SPRITE_BLOCK)) // hash the full 64-byte block
        }
        "bitmap_cell" => {
            let r = node.refs.iter().find(|r| r.kind == "bitmap")?;
            let base = r.addr - node.cell.map(|c| c.2).unwrap_or(0) * 8;
            Some((base, 8000))
        }
        "text_cell" => {
            let r = node.refs.iter().find(|r| r.kind == "charset")?;
            let base = r.addr - node.value.unwrap_or(0) * 8;
            Some((base, 0x800))
        }
        _ => None,
    }
}

fn kind_for_node(node_type: &str) -> Option<&'static str> {
    match node_type {
        "sprite_bounds" => Some("sprite"),
        "bitmap_cell" | "kawari_bitmap_cell" => Some("bitmap"),
        "text_cell" | "kawari_text_cell" => Some("charset"),
        _ => None,
    }
}

/// Spec 927 — the VRAM range a hires node's picture is (`kawari.data`: the 2 KiB charset
/// half of a text cell, the whole bitmap of a bitmap mode), `None` for every other node.
fn vram_data_ref_of(node: &VisualNode) -> Option<(u16, usize)> {
    if !matches!(node.node_type, "kawari_text_cell" | "kawari_bitmap_cell") {
        return None;
    }
    let d = node.kawari.as_ref()?.get("data")?;
    Some((d.get("addr")?.as_u64()? as u16, d.get("length")?.as_u64()? as usize))
}

/// asset-join.ts:38-50 — the classification + the matched candidate + evidence.
#[derive(Debug, Clone)]
pub struct AssetJoinResult {
    pub classification: &'static str,
    pub memory_range: (i64, i64),
    pub ram_hash: String,
    pub candidate: Option<AssetCandidate>,
    pub evidence: String,
    /// Spec 927 — `Some("vram")` when the range is Kawari's video RAM; `None` for C64 RAM.
    pub space: Option<&'static str>,
}

impl AssetJoinResult {
    fn to_json(&self) -> Value {
        let mut o = serde_json::Map::new();
        o.insert("classification".into(), json!(self.classification));
        let mut mr = json!({ "addr": self.memory_range.0, "length": self.memory_range.1 });
        if let Some(sp) = self.space {
            mr["space"] = json!(sp);
        }
        o.insert("memoryRange".into(), mr);
        o.insert("ramHash".into(), json!(self.ram_hash));
        if let Some(c) = &self.candidate {
            o.insert("candidate".into(), c.to_json());
        }
        o.insert("evidence".into(), json!(self.evidence));
        Value::Object(o)
    }
}

/// asset-join.ts:79-117 — `matchVisualNodeToAsset`. J1 exact (hash) match;
/// otherwise honest `runtime_generated` (no trace source ported → no J2 chain).
pub fn match_visual_node_to_asset(ram: &[u8], node: &VisualNode, candidates: &[AssetCandidate]) -> AssetJoinResult {
    let Some((addr, hash_len)) = data_ref_of(node) else {
        return AssetJoinResult {
            classification: "unresolved",
            memory_range: (0, 0),
            ram_hash: String::new(),
            candidate: None,
            evidence: format!("{} has no resolvable data range", node.node_type),
            space: None,
        };
    };
    let ram_hash = hash_ram_range(ram, addr, hash_len);
    join_by_hash(node, addr, hash_len, ram_hash, candidates, None)
}

/// Spec 927 — the join of a hires node: the bytes are Kawari's VRAM (`vram`, the range
/// [`vram_data_ref_of`] names), hashed and matched against the candidates exactly as RAM
/// bytes are. `None` when the node is not a hires node.
pub fn match_vram_node_to_asset(vram: &[u8], node: &VisualNode, candidates: &[AssetCandidate]) -> Option<AssetJoinResult> {
    let (addr, len) = vram_data_ref_of(node)?;
    let end = (addr as usize + len).min(vram.len());
    let bytes = vram.get(addr as usize..end).unwrap_or(&[]);
    Some(join_by_hash(node, addr as i64, len as i64, sha256_hex(bytes), candidates, Some("vram")))
}

/// J1 over a hashed range: an exact candidate, or an honest `runtime_generated`.
fn join_by_hash(
    node: &VisualNode,
    addr: i64,
    hash_len: i64,
    ram_hash: String,
    candidates: &[AssetCandidate],
    space: Option<&'static str>,
) -> AssetJoinResult {
    let memory_range = (addr, hash_len);
    let want_kind = kind_for_node(node.node_type);
    let where_mem = if space == Some("vram") { "VRAM" } else { "RAM" };

    // Step 1 (J1) — exact: runtime bytes == an extracted asset, placed verbatim.
    let exact = candidates
        .iter()
        .find(|c| c.preview_hash == ram_hash && want_kind.map(|wk| c.kind == wk).unwrap_or(true));
    if let Some(c) = exact {
        let where_ = c.file_ref.as_deref().or(c.medium_ref.as_deref()).unwrap_or("?");
        return AssetJoinResult {
            classification: "exact_asset",
            memory_range,
            ram_hash,
            candidate: Some(c.clone()),
            evidence: format!(
                "{where_mem} ${:x}..+{} == {} ({} {} @ {}+${:x})",
                addr, hash_len, c.id, c.kind, c.format, where_, c.offset
            ),
            space,
        };
    }

    // Step 3 — honest no-origin (no trace source supplied — J2 not ported).
    AssetJoinResult {
        classification: "runtime_generated",
        memory_range,
        ram_hash,
        candidate: None,
        evidence: match space {
            Some("vram") => format!("VRAM ${addr:x}..+{hash_len}: no exact asset hash match (no trace source supplied)"),
            _ => "no exact asset hash match (no trace source supplied)".to_string(),
        },
        space,
    }
}

// ── asset-join-knowledge (asset-join-knowledge.ts) ──────────────────────────────

fn hx(n: i64) -> String {
    format!("${:x}", (n as u32))
}

/// asset-join-knowledge.ts:49-104 — `assetJoinToKnowledge(r, ctx)`.
pub fn asset_join_to_knowledge(r: &AssetJoinResult, artifact_id: &str) -> Value {
    if r.space == Some("vram") {
        return vram_join_to_knowledge(r, artifact_id);
    }
    let (mr_addr, mr_len) = r.memory_range;
    let mem_ref = format!("{artifact_id}:mem:{}+{}", hx(mr_addr), mr_len);
    let vis_ref = format!("{artifact_id}:visual:{}", hx(mr_addr));
    let mut ev: Vec<Value> = vec![json!(r.evidence)];
    if !r.ram_hash.is_empty() {
        ev.push(json!(format!("ramHash={}", &r.ram_hash[..r.ram_hash.len().min(12)])));
    }
    let mut relations: Vec<Value> = Vec::new();
    let mut annotations: Vec<Value> = Vec::new();

    // VisualElement → MemoryRange (always).
    relations.push(json!({
        "from": { "kind": "VisualElement", "ref": vis_ref },
        "to": { "kind": "MemoryRange", "ref": mem_ref },
        "relation": "maps-to",
        "evidence": format!("frozen-inspect node @ {}", hx(mr_addr)),
    }));

    if r.classification == "runtime_generated" || r.classification == "unresolved" {
        let which = if r.classification == "unresolved" { "unresolved" } else { "generated" };
        annotations.push(json!({
            "kind": "segment", "addr": mr_addr, "length": mr_len,
            "comment": format!("runtime-{which}: no static asset origin ({})", r.evidence),
            "provenance": "runtime-join", "evidence": ev,
        }));
        return json!({
            "classification": r.classification,
            "relations": relations,
            "annotations": annotations,
            "finding": {
                "kind": "observation",
                "title": format!("No static origin for {} ({})", hx(mr_addr), r.classification),
                "summary": r.evidence,
                "tags": ["vic-inspect", "asset-join", r.classification],
                "addressRange": { "start": mr_addr, "end": mr_addr + mr_len },
            },
        });
    }

    // exact_asset / derived_asset → there is a source candidate.
    let c = r.candidate.as_ref().expect("exact/derived has a candidate");
    let art_ref = format!("{}:file:{}+{}", c.artifact_id, hx(c.offset), c.length);
    let where_ = c.file_ref.as_deref().or(c.medium_ref.as_deref()).unwrap_or("?");

    relations.push(json!({
        "from": { "kind": "MemoryRange", "ref": mem_ref },
        "to": { "kind": "ArtifactRange", "ref": art_ref },
        "relation": "derived-from",
        "evidence": r.evidence,
    }));
    if let Some(m) = &c.medium_ref {
        relations.push(json!({
            "from": { "kind": "ArtifactRange", "ref": art_ref },
            "to": { "kind": "MediaRegion", "ref": format!("{}@{}", m, hx(c.offset)) },
            "relation": "contains",
            "evidence": format!("{} {} on {}", c.kind, c.format, m),
        }));
    }

    // Data label on the destination range (exact_asset path; derived chain omitted).
    let verbatim = if r.classification == "exact_asset" { "verbatim" } else { "derived" };
    annotations.push(json!({
        "kind": "label", "addr": mr_addr, "length": mr_len,
        "name": format!("{}_{}", c.kind, &hx(mr_addr)[1..]),
        "comment": format!("{verbatim} {} {} ⇐ {} ({}+{})", c.kind, c.format, c.id, where_, hx(c.offset)),
        "provenance": "runtime-join", "evidence": ev,
    }));

    json!({
        "classification": r.classification,
        "relations": relations,
        "annotations": annotations,
        "finding": {
            "kind": "observation",
            "title": format!("{}: {} ⇐ {} ({} {})", r.classification, hx(mr_addr), c.id, c.kind, c.format),
            "summary": r.evidence,
            "tags": ["vic-inspect", "asset-join", r.classification, c.kind],
            "addressRange": { "start": mr_addr, "end": mr_addr + mr_len },
        },
    })
}

/// Spec 927 — the knowledge of a join over Kawari's VRAM. The chain names the range as
/// `<artifact>:vram:$addr+len`, never `:mem:`. No annotation is proposed and the finding
/// carries no `addressRange`: both name C64 addresses for the disassembly, and a VRAM
/// address is none.
fn vram_join_to_knowledge(r: &AssetJoinResult, artifact_id: &str) -> Value {
    let (addr, len) = r.memory_range;
    let mem_ref = format!("{artifact_id}:vram:{}+{}", hx(addr), len);
    let vis_ref = format!("{artifact_id}:visual:vram:{}", hx(addr));
    let mut relations: Vec<Value> = vec![json!({
        "from": { "kind": "VisualElement", "ref": vis_ref },
        "to": { "kind": "MemoryRange", "ref": mem_ref },
        "relation": "maps-to",
        "evidence": format!("frozen-inspect node @ VRAM {}", hx(addr)),
    })];
    let mut tags = vec![json!("vic-inspect"), json!("asset-join"), json!("kawari"), json!("vram"), json!(r.classification)];
    let title = match &r.candidate {
        Some(c) => {
            let art_ref = format!("{}:file:{}+{}", c.artifact_id, hx(c.offset), c.length);
            relations.push(json!({
                "from": { "kind": "MemoryRange", "ref": mem_ref },
                "to": { "kind": "ArtifactRange", "ref": art_ref },
                "relation": "derived-from",
                "evidence": r.evidence,
            }));
            if let Some(m) = &c.medium_ref {
                relations.push(json!({
                    "from": { "kind": "ArtifactRange", "ref": art_ref },
                    "to": { "kind": "MediaRegion", "ref": format!("{}@{}", m, hx(c.offset)) },
                    "relation": "contains",
                    "evidence": format!("{} {} on {}", c.kind, c.format, m),
                }));
            }
            tags.push(json!(c.kind));
            format!("{}: VRAM {} ⇐ {} ({} {})", r.classification, hx(addr), c.id, c.kind, c.format)
        }
        None => format!("No static origin for VRAM {} ({})", hx(addr), r.classification),
    };
    json!({
        "classification": r.classification,
        "relations": relations,
        "annotations": [],
        "finding": {
            "kind": "observation",
            "title": title,
            "summary": r.evidence,
            "tags": tags,
        },
    })
}

// ── resolveVisualOrigin (asset-origin.ts) ───────────────────────────────────────

/// asset-origin.ts:22-32 — `resolveVisualOrigin(cp, node, candidates, ctx)`.
/// Returns `{ result, knowledge }` JSON values (the node is supplied by the
/// caller; the WS handler echoes it alongside). 1:1 wire shape.
///
/// Spec 927 — a hires node's origin is in Kawari's VRAM: the checkpoint's VRAM is hashed
/// over the range the node names ([`match_vram_node_to_asset`]).
pub fn resolve_visual_origin(cp: &Value, node: &VisualNode, candidates: &[AssetCandidate], artifact_id: &str) -> (Value, Value) {
    let vram_join = vram_data_ref_of(node)
        .and_then(|_| KawariFrozen::from_checkpoint(cp))
        .and_then(|k| match_vram_node_to_asset(&k.vram, node, candidates));
    let result = match vram_join {
        Some(r) => r,
        None => {
            let ram = decode_ram(cp).unwrap_or_default();
            match_visual_node_to_asset(&ram, node, candidates)
        }
    };
    let knowledge = asset_join_to_knowledge(&result, artifact_id);
    (result.to_json(), knowledge)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A minimal checkpoint: standard text mode, bank 0, screen $0400, char ROM
    /// shadow at $1000. RAM filled so screen RAM holds a known code at the cell.
    fn mk_text_cp(screen_code: u8, color: u8) -> Value {
        let mut ram = vec![0u8; 0x10000];
        // cell (0,0) → screen RAM $0400 index 0.
        ram[0x0400] = screen_code;
        let regs: Vec<i64> = {
            let mut r = vec![0i64; 0x40];
            r[0x11] = 0x1b; // DEN + RSEL, standard text
            r[0x16] = 0xc8; // CSEL, no MCM
            r[0x18] = 0x14; // screen $0400 (1<<4), char $1000 (2<<1)
            r[0x20] = 0x0e; // border light blue
            r[0x21] = 0x06; // bg blue
            r
        };
        let mut color_ram = vec![0i64; 0x400];
        color_ram[0] = color as i64;
        json!({
            "ram": crate::native_snapshot::ta_u8(&ram),
            "vic": { "regs": regs, "color_ram": color_ram },
            "cia2": { "c_cia": [0x3f, 0, 0, 0] }, // bank 0
            "media": Value::Null,
        })
    }

    #[test]
    fn snapshot_standard_text_bank0() {
        let cp = mk_text_cp(0x41, 0x01);
        let snap = build_vic_inspect_snapshot(&cp);
        assert_eq!(snap.mode, VicInspectMode::StandardText);
        assert_eq!(snap.bank_base, 0x0000);
        assert_eq!(snap.screen_base, 0x0400);
        assert_eq!(snap.char_base, 0x1000);
        assert!(snap.char_rom_shadow, "char $1000 in bank 0 = char ROM shadow");
        assert_eq!(snap.border, 0x0e);
        assert_eq!(snap.background, 0x06);
    }

    #[test]
    fn resolve_text_cell_at_origin() {
        let cp = mk_text_cp(0x41, 0x01); // code $41 ('A'), white
        // Visible-frame click inside the display window at cell (0,0):
        // display (4,4) → visible (4+32, 4+35) = (36, 39).
        let node = resolve_visible_node_at(&cp, 36.0, 39.0, None);
        assert_eq!(node.node_type, "text_cell");
        assert_eq!(node.value, Some(0x41));
        assert_eq!(node.color_index, Some(0x01));
        assert_eq!(node.cell, Some((0, 0, 0)));
        // screen RAM ref at $0400, charset ref at $1000 + 0x41*8.
        let screen = node.refs.iter().find(|r| r.kind == "screen_ram").unwrap();
        assert_eq!(screen.addr, 0x0400);
        assert_eq!(screen.value, Some(0x41));
        let charset = node.refs.iter().find(|r| r.kind == "charset").unwrap();
        assert_eq!(charset.addr, 0x1000 + 0x41 * 8);
        assert_eq!(charset.note.as_deref(), Some("char ROM shadow"));
    }

    /// Spec 863 — an NTSC checkpoint (VIC-II model 3, the 6567R8) is read on the NTSC
    /// window: 384 × 247 from line 28, display origin (32, 23), and a sprite on raster
    /// line 5 sits at the BOTTOM of the canvas (row 263 + 5 − 28 = 240), not the top.
    #[test]
    fn an_ntsc_checkpoint_is_read_on_the_ntsc_window() {
        let mut cp = mk_text_cp(0x41, 0x01);
        assert_eq!(visible_frame(&cp), (384, 272, 32, 35), "PAL");
        cp["vic"]["model"] = json!(3);
        assert_eq!(visible_frame(&cp), (384, 247, 32, 23), "NTSC");
        // Cell (0,0) is still display (4,4) → visible (36, 4 + 23).
        let node = resolve_visible_node_at(&cp, 36.0, 27.0, None);
        assert_eq!((node.node_type, node.cell), ("text_cell", Some((0, 0, 0))));
        // Sprite 0 at Y = 4: its first line is raster 5, drawn at canvas row 240.
        let mut regs: Vec<i64> = cp["vic"]["regs"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
        regs[0x00] = 100;
        regs[0x01] = 4;
        regs[0x15] = 0x01;
        cp["vic"]["regs"] = json!(regs);
        let node = resolve_visible_node_at(&cp, (100 - 24 + 32) as f64 + 2.0, 241.0, None);
        assert_eq!(node.node_type, "sprite_bounds", "{node:?}");
        assert_eq!(node.raster.map(|r| r.0), Some(6), "canvas row 241 is raster line 6");
        let top = resolve_visible_node_at(&cp, (100 - 24 + 32) as f64 + 2.0, 3.0, None);
        assert_ne!(top.node_type, "sprite_bounds", "not at the top");
    }

    #[test]
    fn border_pixel_resolves_to_border_node() {
        let cp = mk_text_cp(0x41, 0x01);
        // visible (5,5) is in the open border (display origin is 32,35).
        let node = resolve_visible_node_at(&cp, 5.0, 5.0, None);
        assert_eq!(node.node_type, "border");
        assert_eq!(node.color_index, Some(0x0e));
        let r = &node.refs[0];
        assert_eq!(r.addr, 0xd020);
    }

    #[test]
    fn sprite_bounds_visible_hit() {
        let mut ram = vec![0u8; 0x10000];
        // sprite 0 pointer at $07f8 → block 13 (data $0340).
        ram[0x07f8] = 13;
        let mut regs = vec![0i64; 0x40];
        regs[0x11] = 0x1b;
        regs[0x16] = 0xc8;
        regs[0x18] = 0x14;
        regs[0x15] = 0x01; // sprite 0 enabled
        regs[0x00] = 100; // sprite 0 X
        regs[0x01] = 100; // sprite 0 Y
        regs[0x27] = 0x07; // sprite 0 color yellow
        let cp = json!({
            "ram": crate::native_snapshot::ta_u8(&ram),
            "vic": { "regs": regs, "color_ram": vec![0i64; 0x400] },
            "cia2": { "c_cia": [0x3f, 0, 0, 0] },
            "media": Value::Null,
        });
        // sprite box: x in [100-24+32, ..+24) = [108,132); y in [100-16, ..+21) = [84,105).
        let node = resolve_visible_node_at(&cp, 120.0, 90.0, None);
        assert_eq!(node.node_type, "sprite_bounds");
        assert_eq!(node.value, Some(0));
        assert_eq!(node.color_index, Some(0x07));
        let ptr = node.refs.iter().find(|r| r.kind == "sprite_ptr").unwrap();
        assert_eq!(ptr.addr, 0x0400 + 0x3f8);
        assert_eq!(ptr.value, Some(13));
        let data = node.refs.iter().find(|r| r.kind == "sprite_data").unwrap();
        assert_eq!(data.addr, 13 * 64); // bank 0 + ptr*64 = $0340
    }

    #[test]
    fn origin_runtime_generated_when_no_candidate() {
        let cp = mk_text_cp(0x41, 0x01);
        let node = resolve_visible_node_at(&cp, 36.0, 39.0, None);
        let (result, knowledge) = resolve_visual_origin(&cp, &node, &[], "sess1");
        assert_eq!(result["classification"], "runtime_generated");
        assert_eq!(knowledge["classification"], "runtime_generated");
        // VisualElement → MemoryRange relation always present.
        let rels = knowledge["relations"].as_array().unwrap();
        assert_eq!(rels[0]["relation"], "maps-to");
    }

    #[test]
    fn origin_exact_asset_when_candidate_matches() {
        // Put a known 2KB charset into RAM at $1000 and extract it as a candidate;
        // the text node's charBase ($1000) must exact-match the candidate hash.
        let mut ram = vec![0u8; 0x10000];
        // distinct charset bytes ($1000..$1800).
        for i in 0..0x800usize {
            ram[0x1000 + i] = (i & 0xff) as u8;
        }
        ram[0x0400] = 0x41;
        let mut regs = vec![0i64; 0x40];
        regs[0x11] = 0x1b;
        regs[0x16] = 0xc8;
        // screen $0400, char $1000 (d018=0x14). The join hashes RAM at $1000
        // regardless of the char-ROM-shadow note (it reads the live checkpoint RAM).
        regs[0x18] = 0x14;
        let cp = json!({
            "ram": crate::native_snapshot::ta_u8(&ram),
            "vic": { "regs": regs, "color_ram": vec![0i64; 0x400] },
            "cia2": { "c_cia": [0x3f, 0, 0, 0] },
            "media": Value::Null,
        });
        // candidate over the 2KB at $1000 (offset 0 of a synthetic medium == $1000 RAM).
        let charset_bytes = &ram[0x1000..0x1800];
        let cands = extract_asset_candidates(charset_bytes, "sess1", Some("disk"));
        // the charset candidate hashes the whole 2KB → must match RAM hash at $1000.
        let node = resolve_visible_node_at(&cp, 36.0, 39.0, None);
        let charset = node.refs.iter().find(|r| r.kind == "charset").unwrap();
        assert_eq!(charset.addr, 0x1000 + 0x41 * 8);
        let (result, _k) = resolve_visual_origin(&cp, &node, &cands, "sess1");
        assert_eq!(result["classification"], "exact_asset", "charset bytes match the candidate");
    }
    /// Spec 843 D1 — a raster split, the case the whole feature exists for.
    ///
    /// Two different `$D018` values on two lines: the top half draws its screen from
    /// `$0400`, the bottom half from `$0c00`. A pixel in each half must resolve
    /// against ITS line, not against whichever value the frozen registers happen to
    /// hold — which for a real frame is always the LAST split, because that is what
    /// the machine was left in when the frame ended.
    ///
    /// Fails by construction before the provenance record is captured: without it
    /// both halves answer with the frozen `$D018` and the two screen addresses come
    /// out identical.
    #[test]
    fn a_raster_split_resolves_each_half_against_its_own_line() {
        // Frozen registers say screen $0c00 — the state the BOTTOM split left behind.
        let mut cp = mk_text_cp(0x41, 0x01);
        cp["vic"]["regs"][0x18] = json!(0x34); // screen $0c00 (3<<4), char $1000

        let top_y = 8i64;    // display row 1  → raster 59
        let bottom_y = 160i64; // display row 20 → raster 211

        // The provenance the capture now writes: the top lines ran with $0400.
        let mut lines = Vec::new();
        for y in 0..200i64 {
            let d018 = if y < 100 { 0x14 } else { 0x34 }; // $0400 above, $0c00 below
            lines.push(json!({
                "line": FIRST_DISPLAY_RASTER + y,
                "d011": 0x1b, "d016": 0xc8, "d018": d018,
                "bank": 0, "sprites": [],
            }));
        }
        let prov = json!({ "lines": lines });

        let top = resolve_node_at_display(&cp, 0, top_y, Some(&prov));
        let bottom = resolve_node_at_display(&cp, 0, bottom_y, Some(&prov));

        let screen_of = |n: &VisualNode| -> i64 {
            n.refs.iter().find(|r| r.kind == "screen_ram").expect("a screen_ram ref").addr
        };
        // Row 1 col 0 → index 40; row 20 col 0 → index 800.
        assert_eq!(screen_of(&top), 0x0400 + 40,
            "the top half must resolve against ITS line's $D018 ($0400), not the frozen one");
        assert_eq!(screen_of(&bottom), 0x0c00 + 800,
            "the bottom half resolves against its own line ($0c00)");
        assert_ne!(screen_of(&top) - 40, screen_of(&bottom) - 800,
            "the two halves must not share a base — that is the bug this gate exists for");

        // And without provenance both fall back to the frozen register, which is the
        // old behaviour and exactly the wrong answer for the top half.
        let top_frozen = resolve_node_at_display(&cp, 0, top_y, None);
        assert_eq!(screen_of(&top_frozen), 0x0c00 + 40,
            "with no provenance the top half answers with the bottom split's base");
    }

    /// Spec 843 D2 — the bytes that ARE the picture come back.
    ///
    /// `bitmap` and `charset` refs are 8 bytes long and carried `value: None`, so the
    /// only thing a consumer got was an address. Nothing could draw the cell, and a
    /// rip had nothing to rip.
    #[test]
    fn a_multi_byte_ref_carries_its_run() {
        // `ram` is a typed-array blob in the checkpoint, so the glyph goes in before
        // the fixture is built, not by indexing the JSON afterwards.
        let glyph: Vec<u8> = vec![0x18, 0x3c, 0x66, 0x66, 0x7e, 0x66, 0x66, 0x00];
        let mut ram = vec![0u8; 0x10000];
        ram[0x0400] = 0x41;
        for (i, b) in glyph.iter().enumerate() {
            ram[0x2000 + 0x41 * 8 + i] = *b;
        }
        let regs: Vec<i64> = {
            let mut r = vec![0i64; 0x40];
            r[0x11] = 0x1b;
            r[0x16] = 0xc8;
            r[0x18] = 0x18; // screen $0400, char $2000 — RAM, not the ROM shadow
            r
        };
        let cp = json!({
            "ram": crate::native_snapshot::ta_u8(&ram),
            "vic": { "regs": regs, "color_ram": vec![1i64; 0x400] },
            "cia2": { "c_cia": [0x3f, 0, 0, 0] },
            "media": Value::Null,
        });

        let node = resolve_node_at_display(&cp, 0, 0, None);
        let cs = node.refs.iter().find(|r| r.kind == "charset").expect("a charset ref");
        assert_eq!(cs.length, 8);
        assert_eq!(cs.bytes.as_deref(), Some(&glyph[..]),
            "the eight bytes of the glyph must be on the wire, not just its address");

        // The ROM shadow has no bytes in this image, and says so rather than
        // inventing a swatch from the RAM underneath.
        let mut shadow = mk_text_cp(0x41, 0x01);
        shadow["vic"]["regs"][0x18] = json!(0x14); // char $1000 = ROM shadow
        let node2 = resolve_node_at_display(&shadow, 0, 0, None);
        let cs2 = node2.refs.iter().find(|r| r.kind == "charset").expect("a charset ref");
        assert!(cs2.bytes.is_none(), "a ROM-shadow charset reports no run rather than RAM residue");
        assert_eq!(cs2.note.as_deref(), Some("char ROM shadow"));
    }

    /// Spec 843 D1 — a CHANGE record, not one entry per line, and a line between two
    /// splits still resolves.
    ///
    /// Writing all 312 lines cost ~19 KiB of JSON per checkpoint — 20% on top of a
    /// ~98 KiB anchor, paid by the ring in a shorter rewind window. Two entries
    /// describe a bitmap-over-text screen exactly as well, PROVIDED the resolver
    /// takes the last entry at or before the line rather than an exact match.
    #[test]
    fn a_line_between_two_splits_takes_the_split_in_force() {
        let mut cp = mk_text_cp(0x41, 0x01);
        cp["vic"]["regs"][0x18] = json!(0x34); // frozen: the bottom split

        // TWO entries for the whole frame, the way the capture now emits them.
        let prov = json!({ "lines": [
            { "line": FIRST_DISPLAY_RASTER, "d011": 0x1b, "d016": 0xc8, "d018": 0x14, "bank": 0, "sprites": [] },
            { "line": FIRST_DISPLAY_RASTER + 100, "d011": 0x1b, "d016": 0xc8, "d018": 0x34, "bank": 0, "sprites": [] },
        ]});

        let screen_of = |n: &VisualNode| -> i64 {
            n.refs.iter().find(|r| r.kind == "screen_ram").expect("a screen_ram ref").addr
        };
        // y=8 → raster 59: no entry of its own, and it must take the FIRST split.
        let top = resolve_node_at_display(&cp, 0, 8, Some(&prov));
        assert_eq!(screen_of(&top), 0x0400 + 40,
            "a line with no entry of its own takes the last split at or before it");
        // y=160 → raster 211: after the second entry.
        let bottom = resolve_node_at_display(&cp, 0, 160, Some(&prov));
        assert_eq!(screen_of(&bottom), 0x0c00 + 800, "…and below the split, the second one");
    }

}
