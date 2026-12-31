# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

PeluditOS is an x86-64 operating system kernel written in Rust. The kernel uses a custom bootloader sequence that transitions from protected mode to long mode (64-bit) using multiboot2 protocol and Limine bootloader.

## Design Principles

PeluditOS insists on safety, and is meant to be open source so that other projects can reuse its components.

1. **Stable Rust only**: No nightly features or compiler flags, ever. Use the latest stable version, and check that a feature is stable before using it
2. **Catch bugs at compile time**: Use the types and the constant evaluation to find as many mistakes as possible, as early as possible. The mistakes that shouldn't compile need a `compile_fail` test
3. **Avoid unsafe code**: It's only allowed when it can't be avoided, or when safe code would be too slow. This should be extremely rare, and is usually for the data structures that need concurrent access
   - Isolate it in small modules, with a safe interface that can't be misused
   - Explain why it's valid in a `SAFETY` comment
   - Test it exhaustively
4. **Write libraries**: The components are in separate crates that don't depend on the kernel, in `crates/`. They have generic interfaces, so that it's easy to replace or extend some of them

## Build Commands

### Kernel Building
```bash
# Build the kernel binary for x86_64 target
cargo build --bin peluditOS_x86_64 --target x86_64-unknown-none --release

# Full rebuild and run in QEMU (using Justfile)
just restart-os

# Individual just commands:
just build-long      # Build kernel binary
just rebuild-iso     # Create bootable ISO image
just qemu-run        # Run in QEMU emulator
```

### Testing
```bash
# Run all tests (uses host target with std library available)
cargo test

# Run tests for a specific crate
cargo test -p pelu-alloc

# Run a specific test
cargo test test_allocate_memzone

# Run tests in a specific module
cargo test physical_alloc::
```

### Linting and Formatting
```bash
# Format code
cargo fmt

# Run clippy linter
cargo clippy --target x86_64-unknown-none

# For test code (uses host target)
cargo clippy --tests
```

## Architecture Overview

### Boot Process
1. **Multiboot2 Entry** (`boot/boot/main.s`): Initial entry point from bootloader
2. **Protected Mode Setup** (`boot/boot/multiboot.s`): Validates multiboot magic, sets up stack
3. **Long Mode Transition** (`boot/boot/compatibility-mode.s`, `boot/boot/paging.s`): 
   - Checks CPUID for long mode support
   - Sets up 4-level page tables (PML4, PDPT, PD, PT)
   - Loads GDT with 64-bit segments
   - Enables PAE and long mode via control registers
4. **Higher Half** (`boot/boot/long-mode-entry.s`): Jumps to `KERNEL_VMA` (`0xffffffff80000000`), where the first GiB of physical memory is mapped, and removes the identity mapping
5. **Kernel Entry** (`boot/src/main.rs:kmain`): Rust kernel main function
   - `kmain` calls `boot::<Apic>`. This generic is the only place that chooses the interrupt controller
6. **Fault Handlers** (`boot/src/faults.rs`): Loads the tables of `crates/interrupts`. This is done first, because a fault resets the computer without them. The IDT can't be changed afterwards, so it already contains the handlers of the interrupts
7. **Memory** (`boot/src/memory.rs`): Maps the physical memory in the direct map, and gives the multiboot2 memory map (parsed by `crates/multiboot`) to the buddy allocator
   - The kernel is loaded at 2MB, and followed by a copy of the multiboot2 information and the first page tables. The buddy allocator reserves as many 2MB zones as needed for them. They have to fit in the first GiB
   - `protect_kernel` splits the 2MB pages of the kernel, to only allow what each part needs: the code is read-only, the constants and the IDT are read-only and can't be executed, and the rest can't be executed. This also applies to the direct map. The parts are defined in `link.ld`
   - The only memory allocated before the buddy allocator is ready is for these page tables, by `BootstrapFrames`. The state of the zones is at the end of the biggest region
8. **Kernel Stack** (`boot/src/stack.rs`): Continues with `main`, on a stack followed by a page that is never mapped. An overflow causes a double fault, which is handled on the backup stack
9. **Interrupts** (`boot/src/interrupts.rs`): `Interrupts::new` sets up the controller and enables the interrupts, then the timer is started
   - `boot/src/platform.rs` gives the drivers what they need: it maps their registers, and finds the ACPI tables from the multiboot2 information
10. **Keyboard** (`boot/src/keyboard.rs`): Prints the characters that are typed. The handler of the interrupt only stores the bytes, and `main` converts them

### Memory Management Architecture

The allocator system (`crates/allocators`) implements a hierarchical memory management design:

The kernel uses the types of the `alloc` crate (`Box`, `Vec`, `BTreeMap`...), not its own data structures. They can be used after `memory::init`, because `memory.rs` registers `Heap` as the global allocator. When running out of memory has to be handled, use `Vec::try_reserve`: most of the other types panic.

#### Heap
- **Heap** (`heap.rs`): General purpose heap on top of the buddy allocator, for sizes that are only known at runtime. Uses free lists of blocks for the sizes up to 2KB
- **FreeList** (`structs/free_list.rs`): Intrusive list of freed blocks. The links are inside of the blocks, so it doesn't need to allocate memory

#### Physical Memory Management
- **Buddy Allocator** (`physical_alloc/buddy.rs`): Manages physical page allocation using buddy system algorithm. It never accesses the memory it manages
- **MemZone** (`physical_alloc/memzone.rs`): Hierarchical memory zones from 4KB to 2MB
  - Uses recursive type system: MemZone4K -> MemZone8K -> ... -> MemZone2M
  - Each zone can be split into two smaller zones or consolidated
  - Both sides are stored inside of the zone, so splitting doesn't allocate memory. The smallest zones contain 64 cells and use one bit for each (`MemCells64`), so a 2MB zone takes 96 bytes
- **Frame** (`physical_alloc/frame.rs`): Owned physical memory returned by `BuddyAllocator::alloc`. It has to be given back to `free`, so double frees and wrong sizes don't compile
- **FrameAllocator** (`physical_alloc/frame.rs`): Interface of the allocators of physical memory, for a given size. The page tables only need 4KB pages
- **MemoryMapEntry** (`physical_alloc/memmap.rs`): A region of the physical memory. `BuddyAllocator::new` takes an iterator of them, and the memory to use for the state of the zones

#### Page Tables (`address_translator`)
- **VirtualMemTable** / **VirtualMemCell** (`virtual_mem_table.rs`): Recursive page tables, in the format used by the CPU. The `X86P4` to `X86P1` types are in `x86_types.rs`
- **AddressSpace** (`mod.rs`): Maps and unmaps 4KB (`MemCell`) and 2MB (`MemZone512`) frames, and splits the large pages (`split_unowned`). The kernel uses it through `memory::map` and `memory::unmap`, in `memory::VIRTUAL_MEMORY`

### Fault Handling (`crates/interrupts`)

- **Faults** (`faults.rs`): Each fault is a type that implements `Fault`. The `faults!` table is the only place that describes them: vector, what the handler receives, if it can return, and which stack it uses
- **Handler** / **DefaultHandler** (`idt.rs`): One type handles all of the faults, with an implementation for each of them. The ones that don't need anything special use the default handler, and are listed with `use_default_handler!`. A forgotten fault doesn't compile
- **Idt** (`idt.rs`): `Idt::load` sets the handlers of all the faults and interrupts at once, stores the table in a `Once`, and gives its address to the CPU
- **Segments** (`segments.rs`): The GDT and the TSS. Loading them returns an `Ist`, the proof that the backup stack is ready
- **BackupStack** (`segments.rs`): Its first page is never used. The kernel unmaps it, so that an overflow causes a fault
- **cpu.rs**: The assembly code, and most of the unsafe code of the crate
- The handlers of the kernel are in `boot/src/faults.rs`. They can't wait for a lock, because the code that caused the fault may be holding it

### Interrupts (`crates/interrupts`, `crates/apic`, `crates/acpi`)

- **InterruptController** (`interrupts/src/controller.rs`): Interface of the drivers that send the interrupts to the CPU. It's chosen at compile time, so there isn't any `dyn` or check at runtime. To support other hardware, implement it in another crate and change the type in `kmain`
- **Interrupts** (`interrupts/src/controller.rs`): Contains the controller and its timer. `Interrupts::new` needs a `LoadedIdt`, the proof that the IDT has the handlers for this controller
- **Interrupt** / **InterruptHandler** (`interrupts/src/controller.rs`): An interrupt has a vector, and knows how to tell the controller that it was handled. This is done after the handler, which doesn't have to do it
- **Line** (`interrupts/src/controller.rs`): One of the 16 lines that the devices are connected to, for example 1 for the keyboard. `Interrupts::enable(line, handler)` is the only way to receive its interrupts, so a line can't be enabled without a handler
- **InterruptMutex** (`interrupts/src/lock.rs`): Disables the interrupts while it's locked. Use it for everything that a handler can also access (the screen and the memory do): with another type of lock, the handler could wait forever
- **Registers** (`interrupts/src/registers.rs`): Safe access to the registers of a device. The kernel maps them for the drivers, which use the `Platform` trait
- **Apic** (`apic/src/controller.rs`): Contains the local APIC with its timer (`local.rs`), and the I/O APIC that the devices are connected to (`io.rs`). `LocalRegisters` (`registers.rs`) hides how the registers of the local APIC are accessed: in the memory, or with registers of the CPU if the firmware turned on the x2APIC mode. The speed of the timer is reported by some CPUs (`crystal.rs`), and measured with the PIT otherwise (`pit.rs`). The old controller is turned off (`pic.rs`)
- **AcpiTables** / **Madt** (`acpi/src/`): Finds the ACPI tables, and reads the one about the interrupts. A line isn't always connected to the input with the same number: the timer is usually on the input 2
- The vectors 32 to 47 are for the lines, and 48 is the timer. 231, 239 and 255 are for the interrupts that the controllers send by mistake. The other vectors from 32 are ignored and counted: the firmware may have left some interrupts waiting

### Keyboard (`crates/keyboard`)

- **init** / **read_scancode** (`controller.rs`): The PS/2 controller. The next interrupt is only sent when there is nothing left to read
- **Decoder** (`decoder.rs`): Converts the bytes into characters, with the `Layout` that it receives
- **Layout** (`layout.rs`): The characters of the 4 rows of keys, without any other key, with shift and with AltGr. The number of keys is checked at compile time. The kernel chooses it in `main`: `Layout::US` or `Layout::FRENCH`
- **accent.rs**: The accents that are typed before their letter, like `^` then `e`. The layouts use the combining characters of Unicode for them

### Testing Strategy
The allocator crate uses conditional compilation for testing:
- Production code: `#![cfg_attr(not(test), no_std)]` - compiles as no_std for kernel
- Test code: When `cargo test` runs, std library is available for using Vec, HashMap, etc. to mock physical memory

The mistakes that shouldn't compile are tested with `compile_fail` doc tests. The tests of the interrupts crate also run the assembly code of the handlers, in user mode. Most of the other instructions of the drivers aren't allowed in user mode, so the tests replace them (`fake_cpu.rs` in `apic` and `keyboard`).

## Key Design Patterns

1. **No-std Kernel Code**: All kernel code must work without standard library
2. **Static Lifetime References**: The memory that the kernel never frees is a `&'static mut T`, such as the state of the zones of the buddy allocator
3. **Error Handling**: Uses Result types with custom error enums (no panics in production)
4. **Assembly Integration**: Boot code written in AT&T syntax assembly, linked with Rust via build.rs

## Development Notes

- Target triple: `x86_64-unknown-none` (bare metal, no OS)
- Bootloader: Limine with multiboot2 protocol
- Image format: ISO with both BIOS and UEFI support
- Virtual memory, with 4-level paging. The size of the first two ranges is `MAX_PHYSICAL_MEMORY` (in `boot/src/memory.rs`), these are the addresses for 256GB:
  - `0xffffff0000000000` (`DIRECT_MAP`): the usable physical memory, up to `MAX_PHYSICAL_MEMORY`, the registers of the devices (without cache), and the ACPI tables (read-only). Use `memory::phys_to_virt` to access a physical address
  - `0xffffff4000000000` (`VIRTUAL_MEMORY`): pages mapped with `memory::map`. The last 64KB are the stack of the kernel, after its guard page
  - `0xffffffff80000000` (`KERNEL_VMA`): the VGA buffer, the kernel and the copy of the multiboot2 information. Nothing is writable and executable