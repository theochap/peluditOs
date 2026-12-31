use crate::Registers;

/// What the kernel gives to the drivers.
pub trait Platform {
    /// Maps the page of registers at a physical address. Returns `None` if this isn't possible, for example if there is
    /// normal memory at this address.
    ///
    /// # Safety
    /// These have to be the registers of a device that nothing else uses, and they have to follow the rules of
    /// [`Registers::new`].
    unsafe fn map_registers(&mut self, phys_addr: usize) -> Option<Registers>;

    /// Returns the ACPI table with this signature, including its header. Returns `None` if the computer doesn't have
    /// it.
    fn acpi_table(&mut self, signature: &[u8; 4]) -> Option<&'static [u8]>;
}
