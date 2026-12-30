# peluditOS

Just another x86 OS in Rust

## Requirements

- An x86-64 computer with a local APIC, which all of the recent ones have. The kernel stops with a message if it's
  missing.
- For older computers, implement `InterruptController` for another interrupt controller, and use it in `kmain`
  (`boot/src/main.rs`).
