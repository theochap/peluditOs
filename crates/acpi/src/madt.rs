//! The table that describes the interrupt controllers (the `MADT`).

use crate::{read_u16, read_u32, tables::HEADER_SIZE};

/// The position of the entries, after the address of the local APIC and the flags.
const ENTRIES_OFFSET: usize = HEADER_SIZE + 8;
/// The type and the size of each entry.
const ENTRY_HEADER_SIZE: usize = 2;

const IO_APIC: u8 = 1;
const INTERRUPT_OVERRIDE: u8 = 2;

/// An I/O APIC, to which the devices are connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoApicInfo {
    /// The physical address of its registers.
    pub phys_addr: usize,
    /// The number of its first input. All of the inputs of the computer have a different number.
    pub first_input: u32,
}

/// How one of the 16 original lines of the PC is connected to the I/O APICs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceLine {
    /// The number of the input.
    pub input: u32,
    /// Whether the line is at 0 when there is an interrupt.
    pub is_active_low: bool,
    /// Whether the line keeps its value until the interrupt is handled. Otherwise, only the change is important.
    pub is_level: bool,
}

/// The table that describes the interrupt controllers.
#[derive(Debug, Clone, Copy)]
pub struct Madt<'a>(&'a [u8]);

impl<'a> Madt<'a> {
    pub const SIGNATURE: &'static [u8; 4] = b"APIC";

    /// Returns `None` if this is another table. The table has to include its header.
    pub fn new(table: &'a [u8]) -> Option<Self> {
        (table.starts_with(Self::SIGNATURE) && table.len() >= ENTRIES_OFFSET).then_some(Self(table))
    }

    /// Iterates over the entries with this type, including their header.
    fn entries(&self, entry_type: u8) -> impl Iterator<Item = &'a [u8]> + use<'a> {
        let mut entries = &self.0[ENTRIES_OFFSET..];
        core::iter::from_fn(move || {
            let size = *entries.get(1)? as usize;
            if size < ENTRY_HEADER_SIZE {
                return None;
            }
            let (entry, next) = entries.split_at_checked(size)?;
            entries = next;
            Some(entry)
        })
        .filter(move |entry| entry[0] == entry_type)
    }

    pub fn io_apics(&self) -> impl Iterator<Item = IoApicInfo> + use<'a> {
        self.entries(IO_APIC).filter_map(|entry| {
            Some(IoApicInfo {
                phys_addr: read_u32(entry, 4)? as usize,
                first_input: read_u32(entry, 8)?,
            })
        })
    }

    /// Returns how a line is connected. The numbers of the lines are below 16.
    ///
    /// By default, each line is connected to the input with the same number. The table only contains the other ones.
    pub fn device_line(&self, line: u8) -> DeviceLine {
        /// The values of the flags. The other ones mean that the line works in the default way.
        const ACTIVE_LOW: u16 = 0b11;
        const LEVEL: u16 = 0b11;

        self.entries(INTERRUPT_OVERRIDE)
            .filter(|entry| entry.get(3) == Some(&line))
            .find_map(|entry| {
                let flags = read_u16(entry, 8)?;
                Some(DeviceLine {
                    input: read_u32(entry, 4)?,
                    is_active_low: flags & 0b11 == ACTIVE_LOW,
                    is_level: flags >> 2 & 0b11 == LEVEL,
                })
            })
            .unwrap_or(DeviceLine {
                input: line.into(),
                is_active_low: false,
                is_level: false,
            })
    }
}

#[cfg(test)]
mod tests {
    use std::vec::Vec;

    use super::*;

    /// The table that QEMU creates for a computer with 2 CPUs.
    const QEMU: &[u8] = include_bytes!("../testdata/qemu-madt.bin");

    /// Creates a table with these entries.
    fn table(entries: &[&[u8]]) -> Vec<u8> {
        [&QEMU[..ENTRIES_OFFSET], &entries.concat()].concat()
    }

    #[test]
    fn test_qemu() {
        let madt = Madt::new(QEMU).unwrap();
        let io_apic = IoApicInfo {
            phys_addr: 0xfec0_0000,
            first_input: 0,
        };
        assert!(madt.io_apics().eq([io_apic]));

        for line in 0..16 {
            let expected = DeviceLine {
                // The timer is connected to another input.
                input: if line == 0 { 2 } else { line.into() },
                is_active_low: false,
                is_level: [5, 9, 10, 11].contains(&line),
            };
            assert_eq!(madt.device_line(line), expected, "line {line}");
        }
    }

    #[test]
    fn test_device_line() {
        for (flags, is_active_low, is_level) in [
            (0b00_00, false, false),
            (0b01_01, false, false),
            (0b00_11, true, false),
            (0b11_00, false, true),
            (0b11_11, true, true),
            (0b01_11, true, false),
            // These values are reserved.
            (0b10_10, false, false),
        ] {
            let entry = [2, 10, 0, 9, 0x34, 0x12, 0, 0, flags, 0];
            let table = table(&[&entry]);
            let expected = DeviceLine {
                input: 0x1234,
                is_active_low,
                is_level,
            };
            assert_eq!(Madt::new(&table).unwrap().device_line(9), expected);
        }
    }

    #[test]
    fn test_io_apics() {
        let table = table(&[
            &[1, 12, 8, 0, 0, 0, 0xc0, 0xfe, 0, 0, 0, 0],
            // Another type of entry.
            &[0, 8, 0, 0, 1, 0, 0, 0],
            &[1, 12, 9, 0, 0, 0x10, 0xc0, 0xfe, 24, 0, 0, 0],
        ]);
        let expected = [(0xfec0_0000, 0), (0xfec0_1000, 24)];
        let io_apics = Madt::new(&table).unwrap().io_apics();
        assert!(
            io_apics
                .map(|info| (info.phys_addr, info.first_input))
                .eq(expected)
        );
    }

    /// Invalid tables shouldn't cause a panic or an infinite loop.
    #[test]
    fn test_invalid_tables() {
        assert!(Madt::new(b"").is_none());
        assert!(Madt::new(&QEMU[..ENTRIES_OFFSET - 1]).is_none());
        assert!(Madt::new(&[b"FACP", &QEMU[4..]].concat()).is_none());

        for size in ENTRIES_OFFSET..QEMU.len() {
            let madt = Madt::new(&QEMU[..size]).unwrap();
            assert!(madt.io_apics().count() <= 1);
            assert!((0..16).all(|line| madt.device_line(line).input < 16));
        }

        // This can't be read as another entry, after a first one of 1 byte.
        let io_apic = [1, 12, 0, 0, 0, 0, 0xc0, 0xfe, 0, 0, 0, 0];
        let invalid = table(&[&[9], &io_apic]);
        assert_eq!(invalid[ENTRIES_OFFSET + 1], 1);
        assert_eq!(Madt::new(&invalid).unwrap().io_apics().count(), 0);

        // Entries that are too small.
        for entry in [
            &[1, 0][..],
            &[1, 1],
            &[1, 2],
            &[1, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &[1],
        ] {
            let table = table(&[entry]);
            assert_eq!(Madt::new(&table).unwrap().io_apics().count(), 0);
        }
        let table = table(&[&[2, 9, 0, 1, 7, 0, 0, 0, 0]]);
        assert_eq!(Madt::new(&table).unwrap().device_line(1).input, 1);
    }
}
