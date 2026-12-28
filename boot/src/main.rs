#![no_std]
#![no_main]

extern crate alloc;

use alloc::{format, string::String};
use core::fmt::Write;

use pelu_graphics::{VGA_STATE, clear_screen, kprintln};

mod memory;

/// The entrypoint of the kernel, called by `boot/long-mode-entry.s`.
///
/// `multiboot_info` is the physical address of the multiboot2 information.
#[unsafe(no_mangle)]
pub extern "C" fn kmain(multiboot_info: usize) -> ! {
    // Clear the screen...
    clear_screen();

    kprintln!("Booted in long mode!");

    // SAFETY: the address comes from the bootloader, and we only call this once.
    unsafe { memory::init(multiboot_info) };
    memory::self_test();
    kprintln!("Physical memory allocator ready!");
    memory::heap_self_test();
    memory::paging_self_test();

    let name = String::from("peluditOs");
    let message = format!("Hello from the heap of {name}! 6 * 7 = {}", 6 * 7);
    kprintln!("{message}");

    loop {}
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    // SAFETY: there is only one thread and it won't run anymore. The lock may be held if we panicked while printing.
    unsafe { VGA_STATE.force_unlock() };
    kprintln!("{info}");

    loop {}
}
