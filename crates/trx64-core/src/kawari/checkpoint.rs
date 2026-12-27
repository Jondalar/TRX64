//! kawari/checkpoint — the checkpoint's optional `"kawari"` node (spec 927 §4, B1.13).
//!
//! SPDX-License-Identifier: GPL-3.0-only — derived from vicii-kawari, see `mod.rs`.
//!
//! Present only on a machine with Kawari on; a checkpoint without it restores Kawari
//! off, which is what every checkpoint written before spec 927 means. The node is the
//! `Kawari` struct as serde writes it, plus the VRAM as a `{ $ta: "Uint8Array" }` blob
//! (`kawari.vram`, a raw slot of the checkpoint ring). IDMA/EDMA are bit 4 of the VIC's
//! own `irq_status` / `regs[0x1a]` and travel with the VIC node. The `.vsf` export
//! never sees this node: VICE's snapshot has no Kawari module.

use super::*;
use crate::native_snapshot::{ta_u8, ta_u8_decode};

/// The `"kawari"` node of a machine with Kawari on.
pub fn capture_node(k: &Kawari) -> serde_json::Value {
    let mut node = serde_json::to_value(k).unwrap_or(serde_json::Value::Null);
    if let Some(o) = node.as_object_mut() {
        o.insert("vram".into(), ta_u8(&k.vram));
    }
    node
}

/// Rebuild Kawari from its node. A node without a 64 KiB VRAM blob is refused.
pub fn restore_node(node: &serde_json::Value) -> Result<Kawari, String> {
    let vram = node
        .get("vram")
        .and_then(ta_u8_decode)
        .filter(|v| v.len() == VRAM_BYTES)
        .ok_or_else(|| format!("restore kawari: `vram` must be a {VRAM_BYTES}-byte Uint8Array"))?;
    let mut k: Kawari =
        serde_json::from_value(node.clone()).map_err(|e| format!("restore kawari: {e}"))?;
    k.vram = vram;
    Ok(k)
}

/// Spec 927 B2 — the picture state into the `"kawari"` node: `video` (counters, fetch
/// latches, pixel pipe, sprite planes, palette latch — `video::KawariVideo` as serde
/// writes it) and, unless `omit_framebuffer` (Spec 807: the per-frame producers leave
/// the frames out), the two RGB frames as `fb` / `fbStable` blobs — raw slots of the
/// checkpoint ring, 1040 × 312 × 3 bytes each.
pub fn capture_video(node: &mut serde_json::Value, vic: &crate::vic::VicII, omit_framebuffer: bool) {
    let (Some(o), Some(kw)) = (node.as_object_mut(), vic.kw.as_deref()) else {
        return;
    };
    o.insert("video".into(), serde_json::to_value(kw).unwrap_or(serde_json::Value::Null));
    if !omit_framebuffer {
        o.insert("fb".into(), ta_u8(&kw.dbuf));
        o.insert("fbStable".into(), ta_u8(&kw.displayed));
    }
}

/// Spec 927 B2 — put the picture state of a `"kawari"` node on the VIC. A node without
/// `video` (written before B2) gives a fresh one; a frame blob of the wrong size is
/// left out (the frame then stays black until the next frame is drawn).
pub fn restore_video(node: &serde_json::Value, vic: &mut crate::vic::VicII) -> Result<(), String> {
    let mut kw: video::KawariVideo = match node.get("video") {
        Some(v) if !v.is_null() => {
            serde_json::from_value(v.clone()).map_err(|e| format!("restore kawari.video: {e}"))?
        }
        _ => video::KawariVideo::new(),
    };
    if let Some(fb) = node.get("fb").and_then(ta_u8_decode).filter(|v| v.len() == video::KW_FB_BYTES) {
        kw.dbuf = fb;
    }
    if let Some(fb) = node.get("fbStable").and_then(ta_u8_decode).filter(|v| v.len() == video::KW_FB_BYTES) {
        kw.displayed = fb;
    }
    vic.kw = Some(Box::new(kw));
    Ok(())
}
