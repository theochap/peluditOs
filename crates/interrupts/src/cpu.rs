//! The instructions that can't be written in Rust. Most of the unsafe code of the crate is here.
//!
//! The safe functions can't corrupt the memory, whatever their arguments are. At worst, the CPU resets.

use core::arch::{asm, naked_asm};

use crate::{
    frame::FaultFrame,
    idt::Idt,
    segments::{CODE_SELECTOR, Gdt, TSS_SELECTOR},
};

/// The address and the size of a table, in the format used by `lgdt` and `lidt`.
#[repr(C, packed)]
struct TablePointer {
    /// The offset of the last byte.
    limit: u16,
    addr: u64,
}

impl TablePointer {
    fn new<T>(table: *const T) -> Self {
        Self {
            limit: const { (size_of::<T>() - 1) as u16 },
            addr: table.expose_provenance() as u64,
        }
    }
}

/// Replaces the GDT, and uses its code segment and its TSS.
pub(crate) fn load_segments(gdt: &'static mut Gdt) {
    let pointer = TablePointer::new(&raw const *gdt);
    // SAFETY: the table is valid, and it's never freed or changed. All of the segment registers that depend on the
    // previous table are reloaded, except `fs` and `gs`, which we don't use. The data segments aren't used in 64-bit
    // mode, so they can be null.
    unsafe {
        asm!(
            "lgdt [{pointer}]",
            // The code segment can only be changed with a far jump or a far return.
            "push {code}",
            "lea {tmp}, [rip + 2f]",
            "push {tmp}",
            "retfq",
            "2:",
            "xor {tmp:e}, {tmp:e}",
            "mov ds, {tmp:x}",
            "mov es, {tmp:x}",
            "mov ss, {tmp:x}",
            "mov {tmp:x}, {tss}",
            "ltr {tmp:x}",
            pointer = in(reg) &pointer,
            code = const CODE_SELECTOR,
            tss = const TSS_SELECTOR,
            tmp = out(reg) _,
        )
    };
}

/// Replaces the IDT.
pub(crate) fn load_idt(idt: &'static Idt) {
    let pointer = TablePointer::new(&raw const *idt);
    // SAFETY: the table is never freed or changed. All of its entries contain valid stubs, because they can only be set
    // by the functions of `Idt`. The code segment and the backup stack are ready, because `Idt::load` needs the proof
    // returned by `Segments::load`.
    unsafe { asm!("lidt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags)) };
}

/// Returns the address of the last page fault.
pub(crate) fn page_fault_address() -> usize {
    let cr2;
    // SAFETY: this only reads a register.
    unsafe { asm!("mov {}, cr2", out(reg) cr2, options(nomem, nostack, preserves_flags)) };
    cr2
}

/// Causes a [`Breakpoint`](crate::faults::Breakpoint) fault.
pub fn breakpoint() {
    // SAFETY: the handler restores all of the registers.
    unsafe { asm!("int3") };
}

/// Disables the interrupts of the devices, and returns whether they were enabled.
///
/// The compiler can't move memory accesses across this.
#[cfg(not(test))]
pub(crate) fn disable_interrupts() -> bool {
    const INTERRUPT_FLAG: u64 = 1 << 9;
    let flags: u64;
    // SAFETY: this only changes the interrupt flag.
    unsafe { asm!("pushfq", "pop {}", "cli", out(reg) flags) };
    flags & INTERRUPT_FLAG != 0
}

/// Enables the interrupts of the devices. The compiler can't move memory accesses across this.
///
/// The CPU resets if there is an interrupt before the IDT is loaded.
#[cfg(not(test))]
pub(crate) fn enable_interrupts() {
    // SAFETY: the stubs restore all of the registers. They only use the stack below the current function, because the
    // kernel is compiled without the red zone.
    unsafe { asm!("sti") };
}

/// The tests can't change the interrupt flag, so they use this one.
#[cfg(test)]
pub(crate) static FAKE_INTERRUPT_FLAG: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn disable_interrupts() -> bool {
    FAKE_INTERRUPT_FLAG.swap(false, core::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn enable_interrupts() {
    FAKE_INTERRUPT_FLAG.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// Stops the CPU until the next interrupt.
pub fn wait_for_interrupt() {
    // SAFETY: the stubs restore all of the registers.
    unsafe { asm!("hlt") };
}

/// Stops the CPU forever.
pub fn halt() -> ! {
    // SAFETY: this doesn't access any memory. The non-maskable interrupts can't be disabled, so stop again after them.
    unsafe { asm!("cli", "2:", "hlt", "jmp 2b", options(noreturn)) }
}

/// What to run for a fault or for an interrupt. See [`stub`].
pub(crate) trait Stub {
    /// Whether the CPU pushes an error code.
    const HAS_ERROR_CODE: bool;

    extern "C" fn handle(frame: &FaultFrame);
}

/// The code that the CPU runs when there is a fault or an interrupt: it saves the registers, calls the handler and
/// restores them.
///
/// The CPU aligns the stack to 16 bytes before pushing `ss`, `rsp`, `rflags`, `cs`, `rip` and sometimes an error code.
/// The other registers are pushed in the reverse order of [`FaultFrame`].
///
/// # Safety
/// This can't be called, it can only be used in the entry of the IDT that `S` was made for.
#[unsafe(naked)]
pub(crate) unsafe extern "custom" fn stub<S: Stub>() {
    naked_asm!(
        // Always have an error code, to use the same frame for all of the faults.
        ".if {has_error_code} == 0",
        "push 0",
        ".endif",
        "push r15",
        "push r14",
        "push r13",
        "push r12",
        "push r11",
        "push r10",
        "push r9",
        "push r8",
        "push rbp",
        "push rdi",
        "push rsi",
        "push rdx",
        "push rcx",
        "push rbx",
        "push rax",
        // Rust expects this flag to be cleared. It's restored by `iretq`.
        "cld",
        "mov rdi, rsp",
        // We pushed 21 registers, so this aligns the stack to 16 bytes.
        "sub rsp, 8",
        "call {handle}",
        "add rsp, 8",
        "pop rax",
        "pop rbx",
        "pop rcx",
        "pop rdx",
        "pop rsi",
        "pop rdi",
        "pop rbp",
        "pop r8",
        "pop r9",
        "pop r10",
        "pop r11",
        "pop r12",
        "pop r13",
        "pop r14",
        "pop r15",
        // Remove the error code.
        "add rsp, 8",
        "iretq",
        has_error_code = const S::HAS_ERROR_CODE as u8,
        handle = sym S::handle,
    )
}
