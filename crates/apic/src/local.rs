//! The local APIC, which is inside of each CPU.

use core::time::Duration;

use pelu_interrupts::{Interrupt, Register, Registers, Timer, UnsupportedPeriod};
use spin::Once;

use crate::{
    crystal,
    pit::{self, Countdown},
};

/// The registers of the local APIC. See the volume 2 of the AMD64 manual, "Advanced Programmable Interrupt Controller".
pub(crate) mod register {
    use super::Register;

    /// The number of the CPU, in the last 8 bits.
    pub(crate) const ID: Register = Register::new(0x20);
    /// The interrupts with a lower priority than this one are ignored.
    pub(crate) const TASK_PRIORITY: Register = Register::new(0x80);
    pub(crate) const END_OF_INTERRUPT: Register = Register::new(0xb0);
    pub(crate) const SPURIOUS_INTERRUPT: Register = Register::new(0xf0);
    pub(crate) const TIMER: Register = Register::new(0x320);
    pub(crate) const TIMER_INITIAL_COUNT: Register = Register::new(0x380);
    pub(crate) const TIMER_CURRENT_COUNT: Register = Register::new(0x390);
    pub(crate) const TIMER_DIVIDE: Register = Register::new(0x3e0);
}

/// Set in [`register::SPURIOUS_INTERRUPT`] to turn on the local APIC.
pub(crate) const ENABLED: u32 = 1 << 8;
/// Set in [`register::TIMER`] to disable its interrupt.
pub(crate) const MASKED: u32 = 1 << 16;
/// Set in [`register::TIMER`] to start again after each interrupt.
pub(crate) const PERIODIC: u32 = 1 << 17;
/// The value of [`register::TIMER_DIVIDE`] to count [`DIVISOR`] times slower than the clock.
pub(crate) const DIVIDE_BY_16: u32 = 0b0011;
/// The count has 32 bits, so this is needed for the periods of several seconds.
const DIVISOR: u64 = 16;

/// Sent by the local APIC when an interrupt disappears before the CPU handles it. We don't have to answer.
pub(crate) const SPURIOUS_VECTOR: u8 = 255;

/// The registers of the local APIC. They are at the same address for all of the CPUs, but each one accesses its own.
///
/// This is global because the handlers don't have any argument.
pub(crate) static REGISTERS: Once<Registers> = Once::new();

/// Tells the local APIC that the current interrupt was handled. It also tells the I/O APIC, if it's needed.
pub(crate) fn end_of_interrupt() {
    if let Some(registers) = REGISTERS.get() {
        registers.write(register::END_OF_INTERRUPT, 0);
    }
}

/// Returns the number of the current CPU, which the I/O APIC uses to send its interrupts.
pub(crate) fn cpu_number(registers: &Registers) -> u8 {
    (registers.read(register::ID) >> 24) as u8
}

/// Turns on the local APIC, without its timer.
pub(crate) fn enable(registers: &Registers) {
    // The firmware may have used the timer.
    registers.write(register::TIMER, MASKED | LocalTimer::VECTOR as u32);
    registers.write(register::TIMER_INITIAL_COUNT, 0);
    // Accept all of the interrupts.
    registers.write(register::TASK_PRIORITY, 0);
    registers.write(
        register::SPURIOUS_INTERRUPT,
        ENABLED | SPURIOUS_VECTOR as u32,
    );
}

/// The timer of the local APIC.
pub struct LocalTimer {
    registers: &'static Registers,
    /// The number of times that it counts per second.
    frequency: u64,
}

impl LocalTimer {
    /// Finds the speed of the timer, which depends on the computer. Returns `None` if this isn't possible.
    pub(crate) fn new(registers: &'static Registers) -> Option<Self> {
        registers.write(register::TIMER_DIVIDE, DIVIDE_BY_16);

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
    fn measure_frequency(registers: &Registers) -> Option<u64> {
        /// About 10ms.
        const PIT_COUNT: u16 = (pit::FREQUENCY / 100) as u16;

        // Something can slow us down between the end of the countdown and reading the timer, for example if this is a
        // virtual machine. So do it several times, and keep the best one.
        let mut fewest = u32::MAX;
        for _ in 0..3 {
            let countdown = Countdown::new(PIT_COUNT);
            registers.write(register::TIMER_INITIAL_COUNT, u32::MAX);
            let result = countdown.run();
            let remaining = registers.read(register::TIMER_CURRENT_COUNT);
            registers.write(register::TIMER_INITIAL_COUNT, 0);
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
            .write(register::TIMER, PERIODIC | Self::VECTOR as u32);
        // It starts after this.
        self.registers.write(register::TIMER_INITIAL_COUNT, count);
        Ok(())
    }
}
