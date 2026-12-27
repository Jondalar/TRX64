//! vic_draw.rs — VERBATIM per-cycle VIC-II pixel + sprite + border draw.
//!
//! This is a 1:1 port of VICE's viciisc/vicii-draw-cycle.c (cross-checked against
//! the c64re literal port vic/literal/vicii-draw-cycle.ts). Each VIC master cycle,
//! `vicii_draw_cycle` emits 8 pixels — the graphics shift register, the 8 sprite
//! shift registers (with MC / X-expand / Y-expand / priority), and the border unit
//! — into the chip's `dbuf` framebuffer, AND accumulates the $D01E/$D01F collision
//! latches. The pipeline runs ONE cycle behind (it consumes `cycle_flags_pipe`,
//! the previous cycle's flags), exactly like VICE.
//!
//! SOURCE OF TRUTH (every fn cites its line):
//!   - vice/src/viciisc/vicii-draw-cycle.c
//!   - C64ReverseEngineeringMCP/.../vic/literal/vicii-draw-cycle.ts
//!
//! The module-static pipeline state of the C lives on `VicII` (so the chip stays
//! Clone-able for COW forks); the free functions here take `&mut VicII`. The
//! already-fetched buffers (`v.gbuf`, `v.vbuf[]`, `v.cbuf[]`, `v.sprite[].data`)
//! are produced by the Φ1/Φ2 fetches in `vic.rs::tick()` before the draw runs.
//!
//! Spec 927 B2 — a machine with a Kawari draws through the `<KW = true>` instantiation
//! of the same functions: 16 pixels per cycle beside the 8 (hires pixels, legacy pixels
//! doubled, sprites and border over both, the RGB resolve), the enhanced multicolour
//! chars and sprites, and the hires sprite-background collisions. The Kawari-specific
//! work is in `kawari::video` (GPL-3.0-only, translated from the RTL); here are only
//! the calls, each behind `if KW`, so the `<false>` instantiation every stock machine
//! runs is the code it always was.
//!
//! Pure / sync / deterministic. No I/O.

use crate::kawari::video as kv;
use crate::kawari::Kawari;
use crate::render::{FB_H, FB_W};
use crate::vic::{
    cycle_get_sprite_num, cycle_get_xpos, cycle_is_check_spr_disp, cycle_is_sprite_dma1_dma2,
    cycle_is_sprite_ptr_dma0, cycle_is_visible, VicII,
};

// ── Colour resolution tokens (vicii-draw-cycle.c:30-46) ────────────────────────
// render_buffer holds these tokens; draw_colors resolves them via cregs[].
const COL_NONE: u8 = 0x10;
const COL_VBUF_L: u8 = 0x11;
const COL_VBUF_H: u8 = 0x12;
const COL_CBUF: u8 = 0x13;
const COL_CBUF_MC: u8 = 0x14;
const COL_D02X_EXT: u8 = 0x15;
const COL_D020: u8 = 0x20;
const COL_D021: u8 = 0x21;
const COL_D022: u8 = 0x22;
const COL_D023: u8 = 0x23;
const COL_D025: u8 = 0x25;
const COL_D026: u8 = 0x26;
const COL_D027: u8 = 0x27;

/// vicii-draw-cycle.c:133 — the (vmode|px) → COL token table.
const COLORS: [u8; 32] = [
    COL_D021, COL_D021, COL_CBUF, COL_CBUF, // ECM=0 BMM=0 MCM=0
    COL_D021, COL_D022, COL_D023, COL_CBUF_MC, // ECM=0 BMM=0 MCM=1
    COL_VBUF_L, COL_VBUF_L, COL_VBUF_H, COL_VBUF_H, // ECM=0 BMM=1 MCM=0
    COL_D021, COL_VBUF_H, COL_VBUF_L, COL_CBUF, // ECM=0 BMM=1 MCM=1
    COL_D02X_EXT, COL_D02X_EXT, COL_CBUF, COL_CBUF, // ECM=1 BMM=0 MCM=0
    COL_NONE, COL_NONE, COL_NONE, COL_NONE, // ECM=1 BMM=0 MCM=1
    COL_NONE, COL_NONE, COL_NONE, COL_NONE, // ECM=1 BMM=1 MCM=0
    COL_NONE, COL_NONE, COL_NONE, COL_NONE, // ECM=1 BMM=1 MCM=1
];

// =============================================================================
// SECTION  draw_graphics()  (vicii-draw-cycle.c:144)
// =============================================================================

/// vicii-draw-cycle.c:144 draw_graphics — emit one graphics pixel `i` into
/// render_buffer/pri_buffer from the gbuf shift register + the pipelined mode.
#[inline]
fn draw_graphics<const KW: bool>(v: &mut VicII, i: usize, enh_mc: Option<&Kawari>) {
    // Load new gbuf/vbuf/cbuf values at offset == xscroll.
    if i as u8 == v.xscroll_pipe {
        v.vbuf_reg = v.vbuf_pipe1_reg;
        v.cbuf_reg = v.cbuf_pipe1_reg;
        v.gbuf_reg = v.gbuf_pipe1_reg;
        v.gbuf_mc_flop = 1;
    }

    // Read pixels depending on the video mode.
    if v.vmode16_pipe2 != 0 {
        if (v.vmode11_pipe & 0x08) != 0 || (v.cbuf_reg & 0x08) != 0 {
            // mc pixels
            if v.gbuf_mc_flop != 0 {
                v.gbuf_pixel_reg = v.gbuf_reg >> 6;
            }
        } else {
            // hires pixels
            v.gbuf_pixel_reg = if v.gbuf_reg & 0x80 != 0 { 3 } else { 0 };
        }
    } else {
        // $d023 glitch kludge (MCM=0 -> 1 transition).
        if (v.vmode11_pipe & 0x08) != 0 || (v.cbuf_reg & 0x08) != 0 {
            v.gbuf_pixel_reg = if v.gbuf_reg & 0x80 != 0 { 2 } else { 0 };
        } else {
            v.gbuf_pixel_reg = if v.gbuf_reg & 0x80 != 0 { 3 } else { 0 };
        }
    }
    let px = v.gbuf_pixel_reg;

    // Shift the graphics buffer.
    v.gbuf_reg = (v.gbuf_reg << 1) & 0xff;
    v.gbuf_mc_flop ^= 1;

    // Determine pixel colour token + priority.
    let vmode = v.vmode11_pipe | v.vmode16_pipe;
    let pixel_pri = px & 0x2;
    let mut cc = COLORS[(vmode | px) as usize];

    match cc {
        COL_NONE => cc = 0,
        COL_VBUF_L => cc = v.vbuf_reg & 0x0f,
        COL_VBUF_H => cc = v.vbuf_reg >> 4,
        COL_CBUF => cc = v.cbuf_reg,
        COL_CBUF_MC => cc = v.cbuf_reg & 0x07,
        COL_D02X_EXT => cc = COL_D021 + (v.vbuf_reg >> 6),
        _ => {}
    }

    // Spec 927 — Kawari's enhanced multicolour chars (ECM=0 BMM=0 MCM=1): the cell's
    // colour picks an extended palette (H/pixel_sequencer.v:309-337,
    // F/vicii-draw-cycle.c `draw_graphics`).
    if KW && vmode == 0x04 {
        if let Some(k) = enh_mc {
            cc = kv::enhanced_mc_colour(k, v.cbuf_reg, px);
        }
    }

    v.render_buffer[i] = cc;
    v.pri_buffer[i] = pixel_pri;
}

/// vicii-draw-cycle.c:227 draw_graphics8 — the 8-pixel graphics block, with the
/// mode-register pipelining (vmode11/16 latched mid-block) and the next-cycle
/// gbuf/vbuf/cbuf pipe load.
#[inline]
fn draw_graphics8<const KW: bool>(v: &mut VicII, cycle_flags: u32, k: Option<&Kawari>) {
    let vis_en = cycle_is_visible(cycle_flags);
    let enh_mc = if KW { k.filter(|k| k.enhanced_mc_char()) } else { None };

    // Spec 927 — each lores pixel is followed by its two hires pixels
    // (F/vicii-draw-cycle.c `draw_graphics8`).
    macro_rules! px {
        ($n:expr) => {
            draw_graphics::<KW>(v, $n, enh_mc);
            if KW {
                if let Some(k) = k {
                    kv::draw_hires(v, k, 2 * $n);
                    kv::draw_hires(v, k, 2 * $n + 1);
                }
            }
        };
    }

    px!(0);
    px!(1);
    px!(2);
    px!(3);
    // pixel 4
    v.vmode16_pipe = (v.regs[0x16] & 0x10) >> 2;
    if v.color_latency {
        v.vmode11_pipe |= (v.regs[0x11] & 0x60) >> 2;
    }
    px!(4);
    px!(5);
    // pixel 6
    if v.color_latency {
        v.vmode11_pipe &= (v.regs[0x11] & 0x60) >> 2;
    }
    px!(6);
    // pixel 7
    if v.vmode16_pipe != 0 && v.vmode16_pipe2 == 0 {
        v.gbuf_mc_flop = 0;
    }
    v.vmode16_pipe2 = v.vmode16_pipe;
    px!(7);

    if !v.color_latency {
        v.vmode11_pipe = (v.regs[0x11] & 0x60) >> 2;
    }

    // Shift the pipe.
    v.vbuf_pipe1_reg = v.vbuf_pipe0_reg;
    v.cbuf_pipe1_reg = v.cbuf_pipe0_reg;
    v.gbuf_pipe1_reg = v.gbuf_pipe0_reg;
    if KW {
        let in_window = vis_en && !v.vborder;
        kv::pipe_hires(v, in_window);
    }

    // Keep gbuf 0 outside the visible area.
    if vis_en && !v.vborder {
        v.gbuf_pipe0_reg = v.gbuf;
        v.xscroll_pipe = v.regs[0x16] & 0x07;
    } else {
        v.gbuf_pipe0_reg = 0;
    }

    // Only update vbuf/cbuf in the display state.
    if vis_en && !v.vborder {
        if !v.idle_state {
            v.vbuf_pipe0_reg = v.vbuf[v.dmli];
            v.cbuf_pipe0_reg = v.cbuf[v.dmli];
            v.dmli += 1;
        } else {
            v.vbuf_pipe0_reg = 0;
            v.cbuf_pipe0_reg = 0;
        }
    } else {
        v.dmli = 0;
    }
}

// =============================================================================
// SECTION  draw_sprites()  (vicii-draw-cycle.c:304)
// =============================================================================

/// vicii-draw-cycle.c:304 get_trigger_candidates — sprites whose x (rounded to
/// the 8-pixel block) matches xpos.
#[inline]
fn get_trigger_candidates(v: &VicII, xpos: u16) -> u8 {
    let mut candidate_bits = 0u8;
    for s in 0..8 {
        if (xpos & 0x1f8) == (v.sprite_x_pipe[s] & 0x1f8) {
            candidate_bits |= 1 << s;
        }
    }
    candidate_bits
}

/// vicii-draw-cycle.c:318 trigger_sprites — start rendering a pending sprite on
/// the exact-xpos match.
#[inline]
fn trigger_sprites(v: &mut VicII, xpos: u16, candidate_bits: u8) {
    if candidate_bits == 0 || v.sprite_pending_bits == 0 {
        return;
    }
    for s in 0..8 {
        let m = 1u8 << s;
        if (candidate_bits & m) != 0
            && (v.sprite_pending_bits & m) != 0
            && (v.sprite_active_bits & m) == 0
            && (v.sprite_halt_bits & m) == 0
            && xpos == v.sprite_x_pipe[s]
        {
            v.sbuf_expx_flops |= m;
            v.sbuf_mc_flops |= m;
            v.sprite_active_bits |= m;
        }
    }
}

/// vicii-draw-cycle.c:342 draw_sprites — emit the winning sprite pixel at `i`
/// (with priority vs the foreground graphics pixel) and accumulate collisions.
#[inline]
fn draw_sprites<const KW: bool>(v: &mut VicII, i: usize, k: Option<&Kawari>) {
    if v.sprite_active_bits == 0 {
        return;
    }

    let mut active_sprite: i32 = -1;
    let mut collision_mask: u8 = 0;
    for s in (0..8).rev() {
        let m = 1u8 << s;
        if v.sprite_active_bits & m == 0 {
            continue;
        }
        // Render pixels if the shift register / pixel reg still has data.
        if v.sbuf_reg[s] != 0 || v.sbuf_pixel_reg[s] != 0 {
            if v.sprite_halt_bits & m == 0 {
                if v.sbuf_expx_flops & m != 0 {
                    if v.sprite_mc_bits & m != 0 {
                        if v.sbuf_mc_flops & m != 0 {
                            // fetch 2 bits
                            v.sbuf_pixel_reg[s] = ((v.sbuf_reg[s] >> 22) & 0x03) as u8;
                        }
                        v.sbuf_mc_flops ^= m;
                    } else {
                        // fetch 1 bit -> 0 or 2
                        v.sbuf_pixel_reg[s] = (((v.sbuf_reg[s] >> 23) & 0x01) << 1) as u8;
                    }
                    // Spec 927 — the 3-bit value of the pixel shifted out, used only if
                    // the sprite shows enhanced (F/vicii-draw-cycle.c `draw_sprites`).
                    if KW {
                        if let Some(kw) = v.kw.as_deref_mut() {
                            let pl = &kw.sbuf_plane[s];
                            kw.sbuf_idx[s] = ((((pl[2] >> 23) & 1) << 2)
                                | (((pl[1] >> 23) & 1) << 1)
                                | ((pl[0] >> 23) & 1)) as u8;
                        }
                    }
                }

                // Shift + handle expansion flags.
                if v.sbuf_expx_flops & m != 0 {
                    v.sbuf_reg[s] = (v.sbuf_reg[s] << 1) & 0xffff_ffff;
                    if KW {
                        if let Some(kw) = v.kw.as_deref_mut() {
                            for p in kw.sbuf_plane[s].iter_mut() {
                                *p = (*p << 1) & 0x00ff_ffff;
                            }
                        }
                    }
                }
                if v.sprite_expx_bits & m != 0 {
                    v.sbuf_expx_flops ^= m;
                } else {
                    v.sbuf_expx_flops |= m;
                }
            }

            if v.sbuf_pixel_reg[s] != 0 {
                active_sprite = s as i32;
                collision_mask |= m;
            }
        } else {
            v.sprite_active_bits &= !m;
        }
    }

    if collision_mask != 0 {
        let pixel_pri = v.pri_buffer[i];
        let asx = active_sprite as usize;
        let spri = v.sprite_pri_bits & (1 << asx);
        if !(pixel_pri != 0 && spri != 0) {
            if KW {
                // Spec 927 — the sprite pixel covers its two hires pixels too, and an
                // enhanced sprite's opaque pixel takes its extended-palette token
                // (F/vicii-draw-cycle.c `draw_sprites`; H/pixel_sequencer.v:398-399).
                if let (Some(k), Some(kw)) = (k, v.kw.as_deref_mut()) {
                    let token = match v.sbuf_pixel_reg[asx] {
                        1 => COL_D025,
                        2 if kw.sbuf_idx[asx] != 0
                            && k.sprite_enh() & (1 << asx) != 0
                            && v.sprite_mc_bits & (1 << asx) == 0 =>
                        {
                            kv::COL_ENH_SPRITE | ((asx as u8) << 3) | kw.sbuf_idx[asx]
                        }
                        2 => COL_D027 + asx as u8,
                        3 => COL_D026,
                        _ => COL_NONE,
                    };
                    if token != COL_NONE {
                        v.render_buffer[i] = token;
                        kw.render16[2 * i] = token;
                        kw.render16[2 * i + 1] = token;
                    }
                }
            } else {
                match v.sbuf_pixel_reg[asx] {
                    1 => v.render_buffer[i] = COL_D025,
                    2 => v.render_buffer[i] = COL_D027 + asx as u8,
                    3 => v.render_buffer[i] = COL_D026,
                    _ => {}
                }
            }
        }
        // Foreground pixel under a sprite -> sprite-background collision. Spec 927: in a
        // hires mode the background is the hires picture, two hires pixels under each
        // sprite pixel, either one counts (H/sprites.v:818-820).
        let foreground = if KW && k.is_some_and(|k| k.hires_enabled) {
            v.kw.as_deref().is_some_and(|kw| kw.fg16[2 * i] | kw.fg16[2 * i + 1] != 0)
        } else {
            pixel_pri != 0
        };
        if foreground {
            v.sprite_background_collisions |= collision_mask;
        }
    }

    // 2+ opaque sprites -> sprite-sprite collision.
    if collision_mask & collision_mask.wrapping_sub(1) != 0 {
        v.sprite_sprite_collisions |= collision_mask;
    }
}

/// vicii-draw-cycle.c:433 update_sprite_mc_bits_6569.
#[inline]
fn update_sprite_mc_bits_6569(v: &mut VicII) {
    let next_mc_bits = v.regs[0x1c];
    let toggled = next_mc_bits ^ v.sprite_mc_bits;
    v.sbuf_mc_flops &= !toggled;
    v.sprite_mc_bits = next_mc_bits;
}

/// vicii-draw-cycle.c:442 update_sprite_mc_bits_8565.
#[inline]
fn update_sprite_mc_bits_8565(v: &mut VicII) {
    let next_mc_bits = v.regs[0x1c];
    let toggled = next_mc_bits ^ v.sprite_mc_bits;
    v.sbuf_mc_flops ^= toggled & !v.sbuf_expx_flops;
    v.sprite_mc_bits = next_mc_bits;
}

/// vicii-draw-cycle.c:451 update_sprite_data — load the freshly-DMA'd sprite data
/// into the shift register at the DMA1/DMA2 Φ1 cycle.
#[inline]
fn update_sprite_data<const KW: bool>(v: &mut VicII, cycle_flags: u32) {
    if cycle_is_sprite_dma1_dma2(cycle_flags) {
        let s = cycle_get_sprite_num(cycle_flags);
        v.sbuf_reg[s] = v.sprite[s].data;
        if KW {
            if let Some(kw) = v.kw.as_deref_mut() {
                kw.sbuf_plane[s] = kw.sprite_plane[s];
            }
        }
    }
}

/// vicii-draw-cycle.c:459 update_sprite_xpos — pipe the sprite X positions.
#[inline]
fn update_sprite_xpos(v: &mut VicII) {
    for s in 0..8 {
        v.sprite_x_pipe[s] = v.sprite[s].x;
    }
}

/// vicii-draw-cycle.c:469 draw_sprites8 — the 8-pixel sprite block: per-pixel
/// trigger + draw, the DMA halt/active bookkeeping, and the per-cycle pri/expx/mc
/// register pipelining.
#[inline]
fn draw_sprites8<const KW: bool>(v: &mut VicII, cycle_flags: u32, k: Option<&Kawari>) {
    let xpos = cycle_get_xpos(cycle_flags);
    let spr_en = cycle_is_check_spr_disp(cycle_flags);

    let mut dma_cycle_0 = 0u8;
    let mut dma_cycle_2 = 0u8;
    if cycle_is_sprite_ptr_dma0(cycle_flags) {
        dma_cycle_0 = 1 << cycle_get_sprite_num(cycle_flags);
    }
    if cycle_is_sprite_dma1_dma2(cycle_flags) {
        dma_cycle_2 = 1 << cycle_get_sprite_num(cycle_flags);
    }
    let candidate_bits = get_trigger_candidates(v, xpos);

    // pixel 0
    trigger_sprites(v, xpos, candidate_bits);
    draw_sprites::<KW>(v, 0, k);
    // pixel 1
    trigger_sprites(v, xpos + 1, candidate_bits);
    draw_sprites::<KW>(v, 1, k);
    // pixel 2
    v.sprite_active_bits &= !dma_cycle_2;
    trigger_sprites(v, xpos + 2, candidate_bits);
    draw_sprites::<KW>(v, 2, k);
    // pixel 3
    v.sprite_halt_bits |= dma_cycle_0;
    trigger_sprites(v, xpos + 3, candidate_bits);
    draw_sprites::<KW>(v, 3, k);
    // pixel 4
    if spr_en {
        v.sprite_pending_bits = v.sprite_display_bits;
    }
    update_sprite_data::<KW>(v, cycle_flags);
    trigger_sprites(v, xpos + 4, candidate_bits);
    draw_sprites::<KW>(v, 4, k);
    // pixel 5
    trigger_sprites(v, xpos + 5, candidate_bits);
    draw_sprites::<KW>(v, 5, k);
    // pixel 6
    if !v.color_latency {
        update_sprite_mc_bits_8565(v);
    }
    v.sprite_pri_bits = v.regs[0x1b];
    v.sprite_expx_bits = v.regs[0x1d];
    trigger_sprites(v, xpos + 6, candidate_bits);
    draw_sprites::<KW>(v, 6, k);
    // pixel 7
    if v.color_latency {
        update_sprite_mc_bits_6569(v);
    }
    v.sprite_halt_bits &= !dma_cycle_2;
    trigger_sprites(v, xpos + 7, candidate_bits);
    draw_sprites::<KW>(v, 7, k);

    update_sprite_xpos(v);
}

// =============================================================================
// SECTION  draw_border()  (vicii-draw-cycle.c:541)
// =============================================================================

/// vicii-draw-cycle.c:541 draw_border8 — overwrite render_buffer with the border
/// colour token across a border transition (CSEL handling for the partial-cycle
/// left/right edge).
#[inline]
fn draw_border8<const KW: bool>(v: &mut VicII) {
    let csel = v.regs[0x16] & 0x8;

    // Early exit: no border this cycle.
    if !(v.border_state != 0 || v.main_border) {
        return;
    }
    // Early exit: continuous border.
    if v.border_state != 0 && v.main_border {
        v.render_buffer.fill(COL_D020);
        if KW {
            kw_border(v, 0..16);
        }
        return;
    }

    // Border transition. Spec 927: the 16 hires pixels follow the 8 (F/vicii-draw-cycle.c
    // `draw_border8`), the CSEL=0 edge at the last hires pixel.
    if csel != 0 {
        if v.border_state != 0 {
            v.render_buffer.fill(COL_D020);
            if KW {
                kw_border(v, 0..16);
            }
        }
        v.border_state = u8::from(v.main_border);
    } else {
        if v.border_state != 0 {
            for k in 0..7 {
                v.render_buffer[k] = COL_D020;
            }
            if KW {
                kw_border(v, 0..15);
            }
        }
        v.border_state = u8::from(v.main_border);
        if v.border_state != 0 {
            v.render_buffer[7] = COL_D020;
            if KW {
                kw_border(v, 15..16);
            }
        }
    }
}

/// Spec 927 — the border token over hires pixels `r`.
#[inline]
fn kw_border(v: &mut VicII, r: std::ops::Range<usize>) {
    if let Some(kw) = v.kw.as_deref_mut() {
        kw.render16[r].fill(COL_D020);
    }
}

// =============================================================================
// SECTION  draw_colors()  (vicii-draw-cycle.c:585)
// =============================================================================

/// vicii-draw-cycle.c:585 update_cregs — pull the last colour-register write into
/// the draw's local last_color_reg/value, then arm for the next.
#[inline]
fn update_cregs(v: &mut VicII) {
    v.draw_last_color_reg = v.last_color_reg;
    v.draw_last_color_value = v.last_color_value;
    v.last_color_reg = 0xff;
}

/// vicii-draw-cycle.c:592 draw_colors_6569 — resolve the pipelined pixel ring
/// (one-cycle latency) and write to dbuf. `base` = the dbuf line+offset origin.
#[inline]
fn draw_colors_6569<const KW: bool>(v: &mut VicII, k: Option<&Kawari>, base: usize, i: usize) {
    let lookup_index = (i + 1) & 0x07;
    let token = v.pixel_buffer[lookup_index] as usize;
    // Spec 868 — the override belongs HERE, at the resolve, and not where the token was
    // placed. A token says WHICH register a pixel comes from; only this line says which
    // VALUE. Riding the same lookup keeps the 6569's one-pixel colour latency intact: a
    // turbo store must be a pixel behind too, or the fast machine would draw sharper than
    // the chip does.
    //
    // And the SLOT INDEX is `i`, not `lookup_index`. This call paints screen pixel
    // `base + i + 1` — the value written here is emitted by the call that has `i ==
    // lookup_index`, which for `i == 7` is the first call of the NEXT cycle. So slot `k`
    // belongs to call `k`, and the whole array is one pixel late exactly as the register
    // is. Using `lookup_index` put each cycle's slot 0 after its own slots 1..7: a
    // rotation by one pixel every eight, invisible wherever a cycle writes one colour and
    // a wrong pixel every eight in a picture where it writes eight. Found by the UE2
    // session against real firmware — anomalous source columns at multiples of 8 only,
    // column 360 wrong in 462 of 462 drawn rows.
    v.pixel_buffer[lookup_index] = if v.subcycle_colour.mask == 0 {
        resolve::<KW>(v, k, token)
    } else {
        v.subcycle_colour.pixel(token, i).unwrap_or_else(|| resolve::<KW>(v, k, token))
    };
    if base + i < FB_W * FB_H {
        v.dbuf[base + i] = v.pixel_buffer[i];
    }
    v.pixel_buffer[i] = v.render_buffer[i];
}

/// vicii-draw-cycle.c:606 draw_colors_8565 — the no-latency path (grey-dot).
#[inline]
fn draw_colors_8565<const KW: bool>(v: &mut VicII, k: Option<&Kawari>, base: usize, i: usize) {
    let lookup_index = i;
    if i == 0 && v.pixel_buffer[lookup_index] == v.draw_last_color_reg {
        v.pixel_buffer[lookup_index] = 0x0f;
    } else {
        // Spec 868 — same override as the 6569 path, on this chip's own lookup. No
        // latency here, so `lookup_index == i` and the slot index is `i` on both paths
        // for the same reason: this call paints the pixel it resolves. The grey-dot
        // branch above is untouched — it is about a register CHANGING mid-pixel, which is
        // a different statement.
        let token = v.pixel_buffer[lookup_index] as usize;
        v.pixel_buffer[lookup_index] = if v.subcycle_colour.mask == 0 {
            resolve::<KW>(v, k, token)
        } else {
            v.subcycle_colour.pixel(token, lookup_index).unwrap_or_else(|| resolve::<KW>(v, k, token))
        };
    }
    if base + i < FB_W * FB_H {
        v.dbuf[base + i] = v.pixel_buffer[i];
    }
    v.pixel_buffer[i] = v.render_buffer[i];
}

/// A colour token to its colour index: `cregs`, and with a Kawari the enhanced-sprite
/// token through the extended palettes (F/vicii-draw-cycle.c `resolve_color`).
#[inline]
fn resolve<const KW: bool>(v: &VicII, k: Option<&Kawari>, token: usize) -> u8 {
    if KW && token & kv::COL_ENH_SPRITE as usize != 0 {
        if let Some(k) = k {
            return kv::resolve_enh(&v.cregs, k, token);
        }
    }
    v.cregs[token]
}

/// The stock draw's colour stage (the tests drive it directly).
#[cfg(test)]
fn draw_colors8(v: &mut VicII) {
    draw_colors8_g::<false>(v, None);
}

/// vicii-draw-cycle.c:626 draw_colors8 — the 8-pixel colour-resolve + dbuf store,
/// then advance dbuf_offset by 8. Spec 927: with a Kawari, then the 16 pixels of the
/// RGB frame (`kawari::video::draw_colors16`) through the palette latch.
#[inline]
fn draw_colors8_g<const KW: bool>(v: &mut VicII, k: Option<&Kawari>) {
    let offs = v.dbuf_offset;
    // Guard (= VICE: offs > VICII_DRAW_BUFFER_SIZE - 8). Our dbuf is a full frame;
    // a line never exceeds FB_W, so the per-line offset stays < FB_W-8.
    if offs > FB_W - 8 {
        return;
    }
    let base = v.dbuf_line * FB_W + offs;

    // Apply a pending colour-register write to cregs (VICE draw_colors8:682).
    if v.draw_last_color_reg != 0xff {
        v.cregs[v.draw_last_color_reg as usize] = v.draw_last_color_value;
    }
    if KW {
        kv::palette_apply(v);
    }

    if v.color_latency {
        draw_colors_6569::<KW>(v, k, base, 0);
        draw_colors_6569::<KW>(v, k, base, 1);
        draw_colors_6569::<KW>(v, k, base, 2);
        draw_colors_6569::<KW>(v, k, base, 3);
        draw_colors_6569::<KW>(v, k, base, 4);
        draw_colors_6569::<KW>(v, k, base, 5);
        draw_colors_6569::<KW>(v, k, base, 6);
        draw_colors_6569::<KW>(v, k, base, 7);
    } else {
        draw_colors_8565::<KW>(v, k, base, 0);
        draw_colors_8565::<KW>(v, k, base, 1);
        draw_colors_8565::<KW>(v, k, base, 2);
        draw_colors_8565::<KW>(v, k, base, 3);
        draw_colors_8565::<KW>(v, k, base, 4);
        draw_colors_8565::<KW>(v, k, base, 5);
        draw_colors_8565::<KW>(v, k, base, 6);
        draw_colors_8565::<KW>(v, k, base, 7);
    }
    v.dbuf_offset += 8;

    if KW {
        if let Some(k) = k {
            let mut legacy = [0u8; 8];
            legacy.copy_from_slice(&v.dbuf[base..base + 8]);
            let line = v.dbuf_line;
            kv::draw_colors16(v, k, line, offs, &legacy);
            kv::palette_take(v, k);
        }
    }

    // Spec 868 — the slots are scratch for ONE PHI2 cycle: the pixels they described
    // have just been laid down. The pending latch carries only the LAST store of the
    // cycle into `cregs`, so every other register written this cycle is brought to its
    // final value (slot 7) here, before the slots go; otherwise the next cycle would
    // paint its old colour. `cregs` is indexed by the $D0xx offset, slot r = offset - 0x20.
    // Divider 1 never sets the mask, so the loop does not run there.
    let mut mask = v.subcycle_colour.mask;
    while mask != 0 {
        let r = mask.trailing_zeros() as usize;
        v.cregs[0x20 + r] = v.subcycle_colour.slots[r][7];
        mask &= mask - 1;
    }
    v.subcycle_colour.mask = 0;

    update_cregs(v);
}

// =============================================================================
// SECTION  vicii_draw_cycle()  (vicii-draw-cycle.c:672)
// =============================================================================

/// vicii-draw-cycle.c:672 vicii_draw_cycle — the per-cycle draw entry. Resets the
/// dbuf offset at raster_cycle 1 (capturing the line being drawn), runs the four
/// 8-pixel passes on the LAGGED `cycle_flags_pipe`, then advances the pipe.
pub(crate) fn vicii_draw_cycle(v: &mut VicII, kawari: Option<&Kawari>) {
    // Reset rendering on raster cycle 1. Capture the line whose pixels we are
    // about to lay down so the full-frame dbuf indexes the correct row. (VICE
    // flushes a single-line buffer per line; we accumulate into a full frame.)
    if v.raster_cycle == 1 {
        v.dbuf_offset = 0;
        v.dbuf_line = v.draw_row();
    }

    let cycle_flags = v.cycle_flags_pipe;

    match kawari {
        Some(k) if v.kw.is_some() => {
            draw_graphics8::<true>(v, cycle_flags, Some(k));
            draw_sprites8::<true>(v, cycle_flags, Some(k));
            draw_border8::<true>(v);
            draw_colors8_g::<true>(v, Some(k));
        }
        _ => {
            draw_graphics8::<false>(v, cycle_flags, None);
            draw_sprites8::<false>(v, cycle_flags, None);
            draw_border8::<false>(v);
            draw_colors8_g::<false>(v, None);
        }
    }

    v.cycle_flags_pipe = v.cycle_flags;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vic::SpeedProfile;

    /// Spec 868 — the proof that matters: eight values written inside one PHI2 cycle
    /// come out as eight different pixels in the frame buffer, which is what makes UPic
    /// a picture rather than a 48-wide smear.
    ///
    /// It drives the colour resolve directly, because that is where the override lives;
    /// the border path above only says WHICH register each pixel comes from.
    #[test]
    fn eight_border_values_paint_eight_pixels() {
        let mut v = VicII::new();
        v.speed_profile = SpeedProfile::U64;
        v.turbo_div = 64;
        v.color_latency = false; // the 8565 path: no one-pixel pipeline to unwind here
        v.dbuf_line = 0;
        v.dbuf_offset = 0;

        // The whole cycle is border, as UPic arranges with DEN=0.
        v.render_buffer.fill(COL_D020);
        v.pixel_buffer.fill(COL_D020);

        // Eight stores, one per pixel, exactly as the unrolled loop produces them.
        for pixel in 0..8u32 {
            v.turbo_phase = pixel * 8;
            v.write_reg(0x20, (pixel as u8) + 1);
        }

        draw_colors8(&mut v);

        let row: Vec<u8> = (0..8).map(|i| v.dbuf[i]).collect();
        // The eight values arrive one per pixel. No grey dot here: it belongs to the draw
        // that applies the latch (`vicii_store` waits one draw), and these slots are what
        // the first draw shows.
        assert_eq!(
            row,
            vec![1, 2, 3, 4, 5, 6, 7, 8],
            "each pixel takes the value in force when the VIC sampled it"
        );
        assert_eq!(
            v.subcycle_colour.mask, 0,
            "the slots are scratch for one cycle and are cleared with it"
        );
    }

    /// The 6569 path, across cycle boundaries — the case the two tests around this one
    /// cannot see, and the one that was wrong.
    ///
    /// On this chip the resolve is a pixel behind the token (`lookup_index = (i + 1) & 7`),
    /// so the value a call resolves is emitted by the call with `i == lookup_index` — for
    /// `i == 7` that is the FIRST call of the next cycle. Sixteen stores over two cycles
    /// must therefore come out as sixteen consecutive pixels, and the boundary between
    /// them must be invisible.
    ///
    /// It was not. With the slot taken at `lookup_index`, each cycle's slot 0 was emitted
    /// after its own slots 1..7 — a one-pixel rotation every eight, which no single-cycle
    /// test can show and which is invisible in any program that writes one colour per
    /// cycle. UPic writes eight, and the UE2 session measured it against real firmware:
    /// anomalous source columns at multiples of 8 and nowhere else, column 360 wrong in
    /// 462 of 462 drawn rows, identical at two output scales.
    #[test]
    fn the_run_of_stores_is_unbroken_across_a_cycle_boundary() {
        let mut v = VicII::new();
        v.speed_profile = SpeedProfile::U64;
        v.turbo_div = 64;
        v.color_latency = true; // the 6569: one pixel of pipeline to carry
        v.dbuf_line = 0;
        v.dbuf_offset = 0;
        v.render_buffer.fill(COL_D020);
        v.pixel_buffer.fill(COL_D020);

        // Two cycles, eight stores each, sixteen values that a 4-bit register can still
        // tell apart. Then one idle cycle to flush the last pixel out of the pipeline.
        for cycle in 0..2u8 {
            for pixel in 0..8u32 {
                v.turbo_phase = pixel * 8;
                v.write_reg(0x20, cycle * 8 + pixel as u8);
            }
            draw_colors8(&mut v);
        }
        draw_colors8(&mut v);

        // Pixel 0 of the frame is the pipeline's own start-up — nothing has been resolved
        // into it yet — so the run begins at 1. From there it is every store, in order,
        // with the cycle boundary between the eighth and the ninth showing nothing.
        let run: Vec<u8> = (1..17).map(|i| v.dbuf[i]).collect();
        assert_eq!(
            run,
            (0..16).collect::<Vec<u8>>(),
            "sixteen stores, sixteen consecutive pixels, and no seam at the cycle boundary"
        );
    }

    /// Every colour register, not only the border: a store to `$D021`-`$D02E` inside a
    /// turbo cycle lands at the pixel it was made in, on both chips' resolve paths, and a
    /// register written in the same cycle as another keeps its own slots.
    #[test]
    fn every_colour_register_lands_at_its_pixel() {
        for latency in [false, true] {
            for reg in 0x21u8..=0x2e {
                let mut v = VicII::new();
                v.speed_profile = SpeedProfile::U64;
                v.turbo_div = 64;
                v.color_latency = latency;
                v.dbuf_line = 0;
                v.dbuf_offset = 0;
                // The whole cycle shows this register: background, a multicolour, an ECM
                // background, a sprite colour — the token is what the draw put there.
                v.render_buffer.fill(reg);
                v.pixel_buffer.fill(reg);
                // A border store in the same cycle must not leak into this register's pixels.
                v.turbo_phase = 0;
                v.write_reg(0x20, 0x0f);
                for pixel in 0..8u32 {
                    v.turbo_phase = pixel * 8;
                    v.write_reg(reg, (pixel as u8) + 1);
                }
                assert_eq!(v.subcycle_colour.get(reg).map(|s| s.slots), Some([1, 2, 3, 4, 5, 6, 7, 8]));
                draw_colors8(&mut v);
                if latency {
                    // One pixel of pipeline: flush it with a cycle that writes nothing.
                    draw_colors8(&mut v);
                    let run: Vec<u8> = (1..9).map(|i| v.dbuf[i]).collect();
                    assert_eq!(run, vec![1, 2, 3, 4, 5, 6, 7, 8], "${:04X}, 6569", 0xd000 + u16::from(reg));
                } else {
                    // Pixel 0 is the 8565's grey dot (the register it names was written
                    // this cycle), as in the border test above; 1..7 are the stores.
                    let row: Vec<u8> = (0..8).map(|i| v.dbuf[i]).collect();
                    assert_eq!(&row[1..], &[2, 3, 4, 5, 6, 7, 8], "${:04X}, 8565", 0xd000 + u16::from(reg));
                }
                assert_eq!(v.subcycle_colour.mask, 0, "cleared with the cycle");
            }
        }
    }

    /// Several colour registers stored inside ONE turbo PHI2 cycle: after the draw `cregs`
    /// must hold what the registers hold, for every one of them, not only the last store.
    #[test]
    fn every_register_stored_in_one_turbo_cycle_reaches_cregs() {
        for latency in [false, true] {
            let mut v = VicII::new();
            v.speed_profile = SpeedProfile::U64;
            v.turbo_div = 64;
            v.color_latency = latency;
            v.dbuf_line = 0;
            v.dbuf_offset = 0;
            // $D026-$D02C get 1..7, then $D025 the last store, as the game's loop does.
            for (n, reg) in (0x26u8..=0x2c).enumerate() {
                v.turbo_phase = n as u32;
                v.write_reg(reg, n as u8 + 1);
            }
            v.turbo_phase = 7;
            v.write_reg(0x25, 0x0b);
            draw_colors8(&mut v);
            draw_colors8(&mut v);
            for reg in 0x25u8..=0x2c {
                assert_eq!(
                    v.cregs[reg as usize],
                    v.regs[reg as usize] & 0x0f,
                    "cregs[${:02X}] after the cycle (latency {latency})",
                    reg
                );
            }
        }
    }

    /// The picture: the same multi-store at turbo paints the cycles after it exactly as the
    /// same values arriving at 1 MHz do.
    #[test]
    fn a_multi_store_turbo_cycle_paints_like_one_mhz() {
        let tokens = |v: &mut VicII| {
            // every pixel names one of $D025-$D02C
            for i in 0..FB_W.min(64) {
                v.render_buffer[i % 8] = 0x25 + (i % 8) as u8;
                v.pixel_buffer[i % 8] = 0x25 + (i % 8) as u8;
            }
        };
        for latency in [false, true] {
            let mut rows: Vec<Vec<u8>> = Vec::new();
            for turbo in [true, false] {
                let mut v = VicII::new();
                v.speed_profile = SpeedProfile::U64;
                v.turbo_div = if turbo { 64 } else { 1 };
                v.color_latency = latency;
                v.dbuf_line = 0;
                v.dbuf_offset = 0;
                tokens(&mut v);
                // Old colours first, drawn in: the picture starts from known values.
                for reg in 0x25u8..=0x2c {
                    v.poke_reg(reg, 0x0f);
                }
                draw_colors8(&mut v);
                for (n, reg) in (0x26u8..=0x2c).enumerate() {
                    if turbo {
                        v.turbo_phase = n as u32;
                        v.write_reg(reg, n as u8 + 1);
                    } else {
                        v.poke_reg(reg, n as u8 + 1);
                    }
                }
                if turbo {
                    v.turbo_phase = 7;
                    v.write_reg(0x25, 0x0b);
                } else {
                    v.poke_reg(0x25, 0x0b);
                }
                draw_colors8(&mut v); // the store cycle
                draw_colors8(&mut v); // flush the latch / pipeline
                draw_colors8(&mut v); // the region compared
                rows.push((24..32).map(|i| v.dbuf[i]).collect());
            }
            assert_eq!(rows[0], rows[1], "turbo vs 1 MHz picture (latency {latency})");
        }
    }

    /// The same eight stores on a 1 MHz machine: one value for the whole cycle, which is
    /// the behaviour every C64 in the corpus depends on.
    #[test]
    fn without_turbo_the_cycle_is_one_colour() {
        let mut v = VicII::new();
        v.speed_profile = SpeedProfile::C64;
        v.turbo_div = 1;
        v.color_latency = true;
        v.dbuf_line = 0;
        v.dbuf_offset = 0;
        v.render_buffer.fill(COL_D020);
        v.pixel_buffer.fill(COL_D020);

        for value in 1..=8u8 {
            v.write_reg(0x20, value);
        }
        // The latch holds the last of them; the second draw applies it (`vicii_store`).
        for cycle in 0..2 {
            v.dbuf_offset = cycle * 8;
            draw_colors8(&mut v);
        }

        // The 6569 resolves a pixel behind: pixel 0 is the one before, 1..7 are one colour.
        let row: Vec<u8> = (9..16).map(|i| v.dbuf[i]).collect();
        assert_eq!(row, vec![8; 7], "one latch, one colour: a 6510 cannot say more than one thing per cycle");
    }

    /// The 8565 takes a store the way VICE's `vicii_store` does: the cycle drawn right after
    /// it has not heard of it, the one after that applies it, with the grey dot on pixel 0
    /// and the new colour behind it — and the dot comes once.
    #[test]
    fn the_8565_applies_a_store_in_the_second_draw_and_the_dot_comes_once() {
        let mut v = VicII::new();
        v.speed_profile = SpeedProfile::C64;
        v.turbo_div = 1;
        v.color_latency = false;
        v.dbuf_line = 0;
        v.render_buffer.fill(COL_D020);
        v.pixel_buffer.fill(COL_D020);
        v.write_reg(0x20, 5); // a store between two draws
        let mut rows = Vec::new();
        for cycle in 0..3 {
            v.dbuf_offset = cycle * 8;
            draw_colors8(&mut v);
            rows.push((0..8).map(|i| v.dbuf[cycle * 8 + i]).collect::<Vec<u8>>());
        }
        assert_eq!(rows[0], vec![0; 8], "the next draw does not know the store yet");
        assert_eq!(rows[1], vec![0x0f, 5, 5, 5, 5, 5, 5, 5], "the second applies it: the dot, then the colour");
        assert_eq!(rows[2], vec![5; 8], "and the dot does not come again");
    }
}
