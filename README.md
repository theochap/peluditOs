# peluditOS

Just another x86 OS in Rust

## Requirements

- An x86-64 computer with a local APIC and an I/O APIC, which all of the recent ones have. The kernel stops with a
  message if they are missing.
- A PS/2 keyboard, or a computer that emulates one. The kernel also starts without a keyboard.
- For older computers, implement `InterruptController` for another interrupt controller, and use it in `kmain`
  (`boot/src/main.rs`).
