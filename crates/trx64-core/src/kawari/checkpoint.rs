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
