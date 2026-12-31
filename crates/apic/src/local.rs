//! The local APIC, which is inside of each CPU.

use core::time::Duration;

use pelu_interrupts::{FIRST_VECTOR, Interrupt, Timer, UnsupportedPeriod};
use spin::Once;

use crate::{
    crystal,
    pit::{self, Countdown},
    registers::{LocalRegister, LocalRegisters},
};

/// Set in [`LocalRegister::SpuriousInterrupt`] to turn on the local APIC.
pub(crate) const ENABLED: u32 = 1 << 8;
/// Set in [`LocalRegister::Timer`] to disable its interrupt.
pub(crate) const MASKED: u32 = 1 << 16;
/// Set in [`LocalRegister::Timer`] to start again after each interrupt.
pub(crate) const PERIODIC: u32 = 1 << 17;
/// The value of [`LocalRegister::TimerDivide`] to count [`DIVISOR`] times slower than the clock.
pub(crate) const DIVIDE_BY_16: u32 = 0b0011;
/// The count has 32 bits, so this is needed for the periods of several seconds.
const DIVISOR: u64 = 16;

/// Sent by the local APIC when an interrupt disappears before the CPU handles it. We don't have to answer.
pub(crate) const SPURIOUS_VECTOR: u8 = 255;

/// This is global because the handlers don't have any argument.
pub(crate) static REGISTERS: Once<LocalRegisters> = Once::new();

/// Tells the local APIC that the current interrupt was handled. It also tells the I/O APIC, if it's needed.
pub(crate) fn end_of_interrupt() {
    if let Some(registers) = REGISTERS.get() {
        registers.write(LocalRegister::EndOfInterrupt, 0);
    }
}

/// Turns on the local APIC, without its timer.
pub(crate) fn enable(registers: &LocalRegisters) {
    // The firmware may have used the timer.
    registers.write(LocalRegister::Timer, MASKED | LocalTimer::VECTOR as u32);
    registers.write(LocalRegister::TimerInitialCount, 0);
    // The first vectors are for the faults, so an interrupt can't use them.
    registers.write(LocalRegister::TaskPriority, FIRST_VECTOR as u32 - 16);
    end_previous_interrupts(registers);
    registers.write(
        LocalRegister::SpuriousInterrupt,
        ENABLED | SPURIOUS_VECTOR as u32,
    );
}

/// Ends the interrupts that the firmware was handling when it started the kernel. They would block the other ones.
///
/// The ones that are still waiting can't be removed. We will receive them, see
/// [`InterruptController::end_unexpected`](pelu_interrupts::InterruptController::end_unexpected).
fn end_previous_interrupts(registers: &LocalRegisters) {
    // There can't be more than one for each vector.
    for _ in 0..=u8::MAX {
        let is_done = LocalRegister::IN_SERVICE
            .into_iter()
            .all(|register| registers.read(register) == 0);
        if is_done {
            return;
        }
        registers.write(LocalRegister::EndOfInterrupt, 0);
    }
}

/// The timer of the local APIC.
pub struct LocalTimer {
    registers: &'static LocalRegisters,
    /// The number of times that it counts per second.
    frequency: u64,
}

impl LocalTimer {
    /// Finds the speed of the timer, which depends on the computer. Returns `None` if this isn't possible.
    pub(crate) fn new(registers: &'static LocalRegisters) -> Option<Self> {
        registers.write(LocalRegister::TimerDivide, DIVIDE_BY_16);

        // The estimate is less precise than the PIT, but some computers don't have a PIT.
        let frequency = crystal::reported_frequency()
            .map(|frequency| frequency / DIVISOR)
            .or_else(|| Self::measure_frequency(registers))
            .or_else(|| Some(crystal::estimated_frequency()? / DIVISOR))?;
        Some(Self {
            registers,
            frequency,
        })
    }

    /// Compares the timer with the PIT. Returns `None` if one of them doesn't work.
    fn measure_frequency(registers: &LocalRegisters) -> Option<u64> {
        /// About 10ms.
        const PIT_COUNT: u16 = (pit::FREQUENCY / 100) as u16;

        // Something can slow us down between the end of the countdown and reading the timer, for example if this is a
        // virtual machine. So do it several times, and keep the best one.
        let mut fewest = u32::MAX;
        for _ in 0..3 {
            let countdown = Countdown::new(PIT_COUNT);
            registers.write(LocalRegister::TimerInitialCount, u32::MAX);
            let result = countdown.run();
            let remaining = registers.read(LocalRegister::TimerCurrentCount);
            registers.write(LocalRegister::TimerInitialCount, 0);
            result?;
            fewest = fewest.min(u32::MAX - remaining);
        }

        let frequency = fewest as u64 * pit::FREQUENCY as u64 / PIT_COUNT as u64;
        (frequency > 0).then_some(frequency)
    }

    /// The number of times that the timer has to count for a period.
    fn count(&self, period: Duration) -> Option<u32> {
        const NANOS_PER_SECOND: u128 = 1_000_000_000;
        let count = period.as_nanos().checked_mul(self.frequency.into())? / NANOS_PER_SECOND;
        u32::try_from(count).ok().filter(|count| *count > 0)
    }
}

impl Interrupt for LocalTimer {
    /// After the vectors of the lines.
    const VECTOR: u8 = 48;

    fn end() {
        end_of_interrupt();
    }
}

impl Timer for LocalTimer {
    fn start(&mut self, period: Duration) -> Result<(), UnsupportedPeriod> {
        let count = self.count(period).ok_or(UnsupportedPeriod(period))?;
        self.registers
            .write(LocalRegister::Timer, PERIODIC | Self::VECTOR as u32);
        // It starts after this.
        self.registers
            .write(LocalRegister::TimerInitialCount, count);
        Ok(())
    }
}
