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
//! the node: it stays with the persisted file, as the GMod4's flash does (A2), and
//! [`restore_node`] gives a blank one that the caller replaces with the machine's own
//! (`c64re_snapshot`'s restore keeps the image across). A restored EEPROM is marked dirty,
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

/// The flash image goes on with the machine across a restore (see the module doc): move
/// `old`'s image and its bookkeeping into the restored `k`, keeping `k`'s serial state.
pub fn carry_flash(k: &mut Kawari, old: Option<&Kawari>) {
    if let Some(o) = old {
        let st = k.flash.w25_snapshot();
        k.flash = o.flash.clone();
        let mut st = st;
        st.dirty = o.flash.is_dirty();
        k.flash.w25_restore(&st);
    }
}
