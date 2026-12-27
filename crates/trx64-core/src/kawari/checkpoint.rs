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
//!
//! B3 adds, as blobs: the co-processor core (`coproc_core`, `KawariCpu::to_bytes`; its
//! wrapper `cp` and the SPI master `spi` are serde fields), the settings EEPROM with its
//! 2 KiB image and serial state (`eeprom_chip`, `M95160::to_bytes`), and the flash chip's
//! serial state (`flash_serial`, `W25q16State::to_bytes`). The 2 MiB flash image is not in
//! the node but beside it, as the checkpoint's top-level `kawariFlash` blob, pooled by the
//! ring like `cartFlash`: [`restore_node`] gives a blank flash, and the caller puts the
//! checkpoint's image on it ([`restore_flash`]) or, for a checkpoint written before the
//! image rode in it, the machine's own ([`carry_flash`]). A restored EEPROM is marked dirty,
//! as a cartridge EEPROM's restore is: the host writes it back.

use super::*;
use crate::native_snapshot::{ta_u8, ta_u8_decode};

/// The `"kawari"` node of a machine with Kawari on.
pub fn capture_node(k: &Kawari) -> serde_json::Value {
    let mut node = serde_json::to_value(k).unwrap_or(serde_json::Value::Null);
    if let Some(o) = node.as_object_mut() {
        o.insert("vram".into(), ta_u8(&k.vram));
        o.insert("coproc_core".into(), ta_u8(&k.cpu.to_bytes()));
        o.insert("eeprom_chip".into(), ta_u8(&k.eeprom.to_bytes()));
        o.insert("flash_serial".into(), ta_u8(&k.flash.w25_snapshot().to_bytes()));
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
    // A node written before B3 has none of the three: the configuration's parts stay.
    if let Some(b) = node.get("coproc_core").and_then(ta_u8_decode) {
        k.cpu = crate::kawari_cpu::KawariCpu::from_bytes(&b)
            .ok_or("restore kawari: `coproc_core` is not a co-processor state")?;
    }
    if let Some(b) = node.get("eeprom_chip").and_then(ta_u8_decode) {
        let e = M95160::from_bytes(&b).ok_or("restore kawari: `eeprom_chip` is not an M95160 state")?;
        k.eeprom.restore_state(&e);
    }
    if let Some(b) = node.get("flash_serial").and_then(ta_u8_decode) {
        let mut st = crate::spi_flash::W25q16State::from_bytes(&b)
            .ok_or("restore kawari: `flash_serial` is not a W25Q16JV state")?;
        st.dirty = false;
        k.flash.w25_restore(&st);
    }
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

/// The flash image goes on with the machine across a restore (see the module doc): move
/// `old`'s image and its bookkeeping into the restored `k`, keeping `k`'s serial state.
/// Put the checkpoint's flash image (`kawariFlash`) on a Kawari rebuilt by [`restore_node`].
/// The serial state stays the node's. The image is dirty when the node says so, or when it
/// differs from the flash the machine had (`old`, `None` = none), so the host writes the
/// restored image to the flash file; an unchanged image writes nothing.
pub fn restore_flash(k: &mut Kawari, img: &[u8], old: Option<&Kawari>) {
    let mut st = k.flash.w25_snapshot();
    k.flash.load_image(img);
    st.dirty = st.dirty || old.map_or(true, |o| o.flash.image() != k.flash.image());
    k.flash.w25_restore(&st);
}

/// A checkpoint without `kawariFlash` (written before the image rode in it): the machine's
/// own image goes on, with the node's serial state.
pub fn carry_flash(k: &mut Kawari, old: Option<&Kawari>) {
    if let Some(o) = old {
        let st = k.flash.w25_snapshot();
        k.flash = o.flash.clone();
        let mut st = st;
        st.dirty = o.flash.is_dirty();
        k.flash.w25_restore(&st);
    }
}

/// Spec 927 §5.10 — what the monitor keeps about the co-processor outside the machine state
/// goes on across a restore, as the C64's history ring does: its instruction history, its
/// store ring and the debug state installed for the advance.
pub fn carry_debug(k: &mut Kawari, old: Option<&mut Kawari>) {
    if let Some(o) = old {
        std::mem::swap(&mut k.cp_hist, &mut o.cp_hist);
        std::mem::swap(&mut k.cp_stores, &mut o.cp_stores);
        k.cp_dbg = o.cp_dbg.take();
    }
}
