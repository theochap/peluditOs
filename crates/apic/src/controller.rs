//! Sets up the two parts of the APIC, and implements the interface of `pelu_interrupts`.

use core::fmt;

use pelu_acpi::Madt;
use pelu_interrupts::{
    InterruptController, InterruptEntry, Line, Platform, Registers, UnavailableLine,
};

use crate::{
    cpu,
    io::{self, IoApic},
    local::{self, LocalTimer, REGISTERS, SPURIOUS_VECTOR},
    pic::{self, FALSE_INTERRUPTS},
    registers::LocalRegisters,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApicError {
    /// The CPU doesn't have a local APIC, or the firmware turned it off.
    NotFound,
    /// The I/O APIC can't send interrupts to a CPU with this number, because it only has 8 bits.
    UnsupportedCpu(u32),
    /// The ACPI tables don't contain an I/O APIC, or there are no tables.
    NoIoApic,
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
            Self::UnsupportedCpu(number) => {
                write!(f, "the I/O APIC can't send interrupts to the CPU {number}")
            }
            Self::NoIoApic => write!(f, "cannot find an I/O APIC in the ACPI tables"),
            Self::NotMapped(phys_addr) => {
                write!(f, "cannot map the registers of the APIC at {phys_addr:#x}")
            }
            Self::AlreadyInUse => write!(f, "the APIC is already in use"),
            Self::UnknownTimerSpeed => write!(f, "cannot find the speed of the APIC timer"),
        }
    }
}

/// Returns the number of a CPU in the format of the I/O APIC, which is still limited to 8 bits in the x2APIC mode.
pub(crate) fn io_apic_destination(cpu_number: u32) -> Result<u8, ApicError> {
    /// Sends the interrupts to all of the CPUs.
    const BROADCAST: u8 = 255;
    u8::try_from(cpu_number)
        .ok()
        .filter(|number| *number != BROADCAST)
        .ok_or(ApicError::UnsupportedCpu(cpu_number))
}

/// The interrupt controller of the x86-64 computers. It sends all of the interrupts to the CPU that created it.
pub struct Apic {
    io_apic: IoApic<Registers>,
    cpu: u8,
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
    fn new(platform: &mut impl Platform) -> Result<(Self, LocalTimer), ApicError> {
        /// Cleared if the firmware turned off the local APIC.
        const HAS_APIC: u32 = 1 << 9;

        // Find everything before changing anything.
        if cpu::cpuid(1).is_none_or(|features| features.edx & HAS_APIC == 0) {
            return Err(ApicError::NotFound);
        }
        let madt = platform
            .acpi_table(Madt::SIGNATURE)
            .and_then(Madt::new)
            .ok_or(ApicError::NoIoApic)?;
        let io_info = io::find(&madt).ok_or(ApicError::NoIoApic)?;

        let mut is_new = false;
        let registers = REGISTERS.try_call_once(|| {
            is_new = true;
            LocalRegisters::new(cpu::apic_base(), platform)
        })?;
        if !is_new {
            return Err(ApicError::AlreadyInUse);
        }
        let cpu = io_apic_destination(registers.cpu_number())?;
        // SAFETY: the firmware says that the registers of the I/O APIC are at this address. They are only used by this
        // crate, and the I/O APIC can't access the memory.
        let io_registers = unsafe { platform.map_registers(io_info.phys_addr) }
            .ok_or(ApicError::NotMapped(io_info.phys_addr))?;

        pic::disable();
        let io_apic = IoApic::new(io_registers, io_info, &madt);
        local::enable(registers);
        let timer = LocalTimer::new(registers).ok_or(ApicError::UnknownTimerSpeed)?;
        Ok((Self { io_apic, cpu }, timer))
    }

    fn enable(&mut self, line: Line) -> Result<(), UnavailableLine> {
        self.io_apic
            .enable(line, Self::FIRST_LINE_VECTOR + line.number(), self.cpu)
            .ok_or(UnavailableLine(line))
    }

    fn disable(&mut self, line: Line) {
        self.io_apic.disable(line);
    }

    fn end(_line: Line) {
        local::end_of_interrupt();
    }

    fn end_unexpected() {
        local::end_of_interrupt();
    }
}
