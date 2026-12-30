//! Parser for the ACPI tables, in which the firmware describes the hardware of the computer.
//!
//! The bootloader gives the address of the root table, which contains the addresses of the other ones. Each table has a
//! signature of 4 letters. Use [`AcpiTables`] to find them, and [`Madt`] to read the one about the interrupts.
//!
//! See the ACPI specification, "ACPI Software Programming Model".
#![no_std]
#![deny(unsafe_code)]

#[cfg(test)]
extern crate std;

mod madt;
mod tables;

pub use madt::{DeviceLine, IoApicInfo, Madt};
pub use tables::{AcpiError, AcpiTables, TableMemory};

/// Reads an integer from its little-endian bytes, which don't have to be aligned.
fn read<const SIZE: usize>(bytes: &[u8], offset: usize) -> Option<[u8; SIZE]> {
    bytes.get(offset..)?.first_chunk().copied()
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    read(bytes, offset).map(u16::from_le_bytes)
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    read(bytes, offset).map(u32::from_le_bytes)
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    read(bytes, offset).map(u64::from_le_bytes)
}
