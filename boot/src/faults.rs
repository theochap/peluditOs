//! What the kernel does when there is a fault.
//!
//! All of the faults stop the kernel, except the breakpoints. The handlers can't wait for a lock, because the code that
//! caused the fault may be holding it. This includes [`InterruptMutex`](pelu_interrupts::InterruptMutex), because the
//! faults can't be disabled.
#![forbid(unsafe_code)]

use core::{fmt::Write, ops::Range};

use pelu_graphics::{VGA_STATE, kprintln};
use pelu_interrupts::{
    BackupStack, DefaultHandler, FaultFrame, Handler, Idt, InterruptController, LoadedIdt,
    Segments, breakpoint,
    faults::{Breakpoint, DoubleFault, DoubleFaultInfo, Fault, FaultInfo, NoInfo},
    use_default_handler,
};
use spin::{Mutex, MutexGuard, Once};

use crate::{interrupts::Tick, memory::KERNEL_STACK_GUARD, stop};

/// The size of the stack used for the double faults, which only print a message.
const BACKUP_STACK_SIZE: usize = 16 << 10;

/// The page before the backup stack, see [`backup_stack_guard`].
static BACKUP_STACK_GUARD: Once<Range<usize>> = Once::new();

/// Returns the page before the backup stack. It should never be mapped, to detect the overflows of this stack.
pub fn backup_stack_guard() -> Range<usize> {
    let guard = BACKUP_STACK_GUARD.get();
    guard.expect("the backup stack isn't used yet").clone()
}

static IDT: Once<Idt> = Once::new();

/// Returns the page of the IDT. Nothing changes it after [`init`].
pub fn idt_page() -> Range<usize> {
    let idt = &raw const *IDT.get().expect("the IDT isn't used yet");
    idt as usize..idt.wrapping_add(1) as usize
}

/// The handlers of all the faults.
struct Faults;

/// Prints what happened and stops the kernel.
impl DefaultHandler for Faults {
    fn handle_default<F: Fault>(frame: &FaultFrame, info: F::Info) -> F::Output {
        if F::Info::HAS_ERROR_CODE {
            stop(format_args!("{}: {info}\n{frame}", F::NAME))
        } else {
            stop(format_args!("{}\n{frame}", F::NAME))
        }
    }
}

/// Prints a message and continues.
impl Handler<Breakpoint> for Faults {
    fn handle(frame: &FaultFrame, _info: NoInfo) {
        // Skip the message if the breakpoint is in the code that prints.
        if let Some(mut vga) = VGA_STATE.try_lock() {
            let _ = writeln!(vga, "Breakpoint at {:#x}", frame.rip);
        }
    }
}

/// A stack overflow is a page fault that can't be handled, because the stack is full. This causes a double fault.
impl Handler<DoubleFault> for Faults {
    fn handle(frame: &FaultFrame, info: DoubleFaultInfo) -> ! {
        if KERNEL_STACK_GUARD.contains(&info.page_fault_address()) {
            stop(format_args!("Stack overflow\n{frame}"))
        }
        Self::handle_default::<DoubleFault>(frame, info)
    }
}

use_default_handler!(
    Faults: DivideError, Debug, NonMaskable, Overflow, BoundRange, InvalidOpcode, DeviceNotAvailable, InvalidTss,
    SegmentNotPresent, StackSegment, GeneralProtection, PageFault, X87FloatingPoint, AlignmentCheck, MachineCheck,
    SimdFloatingPoint, Virtualization, ControlProtection, HypervisorInjection, VmmCommunication, Security,
);

/// Sets up the handlers. This has to be called first, because a fault resets the computer without them.
///
/// The IDT can't be changed after this, so it also contains the handlers of the interrupts. They are disabled until the
/// returned value is used to set up the controller.
pub fn init<C: InterruptController>() -> LoadedIdt<C> {
    static SEGMENTS: Mutex<Segments> = Mutex::new(Segments::new());
    static BACKUP_STACK: Mutex<BackupStack<BACKUP_STACK_SIZE>> = Mutex::new(BackupStack::new());

    /// The CPU changes these values until it's turned off, so the lock is never released.
    fn take<T>(value: &'static Mutex<T>) -> &'static mut T {
        MutexGuard::leak(
            value
                .try_lock()
                .expect("the fault handlers are already set up"),
        )
    }

    let backup_stack = take(&BACKUP_STACK);
    BACKUP_STACK_GUARD.call_once(|| backup_stack.guard_page());
    let backup_stack = take(&SEGMENTS)
        .load(backup_stack)
        .expect("the segments are already loaded");

    Idt::load::<C, Faults, Tick>(&IDT, backup_stack)
}

/// Checks that we can continue after a fault.
pub fn self_test() {
    breakpoint();
    kprintln!("Fault handlers ready!");
}
