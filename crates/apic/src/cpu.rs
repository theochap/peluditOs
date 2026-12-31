//! The instructions that can't be written in Rust. The tests use `fake_cpu.rs` instead, because most of them aren't
//! allowed in user mode.

use core::arch::{
    asm,
    x86_64::{__cpuid, _rdtsc, CpuidResult},
};

use crate::{port::Port, registers::LocalRegister};

/// Returns information about the CPU, or `None` if it doesn't know this leaf.
pub(crate) fn cpuid(leaf: u32) -> Option<CpuidResult> {
    // The Intel CPUs return the last leaf instead of an error.
    let last_leaf = __cpuid(0).eax;
    (leaf <= last_leaf).then(|| __cpuid(leaf))
}

/// Reads a register of the CPU (an MSR).
///
/// # Safety
/// The CPU needs to have this register, and reading it can't have an effect on the memory.
unsafe fn read_msr(number: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: guaranteed by the caller.
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") number,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags),
        )
    };
    (high as u64) << 32 | low as u64
}

/// Returns the register that contains the address and the mode of the local APIC. The CPU needs to have one.
pub(crate) fn apic_base() -> u64 {
    const APIC_BASE: u32 = 0x1b;
    // SAFETY: all of the CPUs with a local APIC have this register, and reading it doesn't change anything.
    unsafe { read_msr(APIC_BASE) }
}

/// Reads a register of the local APIC. This causes a fault if it isn't in the x2APIC mode.
pub(crate) fn read_x2apic(register: LocalRegister) -> u32 {
    // SAFETY: the local APIC can't access the memory. At worst, this causes a fault.
    unsafe { read_msr(register.msr()) as u32 }
}

/// Writes to a register of the local APIC. This causes a fault if it isn't in the x2APIC mode.
pub(crate) fn write_x2apic(register: LocalRegister, value: u32) {
    // SAFETY: same as above. The last 32 bits are only used to send interrupts to other CPUs, so they have to be 0.
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") register.msr(),
            in("eax") value,
            in("edx") 0,
            options(nostack, preserves_flags),
        )
    };
}

/// The number of cycles since the CPU started. The speed depends on the CPU, but it's always between 0.5 and 10GHz.
pub(crate) fn cycles() -> u64 {
    // SAFETY: all of the x86-64 CPUs have this instruction, and the kernel is allowed to use it.
    unsafe { _rdtsc() }
}

pub(crate) fn read_port(port: Port) -> u8 {
    let value;
    // SAFETY: the devices that use these ports can't access the memory.
    unsafe {
        asm!(
            "in al, dx",
            in("dx") port as u16,
            out("al") value,
            options(nostack, preserves_flags),
        )
    };
    value
}

pub(crate) fn write_port(port: Port, value: u8) {
    // SAFETY: same as above.
    unsafe {
        asm!(
            "out dx, al",
            in("dx") port as u16,
            in("al") value,
            options(nostack, preserves_flags),
        )
    };
}
