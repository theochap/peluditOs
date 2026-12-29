//! The stack of the kernel.

use core::arch::asm;

use crate::memory;

/// Continues with `main` on a new stack, which can only be done once.
///
/// The stack used during the boot is right after the page tables, so an overflow would overwrite them. The page below
/// this one is never mapped: an overflow causes a double fault, which is reported by [`crate::faults`].
pub fn run(main: extern "C" fn() -> !) -> ! {
    let top = memory::map_kernel_stack();

    // SAFETY: the new stack is mapped, nothing else uses it, and its top is aligned. `main` never returns, so we don't
    // need the previous stack to come back here.
    unsafe {
        asm!(
            "mov rsp, {top}",
            // There is no caller, so this is where the backtraces stop.
            "xor ebp, ebp",
            "call {main}",
            top = in(reg) top,
            main = in(reg) main,
            options(noreturn),
        )
    }
}
