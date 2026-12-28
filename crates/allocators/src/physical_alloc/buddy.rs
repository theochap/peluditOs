use core::ptr;

use crate::{
    kmalloc::{Error, KMalloc},
    kstack::KStack,
    physical_alloc::{
        memmap::{MemoryMap, MemoryMapEntry, MemoryMapKind},
        memzone::{
            AllocError, DEFAULT_MEM_CELL_SIZE, ErrorTypeExt, FreeError, MemCell, MemZone,
            MemZone512, MemZoneExt,
        },
    },
};

#[derive(Debug, PartialEq, Eq)]
pub struct BuddyAllocatorPage<const SIZE: usize = DEFAULT_MEM_CELL_SIZE> {
    pub(crate) zone: MemZone512<SIZE>,
    pub(crate) start_addr: usize,
}

impl<const SIZE: usize> BuddyAllocatorPage<SIZE> {
    pub const fn end_addr(&self) -> usize {
        self.start_addr + MemZone512::<SIZE>::SIZE
    }
}

pub struct BuddyAllocator<const SIZE: usize = DEFAULT_MEM_CELL_SIZE> {
    pub(crate) pages: KStack<BuddyAllocatorPage<SIZE>>,
    pub(super) memmap: MemoryMap,
    pub(super) memmap_cursor: usize,
}

#[derive(Debug, PartialEq, Eq)]

pub enum BuddyAllocatorError {
    OutOfPhysicalMemoryPages,
    AllocationFailed(AllocError),
    OffsetInvalid,
    FreeError(FreeError),
    MallocError(Error),
}

impl<const SIZE: usize> BuddyAllocator<SIZE> {
    const PAGE_SIZE: usize = MemZone512::<SIZE>::SIZE;

    /// The amount of memory that the bootstrap allocator needs to have before an allocation or a free.
    ///
    /// Splitting a 2MB zone down to a single cell takes 400 bytes, and adding a new zone takes 40 bytes.
    /// We may have to do it twice before getting more memory: once for the caller, once in
    /// [`Self::refill_bootstrap_allocator`].
    pub(crate) const BOOTSTRAP_RESERVE: usize = 1024;

    pub fn new(kbox_maker: &mut KMalloc, memmap: MemoryMap) -> Result<Self, Error> {
        let Some(memmap_head) = memmap.head() else {
            return Err(Error::OutOfMemory);
        };
        let start_addr = Self::first_zone(memmap_head);

        // Create the first page.
        Ok(Self {
            pages: KStack::new(
                kbox_maker,
                // We allocate the first 2MB page with a full zone. We assume that the bootstrap allocator
                // is in that page, and that it doesn't need more than that...
                BuddyAllocatorPage {
                    zone: MemZone::Full,
                    start_addr,
                },
            )?,
            memmap,
            // We have allocated the first 2MB page so the cursor is at the next 2MB page.
            memmap_cursor: Self::PAGE_SIZE,
        })
    }

    /// Returns the physical address of the first zone of a memory region.
    ///
    /// The zones have to be aligned to their size, so we skip the memory before the first 2MB boundary.
    /// We also never use the first 2MB of memory, which contain the BIOS data and the VGA buffer.
    fn first_zone(region: &MemoryMapEntry) -> usize {
        region
            .base_addr
            .max(Self::PAGE_SIZE)
            .next_multiple_of(Self::PAGE_SIZE)
    }

    fn try_allocate_new_zone(
        &mut self,
        kbox_maker: &mut KMalloc,
    ) -> Result<(), BuddyAllocatorError> {
        // The head of the memory map is the physical memory zone we're currently allocating from.
        let start_addr = loop {
            let Some(memmap_head) = self.memmap.head() else {
                return Err(BuddyAllocatorError::OutOfPhysicalMemoryPages);
            };

            let start_addr = Self::first_zone(memmap_head) + self.memmap_cursor;

            // Check if we have physical memory available.
            if memmap_head.kind == MemoryMapKind::Usable
                && start_addr + Self::PAGE_SIZE <= memmap_head.base_addr + memmap_head.length
            {
                break start_addr;
            }

            // We have no more physical memory available in the current physical memory zone.
            // Discard it and move on to the start of the next one.
            self.memmap.pop(kbox_maker);
            self.memmap_cursor = 0;
        };

        // We have found a usable physical memory zone.
        // We need to add it to the buddy allocator.
        self.pages
            .push(
                kbox_maker,
                BuddyAllocatorPage {
                    zone: MemZone::Free,
                    start_addr,
                },
            )
            .map_err(BuddyAllocatorError::MallocError)?;

        self.memmap_cursor += Self::PAGE_SIZE;

        Ok(())
    }

    /// Gives some physical memory to the bootstrap allocator if it's running out of memory.
    ///
    /// This has to be called before [`Self::alloc`] and [`Self::free`], which both need memory to split
    /// the zones. If there isn't any physical memory left they can still succeed, so this isn't an error.
    ///
    /// `phys_to_virt` returns the address at which a physical address can be accessed.
    pub fn refill_bootstrap_allocator(
        &mut self,
        kbox_maker: &mut KMalloc,
        phys_to_virt: impl Fn(usize) -> *mut u8,
    ) {
        if kbox_maker.remaining() >= Self::BOOTSTRAP_RESERVE {
            return;
        }

        // If there are no free zones left, use a single page. The bootstrap allocator never gives its memory
        // back, so the zone that contains the page can't be merged anymore. That's why we try to use a full
        // zone first.
        let (phys_addr, size) = if let Ok(addr) = self.alloc::<MemZone512<SIZE>>(kbox_maker) {
            (addr, Self::PAGE_SIZE)
        } else if let Ok(addr) = self.alloc::<MemCell<SIZE>>(kbox_maker) {
            (addr, SIZE)
        } else {
            return;
        };

        // The bootstrap allocator drops the previous value of the memory it initializes, so it has to be zeroed.
        let start = phys_to_virt(phys_addr);
        unsafe { ptr::write_bytes(start, 0, size) };
        kbox_maker.grow(start as usize, start as usize + size);
    }

    /// Allocates a memzone with the buddy allocator.
    /// Returns the address of the allocated memzone.
    pub fn alloc<T: MemZoneExt<SIZE>>(
        &mut self,
        kbox_maker: &mut KMalloc,
    ) -> Result<usize, BuddyAllocatorError> {
        // Iterate over the buddy allocator's zones.
        match self
            .pages
            .apply_until(|page: &mut BuddyAllocatorPage<SIZE>| {
                // Try to allocate the zone.
                match page.zone.alloc::<T>(kbox_maker) {
                    Ok(zone) => Ok(Some(zone + page.start_addr)),
                    Err(error) if error.is_fatal() => Err(error),
                    Err(error) => Ok(None),
                }
            }) {
            Ok(Some(iter_result)) => return Ok(iter_result),
            Err(err) => return Err(BuddyAllocatorError::AllocationFailed(err)),
            Ok(None) => {}
        }

        // If we get here, we should try to add a new allocation zone if there is still physical memory available.
        self.try_allocate_new_zone(kbox_maker)?;

        // Try to allocate the zone again.
        self.alloc::<T>(kbox_maker)
    }

    /// Frees a memzone with the buddy allocator.
    pub fn free<T: MemZoneExt<SIZE>>(
        &mut self,
        kbox_maker: &mut KMalloc,
        addr: usize,
    ) -> Result<(), BuddyAllocatorError> {
        // We need to ensure the offset is valid.
        if addr & T::SIZE_MASK != 0 {
            // If the offset doesn't fit in the memzone, it's invalid.
            return Err(BuddyAllocatorError::OffsetInvalid);
        }

        // Find the memzone that contains the address.
        if self
            .pages
            .apply_until(|page| {
                if addr >= page.start_addr && addr < page.end_addr() {
                    page.zone
                        .free::<T>(addr - page.start_addr, kbox_maker)
                        .map_err(BuddyAllocatorError::FreeError)?;
                    return Ok::<_, BuddyAllocatorError>(Some(()));
                }

                Ok(None)
            })?
            .is_none()
        {
            return Err(BuddyAllocatorError::OffsetInvalid);
        }

        Ok(())
    }
}
