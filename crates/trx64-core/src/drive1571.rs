//! drive1571.rs — the 1570/1571 board (Spec 924 D1, D11): its own NMOS 6502, 2 KiB RAM, 32 KiB
//! ROM, two 6522 VIAs (`viacore.rs`), a CIA 6526 (`ciacore.rs`) and a WD1770 with its mechanism
//! (`wd177x.rs`, `fdd.rs`), ported from VICE's `drive/iec` exactly. The 1570 is this board with one
//! head and its own ROM; the 1541's code path is not touched.
//!
//! The CIA's glue is `cia1571d.c`: PA and PB are inputs pulled up (no parallel cable,
//! `DRIVE_PC_NONE`), the serial port's byte goes to `iec_fast_drive_write` — which, with no
//! C64-side burst mod (`BURST_MOD_NONE`, Spec 924 D7), reaches no CIA, and is logged here.

use crate::ciacore::{CiaBackend, CiaCore, CiaPins, CIA_DDRA, CIA_DDRB, CIA_PRA, CIA_PRB};
use crate::drive1581::FastSerialLog;

/// The CIA's port hooks, over the board's fast-serial state (cia1571d.c).
pub(crate) struct Ports1571<'a> {
    /// `fast_drive_direction[number]` (c64fastiec.c:43): PA1 of VIA1, set by `store_pra`.
    pub fast_dir: &'a bool,
    pub fast_log: &'a mut FastSerialLog,
}

impl CiaBackend for Ports1571<'_> {
    /// cia1571d.c:230-233 read_ciapa.
    fn read_pa(&mut self, pins: &CiaPins) -> u8 {
        let c = &pins.c_cia;
        (0xff & !c[CIA_DDRA]) | (c[CIA_PRA] & c[CIA_DDRA])
    }

    /// cia1571d.c:235-248 read_ciapb: no parallel cable, `byte = 0xff`.
    fn read_pb(&mut self, pins: &CiaPins) -> u8 {
        let c = &pins.c_cia;
        (0xff & !c[CIA_DDRB]) | (c[CIA_PRB] & c[CIA_DDRB])
    }

    /// cia1571d.c:259-266 store_sdr → c64fastiec.c:100-110 iec_fast_drive_write: the byte
    /// reaches the bus only with the direction bit set, and then only a C64 burst mod would
    /// take it (none: Spec 924 D7). It is counted when it would have gone out.
    fn store_sdr(&mut self, _byte: u8) {
        if *self.fast_dir {
            self.fast_log.bytes_out += 1;
        }
    }
    // undump_ciapa/b, store_ciapa/b, pulse_ciapc (parallel cable: none), read_ciaicr,
    // read_sdr, do_reset_cia: cia1571d.c leaves them empty for `DRIVE_PC_NONE`.
}

/// cia1571_setup_context + cia1571_init (cia1571d.c:268-326): `CIA1571D<number>`, a 6526 (model
/// 0, BCD TOD) whose TOD ticks come from `cia1571_set_timing(1000000, 50)` — drive cycles at
/// "1 MHz" even when the drive runs at 2 MHz.
pub(crate) fn new_cia1571(number: u32) -> CiaCore {
    let mut cia = CiaCore::new(&format!("CIA1571D{number}"));
    cia.set_timing(1_000_000, 50);
    cia
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ciacore::CiaCore;

    const PRA: u16 = 0;
    const PRB: u16 = 1;
    const DDRA: u16 = 2;
    const DDRB: u16 = 3;
    const TA_LO: u16 = 4;
    const TA_HI: u16 = 5;
    const TOD_10THS: u16 = 8;
    const TOD_SEC: u16 = 9;
    const SDR: u16 = 12;
    const ICR: u16 = 13;
    const CRA: u16 = 14;

    struct Rig {
        cia: CiaCore,
        dir: bool,
        log: FastSerialLog,
    }

    impl Rig {
        fn new() -> Self {
            let mut cia = new_cia1571(0);
            let mut log = FastSerialLog::default();
            let dir = true;
            cia.clk = 0;
            cia.reset(&mut Ports1571 { fast_dir: &dir, fast_log: &mut log });
            cia.irq_events.clear();
            Rig { cia, dir, log }
        }
        fn store(&mut self, clk: u64, addr: u16, v: u8) {
            self.cia.clk = clk;
            self.cia.store(&mut Ports1571 { fast_dir: &self.dir, fast_log: &mut self.log }, addr, v);
        }
        fn read(&mut self, clk: u64, addr: u16) -> u8 {
            self.cia.clk = clk;
            self.cia.read(&mut Ports1571 { fast_dir: &self.dir, fast_log: &mut self.log }, addr)
        }
        /// Run the alarms cycle by cycle up to `to`.
        fn run(&mut self, from: u64, to: u64) {
            for c in from..=to {
                self.cia.clk = c;
                if c >= self.cia.next_alarm_clk() {
                    self.cia.process_alarms(&mut Ports1571 { fast_dir: &self.dir, fast_log: &mut self.log }, c);
                }
            }
        }
    }

    /// The CIA is the 6526 of the 1571, named `CIA1571D0`, TOD ticks from 1 000 000 / 50.
    #[test]
    fn the_cia_is_a_6526_named_and_timed_as_vice_sets_it() {
        let cia = new_cia1571(1);
        assert_eq!(cia.myname, "CIA1571D1");
        assert_eq!((cia.ticks_per_sec, cia.power_freq, cia.todticks), (1_000_000, 50, 20_000));
        assert_eq!(cia.model, 0, "a 6526");
        assert!(matches!(cia.tod_kind, crate::ciacore::TodKind::Bcd));
    }

    /// cia1571d.c:230-248 — both ports read `(0xff & ~DDR) | (PR & DDR)`: an input is pulled
    /// up, an output reads its own latch; no jumper or IEC line is wired to them.
    #[test]
    fn the_ports_read_inputs_high_and_outputs_as_latched() {
        let mut r = Rig::new();
        assert_eq!(r.read(10, PRA), 0xff);
        assert_eq!(r.read(10, PRB), 0xff);
        r.store(20, PRA, 0x05);
        r.store(20, DDRA, 0x0f);
        assert_eq!(r.read(30, PRA), 0xf5);
        r.store(40, PRB, 0xa0);
        r.store(40, DDRB, 0xf0);
        assert_eq!(r.read(50, PRB), 0xaf);
        assert_eq!(r.read(60, PRA + 16), 0xf5, "the 16-byte window mirrors");
    }

    /// Timer A underflow raises the IRQ line through the hook the board maps onto its third
    /// interrupt source, and an ICR read acknowledges it.
    #[test]
    fn a_timer_underflow_raises_the_irq_and_an_icr_read_clears_it() {
        let mut r = Rig::new();
        r.store(100, ICR, 0x81); // enable TA
        r.store(100, TA_LO, 20);
        r.store(100, TA_HI, 0);
        r.store(101, CRA, 0x01); // start, continuous
        r.run(101, 200);
        let up = r.cia.irq_events.iter().find(|(v, _)| *v).copied().expect("the IRQ line rose");
        assert!((120..=130).contains(&up.1), "after ~21 cycles: {}", up.1);
        r.cia.irq_events.clear();
        let icr = r.read(210, ICR);
        assert_eq!(icr & 0x81, 0x81, "TA flagged with the summary bit: {icr:#x}");
        assert!(r.cia.irq_events.iter().any(|(v, _)| !*v), "the read lowers the line");
        assert_eq!(r.read(220, ICR), 0, "and cleared it");
    }

    /// The BCD TOD advances a tenth per 5 mains ticks of 20 000 cycles at the 50 Hz setting.
    #[test]
    fn the_tod_counts_drive_cycles_at_a_nominal_megahertz() {
        let mut r = Rig::new();
        r.store(10, CRA, 0x80); // 50 Hz
        r.store(10, TOD_SEC, 0x00); // writing the seconds, then 10ths, starts the clock
        r.store(11, TOD_10THS, 0x00);
        r.run(11, 11 + 100_000 + 30_000);
        assert_eq!(r.read(140_000, TOD_10THS) & 0x0f, 1, "one tenth after 100 000 cycles");
    }

    /// cia1571d.c:259 → c64fastiec.c:100-110 — a byte shifted out of the serial port is
    /// counted when PA1's direction bit is set, and not when it is clear.
    #[test]
    fn a_serial_byte_goes_to_the_fast_serial_path_when_the_direction_is_out() {
        let mut r = Rig::new();
        for (dir, want) in [(true, 1u64), (false, 1)] {
            r.dir = dir;
            r.store(10, TA_LO, 2);
            r.store(10, TA_HI, 0);
            r.store(11, CRA, 0x41); // SP output, timer A running
            r.store(12, SDR, 0xa5);
            r.run(12, 400);
            assert_eq!(r.log.bytes_out, want, "dir={dir}");
            r.store(401, CRA, 0x00);
            r.cia.irq_events.clear();
        }
    }

    /// Spec 924 D3 — the drive's interrupt status carries three sources and the CIA's is
    /// the third: a raise on it holds the IRQ line like VIA1 and VIA2.
    #[test]
    fn the_third_interrupt_source_holds_the_irq_line() {
        use crate::drive_6510core::{IntStatus, DRIVE_NUM_INT_SOURCES, IK_IRQ};
        assert_eq!(DRIVE_NUM_INT_SOURCES, 3);
        let mut int = IntStatus::new();
        int.set_irq(2, true, 100);
        assert!(int.global_pending_int & IK_IRQ != 0);
        int.set_irq(0, true, 105);
        int.set_irq(2, false, 110);
        assert!(int.global_pending_int & IK_IRQ != 0, "VIA1 still holds it");
        int.set_irq(0, false, 120);
        assert!(int.global_pending_int & IK_IRQ == 0);
    }
}
