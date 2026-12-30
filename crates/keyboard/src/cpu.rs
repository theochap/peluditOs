//! The instructions that can't be written in Rust. The tests use `fake_cpu.rs` instead, because they aren't allowed in
//! user mode.

use core::arch::asm;

use crate::controller::Port;

pub(crate) fn read_port(port: Port) -> u8 {
    let value;
    // SAFETY: the keyboard controller can't access the memory.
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
    // SAFETY: same as above. `controller.rs` never sends the command that resets the computer.
    unsafe {
        asm!(
            "out dx, al",
            in("dx") port as u16,
            in("al") value,
            options(nostack, preserves_flags),
        )
    };
}
