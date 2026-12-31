//! Access to the registers of the local APIC.
//!
//! There are two ways to access them, and the firmware chooses which one is used when the computer starts. The rest of
//! the crate only uses [`LocalRegisters`], so it doesn't need to know which one it is.

use pelu_interrupts::{Platform, Register, Registers};

use crate::{ApicError, cpu};

/// The registers that we use, with their position in the memory. See the volume 2 of the AMD64 manual, "Advanced
/// Programmable Interrupt Controller".
///
/// Their content is the same in both modes, except [`Self::Id`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub(crate) enum LocalRegister {
    /// Use [`LocalRegisters::cpu_number`] to read it.
    Id = 0x20,
    /// The interrupts of this class and of the lower ones have to wait. The class is in the bits 4 to 7: this is the
    /// vector divided by 16.
    TaskPriority = 0x80,
    EndOfInterrupt = 0xb0,
    SpuriousInterrupt = 0xf0,
    InService0 = 0x100,
    InService1 = 0x110,
    InService2 = 0x120,
    InService3 = 0x130,
    InService4 = 0x140,
    InService5 = 0x150,
    InService6 = 0x160,
    InService7 = 0x170,
    Timer = 0x320,
    TimerInitialCount = 0x380,
    TimerCurrentCount = 0x390,
    TimerDivide = 0x3e0,
}

impl LocalRegister {
    /// The interrupts that are being handled, with one bit for each vector.
    pub(crate) const IN_SERVICE: [Self; 8] = [
        Self::InService0,
        Self::InService1,
        Self::InService2,
        Self::InService3,
        Self::InService4,
        Self::InService5,
        Self::InService6,
        Self::InService7,
    ];

    /// The position of the register in the page.
    fn in_memory(self) -> Register {
        Register::new(self as usize)
    }

    /// The number of the register of the CPU (the MSR), for the x2APIC mode.
    pub(crate) fn msr(self) -> u32 {
        0x800 + (self as u32 >> 4)
    }
}

/// How to access the registers of the local APIC. Each CPU accesses its own ones.
pub(crate) enum LocalRegisters {
    /// The original mode: they are mapped in the memory.
    Memory(Registers),
    /// The x2APIC mode: they are registers of the CPU.
    X2Apic,
}

impl LocalRegisters {
    /// Finds the registers, from the value of [`cpu::apic_base`].
    #[expect(unsafe_code)]
    pub(crate) fn new(apic_base: u64, platform: &mut impl Platform) -> Result<Self, ApicError> {
        const X2APIC_MODE: u64 = 1 << 10;
        /// Bits 12 to 51.
        const ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;

        if apic_base & X2APIC_MODE != 0 {
            return Ok(Self::X2Apic);
        }
        let phys_addr = (apic_base & ADDR_MASK) as usize;
        // SAFETY: the registers of the local APIC are at this address. They are only used by this crate, and the local
        // APIC can't access the memory.
        unsafe { platform.map_registers(phys_addr) }
            .map(Self::Memory)
            .ok_or(ApicError::NotMapped(phys_addr))
    }

    pub(crate) fn read(&self, register: LocalRegister) -> u32 {
        match self {
            Self::Memory(registers) => registers.read(register.in_memory()),
            Self::X2Apic => cpu::read_x2apic(register),
        }
    }

    pub(crate) fn write(&self, register: LocalRegister, value: u32) {
        match self {
            Self::Memory(registers) => registers.write(register.in_memory(), value),
            Self::X2Apic => cpu::write_x2apic(register, value),
        }
    }

    /// Returns the number of the current CPU, which is used to send it interrupts.
    pub(crate) fn cpu_number(&self) -> u32 {
        let id = self.read(LocalRegister::Id);
        match self {
            // Only the last 8 bits are used.
            Self::Memory(_) => id >> 24,
            Self::X2Apic => id,
        }
    }
}
