//! Finds the tables in the physical memory.

use core::fmt;

use crate::{read_u32, read_u64};

/// The size of the header of the tables: signature, size, revision, checksum and information about the manufacturer.
pub(crate) const HEADER_SIZE: usize = 36;

/// The biggest tables take a few hundred KiB, so a bigger size is a mistake.
const MAX_TABLE_SIZE: usize = 16 << 20;

/// The size of the first version of the root pointer, and of the next ones.
const OLD_RSDP_SIZE: usize = 20;
const NEW_RSDP_SIZE: usize = 36;

/// Gives access to the tables. This is implemented by the kernel, because it manages the memory.
#[expect(unsafe_code)]
pub trait TableMemory {
    /// Returns the bytes at a physical address, or `None` if the kernel can't access them.
    ///
    /// # Safety
    /// This has to be a part of an ACPI table, so that nothing changes it.
    unsafe fn read(&mut self, phys_addr: usize, size: usize) -> Option<&'static [u8]>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpiError {
    /// The root pointer isn't valid.
    InvalidRootPointer,
    /// The root table, at this physical address, isn't valid or can't be accessed.
    InvalidRootTable(usize),
}

impl fmt::Display for AcpiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRootPointer => write!(f, "the ACPI root pointer is invalid"),
            Self::InvalidRootTable(phys_addr) => {
                write!(f, "the ACPI root table at {phys_addr:#x} is invalid")
            }
        }
    }
}

/// The bytes of a structure always add up to 0.
fn is_checksum_valid(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .fold(0, |sum: u8, byte| sum.wrapping_add(*byte))
        == 0
}

/// The size of the addresses in the root table.
#[derive(Clone, Copy)]
enum AddressSize {
    /// The first version of the root table (`RSDT`).
    Bits32,
    /// The next ones (`XSDT`).
    Bits64,
}

/// The ACPI tables of the computer.
pub struct AcpiTables<M> {
    memory: M,
    /// The physical addresses of the other tables.
    root: &'static [u8],
    address_size: AddressSize,
}

impl<M: TableMemory> AcpiTables<M> {
    /// Finds the root table from the root pointer (the `RSDP`).
    ///
    /// # Safety
    /// The root pointer has to come from the firmware, and the tables can't be overwritten.
    #[expect(unsafe_code)]
    pub unsafe fn new(rsdp: &[u8], mut memory: M) -> Result<Self, AcpiError> {
        let (address, signature, address_size) =
            root_table_address(rsdp).ok_or(AcpiError::InvalidRootPointer)?;

        // SAFETY: the caller guarantees that this address is valid.
        let table = usize::try_from(address)
            .ok()
            .and_then(|address| unsafe { read_table(&mut memory, address, signature) })
            .ok_or(AcpiError::InvalidRootTable(address as usize))?;
        Ok(Self {
            memory,
            root: &table[HEADER_SIZE..],
            address_size,
        })
    }

    /// The physical addresses of the tables.
    fn addresses(&self) -> impl Iterator<Item = u64> + use<M> {
        let (root, address_size) = (self.root, self.address_size);
        let entry_size = match address_size {
            AddressSize::Bits32 => size_of::<u32>(),
            AddressSize::Bits64 => size_of::<u64>(),
        };
        root.chunks_exact(entry_size)
            .filter_map(move |entry| match address_size {
                AddressSize::Bits32 => read_u32(entry, 0).map(u64::from),
                AddressSize::Bits64 => read_u64(entry, 0),
            })
    }

    /// Returns the first valid table with this signature, including its header.
    #[expect(unsafe_code)]
    pub fn find(&mut self, signature: &[u8; 4]) -> Option<&'static [u8]> {
        self.addresses().find_map(|address| {
            // SAFETY: the address comes from the root table, so there is a table there.
            unsafe { read_table(&mut self.memory, address.try_into().ok()?, signature) }
        })
    }
}

/// Reads the root pointer. Returns the address of the root table, its signature, and the size of its addresses.
fn root_table_address(rsdp: &[u8]) -> Option<(u64, &'static [u8; 4], AddressSize)> {
    let old = rsdp.get(..OLD_RSDP_SIZE)?;
    if !old.starts_with(b"RSD PTR ") || !is_checksum_valid(old) {
        return None;
    }

    // The new version has another address and another checksum, at the end of the old one.
    let revision = old[15];
    if revision >= 2
        && let Some(new) = rsdp.get(..NEW_RSDP_SIZE)
        && is_checksum_valid(new)
        && let Some(address @ 1..) = read_u64(new, 24)
    {
        return Some((address, b"XSDT", AddressSize::Bits64));
    }
    let address = read_u32(old, 16)?;
    Some((address.into(), b"RSDT", AddressSize::Bits32))
}

/// Returns the table at a physical address, including its header. Returns `None` if it has another signature, or if it
/// isn't valid.
///
/// # Safety
/// There has to be a table at this address.
#[expect(unsafe_code)]
unsafe fn read_table(
    memory: &mut impl TableMemory,
    phys_addr: usize,
    signature: &[u8; 4],
) -> Option<&'static [u8]> {
    // SAFETY: all of the tables have a header.
    let header = unsafe { memory.read(phys_addr, HEADER_SIZE) }?;
    if !header.starts_with(signature) {
        return None;
    }

    let size = read_u32(header, 4)? as usize;
    if !(HEADER_SIZE..=MAX_TABLE_SIZE).contains(&size) {
        return None;
    }
    // SAFETY: this is the size of the table.
    let table = unsafe { memory.read(phys_addr, size) }?;
    is_checksum_valid(table).then_some(table)
}

#[cfg(test)]
#[expect(unsafe_code)]
mod tests {
    use std::{boxed::Box, vec, vec::Vec};

    use super::*;

    /// Fake physical memory, which contains tables at some addresses.
    struct FakeMemory(Vec<(usize, &'static [u8])>);

    impl TableMemory for FakeMemory {
        unsafe fn read(&mut self, phys_addr: usize, size: usize) -> Option<&'static [u8]> {
            let (_, bytes) = self.0.iter().find(|(addr, _)| *addr == phys_addr)?;
            bytes.get(..size)
        }
    }

    /// Changes a byte to make the checksum valid.
    fn set_checksum(bytes: &mut [u8], offset: usize) {
        bytes[offset] = 0;
        let sum = bytes
            .iter()
            .fold(0, |sum: u8, byte| sum.wrapping_add(*byte));
        bytes[offset] = sum.wrapping_neg();
    }

    fn table(signature: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut table = signature.to_vec();
        table.extend((HEADER_SIZE as u32 + content.len() as u32).to_le_bytes());
        table.resize(HEADER_SIZE, 0x5a);
        table.extend(content);
        set_checksum(&mut table, 9);
        table
    }

    fn leak(bytes: Vec<u8>) -> &'static [u8] {
        Box::leak(bytes.into_boxed_slice())
    }

    fn old_rsdp(rsdt: u32) -> Vec<u8> {
        let mut rsdp = b"RSD PTR \0PELUDO\0".to_vec();
        rsdp.extend(rsdt.to_le_bytes());
        set_checksum(&mut rsdp, 8);
        rsdp
    }

    fn new_rsdp(rsdt: u32, xsdt: u64) -> Vec<u8> {
        let mut rsdp = old_rsdp(rsdt);
        rsdp[15] = 2;
        set_checksum(&mut rsdp, 8);
        rsdp.extend((NEW_RSDP_SIZE as u32).to_le_bytes());
        rsdp.extend(xsdt.to_le_bytes());
        rsdp.extend([0; 4]);
        set_checksum(&mut rsdp, 32);
        rsdp
    }

    /// Two root tables: the old one only contains the tables `AAAA` and `BBBB`, and the new one `CCCC` and `BBBB`.
    fn memory() -> FakeMemory {
        let old = [0x3000_u32, 0x4000].map(u32::to_le_bytes);
        let new = [0x12_0000_5000_u64, 0x4000].map(u64::to_le_bytes);
        FakeMemory(vec![
            (0x1000, leak(table(b"RSDT", old.as_flattened()))),
            (0x2000, leak(table(b"XSDT", new.as_flattened()))),
            (0x3000, leak(table(b"AAAA", b"first"))),
            (0x4000, leak(table(b"BBBB", b""))),
            (0x12_0000_5000, leak(table(b"CCCC", b"above 4GiB"))),
        ])
    }

    fn new_tables(rsdp: &[u8], memory: FakeMemory) -> Result<AcpiTables<FakeMemory>, AcpiError> {
        unsafe { AcpiTables::new(rsdp, memory) }
    }

    /// The content of the tables `AAAA`, `BBBB` and `CCCC`.
    fn contents(mut tables: AcpiTables<FakeMemory>) -> [Option<&'static [u8]>; 3] {
        [b"AAAA", b"BBBB", b"CCCC"].map(|name| Some(&tables.find(name)?[HEADER_SIZE..]))
    }

    #[test]
    fn test_find() {
        let old = new_tables(&old_rsdp(0x1000), memory()).unwrap();
        assert_eq!(contents(old), [Some(&b"first"[..]), Some(b""), None]);
        let new = new_tables(&new_rsdp(0x1000, 0x2000), memory()).unwrap();
        assert_eq!(contents(new), [None, Some(&b""[..]), Some(b"above 4GiB")]);

        // The old one is used if the new one isn't there.
        for rsdp in [
            new_rsdp(0x1000, 0),
            new_rsdp(0x1000, 0x2000)[..20].to_vec(),
            {
                let mut rsdp = new_rsdp(0x1000, 0x2000);
                rsdp[35] += 1;
                rsdp
            },
        ] {
            let tables = new_tables(&rsdp, memory()).unwrap();
            assert_eq!(contents(tables), [Some(&b"first"[..]), Some(b""), None]);
        }
        // The first version doesn't have the address of the new root table.
        let mut rsdp = old_rsdp(0x1000);
        rsdp.extend(&new_rsdp(0x1000, 0x2000)[20..]);
        set_checksum(&mut rsdp, 32);
        let tables = new_tables(&rsdp, memory()).unwrap();
        assert_eq!(contents(tables), [Some(&b"first"[..]), Some(b""), None]);
    }

    #[test]
    fn test_invalid_root() {
        let error = |rsdp: &[u8]| new_tables(rsdp, memory()).err().unwrap();
        for rsdp in [
            vec![],
            old_rsdp(0x1000)[..19].to_vec(),
            [&b"X"[..], &old_rsdp(0x1000)[1..]].concat(),
            {
                let mut rsdp = old_rsdp(0x1000);
                rsdp[12] += 1;
                rsdp
            },
            {
                let mut rsdp = old_rsdp(0x1000);
                rsdp[7] = b'_';
                set_checksum(&mut rsdp, 8);
                rsdp
            },
        ] {
            assert_eq!(error(&rsdp), AcpiError::InvalidRootPointer);
        }

        // There is nothing at this address, or it's another table.
        for addr in [0x9000, 0x2000, 0x3000] {
            let expected = AcpiError::InvalidRootTable(addr as usize);
            assert_eq!(error(&old_rsdp(addr)), expected);
        }
        let expected = AcpiError::InvalidRootTable(0x1000);
        assert_eq!(error(&new_rsdp(0x2000, 0x1000)), expected);
    }

    #[test]
    fn test_invalid_tables() {
        let mut wrong_checksum = table(b"AAAA", b"first");
        *wrong_checksum.last_mut().unwrap() += 1;
        let with_size = |size: u32| {
            let mut table = table(b"AAAA", b"first");
            table[4..8].copy_from_slice(&size.to_le_bytes());
            set_checksum(&mut table, 9);
            table
        };
        // The rest of the tables can still be used.
        for invalid in [
            wrong_checksum,
            with_size(HEADER_SIZE as u32 - 1),
            with_size(0),
            with_size(1000),
            with_size(u32::MAX),
        ] {
            let mut memory = memory();
            memory.0[2].1 = leak(invalid);
            let tables = new_tables(&old_rsdp(0x1000), memory).unwrap();
            assert_eq!(contents(tables), [None, Some(&b""[..]), None]);
        }

        // A size that isn't a multiple of the size of an address.
        let mut memory = memory();
        memory.0[0].1 = leak(table(b"RSDT", &[0, 0x30, 0, 0, 0, 0x40]));
        let tables = new_tables(&old_rsdp(0x1000), memory).unwrap();
        assert_eq!(contents(tables), [Some(&b"first"[..]), None, None]);
    }
}
