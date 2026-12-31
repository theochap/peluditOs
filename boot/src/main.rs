#![no_std]
#![no_main]

extern crate alloc;

use alloc::{format, string::String};
use core::{
    fmt::{self, Write},
    sync::atomic::{AtomicBool, Ordering},
};

use pelu_apic::Apic;
use pelu_graphics::{VGA_STATE, clear_screen, kprint, kprintln};
use pelu_interrupts::{
    InterruptController, InterruptsDisabled, LoadedIdt, halt, wait_for_interrupt,
};
use pelu_keyboard::Layout;
use pelu_multiboot::MultibootInfo;

use crate::{keyboard::Keyboard, platform::KernelPlatform};

mod faults;
mod interrupts;
mod keyboard;
mod memory;
mod platform;
mod stack;

/// The entrypoint of the kernel, called by `boot/long-mode-entry.s`.
///
/// `multiboot_info` is the physical address of the multiboot2 information.
#[unsafe(no_mangle)]
pub extern "C" fn kmain(multiboot_info: usize) -> ! {
    // SAFETY: the address comes from the bootloader, and we only call this once.
    unsafe { boot::<Apic>(multiboot_info) }
}

/// Starts the kernel. The controller `C` sends the interrupts: use another one here to support other computers.
///
/// # Safety
/// Same as [`memory::init`].
unsafe fn boot<C: InterruptController>(multiboot_info: usize) -> ! {
    // The faults print a message, so the handlers can be set up before anything else.
    let idt = faults::init::<C>();

    // Clear the screen...
    clear_screen();

    kprintln!("Booted in long mode!");
    faults::self_test();

    // SAFETY: guaranteed by the caller.
    let info = unsafe { memory::init(multiboot_info) };

    stack::run(|| main(idt, info))
}

/// The rest of the kernel, which doesn't use the stack of the boot code.
fn main<C: InterruptController>(idt: LoadedIdt<C>, info: MultibootInfo<'static>) -> ! {
    memory::self_test();
    kprintln!("Physical memory allocator ready!");
    memory::heap_self_test();
    memory::paging_self_test();

    let mut interrupts = interrupts::init(idt, &mut KernelPlatform::new(info));
    interrupts::self_test();
    let mut keyboard = Keyboard::new(&mut interrupts, Layout::US)
        .inspect_err(|error| kprintln!("{error}"))
        .ok();

    let name = String::from("peluditOs");
    let message = format!("Hello from the heap of {name}! 6 * 7 = {}", 6 * 7);
    kprintln!("{message}");

    if keyboard.is_some() {
        kprintln!("Type something:");
    }
    loop {
        while let Some(char) = keyboard.as_mut().and_then(Keyboard::read_char) {
            kprint!("{char}");
        }
        // The next interrupt can be the one of the timer, if a key is pressed right before this.
        wait_for_interrupt();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    stop(format_args!("{info}"))
}

/// Prints a message and stops the kernel.
pub fn stop(message: fmt::Arguments) -> ! {
    static IS_STOPPING: AtomicBool = AtomicBool::new(false);

    // Don't run any handler while printing the message.
    let _disabled = InterruptsDisabled::new();

    // Don't try again if printing the message caused another error.
    if !IS_STOPPING.swap(true, Ordering::Relaxed) {
        // SAFETY: there is only one thread and it won't run anymore. The lock may be held if we stopped while printing.
        unsafe { VGA_STATE.force_unlock() };
        kprintln!("{message}");
    }

    halt()
}
