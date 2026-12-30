//! The speed of the clock that the timer uses (the "core crystal clock"), for the CPUs that know it.
//!
//! See the volume 3 of the Intel manual, "APIC Timer", and the leaves 0x15 and 0x16 of the `cpuid` instruction.

use core::arch::x86_64::CpuidResult;

use crate::cpu::cpuid;

/// Returns the speed that the CPU reports, in counts per second.
pub(crate) fn reported_frequency() -> Option<u64> {
    let speed = clock_ratio()?.ecx;
    (speed != 0).then_some(speed.into())
}

/// Estimates the speed from the one of the CPU, in counts per second.
///
/// The speed of the CPU is rounded to 1MHz or more, so this can be slightly wrong.
pub(crate) fn estimated_frequency() -> Option<u64> {
    let ratio = clock_ratio()?;
    let cpu_speed = cpuid(0x16)?.eax as u64 * 1_000_000;
    let speed = cpu_speed * ratio.eax as u64 / ratio.ebx as u64;
    (speed != 0).then_some(speed)
}

/// Returns the leaf that compares the speed of the CPU (`ebx`) with the one of this clock (`eax`). Both are positive,
/// and `ecx` is the speed of the clock or 0.
fn clock_ratio() -> Option<CpuidResult> {
    const HYPERVISOR: u32 = 1 << 31;

    // The other CPUs don't use this clock for the timer. The virtual machines may report the values of the real CPU,
    // but use another speed for their timer.
    let vendor = cpuid(0)?;
    let is_intel = [vendor.ebx, vendor.edx, vendor.ecx].map(u32::to_le_bytes)
        == [*b"Genu", *b"ineI", *b"ntel"];
    if !is_intel || cpuid(1)?.ecx & HYPERVISOR != 0 {
        return None;
    }
    cpuid(0x15).filter(|ratio| ratio.eax != 0 && ratio.ebx != 0)
}
