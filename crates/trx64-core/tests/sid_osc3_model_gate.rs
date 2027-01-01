//! `$D41B` (OSC3) tells a 6581 from an 8580: the 8580 puts triangle and sawtooth out half a
//! cycle later, which reads as one cycle late on OSC3 (reSID `wave.h`, `set_waveform_output`,
//! `tri_saw_pipeline`). The well-known detection rests on it: TEST on, frequency $FFFF,
//! sawtooth on, read OSC3 four cycles later. The accumulator is then 4 * $FFFF = $03FFFC and
//! a 6581 reads 3; an 8580 reads the cycle before, $02FFFD, and gives 2.
//!
//! No ROMs: the program lives in RAM.

use trx64_core::model::{self, C64Model};
use trx64_core::{Machine, NullSink};

fn row(name: &str) -> &'static C64Model {
    model::resolve(name).expect("model")
}

/// Screen off, wait for line $FF twice (the DEN latch of the running frame is then over),
/// then the detection with `wave` in voice 3's control register. Result at $C100.
fn program(wave: u8, pw_hi: u8) -> Vec<u8> {
    vec![
        0x78, // sei
        0xa9, 0x0b, 0x8d, 0x11, 0xd0, // lda #$0b / sta $d011
        0xa9, pw_hi, 0x8d, 0x11, 0xd4, // pulse width of voice 3
        0xa9, 0xff, 0xcd, 0x12, 0xd0, 0xd0, 0xfb, // lda #$ff / cmp $d012 / bne
        0xcd, 0x12, 0xd0, 0xf0, 0xfb, // cmp $d012 / beq
        0xcd, 0x12, 0xd0, 0xd0, 0xfb, // cmp $d012 / bne
        0x8d, 0x12, 0xd4, // sta $d412: TEST
        0x8d, 0x0e, 0xd4, 0x8d, 0x0f, 0xd4, // frequency $ffff
        0xa9, wave, 0x8d, 0x12, 0xd4, // the waveform
        0xae, 0x1b, 0xd4, // ldx $d41b
        0x8e, 0x00, 0xc1, // stx $c100
        0xa9, 0x01, 0x8d, 0x01, 0xc1, // done
        0xb8, 0x50, 0xfe, // clv / bvc *
    ]
}

fn osc3(m: &mut Machine, wave: u8, pw_hi: u8) -> u8 {
    m.write_full(0x0001, 0x37);
    m.poke(0xc100, &[0xee, 0x00]);
    m.poke(0xc000, &program(wave, pw_hi));
    m.c64_core.reg_pc = 0xc000;
    let frame = m.timing().cycles_per_frame;
    m.run_for_full(4 * frame, &mut NullSink, |_, _, _, _, _, _, _| {});
    assert_eq!(m.ram[0xc101], 1, "the program did not finish");
    m.ram[0xc100]
}

const SAW: u8 = 0x20;
const TRIANGLE: u8 = 0x10;
const PULSE: u8 = 0x40;

#[test]
fn the_detection_reads_3_on_a_6581_and_2_on_an_8580() {
    for (name, want) in [("c64-pal", 3), ("c64-ntsc", 3), ("c64c-pal", 2), ("c64c-ntsc", 2)] {
        assert_eq!(osc3(&mut Machine::new_with_model(row(name)), SAW, 0), want, "{name}");
    }
}

#[test]
fn the_triangle_is_late_too_and_the_pulse_is_not() {
    // Triangle: (accumulator >> 11) >> 4, $03FFFC -> 7 and $02FFFD -> 5.
    assert_eq!(osc3(&mut Machine::new_with_model(row("c64-pal")), TRIANGLE, 0), 7);
    assert_eq!(osc3(&mut Machine::new_with_model(row("c64c-pal")), TRIANGLE, 0), 5);
    for name in ["c64-pal", "c64c-pal"] {
        assert_eq!(osc3(&mut Machine::new_with_model(row(name)), PULSE, 0), 0xff, "{name}");
        assert_eq!(osc3(&mut Machine::new_with_model(row(name)), PULSE, 0x0f), 0x00, "{name}");
    }
}

#[test]
fn a_running_machine_takes_the_sid_of_its_new_row() {
    let mut m = Machine::new_with_model(row("c64-pal"));
    assert_eq!(osc3(&mut m, SAW, 0), 3);
    m.put_on_model(row("c64c-pal")).expect("c64c-pal");
    assert_eq!(osc3(&mut m, SAW, 0), 2);
    m.put_on_model(row("c64-pal")).expect("c64-pal");
    assert_eq!(osc3(&mut m, SAW, 0), 3);
}
