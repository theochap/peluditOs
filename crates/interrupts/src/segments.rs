//! The global descriptor table (GDT) and the task state segment (TSS).
//!
//! The CPU still needs them in 64-bit mode: the GDT contains the code segment and the address of the TSS, and the TSS
//! contains the addresses of the backup stacks.

use core::{
    mem::offset_of,
    ops::Range,
    sync::atomic::{AtomicBool, Ordering},
};

use crate::{cpu, faults::Fault};

/// The number of backup stacks that [`Segments::load`] sets up.
pub(crate) const BACKUP_STACKS: usize = 1;

/// The stacks that the handler of the fault `F` can use.
pub trait StackFor<F: Fault> {
    /// The index of the backup stack, or 0 for the current stack.
    const IST: u8;
}

/// The handler uses the same stack as the code that caused the fault.
pub struct CurrentStack;

impl<F: Fault> StackFor<F> for CurrentStack {
    const IST: u8 = 0;
}

/// The proof that the backup stack `N` is ready. "IST" stands for interrupt stack table.
///
/// The CPU always starts from the top of a backup stack, even if it's already in use. This is only possible for the
/// handlers that don't return, because another fault would overwrite the state that they have to restore.
///
/// This can only be created by [`Segments::load`]:
/// ```compile_fail,E0423
/// use pelu_interrupts::Ist;
///
/// let backup_stack = Ist::<1>(());
/// ```
///
/// And it can't be used twice:
/// ```compile_fail,E0382
/// use pelu_interrupts::{Idt, InterruptController, InterruptHandler, Ist, faults::FaultHandlers};
///
/// static IDTS: [spin::Once<Idt>; 2] = [const { spin::Once::new() }; 2];
///
/// fn two_tables<C: InterruptController, F: FaultHandlers, T: InterruptHandler<C::Timer>>(backup_stack: Ist<1>) {
///     let _ = Idt::load::<C, F, T>(&IDTS[0], backup_stack);
///     let _ = Idt::load::<C, F, T>(&IDTS[1], backup_stack);
/// }
/// ```
pub struct Ist<const N: u8>(());

#[cfg(test)]
impl<const N: u8> Ist<N> {
    /// The tests can't load a TSS, and they don't load the tables that need this proof.
    pub(crate) const FAKE: Self = Self(());
}

impl<F: Fault<Output = !>, const N: u8> StackFor<F> for Ist<N> {
    const IST: u8 = {
        assert!(N >= 1 && N <= 7, "the TSS has 7 backup stacks");
        N
    };
}

const PAGE_SIZE: usize = 4096;

/// The memory of a backup stack, which contains whole pages:
/// ```compile_fail,E0080
/// let too_small = pelu_interrupts::BackupStack::<100>::new();
/// ```
///
/// There is another page before it, which is never used. The kernel should unmap it, see [`Self::guard_page`].
#[repr(C, align(4096))]
pub struct BackupStack<const SIZE: usize> {
    guard_page: [u8; PAGE_SIZE],
    stack: [u8; SIZE],
}

impl<const SIZE: usize> BackupStack<SIZE> {
    #[expect(clippy::new_without_default, reason = "this is only used in statics")]
    pub const fn new() -> Self {
        const {
            assert!(
                SIZE > 0 && SIZE.is_multiple_of(PAGE_SIZE),
                "a backup stack needs at least one page of 4KiB, and only whole pages"
            )
        };
        Self {
            guard_page: [0; PAGE_SIZE],
            stack: [0; SIZE],
        }
    }

    /// Returns the addresses of the page before the stack.
    ///
    /// Without it, an overflow of the stack would overwrite something else. If this page isn't mapped, it causes a
    /// fault instead.
    pub fn guard_page(&self) -> Range<usize> {
        let start = (&raw const self.guard_page).addr();
        start..start + PAGE_SIZE
    }
}

/// The task state segment, in the format used by the CPU.
#[repr(C, packed(4))]
pub(crate) struct Tss {
    reserved_0: u32,
    /// The stacks to use when leaving the user mode.
    rsp: [u64; 3],
    reserved_1: u64,
    /// The tops of the backup stacks. `Ist<1>` is the first one.
    pub(crate) ist: [u64; 7],
    reserved_2: u64,
    reserved_3: u16,
    /// The offset of the I/O permissions. There aren't any if this is the size of the TSS.
    io_map: u16,
}

const _: () = {
    assert!(size_of::<Tss>() == 104);
    assert!(offset_of!(Tss, rsp) == 0x04);
    assert!(offset_of!(Tss, ist) == 0x24);
    assert!(offset_of!(Tss, io_map) == 0x66);
};

/// The global descriptor table, in the format used by the CPU.
#[repr(C, align(8))]
pub(crate) struct Gdt {
    null: u64,
    code: u64,
    tss: [u64; 2],
}

/// The offsets of the segments in the GDT, which are used to select them.
pub(crate) const CODE_SELECTOR: u16 = offset_of!(Gdt, code) as u16;
pub(crate) const TSS_SELECTOR: u16 = offset_of!(Gdt, tss) as u16;

/// Present, 64-bit code segment. The CPU ignores its address and its size.
pub(crate) const CODE_DESCRIPTOR: u64 = 1 << 43 | 1 << 44 | 1 << 47 | 1 << 53;

/// Creates the entry of the GDT for a TSS.
pub(crate) const fn tss_descriptor(addr: u64) -> [u64; 2] {
    const PRESENT: u64 = 1 << 47;
    const AVAILABLE_TSS: u64 = 0x9 << 40;
    let limit = size_of::<Tss>() as u64 - 1;

    let addr_low = (addr & 0xff_ffff) << 16 | (addr >> 24 & 0xff) << 56;
    [PRESENT | AVAILABLE_TSS | addr_low | limit, addr >> 32]
}

/// The GDT and the TSS of a CPU.
pub struct Segments {
    pub(crate) gdt: Gdt,
    pub(crate) tss: Tss,
}

impl Segments {
    #[expect(clippy::new_without_default, reason = "this is only used in statics")]
    pub const fn new() -> Self {
        Self {
            gdt: Gdt {
                null: 0,
                code: CODE_DESCRIPTOR,
                tss: [0; 2],
            },
            tss: Tss {
                reserved_0: 0,
                rsp: [0; 3],
                reserved_1: 0,
                ist: [0; 7],
                reserved_2: 0,
                reserved_3: 0,
                io_map: size_of::<Tss>() as u16,
            },
        }
    }

    /// Starts using these tables, and returns the proof that the backup stack is ready.
    ///
    /// This returns `None` if it was already called, because there can only be one proof for each stack. We will need one
    /// for each CPU to support several of them.
    ///
    /// The stack can't be freed or used for something else:
    /// ```compile_fail,E0597
    /// use pelu_interrupts::{BackupStack, Segments};
    ///
    /// fn local_stack(segments: &'static mut Segments) {
    ///     let mut stack = BackupStack::<16384>::new();
    ///     segments.load(&mut stack);
    /// }
    /// ```
    #[must_use = "the backup stack isn't used without an IDT"]
    pub fn load<const SIZE: usize>(
        &'static mut self,
        backup_stack: &'static mut BackupStack<SIZE>,
    ) -> Option<Ist<1>> {
        static IS_LOADED: AtomicBool = AtomicBool::new(false);
        if IS_LOADED.swap(true, Ordering::Relaxed) {
            return None;
        }

        // The stacks grow down, so start from the end.
        let stack_top = (&raw mut *backup_stack).wrapping_add(1);
        self.set_backup_stack(stack_top.expose_provenance() as u64);
        cpu::load_segments(&mut self.gdt);
        Some(Ist(()))
    }

    /// Fills in the tables. The address of the TSS can't change after this.
    pub(crate) fn set_backup_stack(&mut self, stack_top: u64) {
        self.tss.ist[0] = stack_top;
        self.gdt.tss = tss_descriptor((&raw mut self.tss).expose_provenance() as u64);
    }
}
