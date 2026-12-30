//! The PIT, the timer that was used before the APIC. Its speed is always the same, so we use it to measure the speed of
//! the other timers.

use crate::{
    cpu::{cycles, read_port, write_port},
    port::Port,
};

/// The number of times that the PIT counts per second.
pub(crate) const FREQUENCY: u32 = 1_193_182;

/// The maximum time to wait. This is between 0.1 and 2 seconds, depending on the CPU. The PIT can't wait for more than
/// 55ms, so it doesn't work if it's still not done.
pub(crate) const MAX_CYCLES: u64 = 1 << 30;

/// The minimum number of CPU cycles for each count of the PIT, for a CPU at 0.5GHz.
pub(crate) const MIN_CYCLES_PER_COUNT: u64 = 500_000_000 / FREQUENCY as u64;

/// Set in [`Port::Speaker`] to let the second channel count.
const GATE: u8 = 1 << 0;
/// Set in [`Port::Speaker`] to send the second channel to the speaker.
const SPEAKER: u8 = 1 << 1;
/// Set in [`Port::Speaker`] when the second channel is done.
const OUTPUT: u8 = 1 << 5;
/// The bits of [`Port::Speaker`] that can be changed. The other ones have to be 0 when writing.
const WRITABLE: u8 = 0b1111;

/// A countdown that is ready to start.
pub(crate) struct Countdown {
    count: u16,
}

impl Countdown {
    /// Prepares a countdown, which will take `count / FREQUENCY` seconds.
    pub(crate) fn new(count: u16) -> Self {
        /// Second channel, 16-bit count, and set the output at the end.
        const COMMAND: u8 = 0b1011_0000;

        let control = read_port(Port::Speaker);
        write_port(Port::Speaker, control & WRITABLE & !SPEAKER | GATE);
        write_port(Port::PitCommand, COMMAND);
        write_port(Port::PitChannel2, count as u8);
        Self { count }
    }

    /// Starts the countdown and waits until the end. Returns `None` if the PIT doesn't work: some recent computers turn
    /// it off, or don't have one.
    pub(crate) fn run(self) -> Option<()> {
        // It starts after writing the second byte.
        write_port(Port::PitChannel2, (self.count >> 8) as u8);

        let start = cycles();
        while read_port(Port::Speaker) & OUTPUT == 0 {
            if cycles().wrapping_sub(start) > MAX_CYCLES {
                return None;
            }
        }

        // All of the bits are set if there is no device on this port, so it looks like the countdown is already done.
        let min_cycles = self.count as u64 * MIN_CYCLES_PER_COUNT;
        (cycles().wrapping_sub(start) >= min_cycles).then_some(())
    }
}
