//! vsf_export.rs — `.c64re` machine → **VICE-x64sc-loadable** `.vsf` (Spec 791.5,
//! the "Rest und retour" return trip). The existing `vsf::save_vsf` emits the
//! *c64re-own* compact framing, which VICE cannot load; this emits each module in
//! VICE's EXACT `*_snapshot_read_module` field order + size so a real `x64sc`
//! binary loads and resumes it.
//!
//! Modelled fields (regs, RAM, colour RAM, VIC state, CIA/SID regs, cart lines)
//! come from our machine — which is a viciisc-faithful port, so they map 1:1.
//! VICE-internal sub-structures we do NOT model (the interrupt controller, the
//! VIC `draw_cycle` pipeline + the ~121 KB `raster_snapshot`
//! draw-buffer) are emitted **zeroed at their exact byte size** — VICE re-derives
//! them as it runs (a one-frame redraw). Module byte sizes are the ones a real
//! x64sc VSF carries: MAINCPU 103, C64MEM 65555, CIA 77, SID 36, VIC-IISC 123415.

use crate::Machine;

/// Little push-helpers onto a byte buffer (VICE is little-endian; CLOCK = qword).
struct W {
    buf: Vec<u8>,
}
impl W {
    fn new() -> Self {
        W { buf: Vec::new() }
    }
    fn b(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn w(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn dw(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn clock(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes()); // SMW_CLOCK = qword
    }
    fn ba(&mut self, v: &[u8]) {
        self.buf.extend_from_slice(v);
    }
    fn zeros(&mut self, n: usize) {
        self.buf.resize(self.buf.len() + n, 0);
    }
    /// Pad with zeros up to an exact data length (fills un-modelled tail sub-structures).
    fn pad_to(&mut self, n: usize) {
        if self.buf.len() < n {
            let need = n - self.buf.len();
            self.zeros(need);
        }
    }
}

const NAME_LEN: usize = 16;

/// Emit a VICE module: name(16, zero-padded) + major + minor + size(dword, TOTAL
/// module bytes incl. this 22-byte header) + data.
fn module(out: &mut Vec<u8>, name: &str, major: u8, minor: u8, data: &[u8]) {
    let mut nm = [0u8; NAME_LEN];
    let nb = name.as_bytes();
    nm[..nb.len().min(NAME_LEN)].copy_from_slice(&nb[..nb.len().min(NAME_LEN)]);
    out.extend_from_slice(&nm);
    out.push(major);
    out.push(minor);
    let total = (22 + data.len()) as u32;
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(data);
}

/// The 58-byte VICE file header for an x64sc snapshot (machine "C64SC", snapshot
/// version 2.0, VICE 3.10 stamp — matches what x64sc writes; the version stamp is
/// informational, `snapshot_open` gates on magic + machine name).
fn file_header() -> Vec<u8> {
    let mut h = Vec::with_capacity(58);
    let mut magic = [0u8; 19];
    let ms = b"VICE Snapshot File\x1a";
    magic.copy_from_slice(ms);
    h.extend_from_slice(&magic); // 19
    h.push(2); // major
    h.push(0); // minor
    let mut mach = [0u8; 16];
    mach[..5].copy_from_slice(b"C64SC");
    h.extend_from_slice(&mach); // 16
    let mut vm = [0u8; 13];
    vm[..13].copy_from_slice(b"VICE Version\x1a");
    h.extend_from_slice(&vm); // 13
    h.extend_from_slice(&[3, 10, 0, 0, 0, 0, 0, 0]); // viceversion(4)+svn(4)
    debug_assert_eq!(h.len(), 58);
    h
}

fn maincpu(m: &Machine) -> Vec<u8> {
    let mut w = W::new();
    w.clock(m.c64_core.clk); // maincpu_clk (8)
    w.b(m.c64_core.reg_a);
    w.b(m.c64_core.reg_x);
    w.b(m.c64_core.reg_y);
    w.b(m.c64_core.reg_sp);
    w.w(m.c64_core.reg_pc);
    w.b(m.c64_core.status());
    w.dw(0); // last_opcode_info
    w.dw(0); // ane_log_level
    w.dw(0); // lxa_log_level
    // interrupt_write_snapshot + new + sc — the interrupt controller. These CLOCKs are
    // TIMESTAMPS (not scheduled alarms): a real x64sc VSF carries them as 0 and resumes
    // fine (verified against the reference), so 0 is correct here — do NOT use CLOCK_MAX.
    // (Contrast the CART freeze/NMI ALARM times, which MUST be CLOCK_MAX — see c64cart.)
    w.pad_to(103);
    w.buf
}

fn c64mem(m: &Machine) -> Vec<u8> {
    let mut w = W::new();
    w.b(m.port_data); // pport.data ($01)
    w.b(m.port_dir); // pport.dir ($00)
    // export.exrom / export.game — cart lines (1 = inactive / no cart pulling low).
    let (exrom, game) = cart_lines(m);
    w.b(exrom);
    w.b(game);
    w.ba(&m.ram[..]); // 64K
    // pport tail (data_out/data_read/dir_read + fall-off timing) — benign defaults.
    w.b(m.port_data); // data_out
    w.b(m.port_data); // data_read
    w.b(m.port_dir); // dir_read
    w.dw(0); // data_set_clk_bit6
    w.dw(0); // data_set_clk_bit7
    w.b(0); // data_set_bit6
    w.b(0); // data_set_bit7
    w.b(0); // data_falloff_bit6
    w.b(0); // data_falloff_bit7
    w.buf
}

fn cart_lines(m: &Machine) -> (u8, u8) {
    // export.exrom/game are stored ACTIVE-something in VICE; with no cart both are
    // released. A cartridge module (follow-up) will drive these; for now derive from
    // whether a cart is present (crude — refined with the C64CART export slice).
    if m.cartridge.is_some() {
        (0, 0)
    } else {
        (1, 1)
    }
}

/// CIA1 / CIA2: VICE's own `ciacore_snapshot_write_module` (2.5, 77 bytes), written
/// from a copy of the chip (vsf.rs `cia_module_body`).
fn cia(c: &crate::ciacore::CiaCore) -> Vec<u8> {
    crate::vsf::cia_module_body(c)
}

fn sid(m: &Machine) -> Vec<u8> {
    let mut w = W::new();
    w.b(1); // num_sids (single SID)
    w.b(1); // sound on
    w.b(0); // engine (fastsid=0; benign — VICE re-inits from model)
    w.b(0); // model (6581/8580 marker; 0 acceptable)
    w.ba(&m.sid_regs[0..32]); // sid_get_siddata(0)
    w.buf
}

fn vic_iisc(m: &Machine) -> Vec<u8> {
    let v = &m.vic;
    let mut w = W::new();
    w.b(m.model().vicii_id); // model (VICE VICII_MODEL_*: 0 = 6569, 3 = 6567R8, 6 = 6572)
    // Spec 927 — Kawari stays out of the `.vsf`: VICE's VIC-II has no bit 4 in the IRQ
    // latch or mask (IDMA/EDMA), and Kawari's own state has no module here.
    let mut regs = [0u8; 64];
    regs.copy_from_slice(&v.regs[0..64]);
    regs[0x1a] &= 0x0f;
    w.ba(&regs); // 64 registers
    w.dw(v.raster_cycle as u32);
    w.dw(v.cycle_flags);
    w.dw(v.raster_line as u32);
    w.b(v.start_of_frame as u8);
    let latch = v.irq_status & 0x0f;
    w.b(latch | if latch & regs[0x1a] != 0 { 0x80 } else { 0 });
    w.dw(v.raster_irq_line as u32);
    w.b(v.raster_irq_triggered as u8);
    w.ba(&v.vbuf[0..40]);
    w.ba(&v.cbuf[0..40]);
    w.b(v.gbuf);
    w.dw(v.dbuf_offset as u32);
    // dbuf (520-byte draw line) — emit ours.
    let mut dbuf = [0u8; 520];
    for (i, s) in dbuf.iter_mut().enumerate() {
        *s = v.dbuf.get(i).copied().unwrap_or(0);
    }
    w.ba(&dbuf);
    w.dw(v.ysmooth as u32);
    w.b(v.allow_bad_lines as u8);
    w.b(v.sprite_sprite_collisions);
    w.b(v.sprite_background_collisions);
    w.b(v.clear_collisions);
    w.dw(v.idle_state as u32);
    w.dw(v.vcbase as u32);
    w.dw(v.vc as u32);
    w.dw(v.rc as u32);
    w.dw(v.vmli as u32);
    w.dw(v.bad_line as u32);
    w.b(0); // light_pen.state
    w.b(0); // light_pen.triggered
    w.dw(0); // light_pen.x
    w.dw(0); // light_pen.y
    w.dw(0); // light_pen.x_extra_bits
    w.clock(0); // light_pen.trigger_cycle
    w.b(v.reg11_delay);
    w.dw(v.prefetch_cycles as u32);
    w.dw(v.sprite_display_bits as u32);
    w.b(v.sprite_dma);
    w.b(v.last_color_reg);
    w.b(v.last_color_value);
    w.b(v.last_read_phi1);
    w.b(v.last_bus_phi2);
    w.b(v.vborder as u8);
    w.b(v.set_vborder as u8);
    w.b(v.main_border as u8);
    w.b(v.refresh_counter);
    // colour RAM (0x400, low nibble) from io_shadow[$0800..].
    let mut cr = [0u8; 0x400];
    for (i, c) in cr.iter_mut().enumerate() {
        *c = m.io_shadow[0x0800 + i] & 0x0f;
    }
    w.ba(&cr);
    // sprites 8 × (data DW, mc B, mcbase B, pointer B, exp_flop B, x DW).
    for i in 0..crate::vic::NUM_SPRITES {
        let sp = &v.sprite[i];
        w.dw(sp.data);
        w.b(sp.mc);
        w.b(sp.mcbase);
        w.b(sp.pointer);
        w.b(sp.exp_flop);
        w.dw(sp.x as u32);
    }
    // draw_cycle pipeline (174 bytes) — mid-cycle render pipeline, VICE re-derives.
    w.zeros(174);
    // raster_snapshot: current_line + draw_buffer geometry + the zeroed draw-buffer.
    w.dw(v.raster_line as u32); // current_line
    w.dw(384); // draw_buffer_width
    w.dw(312); // draw_buffer_height
    w.dw(384); // draw_buffer_pitch
    w.zeros(121344); // draw_buffer_padded_allocations[0] (VICE re-derives the picture)
    w.buf
}

// ── EasyFlash cartridge (C64CART + CARTEF + FLASH040EF×2) ────────────────────────
const EF_FLASH_SIZE: usize = 0x80000; // 512 KiB per flash chip (lo/hi)
const EF_CART_RAM_SIZE: usize = 0x100; // 256-byte IO2 RAM
const EF_ERASE_MASK_SIZE: usize = 8;
const CARTRIDGE_EASYFLASH: u32 = 32; // VICE cart type id

/// Generic C64CART module (66 bytes) — tells VICE the cart TYPE so it dispatches to
/// the EasyFlash reader for CARTEF/FLASH040EF. game/exrom/ultimax are re-derived by
/// VICE from register_00/02 when it applies the EF config, so best-effort here.
fn c64cart(st: &crate::cart::CartState) -> Vec<u8> {
    let mut w = W::new();
    w.b(1); // number_of_carts
    w.dw(CARTRIDGE_EASYFLASH); // mem_cartridge_type
    w.b(0); // export.game
    w.b(0); // export.exrom
    w.dw(st.current_bank as u32); // romh_bank
    w.dw(st.current_bank as u32); // roml_bank
    w.b(0); // export_ram
    w.b(0); // export.ultimax_phi1
    w.b(0); // export.ultimax_phi2
    // cart_freeze/nmi_alarm_time MUST be CLOCK_MAX ("no alarm scheduled"). 0 reads as
    // "a cart freeze/NMI is due at clk 0" → at a mid-game clk VICE fires it immediately
    // → the EasyFlash freeze/NMI handler re-boots the cart ("the CRT starts new like a
    // reset" — the field symptom). The reference x64sc VSF carries CLOCK_MAX here.
    w.clock(u64::MAX); // cart_freeze_alarm_time
    w.clock(u64::MAX); // cart_nmi_alarm_time
    w.zeros(4); // export_slot1 (game/exrom/phi1/phi2)
    w.zeros(4); // export_slotmain
    w.zeros(4); // export_passthrough
    w.zeros(16); // 4× reserved DW
    w.dw(CARTRIDGE_EASYFLASH); // cart_ids[0]
    debug_assert_eq!(w.buf.len(), 66);
    w.buf
}

/// CARTEF (1048835 bytes): jumper + register_00(bank) + register_02(mode) + IO2 RAM
/// (256) + the two 512 KiB flash images (roml, romh). `flash_img` is the writable
/// image (roml ++ romh) captured from the live mapper.
fn cartef(st: &crate::cart::CartState, flash_img: &[u8]) -> Vec<u8> {
    let f = st.flash.as_ref();
    let mut w = W::new();
    w.b(f.map(|f| f.easyflash_jumper).unwrap_or(0) & 1);
    w.b(st.current_bank as u8); // register_00
    w.b(st.control_register.unwrap_or(0)); // register_02
    // IO2 RAM (256).
    let mut ram = [0u8; EF_CART_RAM_SIZE];
    if let Some(fs) = f {
        for (i, s) in ram.iter_mut().enumerate() {
            *s = fs.easyflash_ram.get(i).copied().unwrap_or(0);
        }
    }
    w.ba(&ram);
    // roml (first 512K) + romh (second 512K) of the writable image.
    let mut lohi = vec![0u8; 2 * EF_FLASH_SIZE];
    let n = flash_img.len().min(lohi.len());
    lohi[..n].copy_from_slice(&flash_img[..n]);
    w.ba(&lohi);
    w.buf
}

/// FLASH040EF (12 bytes): the flash command-FSM for one chip (lo or hi).
fn flash040ef(fsm: Option<&crate::flash040::Flash040SnapState>) -> Vec<u8> {
    let mut w = W::new();
    match fsm {
        Some(s) => {
            w.b(s.state);
            w.b(s.base_state);
            w.b(s.program_byte);
            let mut mask = [0u8; EF_ERASE_MASK_SIZE];
            for (i, m) in mask.iter_mut().enumerate() {
                *m = s.erase_mask.get(i).copied().unwrap_or(0);
            }
            w.ba(&mask);
            w.b(s.last_read);
        }
        None => w.zeros(3 + EF_ERASE_MASK_SIZE + 1),
    }
    debug_assert_eq!(w.buf.len(), 12);
    w.buf
}

/// VICE KEYBOARD module (96 bytes): the key-matrix latch. A resumed snapshot has NO
/// keys physically held (keys are transient input, not resumable machine state), so an
/// all-zero matrix is the correct state — VICE reads "no keys down".
fn keyboard(_m: &Machine) -> Vec<u8> {
    vec![0u8; 96]
}

/// VICE's DRIVECPU0 module data size (x64sc). Our `capture_drive1541` emits the same
/// drivecpu module MINUS the 52-byte interrupt sub-block (`interrupt_write_snapshot` 40
/// + `_new` 12) that VICE appends; we pad to this so VICE reads the module whole.
const VICE_DRIVECPU0_DATA_LEN: usize = 2152;

/// Append the 1541 drive modules (DRIVE8 + DRIVE9/10/11 stubs + DRIVECPU0 + 1541VIA1D0
/// + VIA2D0) to the VSF. Our `capture_drive1541` already produces these in VICE's exact
/// module format (Spec 612 faithful port), so this re-frames each verbatim — only
/// DRIVECPU0 is zero-padded to VICE's full size (its trailing idle interrupt block).
fn append_drive_modules(out: &mut Vec<u8>, blob: &[u8]) {
    let mut off = 0usize;
    while off + 22 <= blob.len() {
        let nend = blob[off..off + 16].iter().position(|&b| b == 0).unwrap_or(16);
        let name = String::from_utf8_lossy(&blob[off..off + nend]).to_string();
        let major = blob[off + 16];
        let minor = blob[off + 17];
        let size =
            u32::from_le_bytes([blob[off + 18], blob[off + 19], blob[off + 20], blob[off + 21]])
                as usize;
        if size < 22 || off + size > blob.len() {
            break;
        }
        let data = &blob[off + 22..off + size];
        if name == "DRIVECPU0" && data.len() < VICE_DRIVECPU0_DATA_LEN {
            let mut d = data.to_vec();
            d.resize(VICE_DRIVECPU0_DATA_LEN, 0); // +52 idle interrupt bytes
            module(out, &name, major, minor, &d);
        } else {
            module(out, &name, major, minor, data);
        }
        off += size;
    }
}

/// Serialize `machine` into a VICE-x64sc `.vsf` byte image (Spec 791.5). Emits the
/// six core modules; the EasyFlash cart (C64CART + CARTEF + FLASH040EF×2) when present;
/// and the 1541 drive (DRIVE8/9/10/11 + DRIVECPU0 + VIA1/VIA2) so VICE resumes the drive.
pub fn save_vice_vsf(m: &mut Machine) -> Vec<u8> {
    let mut out = file_header();
    module(&mut out, "MAINCPU", 1, 3, &maincpu(m));
    module(&mut out, "C64MEM", 0, 1, &c64mem(m));
    module(&mut out, "CIA1", 2, 5, &cia(&m.cia1));
    module(&mut out, "CIA2", 2, 5, &cia(&m.cia2));
    module(&mut out, "SID", 1, 5, &sid(m));
    module(&mut out, "VIC-II", 1, 4, &vic_iisc(m));

    // EasyFlash cart, if present (writable_image needs &mut; take it before the
    // immutable get_state so the borrows don't overlap).
    let clk = m.c64_core.clk;
    let flash_img = m.cartridge.as_mut().and_then(|c| c.writable_image(clk));
    let state = m.cartridge.as_ref().map(|c| c.get_state());
    // VICE has no EasyFlash 3 module, and the EF module below is a 1 MB EasyFlash: an 8 MB
    // EF3 is left out rather than written as something it is not.
    let is_ef3 = m.cartridge.as_ref().is_some_and(|c| c.mapper_type() == crate::cart::MapperType::EasyFlash3);
    if let (Some(st), Some(flash)) = (state.as_ref(), flash_img.as_ref()) {
        if st.flash.is_some() && !is_ef3 {
            module(&mut out, "C64CART", 0, 1, &c64cart(st));
            module(&mut out, "CARTEF", 0, 0, &cartef(st, flash));
            let f = st.flash.as_ref().unwrap();
            module(&mut out, "FLASH040EF", 2, 0, &flash040ef(f.flash_lo.as_ref()));
            module(&mut out, "FLASH040EF", 2, 0, &flash040ef(f.flash_hi.as_ref()));
        }
    }

    // 1541 drive (DRIVE8/9/10/11 + DRIVECPU0 + 1541VIA1D0 + VIA2D0). Our
    // `capture_drive1541` already emits these in VICE's module format (Spec 612).
    // Spec 872 — a 1581 in position A is not written (its DRIVECPU layout is TRX64's, and
    // nothing here was checked against VICE's). Spec 924 — a 1570 or 1571 is: its blob is
    // DRIVE8 (type 1570/1571, the clock and the side), DRIVECPU0, 1541VIA1D0, CIA1571D0, VIA2D0
    // in the order VICE writes them. Like the 1541's it carries no disk image (no GCRIMAGE0),
    // so there is no slot count to cut at VICE's 140.
    if m.drive8.board_1581().is_none() {
        let drive_blob = crate::drive_snapshot::capture_drive1541(&mut m.drive8);
        append_drive_modules(&mut out, &drive_blob);
    }

    // KEYBOARD (the key-matrix latch) so VICE resumes with the same keys held.
    module(&mut out, "KEYBOARD", 0, 0, &keyboard(m));

    // C64GLUE 1.1 (c64_glue_snapshot_write_module): glue type, old vbank, alarm active.
    // JOYPORT0/1: no joystick attached (0).
    let g = &m.vic.glue;
    module(&mut out, "C64GLUE", 1, 1, &[g.kind, g.old_vbank, g.alarm.is_some() as u8]);
    module(&mut out, "JOYPORT0", 0, 0, &[0u8]);
    module(&mut out, "JOYPORT1", 0, 0, &[0u8]);

    out
}
