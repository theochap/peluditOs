//! The stack of the kernel.

use core::arch::asm;

use crate::memory;

/// Continues with `main` on a new stack, which can only be done once. `main` can own values from the previous stack.
///
/// The stack used during the boot is right after the page tables, so an overflow would overwrite them. The page below
/// this one is never mapped: an overflow causes a double fault, which is reported by [`crate::faults`].
pub fn run<F: FnOnce() -> !>(main: F) -> ! {
    /// Runs on the new stack. `main` is still on the previous one.
    extern "C" fn start<F: FnOnce() -> !>(main: *const F) -> ! {
        // SAFETY: the previous stack is never freed, and `run` doesn't use this value anymore.
        let main = unsafe { main.read() };
        main()
    }

    let top = memory::map_kernel_stack();

    // SAFETY: the new stack is mapped, nothing else uses it, and its top is aligned. `start` never returns, so we don't
    // need the previous stack to come back here.
    unsafe {
        asm!(
            "mov rsp, {top}",
            // There is no caller, so this is where the backtraces stop.
            "xor ebp, ebp",
            "call {start}",
            top = in(reg) top,
            start = sym start::<F>,
            in("rdi") &raw const main,
            options(noreturn),
        )
    }
}
