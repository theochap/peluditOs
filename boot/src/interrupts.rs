//! Sets up the interrupts, and handles the ones of the timer. The drivers handle the ones of their devices.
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
    InterruptController, InterruptHandler, Interrupts, LoadedIdt, Platform, Timer,
    num_unexpected_interrupts, wait_for_interrupt,
};

/// The time between two interrupts of the timer.
const TICK: Duration = Duration::from_millis(10);

/// The number of interrupts of the timer.
static NUM_TICKS: AtomicU64 = AtomicU64::new(0);

/// Counts the interrupts of the timer.
pub struct Tick;

impl<T: Timer> InterruptHandler<T> for Tick {
    fn handle() {
        NUM_TICKS.fetch_add(1, Ordering::Relaxed);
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
    match num_unexpected_interrupts() {
        0 => {}
        number => kprintln!("Ignored {number} unexpected interrupts"),
    }
}
