//! kawari/engines — VRAM copy up/down, fill, the blitter, and the DRAM↔VRAM DMA
//! (spec 927 §2.5; H/registers_common.vi:1560-1615 start, 1974-2310 run).
//!
//! SPDX-License-Identifier: GPL-3.0-only — derived from vicii-kawari, see `mod.rs`.
//!
//! Rates are the RTL's, counted in dot4x clocks (32 per 6510 cycle): a copy moves one
//! byte per four clocks (8 per cycle), a fill one per clock (32 per cycle; the fork
//! misses one call and does 31 [927 §6.1.3]), the blitter walks its 8-state loop once
//! per eight clocks. The DMA moves one byte per phi1 slot the VIC hands it.

use super::*;

impl Kawari {
    /// Pixels per byte of the blitter: 4 in the 2-bit mode (`hires_mode == 3'b011`),
    /// else 2 (H/registers_common.vi:441).
    #[inline]
    fn ppb(&self) -> u8 {
        if self.hires_mode == 0b011 {
            4
        } else {
            2
        }
    }

    /// A store to `$D03B` with both port functions at 3: start an engine. The lowest
    /// set bit picks it (an `if / else if` chain on `dbi[0..6]`); the fork compares the
    /// whole value [927 §6.1.5]. The operands are the ports' registers as they are now.
    pub(super) fn engine_start(&mut self, vic: &mut VicII, v: u8) {
        let p1 = u16::from_be_bytes([self.port_hi[0], self.port_lo[0]]);
        let p2 = u16::from_be_bytes([self.port_hi[1], self.port_lo[1]]);
        let num = u16::from_be_bytes([self.port_idx[1], self.port_idx[0]]);
        if v & 0x01 != 0 {
            self.copy_dst = p1;
            self.copy_src = p2;
            self.copy_num = num;
            self.copy_state = 0;
            self.copy_dir = false;
            self.copy_done = false;
        } else if v & 0x02 != 0 {
            self.copy_dst = p1.wrapping_add(num).wrapping_sub(1);
            self.copy_src = p2.wrapping_add(num).wrapping_sub(1);
            self.copy_num = num;
            self.copy_state = 0;
            self.copy_dir = true;
            self.copy_done = false;
        } else if v & 0x04 != 0 {
            self.fill_dst = p1;
            self.fill_num = num;
            self.fill_val = self.port_lo[1];
            self.fill_done = false;
        } else if v & 0x08 != 0 {
            // DRAM → VRAM: VRAM at port 1, the C64 address at port 2.
            self.copy_dst = p1;
            self.dma_addr = p2;
            self.dma_num = num;
            self.copy_dir = false;
            self.dma_done = false;
        } else if v & 0x10 != 0 {
            // VRAM → DRAM: the C64 address at port 1, VRAM at port 2.
            self.dma_addr = p1;
            self.copy_src = p2;
            self.dma_num = num;
            self.copy_dir = true;
            self.dma_done = false;
        } else if v & 0x20 != 0 {
            let ppb = self.ppb() as u16;
            let base = u16::from_be_bytes([self.port_idx[0], self.port_idx[1]]);
            self.blit.width = self.op1 & 0x3ff;
            self.blit.height = self.op2 & 0x3ff;
            self.blit.src_ptr = base
                .wrapping_add(p1 / ppb)
                .wrapping_add(self.port_lo[1] as u16 * self.port_hi[1] as u16);
            self.blit.src_x = self.port_lo[0] & 3;
            self.blit.src_stride = self.port_hi[1];
        } else if v & 0x40 != 0 {
            let ppb = self.ppb() as u16;
            let base = u16::from_be_bytes([self.port_idx[0], self.port_idx[1]]);
            self.blit.flags = (self.op1 >> 8) as u8;
            self.blit.dst_ptr = base
                .wrapping_add(p1 / ppb)
                .wrapping_add(self.port_lo[1] as u16 * self.port_hi[1] as u16);
            self.blit.dst_x = self.port_lo[0] & 3;
            self.blit.dst_stride = self.port_hi[1];
            self.blit.done = false;
            self.blit.state = 0;
            self.blit.init = true;
        }
        self.sync_dma_port(vic);
    }

    /// An engine finished: the done mark and IDMA (H/registers_common.vi:2010-2073).
    fn complete(&mut self, vic: &mut VicII) {
        self.port_idx = [0, 0];
        vic.kawari_idma_set();
    }

    /// Hand the VIC what its next transfer slot needs.
    pub(super) fn sync_dma_port(&self, vic: &mut VicII) {
        let p = &mut vic.kawari_dma;
        p.armed = !self.dma_done && self.dma_num > 0;
        p.to_dram = self.copy_dir;
        p.addr = self.dma_addr;
        p.src = self.copy_src;
    }

    /// The DMA half of one 6510 cycle (H/registers_common.vi:2035-2073): take the byte
    /// the VIC's phi1 slot moved, if it carried one, then the completion check. Only a
    /// slot the PLA maps to RAM takes a VRAM→DRAM byte (the fork ignores the PLA and
    /// uses other slots [927 §6.1.2]); n = 0 moves nothing and completes [927 §6.1.4].
    pub(super) fn dma_cycle(&mut self, vic: &mut VicII, ram: &mut [u8; 0x10000]) {
        let hit = vic.kawari_dma.hit;
        if hit {
            vic.kawari_dma.hit = false;
            let (data, abs, is_ram) = (vic.kawari_dma.data, vic.kawari_dma.abs, vic.kawari_dma.ram);
            if self.copy_dir {
                // The byte came off VRAM at `copy_src` in the VIC's slot (`kawari_dma_slot`).
                if self.cp_dbg.is_some() {
                    self.vram_watch(false, self.copy_src, data, super::debug::VramSource::Dma as u8);
                }
                if is_ram {
                    let old = ram[abs as usize];
                    ram[abs as usize] = data;
                    self.log(2, abs, old, data);
                }
                self.dbo = data;
                self.copy_src = self.copy_src.wrapping_add(1);
            } else {
                let dst = self.copy_dst;
                self.vram_store(dst, data, super::debug::VramSource::Dma as u8);
                self.copy_dst = self.copy_dst.wrapping_add(1);
            }
            self.dma_addr = self.dma_addr.wrapping_add(1);
            self.dma_num = self.dma_num.wrapping_sub(1);
        }
        if self.dma_num == 0 {
            self.dma_done = true;
            self.complete(vic);
        }
        self.sync_dma_port(vic);
    }

    /// One dot4x clock of copy, fill and blitter, in the RTL's order.
    pub(super) fn clock(&mut self, vic: &mut VicII) {
        // ── Copy (H/registers_common.vi:1974-2015) ──
        if self.copy_num > 0 {
            if self.copy_state == 2 {
                // The byte the read in state 0 addressed; no write lands on `src`
                // between, so the source byte is read here.
                let data = self.vram_load(self.copy_src, super::debug::VramSource::Copy as u8);
                if self.flag_regs_overlay {
                    // Into the overlay (since 1.16): `write_ram(1, dst[7:0], .., 1, 0)` —
                    // as a CPU write, never persisted [927 §6.1.6].
                    self.overlay_write(self.copy_dst as u8, data, true, false);
                } else {
                    let dst = self.copy_dst;
                    self.vram_store(dst, data, super::debug::VramSource::Copy as u8);
                }
                self.copy_num -= 1;
                if self.copy_dir {
                    self.copy_src = self.copy_src.wrapping_sub(1);
                    self.copy_dst = self.copy_dst.wrapping_sub(1);
                } else {
                    self.copy_src = self.copy_src.wrapping_add(1);
                    self.copy_dst = self.copy_dst.wrapping_add(1);
                }
            }
            self.copy_state = (self.copy_state + 1) & 3;
        } else if !self.copy_done {
            self.copy_done = true;
            self.complete(vic);
        }
        // ── Fill (H/registers_common.vi:2016-2029) ──
        if self.fill_num > 0 {
            let dst = self.fill_dst;
            let val = self.fill_val;
            self.vram_store(dst, val, super::debug::VramSource::Fill as u8);
            self.fill_dst = self.fill_dst.wrapping_add(1);
            self.fill_num -= 1;
        } else if !self.fill_done {
            self.fill_done = true;
            self.complete(vic);
        }
        // ── Blitter (H/registers_common.vi:2074-2310) ──
        if !self.blit.done {
            self.blit_clock(vic);
        }
    }

    /// One state of the blitter's 8-state loop. Reads come two clocks after their
    /// address (state 1 → 3, 3 → 5) from block RAM no other write reaches between, so
    /// the byte is read where the RTL samples it. The RTL's blocking assignments run in
    /// the order written; so do these. Widths: positions 9 bits, line and pixel counts
    /// 10 bits, the `avail` counters 3 bits.
    fn blit_clock(&mut self, vic: &mut VicII) {
        let ppb = self.ppb();
        // A source or destination read, for the VRAM watch once `b` is done with.
        let mut read: Option<(u16, u8)> = None;
        let b = &mut self.blit;
        let align_of = |x: u8| if ppb == 2 { x & 1 } else { x & 3 };
        match b.state {
            0 => {
                if b.init {
                    b.src_cur = b.src_ptr;
                    b.dst_cur = b.dst_ptr;
                    b.dst_align = align_of(b.dst_x);
                    b.src_align = align_of(b.src_x);
                    b.src_avail = 0;
                    b.dst_avail = 0;
                    b.out_avail = 0;
                    b.pixels_written = 0;
                    b.src_pos = 0;
                    b.dst_pos = 0;
                    b.line = 0;
                    b.init = false;
                }
            }
            3 => {
                if b.dst_avail == 0 {
                    b.dst_avail = ppb;
                    let a = b.dst_cur.wrapping_add(b.dst_pos);
                    b.d = self.vram[a as usize];
                    read = Some((a, b.d));
                }
            }
            5 => {
                if b.src_avail == 0 {
                    b.src_avail = ppb;
                    let a = b.src_cur.wrapping_add(b.src_pos);
                    b.s = self.vram[a as usize];
                    read = Some((a, b.s));
                    b.src_pos = (b.src_pos + 1) & 0x1ff;
                }
                if b.dst_align != 0 {
                    if ppb == 2 {
                        b.o = b.d >> 4;
                        b.d <<= 4;
                        b.out_avail = 1;
                        b.dst_avail = 1;
                    } else {
                        let sh = 2 * b.dst_align;
                        b.o = b.d >> (8 - sh);
                        b.d <<= sh;
                        b.out_avail = b.dst_align;
                        b.dst_avail = 4 - b.dst_align;
                    }
                    b.dst_align = 0;
                }
                if b.src_align != 0 {
                    if ppb == 2 {
                        b.s <<= 4;
                        b.src_avail = b.src_avail.wrapping_sub(1) & 7;
                    } else {
                        b.s <<= 2 * b.src_align;
                        b.src_avail = 4 - b.src_align;
                    }
                    b.src_align = 0;
                }
            }
            6 => {
                let bits = 8 / ppb; // 4 or 2 bits per pixel
                let hi = |x: u8| x >> (8 - bits);
                if b.pixels_written < b.width {
                    let (s, d) = (hi(b.s), hi(b.d));
                    let key = if ppb == 2 { b.flags >> 4 } else { (b.flags >> 4) & 3 };
                    if b.flags & 0x08 != 0 && s == key {
                        b.o = b.o << bits | d; // transparent
                    } else {
                        match b.flags & 7 {
                            0 => b.o = b.o << bits | s,
                            1 => b.o = b.o << bits | (s | d),
                            2 => b.o = b.o << bits | (s & d),
                            3 => b.o = b.o << bits | (s ^ d),
                            _ => {}
                        }
                    }
                    b.d <<= bits;
                    b.s <<= bits;
                    b.src_avail = b.src_avail.wrapping_sub(1) & 7;
                    b.pixels_written = (b.pixels_written + 1) & 0x3ff;
                } else {
                    b.o = b.o << bits | hi(b.d);
                    b.d <<= bits;
                }
                b.dst_avail = b.dst_avail.wrapping_sub(1) & 7;
                b.out_avail = (b.out_avail + 1) & 7;
            }
            7 => {
                if b.out_avail == ppb {
                    let a = b.dst_cur.wrapping_add(b.dst_pos);
                    let o = b.o;
                    b.out_avail = 0;
                    b.dst_pos = (b.dst_pos + 1) & 0x1ff;
                    let mut finished = false;
                    if b.pixels_written >= b.width {
                        b.pixels_written = 0;
                        b.dst_pos = 0;
                        b.dst_cur = b.dst_cur.wrapping_add(b.dst_stride as u16);
                        b.line = (b.line + 1) & 0x3ff;
                        b.dst_align = align_of(b.dst_x);
                        b.src_pos = 0;
                        b.src_cur = b.src_cur.wrapping_add(b.src_stride as u16);
                        b.src_align = align_of(b.src_x);
                        b.src_avail = 0;
                        finished = b.line == b.height;
                    }
                    if finished {
                        b.done = true;
                    }
                    self.vram_store(a, o, super::debug::VramSource::Blitter as u8);
                    if finished {
                        // The done mark is `$D03D` = 0 (port_hi_2), not the indexes.
                        self.port_hi[1] = 0;
                        vic.kawari_idma_set();
                    }
                }
            }
            _ => {}
        }
        if let Some((a, v)) = read {
            if self.cp_dbg.is_some() {
                self.vram_watch(false, a, v, super::debug::VramSource::Blitter as u8);
            }
        }
        self.blit.state = (self.blit.state + 1) & 7;
    }
}
