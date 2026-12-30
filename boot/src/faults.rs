//! What the kernel does when there is a fault.
//!
//! All of the faults stop the kernel, except the breakpoints. The handlers can't wait for a lock, because the code that
//! caused the fault may be holding it. This includes [`InterruptMutex`](pelu_interrupts::InterruptMutex), because the
//! faults can't be disabled.
#![forbid(unsafe_code)]

use core::fmt::Write;

use pelu_graphics::{VGA_STATE, kprintln};
use pelu_interrupts::{
    BackupStack, FaultFrame, Handler, Idt, InterruptController, LoadedIdt, Segments, breakpoint,
    faults::{Breakpoint, DoubleFault, DoubleFaultInfo, Fault, FaultInfo, NoInfo},
};
use spin::{Mutex, MutexGuard};

use crate::{interrupts::Handlers, memory::KERNEL_STACK_GUARD, stop};

/// The size of the stack used for the double faults, which only print a message.
const BACKUP_STACK_SIZE: usize = 16 << 10;

/// Prints what happened and stops the kernel.
struct Report;

impl<F: Fault> Handler<F> for Report {
    fn handle(frame: &FaultFrame, info: F::Info) -> F::Output {
        if F::Info::HAS_ERROR_CODE {
            stop(format_args!("{}: {info}\n{frame}", F::NAME))
        } else {
            stop(format_args!("{}\n{frame}", F::NAME))
        }
    }
}

/// A stack overflow is a page fault that can't be handled, because the stack is full. This causes a double fault.
struct ReportDoubleFault;

impl Handler<DoubleFault> for ReportDoubleFault {
    fn handle(frame: &FaultFrame, info: DoubleFaultInfo) -> ! {
        if KERNEL_STACK_GUARD.contains(&info.page_fault_address()) {
            stop(format_args!("Stack overflow\n{frame}"))
        }
        <Report as Handler<DoubleFault>>::handle(frame, info)
    }
}

/// Prints a message and continues.
struct Continue;

impl Handler<Breakpoint> for Continue {
    fn handle(frame: &FaultFrame, _info: NoInfo) {
        // Skip the message if the breakpoint is in the code that prints.
        if let Some(mut vga) = VGA_STATE.try_lock() {
            let _ = writeln!(vga, "Breakpoint at {:#x}", frame.rip);
        }
    }
}

/// Sets up the handlers. This has to be called first, because a fault resets the computer without them.
///
/// The IDT can't be changed after this, so it also contains the handlers of the interrupts. They are disabled until the
/// returned value is used to set up the controller.
pub fn init<C: InterruptController>() -> LoadedIdt<C> {
    static SEGMENTS: Mutex<Segments> = Mutex::new(Segments::new());
    static BACKUP_STACK: Mutex<BackupStack<BACKUP_STACK_SIZE>> = Mutex::new(BackupStack::new());
    static IDT: Mutex<Option<Idt>> = Mutex::new(None);

    /// The CPU uses the value until it's turned off, so the lock is never released.
    fn take<T>(value: &'static Mutex<T>) -> &'static mut T {
        MutexGuard::leak(
            value
                .try_lock()
                .expect("the fault handlers are already set up"),
        )
    }

    let backup_stack = take(&SEGMENTS)
        .load(take(&BACKUP_STACK))
        .expect("the segments are already loaded");

    let idt = take(&IDT).insert(Idt::new::<Report>(backup_stack));
    idt.set::<Breakpoint, Continue>();
    idt.set::<DoubleFault, ReportDoubleFault>();
    idt.load_with_interrupts::<C, Handlers>()
}

/// Checks that we can continue after a fault.
pub fn self_test() {
    breakpoint();
    kprintln!("Fault handlers ready!");
}
