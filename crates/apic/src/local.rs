//! The local APIC, which is inside of each CPU.

use core::{fmt, time::Duration};

use pelu_interrupts::{
    Interrupt, InterruptController, InterruptEntry, MapRegisters, Register, Registers, Timer,
    UnsupportedPeriod,
};
use spin::Once;

use crate::{
    cpu, crystal,
    pic::{self, FALSE_INTERRUPTS},
    pit::{self, Countdown},
};

/// The registers of the local APIC. See the volume 2 of the AMD64 manual, "Advanced Programmable Interrupt Controller".
pub(crate) mod register {
    use super::Register;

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
const SPURIOUS_VECTOR: u8 = 255;

/// The registers of the local APIC. They are at the same address for all of the CPUs, but each one accesses its own.
///
/// This is global because the handlers don't have any argument.
static REGISTERS: Once<Registers> = Once::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApicError {
    /// The CPU doesn't have a local APIC, or the firmware turned it off.
    NotFound,
    /// The firmware turned on the x2APIC mode, which doesn't use the same registers.
    X2ApicMode,
    /// The kernel can't map the registers, which are at this physical address.
    NotMapped(usize),
    /// The registers are already in use, because the controller was already created.
    AlreadyInUse,
    /// We don't know the speed of the timer: the CPU doesn't report it, and the PIT doesn't work.
    UnknownTimerSpeed,
}

impl fmt::Display for ApicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => write!(f, "this computer doesn't have a local APIC"),
            Self::X2ApicMode => write!(f, "the x2APIC mode isn't supported"),
            Self::NotMapped(phys_addr) => {
                write!(f, "cannot map the registers of the APIC at {phys_addr:#x}")
            }
            Self::AlreadyInUse => write!(f, "the APIC is already in use"),
            Self::UnknownTimerSpeed => write!(f, "cannot find the speed of the APIC timer"),
        }
    }
}

/// Returns the physical address of the registers, from the value of [`cpu::apic_base`].
pub(crate) fn registers_addr(apic_base: u64) -> Result<usize, ApicError> {
    const X2APIC_MODE: u64 = 1 << 10;
    /// Bits 12 to 51.
    const ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;

    if apic_base & X2APIC_MODE != 0 {
        return Err(ApicError::X2ApicMode);
    }
    Ok((apic_base & ADDR_MASK) as usize)
}

/// The interrupt controller of the x86-64 computers.
pub struct Apic {
    // The I/O APIC will be here.
    _private: (),
}

impl InterruptController for Apic {
    type Timer = LocalTimer;
    type Error = ApicError;

    const INTERNAL_INTERRUPTS: &'static [InterruptEntry] = &[
        InterruptEntry::ignored::<{ FALSE_INTERRUPTS[0] }>(),
        InterruptEntry::ignored::<{ FALSE_INTERRUPTS[1] }>(),
        InterruptEntry::ignored::<SPURIOUS_VECTOR>(),
    ];

    #[expect(unsafe_code)]
    fn new(memory: &mut impl MapRegisters) -> Result<(Self, LocalTimer), ApicError> {
        /// Cleared if the firmware turned off the local APIC.
        const HAS_APIC: u32 = 1 << 9;

        if cpu::cpuid(1).is_none_or(|features| features.edx & HAS_APIC == 0) {
            return Err(ApicError::NotFound);
        }
        let phys_addr = registers_addr(cpu::apic_base())?;

        let mut is_new = false;
        let registers = REGISTERS.try_call_once(|| {
            is_new = true;
            // SAFETY: the CPU has a local APIC, and its registers are at this address. They are only used by this
            // module, and the local APIC can't access the memory.
            unsafe { memory.map_registers(phys_addr) }.ok_or(ApicError::NotMapped(phys_addr))
        })?;
        if !is_new {
            return Err(ApicError::AlreadyInUse);
        }

        pic::disable();
        enable(registers);
        let timer = LocalTimer::new(registers).ok_or(ApicError::UnknownTimerSpeed)?;
        Ok((Self { _private: () }, timer))
    }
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
    /// After the vectors of the PIC.
    const VECTOR: u8 = 48;

    fn end() {
        if let Some(registers) = REGISTERS.get() {
            registers.write(register::END_OF_INTERRUPT, 0);
        }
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
