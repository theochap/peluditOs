//! The interrupts of the timer and of the devices.
//!
//! This works with any [`InterruptController`], which is chosen in [`crate::kmain`].
#![forbid(unsafe_code)]

use core::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use pelu_graphics::kprintln;
use pelu_interrupts::{
    InterruptController, InterruptHandler, Interrupts, Line, LineHandler, LoadedIdt, Platform,
    Timer, wait_for_interrupt,
};

use crate::keyboard;

/// The time between two interrupts of the timer.
const TICK: Duration = Duration::from_millis(10);

/// The number of interrupts of the timer.
static NUM_TICKS: AtomicU64 = AtomicU64::new(0);

/// The handlers of all the interrupts.
pub struct Handlers;

/// Counts the interrupts of the timer.
impl<T: Timer> InterruptHandler<T> for Handlers {
    fn handle() {
        NUM_TICKS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Calls the driver of the device.
impl LineHandler for Handlers {
    fn handle(line: Line) {
        if line == Line::KEYBOARD {
            keyboard::receive();
        }
    }
}

/// Sets up the controller, enables the interrupts and starts the timer. The memory has to be initialized.
pub fn init<C: InterruptController>(
    idt: LoadedIdt<C>,
    platform: &mut impl Platform,
) -> Interrupts<C> {
    let mut interrupts = Interrupts::new(idt, platform)
        .unwrap_or_else(|error| panic!("cannot set up the interrupts: {error}"));
    interrupts
        .timer
        .start(TICK)
        .unwrap_or_else(|error| panic!("cannot start the timer: {error}"));
    interrupts
}

/// Checks that the timer interrupts us.
pub fn self_test() {
    let start = NUM_TICKS.load(Ordering::Relaxed);
    while NUM_TICKS.load(Ordering::Relaxed) - start < 5 {
        wait_for_interrupt();
    }
    kprintln!("Timer ready, with a period of {TICK:?}!");
}
