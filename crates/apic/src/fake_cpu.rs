//! Replaces `cpu.rs` in the tests. This stores what is written to the I/O ports, and simulates the PIT.

use core::cell::{Cell, RefCell};
use std::{boxed::Box, thread_local, vec::Vec};

use crate::port::Port;

thread_local! {
    pub(crate) static HAS_APIC: Cell<bool> = const { Cell::new(true) };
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

pub(crate) fn has_apic() -> bool {
    HAS_APIC.get()
}

pub(crate) fn apic_base() -> u64 {
    assert!(has_apic());
    APIC_BASE.get()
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
