//! What the drivers need from the kernel.

use core::fmt::Write;

use pelu_acpi::{AcpiTables, TableMemory};
use pelu_graphics::kprintln;
use pelu_interrupts::{Platform, Registers};
use pelu_multiboot::MultibootInfo;

use crate::memory;

/// Gives access to the ACPI tables in the physical memory.
struct FirmwareMemory;

impl TableMemory for FirmwareMemory {
    unsafe fn read(&mut self, phys_addr: usize, size: usize) -> Option<&'static [u8]> {
        // SAFETY: the caller guarantees that this is an ACPI table.
        unsafe { memory::map_firmware_table(phys_addr, size) }
    }
}

/// Maps the registers of the devices, and finds the ACPI tables.
pub struct KernelPlatform {
    /// This is `None` if the computer doesn't have any table.
    tables: Option<AcpiTables<FirmwareMemory>>,
}

impl KernelPlatform {
    /// The memory has to be initialized.
    pub fn new(info: MultibootInfo<'static>) -> Self {
        let tables = info.acpi_rsdp().and_then(|rsdp| {
            // SAFETY: the bootloader copied the root pointer from the firmware. The tables aren't in the memory that
            // the kernel uses, so nothing changes them.
            unsafe { AcpiTables::new(rsdp, FirmwareMemory) }
                .inspect_err(|error| kprintln!("{error}"))
                .ok()
        });
        Self { tables }
    }
}

impl Platform for KernelPlatform {
    unsafe fn map_registers(&mut self, phys_addr: usize) -> Option<Registers> {
        // SAFETY: guaranteed by the caller.
        unsafe { memory::map_registers(phys_addr) }
    }

    fn acpi_table(&mut self, signature: &[u8; 4]) -> Option<&'static [u8]> {
        self.tables.as_mut()?.find(signature)
    }
}
