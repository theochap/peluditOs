//! Access to the registers of a device, for the devices that map them in the physical memory.

use core::ptr::NonNull;

/// The position of a register of 32 bits in a page.
///
/// It has to be aligned, and inside of the page:
/// ```compile_fail,E0080
/// const REGISTER: pelu_interrupts::Register = pelu_interrupts::Register::new(0x1000);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Register(usize);

impl Register {
    /// Creates a register from its offset in bytes.
    pub const fn new(offset: usize) -> Self {
        assert!(
            offset < Registers::SIZE && offset.is_multiple_of(size_of::<u32>()),
            "the register isn't aligned, or it isn't in the page"
        );
        Self(offset / size_of::<u32>())
    }
}

/// A page of registers.
pub struct Registers(NonNull<[u32; Registers::SIZE / size_of::<u32>()]>);

// SAFETY: these are the registers of a device, which can be used from anywhere. The accesses are volatile, and they
// can't be split.
unsafe impl Send for Registers {}
unsafe impl Sync for Registers {}

impl Registers {
    pub const SIZE: usize = 4096;

    /// # Safety
    /// - A page of registers has to be mapped at this address, forever and without any cache.
    /// - Writing any value in these registers can't corrupt the memory. A device that can access the memory needs
    ///   another type, with stricter rules.
    pub unsafe fn new(ptr: NonNull<u8>) -> Self {
        Self(ptr.cast())
    }

    fn ptr(&self, register: Register) -> *mut u32 {
        self.0.cast::<u32>().as_ptr().wrapping_add(register.0)
    }

    pub fn read(&self, register: Register) -> u32 {
        // SAFETY: the page is mapped, and `Register::new` checks that the register is aligned and inside of it.
        unsafe { self.ptr(register).read_volatile() }
    }

    pub fn write(&self, register: Register, value: u32) {
        // SAFETY: same as above. The value can't corrupt the memory.
        unsafe { self.ptr(register).write_volatile(value) };
    }
}

/// Maps the registers that the drivers need. This is implemented by the kernel, because it manages the memory.
pub trait MapRegisters {
    /// Maps the page of registers at a physical address. Returns `None` if this isn't possible, for example if there is
    /// normal memory at this address.
    ///
    /// # Safety
    /// These have to be the registers of a device that nothing else uses, and they have to follow the rules of
    /// [`Registers::new`].
    unsafe fn map_registers(&mut self, phys_addr: usize) -> Option<Registers>;
}
