//! Parser for the multiboot2 information structure that the bootloader passes to the kernel.
//!
//! It starts with its total size (`u32`) and a reserved field (`u32`), followed by a list of tags aligned to 8 bytes.
//! Each tag starts with its type (`u32`) and its size (`u32`, without the padding).

#![cfg_attr(not(test), no_std)]

const HEADER_SIZE: usize = 8;
const TAG_HEADER_SIZE: usize = 8;
const TAG_ALIGN: usize = 8;

const TAG_TYPE_END: u32 = 0;
const TAG_TYPE_MEMORY_MAP: u32 = 6;
const TAG_TYPE_ACPI_OLD: u32 = 14;
const TAG_TYPE_ACPI_NEW: u32 = 15;

/// The size of the entry size and the entry version, at the start of the memory map tag.
const MEMORY_MAP_HEADER_SIZE: usize = 8;
/// The minimum size of an entry: base address (`u64`), length (`u64`) and type (`u32`).
const MEMORY_MAP_MIN_ENTRY_SIZE: usize = 20;
const MEMORY_TYPE_AVAILABLE: u32 = 1;

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let bytes = bytes.get(offset..)?.first_chunk()?;
    Some(u32::from_le_bytes(*bytes))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let bytes = bytes.get(offset..)?.first_chunk()?;
    Some(u64::from_le_bytes(*bytes))
}

/// A region of the physical memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryRegion {
    pub base_addr: u64,
    pub length: u64,
    /// Whether the memory is available for the kernel to use.
    pub usable: bool,
}

/// The multiboot2 information structure.
#[derive(Debug, Clone, Copy)]
pub struct MultibootInfo<'a>(&'a [u8]);

impl<'a> MultibootInfo<'a> {
    /// Returns `None` if the bytes are too short to contain the information structure.
    pub fn new(bytes: &'a [u8]) -> Option<Self> {
        let total_size = read_u32(bytes, 0)? as usize;
        if total_size < HEADER_SIZE {
            return None;
        }
        bytes.get(..total_size).map(Self)
    }

    /// Returns `None` if the information structure is bigger than `max_size`.
    ///
    /// # Safety
    /// `ptr` has to point to a multiboot2 information structure, which has to stay unmodified for `'a`. The memory
    /// has to be valid for `max_size` bytes, but the bytes after the structure are never read.
    pub unsafe fn from_ptr(ptr: *const u8, max_size: usize) -> Option<Self> {
        if max_size < HEADER_SIZE {
            return None;
        }
        // SAFETY: the memory contains at least the header.
        let total_size = unsafe { ptr.cast::<u32>().read_unaligned() } as usize;
        if total_size > max_size {
            return None;
        }
        // SAFETY: the memory is valid for `max_size` bytes, which is at least `total_size`.
        Self::new(unsafe { core::slice::from_raw_parts(ptr, total_size) })
    }

    pub fn as_bytes(&self) -> &'a [u8] {
        self.0
    }

    /// Iterates over the type and the content of the tags.
    fn tags(&self) -> impl Iterator<Item = (u32, &'a [u8])> + use<'a> {
        let bytes = self.0;
        let mut offset = HEADER_SIZE;

        core::iter::from_fn(move || {
            let tag_type = read_u32(bytes, offset)?;
            let size = read_u32(bytes, offset + 4)? as usize;
            if tag_type == TAG_TYPE_END {
                return None;
            }

            let content = bytes.get(offset + TAG_HEADER_SIZE..offset.checked_add(size)?)?;
            offset = (offset + size).next_multiple_of(TAG_ALIGN);
            Some((tag_type, content))
        })
    }

    /// Returns a copy of the root pointer of the ACPI tables (the RSDP), if the bootloader found one.
    ///
    /// The computers with a recent version of ACPI can have two of them. This returns the new one.
    pub fn acpi_rsdp(&self) -> Option<&'a [u8]> {
        let find = |tag_type| self.tags().find(|(other, _)| *other == tag_type);
        let (_, content) = find(TAG_TYPE_ACPI_NEW).or_else(|| find(TAG_TYPE_ACPI_OLD))?;
        Some(content)
    }

    /// Iterates over the regions of the memory map.
    ///
    /// Returns `None` if the bootloader didn't provide a valid memory map.
    pub fn memory_map(&self) -> Option<impl Iterator<Item = MemoryRegion> + Clone + use<'a>> {
        let (_, content) = self
            .tags()
            .find(|(tag_type, _)| *tag_type == TAG_TYPE_MEMORY_MAP)?;

        // The entries can get bigger in future versions, so we have to use the size from the tag.
        let entry_size = read_u32(content, 0)? as usize;
        if entry_size < MEMORY_MAP_MIN_ENTRY_SIZE {
            return None;
        }

        Some(
            content
                .get(MEMORY_MAP_HEADER_SIZE..)?
                .chunks_exact(entry_size)
                .filter_map(|entry| {
                    Some(MemoryRegion {
                        base_addr: read_u64(entry, 0)?,
                        length: read_u64(entry, 8)?,
                        usable: read_u32(entry, 16)? == MEMORY_TYPE_AVAILABLE,
                    })
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Limine 9.3.3 passes to the kernel in QEMU with 6GB of memory.
    const QEMU_6G: &[u8] = include_bytes!("../testdata/qemu-6g.bin");

    #[test]
    fn test_memory_map() {
        let regions: Vec<_> = MultibootInfo::new(QEMU_6G)
            .unwrap()
            .memory_map()
            .unwrap()
            .map(|region| (region.base_addr, region.length, region.usable))
            .collect();

        assert_eq!(
            regions,
            [
                (0x0, 0x9fc00, true),
                (0x9fc00, 0x400, false),
                (0xf0000, 0x10000, false),
                (0x100000, 0xbfee0000, true),
                (0xbffe0000, 0x20000, false),
                (0xfffc0000, 0x40000, false),
                (0x100000000, 0xc0000000, true),
                (0xfd00000000, 0x300000000, false),
            ]
        );
    }

    #[test]
    fn test_acpi_rsdp() {
        let info = MultibootInfo::new(QEMU_6G).unwrap();
        let rsdp = info.acpi_rsdp().unwrap();
        assert_eq!(rsdp.len(), 20);
        assert_eq!(rsdp[..8], *b"RSD PTR ");

        /// Creates the information structure from tags with a content of 8 bytes.
        fn info_with_tags(tags: &[(u32, [u8; 8])]) -> Vec<u8> {
            let size = HEADER_SIZE + (tags.len() + 1) * TAG_HEADER_SIZE + tags.len() * 8;
            let mut info = [size as u32, 0].map(u32::to_le_bytes).concat();
            for (tag_type, content) in tags {
                info.extend([*tag_type, 16].map(u32::to_le_bytes).concat());
                info.extend(content);
            }
            info.extend([TAG_TYPE_END, 8].map(u32::to_le_bytes).concat());
            info
        }

        // The new one is always used, whatever their order is.
        let old = (TAG_TYPE_ACPI_OLD, *b"old rsdp");
        let new = (TAG_TYPE_ACPI_NEW, *b"new rsdp");
        for (tags, expected) in [
            (vec![], None),
            (vec![old], Some(&old.1)),
            (vec![new], Some(&new.1)),
            (vec![old, new], Some(&new.1)),
            (vec![new, old], Some(&new.1)),
        ] {
            let info = info_with_tags(&tags);
            let rsdp = MultibootInfo::new(&info).unwrap().acpi_rsdp();
            assert_eq!(rsdp, expected.map(|rsdp| &rsdp[..]));
        }
    }

    #[test]
    fn test_from_ptr() {
        let from_ptr = |max_size| unsafe { MultibootInfo::from_ptr(QEMU_6G.as_ptr(), max_size) };

        for max_size in [QEMU_6G.len(), usize::MAX] {
            assert_eq!(from_ptr(max_size).unwrap().as_bytes(), QEMU_6G);
        }
        for max_size in [0, HEADER_SIZE - 1, HEADER_SIZE, QEMU_6G.len() - 1] {
            assert!(from_ptr(max_size).is_none());
        }
        // Nothing is read if there isn't enough memory for the header.
        assert!(unsafe { MultibootInfo::from_ptr(core::ptr::null(), 0) }.is_none());
    }

    #[test]
    fn test_no_memory_map() {
        // Only contains the end tag.
        let info = [16_u32, 0, TAG_TYPE_END, 8].map(u32::to_le_bytes);
        let info = MultibootInfo::new(info.as_flattened()).unwrap();
        assert!(info.memory_map().is_none());
    }

    /// Invalid information shouldn't cause a panic or an infinite loop.
    #[test]
    fn test_invalid_info() {
        assert!(MultibootInfo::new(&[]).is_none());
        assert!(MultibootInfo::new(&QEMU_6G[..QEMU_6G.len() - 1]).is_none());

        for size in 0..QEMU_6G.len() {
            let mut info = QEMU_6G[..size].to_vec();
            if size >= 4 {
                info[..4].copy_from_slice(&(size as u32).to_le_bytes());
            }
            if let Some(regions) = MultibootInfo::new(&info).and_then(|info| info.memory_map()) {
                assert!(regions.count() <= 8);
            }
        }

        // A tag with a size of 0
        let info = [16_u32, 0, TAG_TYPE_MEMORY_MAP, 0].map(u32::to_le_bytes);
        let info = MultibootInfo::new(info.as_flattened()).unwrap();
        assert!(info.memory_map().is_none());
    }
}
