//! Spec 927 A1 — the VIC-II Kawari co-processor's 6502, a translation of `cpu6502.v`.
//!
//! This file is a Rust translation of `cores/icepi/vicii-kawari/hdl/cpu6502.v`, which is
//! itself a merge of two upstream files, `cpu.v` and `ALU.v`, from
//! <https://github.com/Arlet/verilog-6502>, with Kawari's local changes (modules renamed,
//! A/X/Y/S/P/PC observability ports, A/X/Y/S reset to 0). The state machine, the `casex`
//! decode, the ALU and the BCD adjust are translated state by state; nothing is taken from an
//! NMOS 6502 table.
//!
//! The upstream licence notice, retained as the Verilog source carries it:
//!
//! ```text
//! (C) Arlet Ottens, <arlet@c-scape.nl>
//!
//! Feel free to use this code in any project (commercial or not), as long as you
//! keep this message, and the copyright notice. This code is provided "as is",
//! without any warranties of any kind.
//! ```
//!
//! # Clocking
//!
//! The RTL is clocked: every register changes on `posedge clk`, the outputs `AB`, `DO`, `WE`
//! are combinational from the registers and from `DI`. [`KawariCpu::clock`] is exactly one
//! rising edge: it returns the outputs as they stood *before* the edge and then updates every
//! register from the same pre-edge values. `RDY` is an input of that edge. It gates what the
//! RTL gates (PC, the ALU result registers, the decode registers, the register file, `DIHOLD`)
//! and nothing else: the flags C/Z/N/I/D/V, `adj_bcd`, `res`, `NMI_edge` and the state-keyed
//! pieces are *not* `RDY` gated in the RTL, so a held cycle clocks them again, and so does
//! this translation. `RDY` low also switches `DIMUX` from `DI` to `DIHOLD`.
//!
//! The core assumes a synchronous memory: the byte for the address it presented on one bus
//! cycle is on `DI` on the next. [`KawariCpu::step`] provides that memory over a [`KawariBus`]:
//! on an `RDY` clock the access happens (a write, or a read whose byte is `DI` of the next
//! clock); on an `RDY`-low clock nothing happens and `DI` stays. That is the contract
//! `videoram_cpu.v` builds with its registered address and its re-address cycle. The wrapper's
//! own timing (the 1 + 2^speed clocks per bus cycle, legacy arbitration, the `$FFFC/D` shadow)
//! is not here.
//!
//! # Values the RTL leaves open
//!
//! Registers with no initial value and no reset (PC, the decode registers, the ALU result)
//! start at 0 in [`KawariCpu::new`]. States whose ALU inputs are `x` in the RTL (`DECODE`,
//! `ABS1`) are given op ADD with all inputs 0; nothing reads that result. After a write
//! cycle, `DI` of the next clock is the byte written. Both are noted at their place.

/// What the core sees of memory: a 64 KiB space.
pub trait KawariBus {
    fn read(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, value: u8);
}

// ---- state machine ----------------------------------------------------------------------

pub const ABS0: u8 = 0;
pub const ABS1: u8 = 1;
pub const ABSX0: u8 = 2;
pub const ABSX1: u8 = 3;
pub const ABSX2: u8 = 4;
pub const BRA0: u8 = 5;
pub const BRA1: u8 = 6;
pub const BRA2: u8 = 7;
pub const BRK0: u8 = 8;
pub const BRK1: u8 = 9;
pub const BRK2: u8 = 10;
pub const BRK3: u8 = 11;
pub const DECODE: u8 = 12;
pub const FETCH: u8 = 13;
pub const INDX0: u8 = 14;
pub const INDX1: u8 = 15;
pub const INDX2: u8 = 16;
pub const INDX3: u8 = 17;
pub const INDY0: u8 = 18;
pub const INDY1: u8 = 19;
pub const INDY2: u8 = 20;
pub const INDY3: u8 = 21;
pub const JMP0: u8 = 22;
pub const JMP1: u8 = 23;
pub const JMPI0: u8 = 24;
pub const JMPI1: u8 = 25;
pub const JSR0: u8 = 26;
pub const JSR1: u8 = 27;
pub const JSR2: u8 = 28;
pub const JSR3: u8 = 29;
pub const PULL0: u8 = 30;
pub const PULL1: u8 = 31;
pub const PULL2: u8 = 32;
pub const PUSH0: u8 = 33;
pub const PUSH1: u8 = 34;
pub const READ: u8 = 35;
pub const REG: u8 = 36;
pub const RTI0: u8 = 37;
pub const RTI1: u8 = 38;
pub const RTI2: u8 = 39;
pub const RTI3: u8 = 40;
pub const RTI4: u8 = 41;
pub const RTS0: u8 = 42;
pub const RTS1: u8 = 43;
pub const RTS2: u8 = 44;
pub const RTS3: u8 = 45;
pub const WRITE: u8 = 46;
pub const ZP0: u8 = 47;
pub const ZPX0: u8 = 48;
pub const ZPX1: u8 = 49;

// register file select
const SEL_A: u8 = 0;
const SEL_S: u8 = 1;
const SEL_X: u8 = 2;
const SEL_Y: u8 = 3;

// ALU operations
const OP_OR: u8 = 0b1100;
const OP_AND: u8 = 0b1101;
const OP_EOR: u8 = 0b1110;
const OP_ADD: u8 = 0b0011;
const OP_SUB: u8 = 0b0111;
const OP_ROL: u8 = 0b1011;
const OP_A: u8 = 0b1111;

// ---- casex patterns ---------------------------------------------------------------------

/// A Verilog `casex` item of 8 bits written `0`, `1`, `x`, `_`: (care mask, value).
const fn p(s: &str) -> (u8, u8) {
    let b = s.as_bytes();
    let (mut m, mut v, mut n, mut i) = (0u8, 0u8, 0, 0);
    while i < b.len() {
        let c = b[i];
        i += 1;
        if c == b'_' {
            continue;
        }
        m <<= 1;
        v <<= 1;
        if c == b'0' {
            m |= 1;
        } else if c == b'1' {
            m |= 1;
            v |= 1;
        }
        n += 1;
    }
    assert!(n == 8);
    (m, v)
}

/// True when `ir` matches any of the `casex` items (one arm of a `casex`).
macro_rules! cx {
    ($ir:expr, $($pat:literal),+) => {{
        let ir: u8 = $ir;
        false $( || { const P: (u8, u8) = p($pat); ir & P.0 == P.1 } )+
    }};
}

// ---- ALU --------------------------------------------------------------------------------

/// `cpu6502_alu`'s combinational part. Returns (OUT, CO, N, HC, AI7, BI7) as they are
/// registered at the clock edge.
fn alu(op: u8, right: bool, ai: u8, bi: u8, ci: bool, bcd: bool) -> (u8, bool, bool, bool, bool, bool) {
    let mut temp_logic: u16 = match op & 3 {
        0 => (ai | bi) as u16,
        1 => (ai & bi) as u16,
        2 => (ai ^ bi) as u16,
        _ => ai as u16,
    };
    if right {
        temp_logic = (((ai & 1) as u16) << 8) | ((ci as u16) << 7) | ((ai >> 1) as u16);
    }
    let temp_bi: u8 = match (op >> 2) & 3 {
        0 => bi,
        1 => !bi,
        2 => temp_logic as u8,
        _ => 0,
    };
    let adder_ci: u16 = if right || (op >> 2) & 3 == 3 { 0 } else { ci as u16 };
    // temp_l is 5 bits, temp_h is 5 bits
    let temp_l: u16 = ((temp_logic & 0xF) + (temp_bi as u16 & 0xF) + adder_ci) & 0x1F;
    let hc9 = bcd && ((temp_l >> 1) & 7) >= 5;
    let temp_hc = (temp_l & 0x10) != 0 || hc9;
    let temp_h: u16 = ((temp_logic >> 4) + (temp_bi as u16 >> 4) + temp_hc as u16) & 0x1F;
    let co9 = bcd && ((temp_h >> 1) & 7) >= 5;
    let temp: u16 = (temp_h << 4) | (temp_l & 0xF);
    (
        temp as u8,
        (temp & 0x100) != 0 || co9,
        (temp & 0x80) != 0,
        temp_hc,
        ai & 0x80 != 0,
        temp_bi & 0x80 != 0,
    )
}

// ---- the decode ------------------------------------------------------------------------

/// What the RTL's `casex` blocks make of one IR byte: the state after DECODE and the decode
/// registers loaded at DECODE (`adc_sbc`/`adc` also at BRK0). `next == DECODE` is the RTL's
/// "no casex item": the state is not assigned and the byte costs one DECODE cycle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Decoded {
    pub next: u8,
    pub load_reg: bool,
    pub dst_reg: u8,
    pub src_reg: u8,
    pub index_y: bool,
    pub store: bool,
    pub write_back: bool,
    pub load_only: bool,
    pub inc: bool,
    pub shift: bool,
    pub compare: bool,
    pub shift_right: bool,
    pub rotate: bool,
    pub op: u8,
    pub bit_ins: bool,
    pub php: bool,
    pub clc: bool,
    pub plp: bool,
    pub sec: bool,
    pub cli: bool,
    pub sei: bool,
    pub clv: bool,
    pub cld: bool,
    pub sed: bool,
    pub brk: bool,
    pub adc_sbc: bool,
    /// `011x_xx01`: `adc_bcd` takes D at DECODE/BRK0 (else 0).
    pub adc: bool,
}

/// The decode of one IR byte, item by item as the RTL's `casex` blocks list them.
pub fn decode(ir: u8) -> Decoded {
    let next = if cx!(ir, "0000_0000") {
        BRK0
    } else if cx!(ir, "0010_0000") {
        JSR0
    } else if cx!(ir, "0010_1100") {
        ABS0
    } else if cx!(ir, "0100_0000") {
        RTI0
    } else if cx!(ir, "0100_1100") {
        JMP0
    } else if cx!(ir, "0110_0000") {
        RTS0
    } else if cx!(ir, "0110_1100") {
        JMPI0
    } else if cx!(ir, "0x00_1000") {
        PUSH0
    } else if cx!(ir, "0x10_1000") {
        PULL0
    } else if cx!(ir, "0xx1_1000") {
        REG
    } else if cx!(ir, "1xx0_00x0") {
        FETCH
    } else if cx!(ir, "1xx0_1100") {
        ABS0
    } else if cx!(ir, "1xxx_1000") {
        REG
    } else if cx!(ir, "xxx0_0001") {
        INDX0
    } else if cx!(ir, "xxx0_01xx") {
        ZP0
    } else if cx!(ir, "xxx0_1001") {
        FETCH
    } else if cx!(ir, "xxx0_1101") {
        ABS0
    } else if cx!(ir, "xxx0_1110") {
        ABS0
    } else if cx!(ir, "xxx1_0000") {
        BRA0
    } else if cx!(ir, "xxx1_0001") {
        INDY0
    } else if cx!(ir, "xxx1_01xx") {
        ZPX0
    } else if cx!(ir, "xxx1_1001") {
        ABSX0
    } else if cx!(ir, "xxx1_11xx") {
        ABSX0
    } else if cx!(ir, "xxxx_1010") {
        REG
    } else {
        DECODE // no casex item: the RTL assigns nothing
    };
    Decoded {
        next,
        load_reg: cx!(
            ir,
            "0xx0_1010",
            "0xxx_xx01",
            "100x_10x0",
            "1010_xxx0",
            "1011_1010",
            "1011_x1x0",
            "1100_1010",
            "1x1x_xx01",
            "xxx0_1000"
        ),
        dst_reg: if cx!(ir, "1110_1000", "1100_1010", "101x_xx10") {
            SEL_X
        } else if cx!(ir, "0x00_1000", "1001_1010") {
            SEL_S
        } else if cx!(ir, "1x00_1000", "101x_x100", "1010_x000") {
            SEL_Y
        } else {
            SEL_A
        },
        src_reg: if cx!(ir, "1011_1010") {
            SEL_S
        } else if cx!(ir, "100x_x110", "100x_1x10", "1110_xx00", "1100_1010") {
            SEL_X
        } else if cx!(ir, "100x_x100", "1001_1000", "1100_xx00", "1x00_1000") {
            SEL_Y
        } else {
            SEL_A
        },
        index_y: cx!(ir, "xxx1_0001", "10x1_x110", "xxxx_1001"),
        store: cx!(ir, "100x_x1x0", "100x_xx01"),
        write_back: cx!(ir, "0xxx_x110", "11xx_x110"),
        load_only: cx!(ir, "101x_xxxx"),
        inc: cx!(ir, "111x_x110", "11x0_1000"),
        shift: cx!(ir, "0xxx_x110", "0xxx_1010"),
        compare: cx!(ir, "11x0_0x00", "11x0_1100", "110x_xx01"),
        shift_right: cx!(ir, "01xx_xx10"),
        rotate: cx!(ir, "0x1x_1010", "0x1x_x110"),
        op: if cx!(ir, "00xx_xx10") {
            OP_ROL
        } else if cx!(ir, "0010_x100") {
            OP_AND
        } else if cx!(ir, "01xx_xx10") {
            OP_A
        } else if cx!(ir, "1000_1000", "1100_1010", "110x_x110", "11xx_xx01", "11x0_0x00", "11x0_1100") {
            OP_SUB
        } else if cx!(ir, "010x_xx01", "00xx_xx01") {
            0b1100 | ((ir >> 5) & 3) // { 2'b11, IR[6:5] }
        } else {
            OP_ADD
        },
        bit_ins: cx!(ir, "0010_x100"),
        php: ir == 0x08,
        clc: ir == 0x18,
        plp: ir == 0x28,
        sec: ir == 0x38,
        cli: ir == 0x58,
        sei: ir == 0x78,
        clv: ir == 0xB8,
        cld: ir == 0xD8,
        sed: ir == 0xF8,
        brk: ir == 0x00,
        adc_sbc: cx!(ir, "x11x_xx01"),
        adc: cx!(ir, "011x_xx01"),
    }
}

/// An instruction as the monitor shows it: derived from [`decode`] — the next state gives
/// the addressing mode and the length, the decode registers give the name — so the
/// listing is what this core executes, the bytes the NMOS 6502 leaves undocumented
/// included. No opcode table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpInfo {
    /// Upper case. `*ASL`/`*ROL`/`*LSR`/`*ROR` (`$1A $3A $5A $7A`): the shift runs and
    /// sets C (`C` at DECODE on `shift`), but nothing loads A (`load_reg` 0), so A, N and
    /// Z keep their values.
    pub mnemonic: &'static str,
    /// `imp acc imm zp zpx zpy abs absx absy ind indx indy rel`, the names the C64
    /// disassembler uses.
    pub mode: &'static str,
    /// Bytes, opcode included: how far PC moves before the next opcode fetch (BRK is
    /// listed as one, as every 6502 disassembler does, though its pushed PC skips two).
    pub len: u8,
}

const REG_NAMES: [&str; 4] = ["A", "S", "X", "Y"];

/// The monitor's view of `ir` (see [`OpInfo`]).
pub fn op_info(ir: u8) -> OpInfo {
    let d = decode(ir);
    let r = |sel: u8| REG_NAMES[sel as usize & 3];
    let (mode, len) = match d.next {
        BRK0 | RTI0 | RTS0 | PUSH0 | PULL0 | DECODE => ("imp", 1),
        REG => (if d.shift { "acc" } else { "imp" }, 1),
        JSR0 | JMP0 | ABS0 => ("abs", 3),
        JMPI0 => ("ind", 3),
        FETCH => ("imm", 2),
        ZP0 => ("zp", 2),
        ZPX0 => (if d.index_y { "zpy" } else { "zpx" }, 2),
        INDX0 => ("indx", 2),
        INDY0 => ("indy", 2),
        ABSX0 => (if d.index_y { "absy" } else { "absx" }, 3),
        _ => ("rel", 2), // BRA0
    };
    let shift_name = |d: &Decoded| match (d.shift_right, d.rotate) {
        (false, false) => "ASL",
        (false, true) => "ROL",
        (true, false) => "LSR",
        (true, true) => "ROR",
    };
    let name: &'static str = match d.next {
        BRK0 => "BRK",
        JSR0 => "JSR",
        RTI0 => "RTI",
        RTS0 => "RTS",
        JMP0 | JMPI0 => "JMP",
        PUSH0 => if d.php { "PHP" } else { ["PHA", "PHS", "PHX", "PHY"][d.src_reg as usize & 3] },
        PULL0 => if d.plp { "PLP" } else { ["PLA", "PLS", "PLX", "PLY"][d.dst_reg as usize & 3] },
        BRA0 => ["BPL", "BMI", "BVC", "BVS", "BCC", "BCS", "BNE", "BEQ"][(ir >> 5) as usize],
        DECODE => "NOP",
        _ => {
            if d.store {
                // WE is raised by `store` only in the states that address memory; FETCH
                // (immediate) has none, so `$89` reads its operand and writes nothing.
                if d.next == FETCH {
                    "NOP"
                } else {
                    ["STA", "STS", "STX", "STY"][d.src_reg as usize & 3]
                }
            } else if d.write_back {
                if d.shift {
                    shift_name(&d)
                } else if d.inc {
                    "INC"
                } else {
                    "DEC"
                }
            } else if d.compare {
                ["CMP", "CPS", "CPX", "CPY"][d.src_reg as usize & 3]
            } else if d.bit_ins {
                "BIT"
            } else if d.adc_sbc {
                if d.op == OP_SUB { "SBC" } else { "ADC" }
            } else if d.clc {
                "CLC"
            } else if d.sec {
                "SEC"
            } else if d.cli {
                "CLI"
            } else if d.sei {
                "SEI"
            } else if d.clv {
                "CLV"
            } else if d.cld {
                "CLD"
            } else if d.sed {
                "SED"
            } else if d.shift {
                if d.load_reg {
                    shift_name(&d)
                } else {
                    match shift_name(&d) {
                        "ASL" => "*ASL",
                        "ROL" => "*ROL",
                        "LSR" => "*LSR",
                        _ => "*ROR",
                    }
                }
            } else if d.load_reg {
                let (dst, src) = (r(d.dst_reg), r(d.src_reg));
                if d.next == REG {
                    if d.inc {
                        ["INA", "INS", "INX", "INY"][d.dst_reg as usize & 3]
                    } else if d.op == OP_SUB {
                        ["DEA", "DES", "DEX", "DEY"][d.dst_reg as usize & 3]
                    } else {
                        match (src, dst) {
                            ("A", "X") => "TAX",
                            ("A", "Y") => "TAY",
                            ("S", "X") => "TSX",
                            ("X", "A") => "TXA",
                            ("X", "S") => "TXS",
                            ("Y", "A") => "TYA",
                            _ => "T??",
                        }
                    }
                } else if d.load_only {
                    ["LDA", "LDS", "LDX", "LDY"][d.dst_reg as usize & 3]
                } else {
                    match d.op {
                        OP_OR => "ORA",
                        OP_AND => "AND",
                        OP_EOR => "EOR",
                        _ => "LD?",
                    }
                }
            } else {
                // Reads at most; no register, flag or memory takes anything.
                "NOP"
            }
        }
    };
    OpInfo { mnemonic: name, mode, len }
}

// ---- the core ---------------------------------------------------------------------------

/// What the core drives during a clock (before the edge): address bus, data out, write enable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outputs {
    pub ab: u16,
    pub dout: u8,
    pub we: bool,
}

/// The whole internal state of `cpu6502` plus the one-byte memory output register of the
/// synchronous memory it assumes (`di_reg`). Cloning it is a complete snapshot, mid-instruction
/// included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KawariCpu {
    pc: u16,
    abl: u8,
    abh: u8,
    /// ALU result register (`ADD` / `OUT`)
    add: u8,
    alu_co: bool,
    alu_n: bool,
    alu_hc: bool,
    alu_ai7: bool,
    alu_bi7: bool,
    dihold: u8,
    irhold: u8,
    irhold_valid: bool,
    /// A, S, X, Y in the RTL's index order (SEL_A=0, SEL_S=1, SEL_X=2, SEL_Y=3)
    axys: [u8; 4],
    c: bool,
    z: bool,
    i: bool,
    d: bool,
    v: bool,
    n: bool,
    state: u8,
    res: bool,
    adj_bcd: bool,
    backwards: bool,
    cond_code: u8,
    nmi_1: bool,
    nmi_edge: bool,
    // decode registers (loaded at DECODE)
    load_reg: bool,
    dst_reg: u8,
    src_reg: u8,
    index_y: bool,
    store: bool,
    write_back: bool,
    load_only: bool,
    inc: bool,
    adc_sbc: bool,
    adc_bcd: bool,
    shift: bool,
    compare: bool,
    shift_right: bool,
    rotate: bool,
    op: u8,
    bit_ins: bool,
    php: bool,
    clc: bool,
    plp: bool,
    sec: bool,
    cli: bool,
    sei: bool,
    clv: bool,
    cld: bool,
    sed: bool,
    brk: bool,
    /// the byte the synchronous memory presents as `DI` on the next clock
    di_reg: u8,
}

impl Default for KawariCpu {
    fn default() -> Self {
        Self::new()
    }
}

impl KawariCpu {
    /// Power-on: the registers with an initialiser in the RTL (`C Z I D V N NMI_edge NMI_1` = 0)
    /// are 0, the state is BRK0 as reset leaves it, everything else is 0. Run at least one
    /// [`clock`](Self::clock)/[`step`](Self::step) with `reset` high before use: that is what
    /// zeroes A/X/Y/S and sets `res`.
    pub fn new() -> Self {
        KawariCpu {
            pc: 0,
            abl: 0,
            abh: 0,
            add: 0,
            alu_co: false,
            alu_n: false,
            alu_hc: false,
            alu_ai7: false,
            alu_bi7: false,
            dihold: 0,
            irhold: 0,
            irhold_valid: false,
            axys: [0; 4],
            c: false,
            z: false,
            i: false,
            d: false,
            v: false,
            n: false,
            state: BRK0,
            res: false,
            adj_bcd: false,
            backwards: false,
            cond_code: 0,
            nmi_1: false,
            nmi_edge: false,
            load_reg: false,
            dst_reg: 0,
            src_reg: 0,
            index_y: false,
            store: false,
            write_back: false,
            load_only: false,
            inc: false,
            adc_sbc: false,
            adc_bcd: false,
            shift: false,
            compare: false,
            shift_right: false,
            rotate: false,
            op: 0,
            bit_ins: false,
            php: false,
            clc: false,
            plp: false,
            sec: false,
            cli: false,
            sei: false,
            clv: false,
            cld: false,
            sed: false,
            brk: false,
            di_reg: 0,
        }
    }

    // ---- observability (A_out .. PC_out) ----

    pub fn a(&self) -> u8 {
        self.axys[SEL_A as usize]
    }
    pub fn x(&self) -> u8 {
        self.axys[SEL_X as usize]
    }
    pub fn y(&self) -> u8 {
        self.axys[SEL_Y as usize]
    }
    pub fn s(&self) -> u8 {
        self.axys[SEL_S as usize]
    }
    /// `P = { N, V, 2'b11, D, I, Z, C }`
    pub fn p(&self) -> u8 {
        ((self.n as u8) << 7)
            | ((self.v as u8) << 6)
            | 0x30
            | ((self.d as u8) << 3)
            | ((self.i as u8) << 2)
            | ((self.z as u8) << 1)
            | (self.c as u8)
    }
    pub fn pc(&self) -> u16 {
        self.pc
    }
    /// The microcode state (one of the `ABS0`..`ZPX1` constants).
    pub fn state(&self) -> u8 {
        self.state
    }
    /// The captured NMI edge (set on a rising NMI, cleared in BRK3).
    pub fn nmi_edge(&self) -> bool {
        self.nmi_edge
    }
    /// True while the core is in its reset sequence (`res`).
    pub fn in_reset_sequence(&self) -> bool {
        self.res
    }

    // ---- the monitor's handles (spec 927 §5.10) ----

    /// What a DECODE edge with this `di` and IRQ line decodes: the IR and whether it takes
    /// an interrupt instead (`(~I & IRQ) | NMI_edge`), exactly as [`clock`](Self::clock)
    /// forms them.
    pub fn decode_ir(&self, di: u8, irq: bool) -> (u8, bool) {
        let intr = (irq && !self.i) || self.nmi_edge;
        let ir = if intr {
            0x00
        } else if self.irhold_valid {
            self.irhold
        } else {
            di
        };
        (ir, intr)
    }

    /// The registers as the next instruction sees them: `(A, X, Y, S, P)`. In DECODE the
    /// previous instruction's register and flag writes are still to come (they land on
    /// this DECODE's RDY edge), so a copy takes that edge and is read; in any other state
    /// the registers as they stand. The copy's DI and interrupt inputs reach only the
    /// decode, never those writes.
    pub fn committed(&self) -> (u8, u8, u8, u8, u8) {
        if self.state != DECODE {
            return (self.a(), self.x(), self.y(), self.s(), self.p());
        }
        let mut c = self.clone();
        c.clock(0xea, false, false, true, false);
        (c.a(), c.x(), c.y(), c.s(), c.p())
    }

    /// Set A, X, Y or S (`sel` `'a' 'x' 'y' 's'`).
    pub fn set_reg(&mut self, sel: char, v: u8) {
        let i = match sel {
            'a' => SEL_A,
            'x' => SEL_X,
            'y' => SEL_Y,
            _ => SEL_S,
        };
        self.axys[i as usize] = v;
    }

    /// Set the flags from a P byte (bits 5 and 4 are not stored: P reads them as 1).
    pub fn set_p(&mut self, p: u8) {
        self.n = p & 0x80 != 0;
        self.v = p & 0x40 != 0;
        self.d = p & 0x08 != 0;
        self.i = p & 0x04 != 0;
        self.z = p & 0x02 != 0;
        self.c = p & 0x01 != 0;
    }

    /// In DECODE, before its RDY edge: decode the opcode at `pc` instead of the one that
    /// was fetched. PC and `{ABH, ABL}` become what the fetch of `pc` would have left
    /// (PC one past the opcode; `{ABH, ABL}` the opcode's address, which an interrupt
    /// taken at this DECODE pushes), and IRHOLD is dropped so DI is decoded. The caller
    /// points the memory at `pc` (the wrapper's registered address). The previous
    /// instruction's pending register and flag writes are not touched.
    pub fn redirect(&mut self, pc: u16) {
        debug_assert_eq!(self.state, DECODE);
        self.pc = pc.wrapping_add(1);
        self.abl = pc as u8;
        self.abh = (pc >> 8) as u8;
        self.irhold_valid = false;
    }

    /// The register file index the RTL's `regsel` selects in `state`.
    fn regsel_for(&self, st: u8) -> u8 {
        match st {
            INDY1 | INDX0 | ZPX0 | ABSX0 => {
                if self.index_y {
                    SEL_Y
                } else {
                    SEL_X
                }
            }
            DECODE => self.dst_reg,
            BRK0 | BRK3 | JSR0 | JSR2 | PULL0 | PULL1 | PUSH1 | RTI0 | RTI3 | RTS0 | RTS2 => SEL_S,
            _ => self.src_reg,
        }
    }

    // ---- one bus access over a KawariBus ----

    /// One RTL clock with the synchronous memory of [`KawariBus`] attached. With `rdy` high
    /// this is one bus cycle: the core's address is read (its byte is `DI` next clock) or, when
    /// `WE` is high, the byte is written (and is `DI` next clock). With `rdy` low the core is
    /// held and the memory is not touched.
    pub fn step<B: KawariBus>(&mut self, bus: &mut B, rdy: bool, irq: bool, nmi: bool, reset: bool) -> Outputs {
        let di = self.di_reg;
        let o = self.clock(di, irq, nmi, rdy, reset);
        if rdy {
            if o.we {
                bus.write(o.ab, o.dout);
                self.di_reg = o.dout;
            } else {
                self.di_reg = bus.read(o.ab);
            }
        }
        o
    }

    // ---- the clock edge ----

    /// One rising edge of `clk`. Returns `AB`, `DO`, `WE` as they were before the edge.
    pub fn clock(&mut self, di: u8, irq: bool, nmi: bool, rdy: bool, reset: bool) -> Outputs {
        let o = self.clone(); // every right-hand side below reads the pre-edge value
        let st = o.state;
        let dimux: u8 = if rdy { di } else { o.dihold };
        let regsel = o.regsel_for(st);
        let regfile = o.axys[regsel as usize];
        let pcl = o.pc as u8;
        let pch = (o.pc >> 8) as u8;
        let intr = (irq && !o.i) || o.nmi_edge; // (~I & IRQ) | NMI_edge
        let ir: u8 = if intr {
            0x00
        } else if o.irhold_valid {
            o.irhold
        } else {
            dimux
        };
        let p = o.p();
        // The `casex` decode of IR, read only on an RDY clock in DECODE (next state, decode
        // registers) and BRK0 (`adc_sbc`/`adc_bcd`); a pure function of IR, shared with the
        // monitor's disassembler (`op_info`).
        let dec = if rdy && (st == DECODE || st == BRK0) { decode(ir) } else { Decoded::default() };

        // ---- Address generator
        let ab: u16 = match st {
            ABSX1 | INDX3 | INDY2 | JMP1 | JMPI1 | RTI4 | ABS1 => ((dimux as u16) << 8) | o.add as u16,
            BRA2 | INDY3 | ABSX2 => ((o.add as u16) << 8) | o.abl as u16,
            BRA1 => ((o.abh as u16) << 8) | o.add as u16,
            JSR0 | PUSH1 | RTS0 | RTI0 | BRK0 => 0x0100 | regfile as u16,
            BRK1 | JSR1 | PULL1 | RTS1 | RTS2 | RTI1 | RTI2 | RTI3 | BRK2 => 0x0100 | o.add as u16,
            INDY1 | INDX1 | ZPX1 | INDX2 => o.add as u16,
            ZP0 | INDY0 => dimux as u16,
            REG | READ | WRITE => ((o.abh as u16) << 8) | o.abl as u16,
            _ => o.pc,
        };

        // ---- Data out
        let dout: u8 = match st {
            WRITE => o.add,
            JSR0 | BRK0 => pch,
            JSR1 | BRK1 => pcl,
            PUSH1 => {
                if o.php {
                    p
                } else {
                    o.add
                }
            }
            BRK2 => {
                if irq || o.nmi_edge {
                    p & 0b1110_1111
                } else {
                    p
                }
            }
            _ => regfile,
        };

        // ---- Write enable
        let we = match st {
            BRK0 | BRK1 | BRK2 | JSR0 | JSR1 | PUSH1 | WRITE => true,
            INDX3 | INDY3 | ABSX2 | ABS1 | ZPX1 | ZP0 => o.store,
            _ => false,
        };

        // ---- PC
        let pc_temp: u16 = match st {
            DECODE => {
                if intr {
                    ((o.abh as u16) << 8) | o.abl as u16
                } else {
                    o.pc
                }
            }
            JMP1 | JMPI1 | JSR3 | RTS3 | RTI4 => ((dimux as u16) << 8) | o.add as u16,
            BRA1 => ((o.abh as u16) << 8) | o.add as u16,
            BRA2 => ((o.add as u16) << 8) | pcl as u16,
            BRK2 => {
                if o.res {
                    0xFFFC
                } else if o.nmi_edge {
                    0xFFFA
                } else {
                    0xFFFE
                }
            }
            _ => o.pc,
        };
        let pc_inc: bool = match st {
            DECODE => !intr,
            ABS0 | ABSX0 | FETCH | BRA0 | BRA2 | BRK3 | JMPI1 | JMP1 | RTI4 | RTS3 => true,
            BRA1 => o.alu_co == o.backwards, // CO ^~ backwards
            _ => false,
        };

        // ---- ALU inputs
        let alu_op: u8 = match st {
            READ => o.op,
            BRA1 => {
                if o.backwards {
                    OP_SUB
                } else {
                    OP_ADD
                }
            }
            FETCH | REG => o.op,
            DECODE | ABS1 => OP_ADD, // 4'bx in the RTL; the result is not read
            PUSH1 | BRK0 | BRK1 | BRK2 | JSR0 | JSR1 => OP_SUB,
            _ => OP_ADD,
        };
        let alu_right = (st == FETCH || st == REG || st == READ) && o.shift_right;
        let ai: u8 = match st {
            JSR1 | RTS1 | RTI1 | RTI2 | BRK1 | BRK2 | INDX1 => o.add,
            REG | ZPX0 | INDX0 | ABSX0 | RTI0 | RTS0 | JSR0 | JSR2 | BRK0 | PULL0 | INDY1 | PUSH0 | PUSH1 => regfile,
            BRA0 | READ => dimux,
            BRA1 => o.abh,
            FETCH => {
                if o.load_only {
                    0
                } else {
                    regfile
                }
            }
            DECODE | ABS1 => 0, // 8'hxx
            _ => 0,
        };
        let bi: u8 = match st {
            BRA1 | RTS1 | RTI0 | RTI1 | RTI2 | INDX1 | READ | REG | JSR0 | JSR1 | JSR2 | BRK0 | BRK1 | BRK2 | PUSH0
            | PUSH1 | PULL0 | RTS0 => 0x00,
            BRA0 => pcl,
            DECODE | ABS1 => 0, // 8'hxx
            _ => dimux,
        };
        let ci: bool = match st {
            INDY2 | BRA1 | ABSX1 => o.alu_co,
            DECODE | ABS1 => false, // 1'bx
            READ | REG => {
                if o.rotate {
                    o.c
                } else if o.shift {
                    false
                } else {
                    o.inc
                }
            }
            FETCH => {
                if o.rotate {
                    o.c
                } else if o.compare {
                    true
                } else if o.shift || o.load_only {
                    false
                } else {
                    o.c
                }
            }
            PULL0 | RTI0 | RTI1 | RTI2 | RTS0 | RTS1 | INDY0 | INDX1 => true,
            _ => false,
        };
        let (a_out, a_co, a_n, a_hc, a_ai7, a_bi7) = alu(alu_op, alu_right, ai, bi, ci, o.adc_bcd && st == FETCH);
        let av = o.alu_ai7 ^ o.alu_bi7 ^ o.alu_co ^ o.alu_n;
        let az = o.add == 0;
        let an = o.alu_n;

        // ---- BCD adjust of the (registered) ALU result
        let adjl: u8 = if !o.adj_bcd {
            0
        } else {
            match (o.adc_bcd, o.alu_hc) {
                (false, false) => 10,
                (false, true) => 0,
                (true, false) => 0,
                (true, true) => 6,
            }
        };
        let adjh: u8 = if !o.adj_bcd {
            0
        } else {
            match (o.adc_bcd, o.alu_co) {
                (false, false) => 10,
                (false, true) => 0,
                (true, false) => 0,
                (true, true) => 6,
            }
        };

        // ---- register file write
        let write_register = match st {
            DECODE => o.load_reg && !o.plp,
            PULL1 | RTS2 | RTI3 | BRK3 | JSR0 | JSR2 => true,
            _ => false,
        };

        // ---- branch condition
        let cond_true = match o.cond_code {
            0 => !o.n,
            1 => o.n,
            2 => !o.v,
            3 => o.v,
            4 => !o.c,
            5 => o.c,
            6 => !o.z,
            _ => o.z,
        };

        // =========================== the clock edge ===========================

        // PC
        if rdy {
            self.pc = pc_temp.wrapping_add(pc_inc as u16);
        }

        // ABH/ABL
        if !matches!(st, PUSH0 | PUSH1 | PULL0 | PULL1 | PULL2) && rdy {
            self.abl = ab as u8;
            self.abh = (ab >> 8) as u8;
        }

        // adj_bcd (not RDY gated)
        self.adj_bcd = o.adc_sbc && o.d;

        // register file. `{ADD[7:4]+ADJH, ADD[3:0]+ADJL}`: each nibble sum is 4 bits wide.
        if reset {
            self.axys = [0; 4];
        } else if write_register && rdy {
            self.axys[regsel as usize] = if st == JSR0 {
                dimux
            } else {
                ((((o.add >> 4).wrapping_add(adjh)) & 0xF) << 4) | ((o.add & 0xF).wrapping_add(adjl) & 0xF)
            };
        }

        // ALU result registers
        if rdy {
            self.add = a_out;
            self.alu_co = a_co;
            self.alu_n = a_n;
            self.alu_hc = a_hc;
            self.alu_ai7 = a_ai7;
            self.alu_bi7 = a_bi7;
        }

        // backwards
        if rdy {
            self.backwards = dimux & 0x80 != 0;
        }

        // C
        if o.shift && st == WRITE {
            self.c = o.alu_co;
        } else if st == RTI2 {
            self.c = dimux & 1 != 0;
        } else if !o.write_back && st == DECODE {
            if o.adc_sbc || o.shift || o.compare {
                self.c = o.alu_co;
            } else if o.plp {
                self.c = o.add & 1 != 0;
            } else {
                if o.sec {
                    self.c = true;
                }
                if o.clc {
                    self.c = false;
                }
            }
        }

        // Z
        if st == WRITE {
            self.z = az;
        } else if st == RTI2 {
            self.z = dimux & 2 != 0;
        } else if st == DECODE {
            if o.plp {
                self.z = o.add & 2 != 0;
            } else if (o.load_reg && regsel != SEL_S) || o.compare || o.bit_ins {
                self.z = az;
            }
        }

        // N
        if st == WRITE {
            self.n = an;
        } else if st == RTI2 {
            self.n = dimux & 0x80 != 0;
        } else if st == DECODE {
            if o.plp {
                self.n = o.add & 0x80 != 0;
            } else if (o.load_reg && regsel != SEL_S) || o.compare {
                self.n = an;
            }
        } else if st == FETCH && o.bit_ins {
            self.n = dimux & 0x80 != 0;
        }

        // I
        if st == BRK3 {
            self.i = true;
        } else if st == RTI2 {
            self.i = dimux & 4 != 0;
        } else if st == REG {
            if o.sei {
                self.i = true;
            }
            if o.cli {
                self.i = false;
            }
        } else if st == DECODE && o.plp {
            self.i = o.add & 4 != 0;
        }

        // D
        if st == RTI2 {
            self.d = dimux & 8 != 0;
        } else if st == DECODE {
            if o.sed {
                self.d = true;
            }
            if o.cld {
                self.d = false;
            }
            if o.plp {
                self.d = o.add & 8 != 0;
            }
        }

        // V
        if st == RTI2 {
            self.v = dimux & 0x40 != 0;
        } else if st == DECODE {
            if o.adc_sbc {
                self.v = av;
            }
            if o.clv {
                self.v = false;
            }
            if o.plp {
                self.v = o.add & 0x40 != 0;
            }
        } else if st == FETCH && o.bit_ins {
            self.v = dimux & 0x40 != 0;
        }

        // IRHOLD
        if reset {
            self.irhold_valid = false;
        } else if rdy {
            if st == PULL0 || st == PUSH0 {
                self.irhold = dimux;
                self.irhold_valid = true;
            } else if st == DECODE {
                self.irhold_valid = false;
            }
        }

        // DIHOLD
        if rdy {
            self.dihold = di;
        }

        // state machine (reset is asynchronous and wins over RDY)
        if reset {
            self.state = BRK0;
        } else if rdy {
            self.state = match st {
                DECODE => dec.next,
                ZP0 => {
                    if o.write_back {
                        READ
                    } else {
                        FETCH
                    }
                }
                ZPX0 => ZPX1,
                ZPX1 => {
                    if o.write_back {
                        READ
                    } else {
                        FETCH
                    }
                }
                ABS0 => ABS1,
                ABS1 => {
                    if o.write_back {
                        READ
                    } else {
                        FETCH
                    }
                }
                ABSX0 => ABSX1,
                ABSX1 => {
                    if o.alu_co || o.store || o.write_back {
                        ABSX2
                    } else {
                        FETCH
                    }
                }
                ABSX2 => {
                    if o.write_back {
                        READ
                    } else {
                        FETCH
                    }
                }
                INDX0 => INDX1,
                INDX1 => INDX2,
                INDX2 => INDX3,
                INDX3 => FETCH,
                INDY0 => INDY1,
                INDY1 => INDY2,
                INDY2 => {
                    if o.alu_co || o.store {
                        INDY3
                    } else {
                        FETCH
                    }
                }
                INDY3 => FETCH,
                READ => WRITE,
                WRITE => FETCH,
                FETCH => DECODE,
                REG => DECODE,
                PUSH0 => PUSH1,
                PUSH1 => DECODE,
                PULL0 => PULL1,
                PULL1 => PULL2,
                PULL2 => DECODE,
                JSR0 => JSR1,
                JSR1 => JSR2,
                JSR2 => JSR3,
                JSR3 => FETCH,
                RTI0 => RTI1,
                RTI1 => RTI2,
                RTI2 => RTI3,
                RTI3 => RTI4,
                RTI4 => DECODE,
                RTS0 => RTS1,
                RTS1 => RTS2,
                RTS2 => RTS3,
                RTS3 => FETCH,
                BRA0 => {
                    if cond_true {
                        BRA1
                    } else {
                        DECODE
                    }
                }
                BRA1 => {
                    if o.alu_co != o.backwards {
                        BRA2
                    } else {
                        DECODE
                    }
                }
                BRA2 => DECODE,
                JMP0 => JMP1,
                JMP1 => DECODE,
                JMPI0 => JMPI1,
                JMPI1 => JMP0,
                BRK0 => BRK1,
                BRK1 => BRK2,
                BRK2 => BRK3,
                BRK3 => JMP0,
                other => other,
            };
        }

        // res
        if reset {
            self.res = true;
        } else if st == DECODE {
            self.res = false;
        }

        // decode registers
        if st == DECODE && rdy {
            self.load_reg = dec.load_reg;
            self.dst_reg = dec.dst_reg;
            self.src_reg = dec.src_reg;
            self.index_y = dec.index_y;
            self.store = dec.store;
            self.write_back = dec.write_back;
            self.load_only = dec.load_only;
            self.inc = dec.inc;
            self.shift = dec.shift;
            self.compare = dec.compare;
            self.shift_right = dec.shift_right;
            self.rotate = dec.rotate;
            self.op = dec.op;
            self.bit_ins = dec.bit_ins;
            self.php = dec.php;
            self.clc = dec.clc;
            self.plp = dec.plp;
            self.sec = dec.sec;
            self.cli = dec.cli;
            self.sei = dec.sei;
            self.clv = dec.clv;
            self.cld = dec.cld;
            self.sed = dec.sed;
            self.brk = dec.brk;
        }
        if (st == DECODE || st == BRK0) && rdy {
            self.adc_sbc = dec.adc_sbc;
            self.adc_bcd = if dec.adc { o.d } else { false };
        }

        // cond_code
        if rdy {
            self.cond_code = ir >> 5;
        }

        // NMI
        self.nmi_1 = nmi;
        if o.nmi_edge && st == BRK3 {
            self.nmi_edge = false;
        } else if nmi && !o.nmi_1 {
            self.nmi_edge = true;
        }

        let _ = (OP_OR, OP_AND, OP_EOR, o.brk);
        Outputs { ab, dout, we }
    }

    // ---- snapshot ----

    /// A complete snapshot of the internal state (mid-instruction included).
    pub fn snapshot(&self) -> KawariCpu {
        self.clone()
    }

    /// Restore a snapshot taken with [`snapshot`](Self::snapshot).
    pub fn restore(&mut self, snap: &KawariCpu) {
        *self = snap.clone();
    }

    /// The state as bytes (format version 1).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = vec![1u8];
        b.extend_from_slice(&self.pc.to_le_bytes());
        b.extend_from_slice(&[self.abl, self.abh, self.add, self.dihold, self.irhold, self.state]);
        b.extend_from_slice(&self.axys);
        b.extend_from_slice(&[self.cond_code, self.dst_reg, self.src_reg, self.op, self.di_reg]);
        let flags = [
            self.alu_co,
            self.alu_n,
            self.alu_hc,
            self.alu_ai7,
            self.alu_bi7,
            self.irhold_valid,
            self.c,
            self.z,
            self.i,
            self.d,
            self.v,
            self.n,
            self.res,
            self.adj_bcd,
            self.backwards,
            self.nmi_1,
            self.nmi_edge,
            self.load_reg,
            self.index_y,
            self.store,
            self.write_back,
            self.load_only,
            self.inc,
            self.adc_sbc,
            self.adc_bcd,
            self.shift,
            self.compare,
            self.shift_right,
            self.rotate,
            self.bit_ins,
            self.php,
            self.clc,
            self.plp,
            self.sec,
            self.cli,
            self.sei,
            self.clv,
            self.cld,
            self.sed,
            self.brk,
        ];
        b.extend(flags.iter().map(|&f| f as u8));
        b
    }

    /// Inverse of [`to_bytes`](Self::to_bytes); `None` for a wrong length or version.
    pub fn from_bytes(b: &[u8]) -> Option<KawariCpu> {
        const NFLAGS: usize = 40;
        if b.len() != 1 + 2 + 6 + 4 + 5 + NFLAGS || b[0] != 1 {
            return None;
        }
        let mut s = KawariCpu::new();
        s.pc = u16::from_le_bytes([b[1], b[2]]);
        s.abl = b[3];
        s.abh = b[4];
        s.add = b[5];
        s.dihold = b[6];
        s.irhold = b[7];
        s.state = b[8];
        if s.state > ZPX1 {
            return None;
        }
        s.axys.copy_from_slice(&b[9..13]);
        s.cond_code = b[13];
        s.dst_reg = b[14];
        s.src_reg = b[15];
        s.op = b[16];
        s.di_reg = b[17];
        let f = |k: usize| b[18 + k] != 0;
        s.alu_co = f(0);
        s.alu_n = f(1);
        s.alu_hc = f(2);
        s.alu_ai7 = f(3);
        s.alu_bi7 = f(4);
        s.irhold_valid = f(5);
        s.c = f(6);
        s.z = f(7);
        s.i = f(8);
        s.d = f(9);
        s.v = f(10);
        s.n = f(11);
        s.res = f(12);
        s.adj_bcd = f(13);
        s.backwards = f(14);
        s.nmi_1 = f(15);
        s.nmi_edge = f(16);
        s.load_reg = f(17);
        s.index_y = f(18);
        s.store = f(19);
        s.write_back = f(20);
        s.load_only = f(21);
        s.inc = f(22);
        s.adc_sbc = f(23);
        s.adc_bcd = f(24);
        s.shift = f(25);
        s.compare = f(26);
        s.shift_right = f(27);
        s.rotate = f(28);
        s.bit_ins = f(29);
        s.php = f(30);
        s.clc = f(31);
        s.plp = f(32);
        s.sec = f(33);
        s.cli = f(34);
        s.sei = f(35);
        s.clv = f(36);
        s.cld = f(37);
        s.sed = f(38);
        s.brk = f(39);
        Some(s)
    }
}
