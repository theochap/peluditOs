use core::{mem::MaybeUninit, ops::Range};

use crate::physical_alloc::{
    frame::{Frame, FrameAllocator},
    memmap::{MemoryMapEntry, MemoryMapKind},
    memzone::{
        DEFAULT_MEM_CELL_SIZE, FreeError, MemCell, MemZone, MemZone2, MemZone4, MemZone8,
        MemZone16, MemZone32, MemZone64, MemZone128, MemZone256, MemZone512, MemZoneExt,
    },
};

pub struct BuddyAllocator<const SIZE: usize = DEFAULT_MEM_CELL_SIZE> {
    /// The 2MB zones of the physical memory, sorted by address. The ones we can't use are always full.
    pub(super) zones: &'static mut [MemZone512<SIZE>],
    /// The physical address of the first zone.
    pub(super) start_addr: usize,
    /// All of the zones before this index are full, so we don't have to look for memory in them.
    first_free: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BuddyAllocatorError {
    /// The memory given to the allocator is too small for the state of all of the zones.
    NotEnoughZones,
    OutOfPhysicalMemoryPages,
    OffsetInvalid,
    SizeInvalid,
    FreeError(FreeError),
}

/// Calls a method with the type of the memzone that has the given size.
macro_rules! match_size {
    ($size:expr, $self:ident.$method:ident($($arg:expr),*)) => {
        match $size {
            size if size == MemCell::<SIZE>::SIZE => $self.$method::<MemCell<SIZE>>($($arg),*),
            size if size == MemZone2::<SIZE>::SIZE => $self.$method::<MemZone2<SIZE>>($($arg),*),
            size if size == MemZone4::<SIZE>::SIZE => $self.$method::<MemZone4<SIZE>>($($arg),*),
            size if size == MemZone8::<SIZE>::SIZE => $self.$method::<MemZone8<SIZE>>($($arg),*),
            size if size == MemZone16::<SIZE>::SIZE => $self.$method::<MemZone16<SIZE>>($($arg),*),
            size if size == MemZone32::<SIZE>::SIZE => $self.$method::<MemZone32<SIZE>>($($arg),*),
            size if size == MemZone64::<SIZE>::SIZE => $self.$method::<MemZone64<SIZE>>($($arg),*),
            size if size == MemZone128::<SIZE>::SIZE => $self.$method::<MemZone128<SIZE>>($($arg),*),
            size if size == MemZone256::<SIZE>::SIZE => $self.$method::<MemZone256<SIZE>>($($arg),*),
            size if size == MemZone512::<SIZE>::SIZE => $self.$method::<MemZone512<SIZE>>($($arg),*),
            _ => Err(BuddyAllocatorError::SizeInvalid),
        }
    };
}

impl<const SIZE: usize> BuddyAllocator<SIZE> {
    const PAGE_SIZE: usize = MemZone512::<SIZE>::SIZE;

    /// Creates a buddy allocator for the usable regions of the memory map.
    ///
    /// `zones` is used to store the state of the zones, see [`Self::num_zones`] for its size. The zones that contain
    /// some of the `reserved` memory are full, for example because they contain the kernel. The parts that aren't used
    /// can be given back with [`Self::free`].
    pub fn new(
        zones: &'static mut [MaybeUninit<MemZone512<SIZE>>],
        regions: impl Iterator<Item = MemoryMapEntry> + Clone,
        reserved: Range<usize>,
    ) -> Result<Self, BuddyAllocatorError> {
        let all_zones = Self::all_zones(regions.clone());
        let zones = zones
            .get_mut(..all_zones.len() / Self::PAGE_SIZE)
            .ok_or(BuddyAllocatorError::NotEnoughZones)?;
        for zone in &mut *zones {
            zone.write(MemZone::Full);
        }

        let buddy_allocator = Self {
            // SAFETY: we just initialized all of the zones.
            zones: unsafe { zones.assume_init_mut() },
            start_addr: all_zones.start,
            first_free: 0,
        };

        for addr in regions.flat_map(|region| Self::zones_of(&region).step_by(Self::PAGE_SIZE)) {
            let is_reserved = addr < reserved.end && reserved.start < addr + Self::PAGE_SIZE;
            if !is_reserved && let Some((index, _)) = buddy_allocator.find_zone(addr) {
                buddy_allocator.zones[index] = MemZone::Free;
            }
        }

        Ok(buddy_allocator)
    }

    /// Returns the number of zones that [`Self::new`] needs for a memory map. This includes the ones between the
    /// regions, that we can't use.
    pub fn num_zones(regions: impl Iterator<Item = MemoryMapEntry>) -> usize {
        Self::all_zones(regions).len() / Self::PAGE_SIZE
    }

    /// Returns the physical addresses from the first to the last zone that can be used in a memory map.
    fn all_zones(regions: impl Iterator<Item = MemoryMapEntry>) -> Range<usize> {
        regions
            .map(|region| Self::zones_of(&region))
            .filter(|zones| !zones.is_empty())
            .reduce(|all, zones| all.start.min(zones.start)..all.end.max(zones.end))
            .unwrap_or(0..0)
    }

    /// Returns the physical addresses of the zones that can be used in a memory region.
    ///
    /// The zones have to be aligned to their size, so we skip the memory before the first 2MB boundary and after the
    /// last one. We also never use the first 2MB of memory, which contain the BIOS data and the VGA buffer.
    fn zones_of(region: &MemoryMapEntry) -> Range<usize> {
        let start_addr = region
            .base_addr
            .max(Self::PAGE_SIZE)
            .next_multiple_of(Self::PAGE_SIZE);
        let end_addr = region.base_addr + region.length;

        match region.kind {
            MemoryMapKind::Usable => start_addr..end_addr - end_addr % Self::PAGE_SIZE,
            MemoryMapKind::Reserved => start_addr..start_addr,
        }
    }

    /// Returns the index of the zone that contains a physical address, and the offset of the address in the zone.
    fn find_zone(&self, addr: usize) -> Option<(usize, usize)> {
        let offset = addr.checked_sub(self.start_addr)?;
        let index = offset / Self::PAGE_SIZE;
        (index < self.zones.len()).then_some((index, offset % Self::PAGE_SIZE))
    }

    /// Allocates a memzone with the buddy allocator.
    pub fn alloc<T: MemZoneExt<SIZE>>(&mut self) -> Result<Frame<T>, BuddyAllocatorError> {
        let is_full = |zone: &MemZone512<SIZE>| zone.is_full();
        while self.zones.get(self.first_free).is_some_and(is_full) {
            self.first_free += 1;
        }

        for (i, zone) in self.zones.iter_mut().enumerate().skip(self.first_free) {
            if let Ok(offset) = zone.alloc::<T>() {
                let addr = self.start_addr + i * Self::PAGE_SIZE + offset;
                // SAFETY: this memory was free, so there isn't another frame that uses it.
                return Ok(unsafe { Frame::from_addr(addr) });
            }
        }

        Err(BuddyAllocatorError::OutOfPhysicalMemoryPages)
    }

    /// Frees a memzone with the buddy allocator.
    ///
    /// This can only fail if the frame comes from another allocator, or from an invalid address.
    pub fn free<T: MemZoneExt<SIZE>>(
        &mut self,
        frame: Frame<T>,
    ) -> Result<(), BuddyAllocatorError> {
        let (index, offset) = self
            .find_zone(frame.into_addr())
            .ok_or(BuddyAllocatorError::OffsetInvalid)?;

        self.zones[index]
            .free::<T>(offset)
            .map_err(BuddyAllocatorError::FreeError)?;
        self.first_free = self.first_free.min(index);

        Ok(())
    }

    fn alloc_addr<T: MemZoneExt<SIZE>>(&mut self) -> Result<usize, BuddyAllocatorError> {
        self.alloc::<T>().map(Frame::into_addr)
    }

    unsafe fn free_addr<T: MemZoneExt<SIZE>>(
        &mut self,
        addr: usize,
    ) -> Result<(), BuddyAllocatorError> {
        self.free(unsafe { Frame::<T>::from_addr(addr) })
    }

    /// Same as [`Self::alloc`], for a size that is only known at runtime. Returns the physical address of the memory.
    ///
    /// The size has to be the one of a memzone: a power of two, from a single cell to 2MB.
    pub fn alloc_size(&mut self, size: usize) -> Result<usize, BuddyAllocatorError> {
        match_size!(size, self.alloc_addr())
    }

    /// Frees memory that was allocated with [`Self::alloc_size`].
    ///
    /// # Safety
    /// The address has to come from [`Self::alloc_size`], with the same size. The memory can't be used after this.
    pub unsafe fn free_size(
        &mut self,
        addr: usize,
        size: usize,
    ) -> Result<(), BuddyAllocatorError> {
        unsafe { match_size!(size, self.free_addr(addr)) }
    }
}

impl<const SIZE: usize, T: MemZoneExt<SIZE>> FrameAllocator<T> for BuddyAllocator<SIZE> {
    fn alloc(&mut self) -> Result<Frame<T>, BuddyAllocatorError> {
        BuddyAllocator::alloc(self)
    }

    fn free(&mut self, frame: Frame<T>) -> Result<(), BuddyAllocatorError> {
        BuddyAllocator::free(self, frame)
    }
}
