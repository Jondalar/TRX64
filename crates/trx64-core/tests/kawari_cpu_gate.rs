//! Spec 927 A1 gate: the Kawari co-processor's 6502 (`kawari_cpu.rs`, a translation of
//! `cpu6502.v`). Every expected value below is derived from the Verilog's state graph, ALU
//! equations and `casex` decode, not from an NMOS reference.

use trx64_core::kawari_cpu::*;

#[derive(Clone)]
struct Mem {
    b: Vec<u8>,
    writes: Vec<(u16, u8)>,
    reads: Vec<u16>,
    accesses: u64,
}
impl Mem {
    fn new() -> Mem {
        Mem { b: vec![0; 0x10000], writes: vec![], reads: vec![], accesses: 0 }
    }
    fn load(&mut self, a: u16, bytes: &[u8]) {
        self.b[a as usize..a as usize + bytes.len()].copy_from_slice(bytes);
    }
}
impl KawariBus for Mem {
    fn read(&mut self, a: u16) -> u8 {
        self.accesses += 1;
        self.reads.push(a);
        self.b[a as usize]
    }
    fn write(&mut self, a: u16, v: u8) {
        self.accesses += 1;
        self.writes.push((a, v));
        self.b[a as usize] = v;
    }
}

/// Program at `start`, reset vector -> start, reset sequence run to the first DECODE.
fn boot(m: &mut Mem, start: u16, prog: &[u8]) -> KawariCpu {
    m.load(start, prog);
    m.load(0xFFFC, &start.to_le_bytes());
    let mut c = KawariCpu::new();
    c.step(m, false, false, false, true);
    while c.state() != DECODE {
        c.step(m, true, false, false, false);
    }
    c
}
/// Bus cycles from this DECODE to the next one (the DECODE clock itself counts).
fn instr(c: &mut KawariCpu, m: &mut Mem) -> u32 {
    assert_eq!(c.state(), DECODE);
    let mut n = 0;
    loop {
        c.step(m, true, false, false, false);
        n += 1;
        if c.state() == DECODE {
            return n;
        }
    }
}
fn run(c: &mut KawariCpu, m: &mut Mem, n: usize) -> Vec<u32> {
    (0..n).map(|_| instr(c, m)).collect()
}
/// The CPU one DECODE clock later: the previous instruction's register and flag write-back.
fn view(c: &KawariCpu, m: &Mem) -> KawariCpu {
    let (mut c2, mut m2) = (c.clone(), m.clone());
    c2.step(&mut m2, true, false, false, false);
    c2
}
fn nvzc(c: &KawariCpu) -> (bool, bool, bool, bool) {
    let p = c.p();
    (p & 0x80 != 0, p & 0x40 != 0, p & 2 != 0, p & 1 != 0)
}

#[test]
fn reset_sequence_writes_three_bytes_and_fetches_the_vector() {
    let mut m = Mem::new();
    m.load(0x0200, &[0xEA]);
    m.load(0xFFFC, &[0x00, 0x02]);
    let mut c = KawariCpu::new();
    c.step(&mut m, false, false, false, true); // reset clock, RDY low: nothing on the bus
    assert_eq!(m.accesses, 0);
    assert_eq!(c.state(), BRK0);
    assert_eq!(c.s(), 0);
    let mut n = 0;
    while c.state() != DECODE {
        c.step(&mut m, true, false, false, false);
        n += 1;
    }
    // BRK0 BRK1 BRK2 BRK3 JMP0 JMP1
    assert_eq!(n, 6);
    // S starts at 0: BRK0 writes $0100, then the ALU chain S-1 gives $01FF, $01FE. DO is PCH, PCL
    // (PC = 0 at power-on) and P (all flags clear, bits 4/5 set).
    assert_eq!(m.writes, vec![(0x0100, 0x00), (0x01FF, 0x00), (0x01FE, 0x30)]);
    assert_eq!(c.s(), 0xFD);
    assert!(c.p() & 4 != 0, "BRK3 sets I");
    // vector fetch: $FFFC then $FFFD (res selects $FFFC), then the first opcode
    let i = m.reads.iter().position(|&a| a == 0xFFFC).unwrap();
    assert_eq!(m.reads[i + 1], 0xFFFD);
    assert_eq!(m.reads[i + 2], 0x0200);
    assert_eq!(c.pc(), 0x0201);
    assert!(c.in_reset_sequence());
    c.step(&mut m, true, false, false, false); // the first DECODE clears res
    assert!(!c.in_reset_sequence());
}

#[test]
fn stores_in_every_addressing_mode() {
    let mut m = Mem::new();
    m.load(0x42, &[0x00, 0x30]); // ($40,X=2) -> $3000
    m.load(0x50, &[0x00, 0x31]); // ($50),Y=3 -> $3103
    #[rustfmt::skip]
    let prog = [
        0xA2,0x02, 0xA0,0x03,          // LDX #2, LDY #3
        0xA9,0x11, 0x85,0x10,          // STA $10
        0xA9,0x22, 0x95,0x10,          // STA $10,X   -> $12
        0xA9,0x33, 0x8D,0x00,0x20,     // STA $2000
        0xA9,0x44, 0x9D,0x00,0x20,     // STA $2000,X -> $2002
        0xA9,0x55, 0x99,0x00,0x20,     // STA $2000,Y -> $2003
        0xA9,0x66, 0x81,0x40,          // STA ($40,X) -> $3000
        0xA9,0x77, 0x91,0x50,          // STA ($50),Y -> $3103
        0x86,0x60,                     // STX $60
        0x84,0x61,                     // STY $61
        0x96,0x70,                     // STX $70,Y -> $73
        0x94,0x80,                     // STY $80,X -> $82
        0x8E,0x00,0x21,                // STX $2100
        0x8C,0x01,0x21,                // STY $2101
    ];
    let mut c = boot(&mut m, 0x0200, &prog);
    run(&mut c, &mut m, 25);
    let expect: [(usize, u8); 13] = [
        (0x10, 0x11),
        (0x12, 0x22),
        (0x2000, 0x33),
        (0x2002, 0x44),
        (0x2003, 0x55),
        (0x3000, 0x66),
        (0x3103, 0x77),
        (0x60, 0x02),
        (0x61, 0x03),
        (0x73, 0x02),
        (0x82, 0x03),
        (0x2100, 0x02),
        (0x2101, 0x03),
    ];
    for (a, v) in expect {
        assert_eq!(m.b[a], v, "mem[{a:04x}]");
    }
}

#[test]
fn loads_in_every_addressing_mode() {
    let mut m = Mem::new();
    m.load(0x10, &[0xA1]);
    m.load(0x12, &[0xA2, 0xA3]);
    m.load(0x2000, &[0xA4]);
    m.load(0x2002, &[0xA5, 0xA6]);
    m.load(0x3000, &[0xA7]);
    m.load(0x3103, &[0xA8]);
    m.load(0x42, &[0x00, 0x30]);
    m.load(0x50, &[0x00, 0x31]);
    #[rustfmt::skip]
    let prog = [
        0xA2,0x02, 0xA0,0x03,
        0xA5,0x10, 0x85,0x90,          // LDA zp        A1
        0xB5,0x10, 0x85,0x91,          // LDA zp,X      $12 = A2
        0xAD,0x00,0x20, 0x85,0x92,     // LDA abs       A4
        0xBD,0x00,0x20, 0x85,0x93,     // LDA abs,X     $2002 = A5
        0xB9,0x00,0x20, 0x85,0x94,     // LDA abs,Y     $2003 = A6
        0xA1,0x40, 0x85,0x95,          // LDA (zp,X)    A7
        0xB1,0x50, 0x85,0x96,          // LDA (zp),Y    A8
        0xA6,0x10, 0x86,0x97,          // LDX zp        A1
        0xA2,0x02,
        0xB6,0x10, 0x86,0x98,          // LDX zp,Y      $13 = A3
        0xA2,0x02,
        0xAE,0x00,0x20, 0x86,0x99,     // LDX abs       A4
        0xA2,0x02,
        0xBE,0x00,0x20, 0x86,0x9A,     // LDX abs,Y     $2003 = A6
        0xA2,0x02,
        0xA4,0x10, 0x84,0x9B,          // LDY zp        A1
        0xA0,0x03,
        0xB4,0x10, 0x84,0x9C,          // LDY zp,X      $12 = A2
        0xA0,0x03,
        0xAC,0x00,0x20, 0x84,0x9D,     // LDY abs       A4
        0xA0,0x03,
        0xBC,0x00,0x20, 0x84,0x9E,     // LDY abs,X     $2002 = A5
    ];
    let mut c = boot(&mut m, 0x0200, &prog);
    for _ in 0..80 {
        instr(&mut c, &mut m);
        if c.pc() > 0x0200 + prog.len() as u16 {
            break;
        }
    }
    let expect: [(usize, u8); 15] = [
        (0x90, 0xA1),
        (0x91, 0xA2),
        (0x92, 0xA4),
        (0x93, 0xA5),
        (0x94, 0xA6),
        (0x95, 0xA7),
        (0x96, 0xA8),
        (0x97, 0xA1),
        (0x98, 0xA3),
        (0x99, 0xA4),
        (0x9A, 0xA6),
        (0x9B, 0xA1),
        (0x9C, 0xA2),
        (0x9D, 0xA4),
        (0x9E, 0xA5),
    ];
    for (a, v) in expect {
        assert_eq!(m.b[a], v, "mem[{a:04x}]");
    }
}

#[test]
fn load_flags_and_transfers() {
    let mut m = Mem::new();
    // LDA #$80 ; LDX #0 ; TXA ; TSX ; LDX #$40 ; TXS ; INX
    let mut c = boot(&mut m, 0x0200, &[0xA9, 0x80, 0xA2, 0x00, 0x8A, 0xBA, 0xA2, 0x40, 0x9A, 0xE8]);
    run(&mut c, &mut m, 1);
    let v = view(&c, &m);
    assert_eq!((v.a(), nvzc(&v).0, nvzc(&v).2), (0x80, true, false));
    run(&mut c, &mut m, 1); // LDX #0
    let v = view(&c, &m);
    assert_eq!((v.x(), nvzc(&v).0, nvzc(&v).2), (0, false, true));
    run(&mut c, &mut m, 1); // TXA
    let v = view(&c, &m);
    assert_eq!((v.a(), nvzc(&v).2), (0, true));
    run(&mut c, &mut m, 1); // TSX: S = $FD after reset
    let v = view(&c, &m);
    assert_eq!((v.x(), nvzc(&v).0), (0xFD, true));
    run(&mut c, &mut m, 2); // LDX #$40 ; TXS
    let v = view(&c, &m);
    assert_eq!(v.s(), 0x40);
    assert_eq!(v.x(), 0x40);
    run(&mut c, &mut m, 1); // INX
    let v = view(&c, &m);
    assert_eq!(v.x(), 0x41);
    assert_eq!(v.s(), 0x40);
}

fn alu_case(dec: bool, a: u8, carry: bool, b: u8, sub: bool) -> KawariCpu {
    let mut m = Mem::new();
    let mut prog = vec![if dec { 0xF8 } else { 0xD8 }, 0xA9, a, if carry { 0x38 } else { 0x18 }];
    prog.extend_from_slice(&[if sub { 0xE9 } else { 0x69 }, b]);
    let mut c = boot(&mut m, 0x0200, &prog);
    run(&mut c, &mut m, 4);
    view(&c, &m)
}

#[test]
fn adc_sbc_binary() {
    // (a, carry in, b, sub, A, N, V, Z, C)
    let cases = [
        (0x50, false, 0x50, false, 0xA0, true, true, false, false),
        (0xFF, false, 0x01, false, 0x00, false, false, true, true),
        (0x7F, true, 0x00, false, 0x80, true, true, false, false),
        (0x50, true, 0xF0, true, 0x60, false, false, false, false),
        (0x00, true, 0x01, true, 0xFF, true, false, false, false),
        (0x80, true, 0x01, true, 0x7F, false, true, false, true),
        (0x10, false, 0x01, true, 0x0E, false, false, false, true),
    ];
    for (a, ci, b, sub, ea, n, v, z, co) in cases {
        let c = alu_case(false, a, ci, b, sub);
        assert_eq!(c.a(), ea, "A for {a:02x} {} {b:02x}", if sub { "-" } else { "+" });
        assert_eq!(nvzc(&c), (n, v, z, co), "NVZC for {a:02x} {} {b:02x}", if sub { "-" } else { "+" });
    }
}

#[test]
fn adc_sbc_decimal_as_adj_bcd_does_it() {
    // Z, N and V are the unadjusted ALU result's; C is the (BCD) carry out.
    let cases = [
        // 09+01: ALU 0x1A, HC -> +6 on the low nibble: 0x10
        (0x09, false, 0x01, false, 0x10, false, false, false, false),
        // 99+01: ALU 0xAA, HC and CO -> +6 / +6: 0x00 with carry; Z is 0 because OUT=0xAA
        (0x99, false, 0x01, false, 0x00, true, true, false, true),
        // 58+46: ALU 0xAE -> 0x04, carry
        (0x58, false, 0x46, false, 0x04, true, false, false, true),
        // 50-01: ALU 0x4F, CO=1 (no borrow), HC=0 -> low +10: 0x49
        (0x50, true, 0x01, true, 0x49, false, false, false, true),
        // 00-01: ALU 0xFF, CO=0, HC=0 -> +10 / +10: 0x99, borrow
        (0x00, true, 0x01, true, 0x99, true, false, false, false),
    ];
    for (a, ci, b, sub, ea, n, v, z, co) in cases {
        let c = alu_case(true, a, ci, b, sub);
        assert_eq!(c.a(), ea, "A for {a:02x} {} {b:02x}", if sub { "-" } else { "+" });
        assert_eq!(nvzc(&c), (n, v, z, co), "NVZC for {a:02x} {} {b:02x}", if sub { "-" } else { "+" });
    }
}

#[test]
fn compares_and_bit() {
    let mut m = Mem::new();
    m.load(0x10, &[0xC0]);
    #[rustfmt::skip]
    let prog = [
        0xA9,0x40, 0xC9,0x40, 0xC9,0x41, 0xC9,0x3F,
        0xA2,0x10, 0xE0,0x10, 0xA0,0x05, 0xC0,0x06,
        0xA9,0x01, 0x24,0x10,
    ];
    let mut c = boot(&mut m, 0x0200, &prog);
    run(&mut c, &mut m, 2);
    let v = view(&c, &m);
    assert_eq!((nvzc(&v), v.a()), ((false, false, true, true), 0x40)); // equal: Z C
    run(&mut c, &mut m, 1);
    let v = view(&c, &m);
    assert_eq!(nvzc(&v), (true, false, false, false)); // 0x40-0x41 = 0xFF, borrow
    run(&mut c, &mut m, 1);
    let v = view(&c, &m);
    assert_eq!(nvzc(&v), (false, false, false, true));
    run(&mut c, &mut m, 2); // LDX #$10 ; CPX #$10
    let v = view(&c, &m);
    assert_eq!(nvzc(&v), (false, false, true, true));
    run(&mut c, &mut m, 2); // LDY #5 ; CPY #6
    let v = view(&c, &m);
    assert_eq!(nvzc(&v), (true, false, false, false));
    run(&mut c, &mut m, 2); // LDA #1 ; BIT $10 (0xC0): Z from A&M, N/V from M
    let v = view(&c, &m);
    assert_eq!(v.a(), 0x01);
    assert_eq!((nvzc(&v).0, nvzc(&v).1, nvzc(&v).2), (true, true, true));
}

#[test]
fn shifts_rotates_and_read_modify_write() {
    let mut m = Mem::new();
    m.load(0x10, &[0x41]);
    m.load(0x11, &[0xFF]);
    m.load(0x12, &[0x00]);
    #[rustfmt::skip]
    let prog = [
        0xA9,0x81, 0x0A,               // ASL A   -> 02 C
        0x4A,                          // LSR A   -> 01 C=0
        0x38, 0x6A,                    // SEC; ROR A -> 80 C=1 N
        0x2A,                          // ROL A (C=1) -> 01 C=1
        0x06,0x10,                     // ASL $10 : 41 -> 82, C=0 N
        0x46,0x10,                     // LSR $10 : 82 -> 41, C=0
        0xE6,0x11,                     // INC $11 : FF -> 00 Z
        0xC6,0x12,                     // DEC $12 : 00 -> FF N
    ];
    let mut c = boot(&mut m, 0x0200, &prog);
    run(&mut c, &mut m, 2);
    let v = view(&c, &m);
    assert_eq!((v.a(), nvzc(&v)), (0x02, (false, false, false, true)));
    run(&mut c, &mut m, 1); // LSR A: 0x02 -> 0x01, bit 0 out is 0
    let v = view(&c, &m);
    assert_eq!((v.a(), nvzc(&v)), (0x01, (false, false, false, false)));
    run(&mut c, &mut m, 2);
    let v = view(&c, &m);
    assert_eq!((v.a(), nvzc(&v)), (0x80, (true, false, false, true)));
    run(&mut c, &mut m, 1);
    let v = view(&c, &m);
    assert_eq!((v.a(), nvzc(&v)), (0x01, (false, false, false, true)));
    run(&mut c, &mut m, 1);
    assert_eq!(m.b[0x10], 0x82);
    assert_eq!(nvzc(&c), (true, false, false, false));
    run(&mut c, &mut m, 1);
    assert_eq!(m.b[0x10], 0x41);
    assert_eq!(nvzc(&c), (false, false, false, false));
    run(&mut c, &mut m, 1);
    assert_eq!(m.b[0x11], 0x00);
    assert_eq!(nvzc(&c).2, true);
    run(&mut c, &mut m, 1);
    assert_eq!(m.b[0x12], 0xFF);
    assert_eq!((nvzc(&c).0, nvzc(&c).2), (true, false));
}

fn branch_case(start: u16, prog: &[u8]) -> (u32, u16) {
    let mut m = Mem::new();
    let mut c = boot(&mut m, start, prog);
    let n = instr(&mut c, &mut m);
    (n, c.pc())
}

#[test]
fn branches_taken_not_taken_and_page_cross() {
    // flags after reset: Z=0 -> BNE taken, BEQ not taken. pc at DECODE = next opcode + 1.
    assert_eq!(branch_case(0x0200, &[0xD0, 0x10]), (3, 0x0213)); // target $0212, same page
    assert_eq!(branch_case(0x0200, &[0xF0, 0x10]), (2, 0x0203)); // falls through to $0202
    assert_eq!(branch_case(0x02F0, &[0xD0, 0x20]), (4, 0x0313)); // forward, crosses: $0312
    assert_eq!(branch_case(0x0310, &[0xD0, 0xF0]), (3, 0x0303)); // backward, same page: $0302
    assert_eq!(branch_case(0x0300, &[0xD0, 0xF0]), (4, 0x02F3)); // backward, crosses: $02F2
}

#[test]
fn jsr_rts_stack_and_cycles() {
    let mut m = Mem::new();
    m.load(0x0300, &[0xA2, 0x05, 0x60]); // LDX #5 ; RTS
    let mut c = boot(&mut m, 0x0200, &[0x20, 0x00, 0x03, 0xA9, 0x77]);
    assert_eq!(instr(&mut c, &mut m), 6); // JSR
    // JSR pushes the address of its last operand byte: $0202
    assert_eq!((m.b[0x01FD], m.b[0x01FC]), (0x02, 0x02));
    assert_eq!(c.pc(), 0x0301);
    assert_eq!(instr(&mut c, &mut m), 2); // LDX #5
    assert_eq!(instr(&mut c, &mut m), 6); // RTS
    assert_eq!(c.pc(), 0x0204); // next opcode at $0203
    instr(&mut c, &mut m); // LDA #$77
    let v = view(&c, &m);
    assert_eq!((v.a(), v.x(), v.s()), (0x77, 0x05, 0xFD));
}

#[test]
fn stack_push_pull() {
    let mut m = Mem::new();
    // LDA #$42 ; PHA ; LDA #0 ; PLA ; SEC ; PHP ; CLC ; PLP
    let prog = [0xA9, 0x42, 0x48, 0xA9, 0x00, 0x68, 0x38, 0x08, 0x18, 0x28];
    let mut c = boot(&mut m, 0x0200, &prog);
    assert_eq!(run(&mut c, &mut m, 2), vec![2, 3]);
    assert_eq!(m.b[0x01FD], 0x42);
    assert_eq!(c.s(), 0xFD); // S is written back at the next DECODE
    assert_eq!(view(&c, &m).s(), 0xFC);
    assert_eq!(instr(&mut c, &mut m), 2); // LDA #0
    assert_eq!(instr(&mut c, &mut m), 4); // PLA
    let v = view(&c, &m);
    assert_eq!((v.a(), v.s(), nvzc(&v).2), (0x42, 0xFD, false));
    run(&mut c, &mut m, 1); // SEC
    assert_eq!(instr(&mut c, &mut m), 3); // PHP: B and bit 5 set, I set by the reset sequence
    assert_eq!(m.b[0x01FD], 0x35);
    run(&mut c, &mut m, 1); // CLC
    assert_eq!(nvzc(&view(&c, &m)).3, false);
    assert_eq!(instr(&mut c, &mut m), 4); // PLP restores C
    let v = view(&c, &m);
    assert!(nvzc(&v).3);
    assert_eq!(v.s(), 0xFD);
}

#[test]
fn brk_rti() {
    let mut m = Mem::new();
    m.load(0xFFFE, &[0x00, 0x04]);
    m.load(0x0400, &[0xA2, 0x09, 0x40]); // LDX #9 ; RTI
    // CLI ; BRK ; (pad) ; LDA #$11
    let mut c = boot(&mut m, 0x0200, &[0x58, 0x00, 0xEA, 0xA9, 0x11]);
    assert_eq!(instr(&mut c, &mut m), 2); // CLI
    assert_eq!(instr(&mut c, &mut m), 7); // BRK
    // pushed: PC of BRK + 2 = $0203, then P with B (I clear after CLI): $30
    assert_eq!((m.b[0x01FD], m.b[0x01FC], m.b[0x01FB]), (0x02, 0x03, 0x30));
    assert_eq!(c.pc(), 0x0401);
    assert!(nvzc(&c) == (false, false, false, false) && c.p() & 4 != 0, "I set by BRK3");
    run(&mut c, &mut m, 1); // LDX #9
    assert_eq!(instr(&mut c, &mut m), 6); // RTI
    assert_eq!(c.pc(), 0x0204);
    assert_eq!(c.p() & 4, 0, "I restored from the stack");
    assert_eq!(c.s(), 0xFD);
    run(&mut c, &mut m, 1);
    let v = view(&c, &m);
    assert_eq!((v.a(), v.x()), (0x11, 0x09));
}

/// Steps with the interrupt lines under test control; `lines` decides (irq, nmi) per step.
/// Returns the return address of every interrupt entry (the opcode the interrupt pre-empted).
fn run_irq(c: &mut KawariCpu, m: &mut Mem, steps: usize, mut lines: impl FnMut(usize, &KawariCpu) -> (bool, bool)) -> Vec<u16> {
    let mut returns = vec![];
    for k in 0..steps {
        let (irq, nmi) = lines(k, c);
        let cand = c.pc().wrapping_sub(1);
        let was_decode = c.state() == DECODE;
        c.step(m, true, irq, nmi, false);
        if was_decode && c.state() == BRK0 {
            returns.push(cand);
        }
    }
    returns
}

#[test]
fn irq_masked_and_unmasked() {
    // I is set after reset: a held IRQ line does nothing
    let mut m = Mem::new();
    m.b[0x200..0x300].fill(0xEA);
    m.load(0xFFFE, &[0x00, 0x05]);
    let mut c = boot(&mut m, 0x0200, &[0xEA, 0xEA, 0xA2, 0x05]);
    let w = m.writes.len();
    let r = run_irq(&mut c, &mut m, 12, |_, _| (true, false));
    assert!(r.is_empty());
    assert_eq!(m.writes.len(), w);
    assert_eq!(view(&c, &m).x(), 5);

    // CLI, then the line is honoured at the next DECODE; B is clear in the pushed P. The line is
    // dropped once BRK3 has run (state JMP0), as a handler would acknowledge the source.
    let mut m = Mem::new();
    m.b[0x200..0x300].fill(0xEA);
    m.load(0xFFFE, &[0x00, 0x05]);
    m.load(0x0500, &[0xA2, 0x07, 0x40]); // LDX #7 ; RTI
    let mut c = boot(&mut m, 0x0200, &[0x58]);
    let mut seen = false;
    let r = run_irq(&mut c, &mut m, 80, |_, c| {
        if c.state() == JMP0 {
            seen = true;
        }
        (!seen, false)
    });
    assert_eq!(r, vec![0x0201]);
    assert_eq!((m.b[0x01FD], m.b[0x01FC], m.b[0x01FB]), (0x02, 0x01, 0x20));
    let v = view(&c, &m);
    assert_eq!((v.x(), v.s()), (7, 0xFD));
}

#[test]
fn nmi_is_edge_triggered() {
    let mut m = Mem::new();
    m.load(0xFFFA, &[0x00, 0x06]);
    m.load(0x0600, &[0xE8, 0x40]); // INX ; RTI
    m.b[0x200..0x300].fill(0xEA);
    let mut c = boot(&mut m, 0x0200, &[]);
    // NMI rises at step 10 and stays high: one entry, although I is set (NMI ignores it)
    let r = run_irq(&mut c, &mut m, 150, |k, _| (false, k >= 10));
    assert_eq!(r.len(), 1);
    assert!(!c.nmi_edge());
    let ret = r[0];
    assert_eq!((m.b[0x01FD], m.b[0x01FC]), ((ret >> 8) as u8, ret as u8));
    assert_eq!(m.b[0x01FB], 0x24); // B clear, I set
    assert_eq!(view(&c, &m).x(), 1);
    // the line goes low and rises twice more: two further entries
    let r = run_irq(&mut c, &mut m, 200, |k, _| (false, k % 100 >= 50));
    assert_eq!(r.len(), 2);
}

#[test]
fn rdy_holds_the_core_mid_instruction() {
    let mut m = Mem::new();
    m.load(0x10, &[0x07]);
    m.load(0x0300, &[0xE6, 0x10, 0x60]); // INC $10 ; RTS
    #[rustfmt::skip]
    let prog = [0xA9,0x21, 0x8D,0x00,0x20, 0x20,0x00,0x03, 0x65,0x10, 0xEE,0x00,0x20, 0xA2,0x04];
    let mut c1 = boot(&mut m, 0x0200, &prog);
    let mut m1 = m.clone();
    let mut c2 = c1.clone();
    let mut m2 = m.clone();
    let before = m2.accesses;
    let mut n1 = 0;
    for _ in 0..80 {
        c1.step(&mut m1, true, false, false, false);
        n1 += 1;
    }
    // same RDY-clock count, but two low clocks before every RDY clock
    let mut n2 = 0;
    let mut held_accesses = 0;
    while n2 < n1 {
        for _ in 0..2 {
            let (st, pc) = (c2.state(), c2.pc());
            let acc = m2.accesses;
            c2.step(&mut m2, false, false, false, false);
            held_accesses += m2.accesses - acc;
            assert_eq!((c2.state(), c2.pc()), (st, pc), "held core must not advance");
        }
        c2.step(&mut m2, true, false, false, false);
        n2 += 1;
    }
    assert_eq!(held_accesses, 0);
    assert!(m2.accesses > before);
    assert_eq!(m1.b, m2.b);
    assert_eq!((c1.a(), c1.x(), c1.y(), c1.s(), c1.p(), c1.pc()), (c2.a(), c2.x(), c2.y(), c2.s(), c2.p(), c2.pc()));
    assert_eq!(m1.b[0x2000], 0x22); // the program really ran: STA then INC abs
    assert_eq!(m1.b[0x10], 0x08);
}

#[test]
fn undocumented_opcodes_as_the_verilog_decodes_them() {
    // 0x1A: xxxx_1010 -> REG, a 2-cycle NOP, no operand
    let mut m = Mem::new();
    let mut c = boot(&mut m, 0x0200, &[0x1A, 0xA9, 0x05]);
    assert_eq!(instr(&mut c, &mut m), 2);
    instr(&mut c, &mut m);
    assert_eq!(view(&c, &m).a(), 0x05);

    // 0x04: xxx0_01xx -> ZP0 -> FETCH, consumes one operand, reads memory, 3 cycles
    let mut m = Mem::new();
    let mut c = boot(&mut m, 0x0200, &[0x04, 0x10, 0xA9, 0x06]);
    assert_eq!(instr(&mut c, &mut m), 3);
    assert!(m.reads.contains(&0x0010));
    instr(&mut c, &mut m);
    assert_eq!(view(&c, &m).a(), 0x06);

    // 0x80: 1xx0_00x0 -> FETCH, a 2-cycle immediate NOP
    let mut m = Mem::new();
    let mut c = boot(&mut m, 0x0200, &[0x80, 0xFF, 0xA9, 0x08]);
    assert_eq!(instr(&mut c, &mut m), 2);
    instr(&mut c, &mut m);
    assert_eq!(view(&c, &m).a(), 0x08);

    // 0x0C matches no casex item: the state stays DECODE, one cycle, PC moves on by one byte
    let mut m = Mem::new();
    let mut c = boot(&mut m, 0x0200, &[0x0C, 0xA9, 0x07]);
    assert_eq!(instr(&mut c, &mut m), 1);
    assert_eq!(c.state(), DECODE);
    assert_eq!(c.pc(), 0x0202);
    instr(&mut c, &mut m);
    assert_eq!(view(&c, &m).a(), 0x07);

    // 0xA7 (NMOS LAX zp) decodes as ZP0 with load_reg clear: reads, writes nothing, A unchanged
    let mut m = Mem::new();
    m.load(0x10, &[0x00]);
    let mut c = boot(&mut m, 0x0200, &[0xA9, 0x55, 0xA7, 0x10, 0xEA]);
    run(&mut c, &mut m, 1);
    assert_eq!(instr(&mut c, &mut m), 3);
    let v = view(&c, &m);
    assert_eq!(v.a(), 0x55);
    assert!(!nvzc(&v).2);
}

#[test]
fn cycle_counts_from_the_state_graph() {
    // (setup instructions, setup count, instruction, expected cycles)
    let cases: Vec<(&[u8], usize, &[u8], u32)> = vec![
        (&[], 0, &[0xA9, 0x01], 2),                    // LDA #
        (&[], 0, &[0xA5, 0x10], 3),                    // LDA zp
        (&[0xA2, 0x01], 1, &[0xB5, 0x10], 4),          // LDA zp,X
        (&[], 0, &[0xAD, 0x00, 0x20], 4),              // LDA abs
        (&[0xA2, 0x01], 1, &[0xBD, 0x00, 0x20], 4),    // LDA abs,X no cross
        (&[0xA2, 0xFF], 1, &[0xBD, 0x01, 0x20], 5),    // LDA abs,X cross
        (&[0xA2, 0x01], 1, &[0x9D, 0x00, 0x20], 5),    // STA abs,X always ABSX2
        (&[0xA2, 0x01], 1, &[0xA1, 0x40], 6),          // LDA (zp,X)
        (&[0xA0, 0x01], 1, &[0xB1, 0x50], 5),          // LDA (zp),Y no cross ($50 -> $3100)
        (&[0xA0, 0x80], 1, &[0xB1, 0x52], 6),          // LDA (zp),Y cross ($52 -> $3180 + $80)
        (&[0xA0, 0x01], 1, &[0x91, 0x50], 6),          // STA (zp),Y
        (&[], 0, &[0xE6, 0x10], 5),                    // INC zp
        (&[0xA2, 0x01], 1, &[0xF6, 0x10], 6),          // INC zp,X
        (&[], 0, &[0xEE, 0x00, 0x20], 6),              // INC abs
        (&[0xA2, 0x01], 1, &[0xFE, 0x00, 0x20], 7),    // INC abs,X
        (&[], 0, &[0x0A], 2),                          // ASL A
        (&[], 0, &[0xAA], 2),                          // TAX
        (&[], 0, &[0xEA], 2),                          // NOP
        (&[], 0, &[0x48], 3),                          // PHA
        (&[], 0, &[0x08], 3),                          // PHP
        (&[], 0, &[0x68], 4),                          // PLA
        (&[], 0, &[0x28], 4),                          // PLP
        (&[], 0, &[0x4C, 0x00, 0x03], 3),              // JMP abs
        (&[], 0, &[0x6C, 0x00, 0x04], 5),              // JMP (ind)
        (&[], 0, &[0x20, 0x00, 0x03], 6),              // JSR
        (&[], 0, &[0x00], 7),                          // BRK
    ];
    for (setup, nsetup, ins, want) in cases {
        let mut m = Mem::new();
        m.load(0x50, &[0x00, 0x31]);
        m.load(0x52, &[0x80, 0x31]);
        m.load(0x40, &[0x00, 0x30]);
        m.load(0x41, &[0x00, 0x30]);
        m.load(0x0400, &[0x00, 0x03]);
        let mut prog = setup.to_vec();
        prog.extend_from_slice(ins);
        let mut c = boot(&mut m, 0x0200, &prog);
        run(&mut c, &mut m, nsetup);
        assert_eq!(instr(&mut c, &mut m), want, "{ins:02x?}");
    }
    // RTS and RTI: 6 each (stack primed through TXS)
    let mut m = Mem::new();
    m.load(0x01FC, &[0x00, 0x03]);
    let mut c = boot(&mut m, 0x0200, &[0xA2, 0xFB, 0x9A, 0x60]);
    run(&mut c, &mut m, 2);
    assert_eq!(instr(&mut c, &mut m), 6);
    let mut m = Mem::new();
    m.load(0x01FB, &[0x00, 0x00, 0x03]);
    let mut c = boot(&mut m, 0x0200, &[0xA2, 0xFA, 0x9A, 0x40]);
    run(&mut c, &mut m, 2);
    assert_eq!(instr(&mut c, &mut m), 6);
}

#[test]
fn snapshot_resumes_mid_instruction() {
    let mut m = Mem::new();
    m.load(0x0300, &[0xE6, 0x10, 0x60]);
    #[rustfmt::skip]
    let prog = [0xA9,0x21, 0x8D,0x00,0x20, 0x20,0x00,0x03, 0x65,0x10, 0xEE,0x00,0x20, 0xA2,0x04, 0x6A, 0x4C,0x00,0x02];
    let mut c = boot(&mut m, 0x0200, &prog);
    // stop in the middle of STA abs: after its ABS0 clock
    while c.state() != ABS1 {
        c.step(&mut m, true, false, false, false);
    }
    let bytes = c.to_bytes();
    let c_snap = c.snapshot();
    let mut m2 = m.clone();
    let mut c2 = KawariCpu::from_bytes(&bytes).expect("roundtrip");
    assert_eq!(c2, c);
    let mut c3 = KawariCpu::new();
    c3.restore(&c_snap);
    assert_eq!(c3, c);
    for _ in 0..120 {
        c.step(&mut m, true, false, false, false);
        c2.step(&mut m2, true, false, false, false);
        assert_eq!(c, c2);
    }
    assert_eq!(m.b, m2.b);
    assert!(KawariCpu::from_bytes(&bytes[1..]).is_none());
}
