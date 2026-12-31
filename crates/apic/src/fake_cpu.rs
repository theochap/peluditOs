//! Replaces `cpu.rs` in the tests. This simulates the information about the CPU and the PIT, and stores what is written
//! to the I/O ports.

use core::{
    arch::x86_64::CpuidResult,
    cell::{Cell, RefCell},
};
use std::{boxed::Box, collections::BTreeMap, thread_local, vec::Vec};

use crate::{port::Port, registers::LocalRegister};

thread_local! {
    /// The leaves of `cpuid`, with `eax`, `ebx`, `ecx` and `edx`. The CPU only has a local APIC by default.
    pub(crate) static CPUID: RefCell<Vec<(u32, [u32; 4])>> =
        const { RefCell::new(Vec::new()) };
    /// The registers of the local APIC in the x2APIC mode, with their number. Reading the other ones causes a fault.
    pub(crate) static X2APIC: RefCell<BTreeMap<u32, u32>> = const { RefCell::new(BTreeMap::new()) };
    pub(crate) static APIC_BASE: Cell<u64> = const { Cell::new(0xfee0_0900) };
    /// The number of cycles that the PIT needs for each count, or `None` if it doesn't work.
    pub(crate) static CYCLES_PER_COUNT: Cell<Option<u64>> = const { Cell::new(Some(1000)) };
    /// Called when the PIT is done.
    pub(crate) static ON_PIT_DONE: RefCell<Box<dyn FnMut()>> = RefCell::new(Box::new(|| {}));
    pub(crate) static WRITES: RefCell<Vec<(Port, u8)>> = const { RefCell::new(Vec::new()) };
    static CYCLES: Cell<u64> = const { Cell::new(0) };
    /// The first byte of the count, and the cycle at the end of the countdown.
    static FIRST_BYTE: Cell<Option<u8>> = const { Cell::new(None) };
    static COUNTDOWN_END: Cell<Option<u64>> = const { Cell::new(None) };
    /// Whether `ON_PIT_DONE` was called for this countdown.
    static IS_REPORTED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn cpuid(leaf: u32) -> Option<CpuidResult> {
    let [eax, ebx, ecx, edx] = CPUID.with_borrow(|leaves| {
        let mut leaves = leaves.iter();
        leaves
            .find(|(number, _)| *number == leaf)
            .map(|(_, registers)| *registers)
    })?;
    Some(CpuidResult { eax, ebx, ecx, edx })
}

pub(crate) fn apic_base() -> u64 {
    APIC_BASE.get()
}

pub(crate) fn read_x2apic(register: LocalRegister) -> u32 {
    X2APIC.with_borrow(|registers| registers[&register.msr()])
}

pub(crate) fn write_x2apic(register: LocalRegister, value: u32) {
    X2APIC.with_borrow_mut(|registers| {
        registers.insert(register.msr(), value);
        // This ends the interrupt with the highest vector.
        if register == LocalRegister::EndOfInterrupt {
            let mut in_service = LocalRegister::IN_SERVICE.into_iter().rev();
            let last = in_service.find(|register| registers[&register.msr()] != 0);
            if let Some(bits) = last.and_then(|register| registers.get_mut(&register.msr())) {
                *bits &= !(1 << bits.ilog2());
            }
        }
    });
}

pub(crate) fn cycles() -> u64 {
    // Every access takes some time.
    CYCLES.set(CYCLES.get() + 500);
    CYCLES.get()
}

pub(crate) fn read_port(port: Port) -> u8 {
    assert_eq!(port, Port::Speaker);
    let is_done = COUNTDOWN_END.get().is_some_and(|end| cycles() >= end);
    if is_done && !IS_REPORTED.replace(true) {
        ON_PIT_DONE.with_borrow_mut(|on_done| on_done());
    }
    // The speaker is on, and the other bits have to stay the same.
    if is_done { 0b0010_1110 } else { 0b0000_1110 }
}

pub(crate) fn write_port(port: Port, value: u8) {
    WRITES.with_borrow_mut(|writes| writes.push((port, value)));
    match port {
        Port::PitCommand => {
            FIRST_BYTE.set(None);
            COUNTDOWN_END.set(None);
            IS_REPORTED.set(false);
        }
        Port::PitChannel2 => match FIRST_BYTE.get() {
            None => FIRST_BYTE.set(Some(value)),
            Some(first) => {
                let count = u16::from_le_bytes([first, value]) as u64;
                let end = CYCLES_PER_COUNT.get().map(|cycles| cycles * count);
                COUNTDOWN_END.set(end.map(|duration| CYCLES.get() + duration));
            }
        },
        _ => {}
    }
}
