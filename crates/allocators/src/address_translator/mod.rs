//! A simple module to translate between the virtual and physical address spaces
//!
//! The page tables have the format used by the CPU, so we can use them to change what is mapped.

mod virtual_mem_table;
mod x86_types;

#[cfg(test)]
mod tests;

use core::{ops::Range, ptr};

pub use virtual_mem_table::{AddressTranslationError, PageFlags};

use virtual_mem_table::{
    SetEntryError, TableOrLargePage, VirtualMemCell, VirtualMemCellExt, VirtualMemTable,
};
use x86_types::{X86P1, X86P2, X86P4};

use crate::physical_alloc::{
    frame::{Frame, FrameAllocator},
    memzone::{MemCell, MemZone512, MemZoneExt},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapError {
    /// The address isn't aligned to the size of the page, or it's outside of the memory that can be changed.
    InvalidAddress,
    AlreadyMapped,
    /// There is no page of this size at this address.
    NotMapped,
    /// There isn't enough physical memory for a new page table.
    OutOfMemory,
}

impl From<SetEntryError> for MapError {
    fn from(error: SetEntryError) -> Self {
        match error {
            SetEntryError::AlreadyPresent { .. } => Self::AlreadyMapped,
        }
    }
}

/// The types of memzones that can be mapped with a single entry.
pub trait Page: MemZoneExt {
    /// Adds the page to the tables, after creating the ones that are missing.
    fn set(
        address_space: &mut AddressSpace,
        allocator: &mut impl FrameAllocator<MemCell>,
        virt_addr: usize,
        phys_addr: usize,
        flags: PageFlags,
    ) -> Result<(), MapError>;

    /// Removes the page from the tables and returns its physical address, or `None` if it isn't mapped.
    fn remove(address_space: &mut AddressSpace, virt_addr: usize) -> Option<usize>;
}

/// 4kB page, mapped by a P1 table.
impl Page for MemCell {
    fn set(
        address_space: &mut AddressSpace,
        allocator: &mut impl FrameAllocator<MemCell>,
        virt_addr: usize,
        phys_addr: usize,
        flags: PageFlags,
    ) -> Result<(), MapError> {
        let phys_offset = address_space.phys_offset;
        let p2_table = address_space.create_p2_table(allocator, virt_addr)?;

        let Some(cell) = p2_table.entry_mut(virt_addr).as_table_mut() else {
            // This is a large page.
            return Err(MapError::AlreadyMapped);
        };
        let p1_table = create_table(cell, allocator, phys_offset)?;
        p1_table.set_entry(virt_addr, VirtualMemCell::page(phys_addr, flags))?;
        Ok(())
    }

    fn remove(address_space: &mut AddressSpace, virt_addr: usize) -> Option<usize> {
        let phys_offset = address_space.phys_offset;
        let p2_table = address_space.p2_table(virt_addr)?;

        let cell = p2_table.entry_mut(virt_addr).as_table_mut()?;
        take_entry(find_table(cell, phys_offset)?.entry_mut(virt_addr))
    }
}

/// 2MB page, mapped by a P2 table.
impl Page for MemZone512 {
    fn set(
        address_space: &mut AddressSpace,
        allocator: &mut impl FrameAllocator<MemCell>,
        virt_addr: usize,
        phys_addr: usize,
        flags: PageFlags,
    ) -> Result<(), MapError> {
        let AddressSpace {
            phys_offset, flush, ..
        } = *address_space;
        let p2_table = address_space.create_p2_table(allocator, virt_addr)?;

        // If all of the small pages were unmapped, we don't need their table anymore.
        if let Some(cell) = p2_table.entry_mut(virt_addr).as_table_mut()
            && find_table(cell, phys_offset).is_some_and(|p1_table| p1_table.is_empty())
            && let Some(p1_addr) = take_entry(cell)
        {
            flush(virt_addr);
            // SAFETY: this was allocated by `create_table`, and it isn't used anymore.
            let _ = allocator.free(unsafe { Frame::<MemCell>::from_addr(p1_addr) });
        }

        p2_table.set_entry(virt_addr, VirtualMemCell::large_page(phys_addr, flags))?;
        Ok(())
    }

    fn remove(address_space: &mut AddressSpace, virt_addr: usize) -> Option<usize> {
        let entry = address_space.p2_table(virt_addr)?.entry_mut(virt_addr);
        match entry.get() {
            TableOrLargePage::LargePage(_) => take_entry(entry),
            TableOrLargePage::PageTable(_) => None,
        }
    }
}

/// Returns the table that a cell points to, if there is one.
fn find_table<const NUM_ENTRIES: usize, Inner: VirtualMemCellExt>(
    cell: &mut VirtualMemCell<VirtualMemTable<NUM_ENTRIES, Inner>>,
    phys_offset: usize,
) -> Option<&mut VirtualMemTable<NUM_ENTRIES, Inner>> {
    // SAFETY: the cells come from an address space, so they point to valid tables.
    cell.is_present()
        .then(|| unsafe { cell.table_mut(phys_offset) })
}

/// Returns the table that a cell points to, after creating it if there isn't one.
fn create_table<'a, const NUM_ENTRIES: usize, Inner: VirtualMemCellExt>(
    cell: &'a mut VirtualMemCell<VirtualMemTable<NUM_ENTRIES, Inner>>,
    allocator: &mut impl FrameAllocator<MemCell>,
    phys_offset: usize,
) -> Result<&'a mut VirtualMemTable<NUM_ENTRIES, Inner>, MapError> {
    if !cell.is_present() {
        let frame = allocator.alloc().map_err(|_| MapError::OutOfMemory)?;
        let phys_addr = frame.into_addr();
        // SAFETY: we own this memory. An empty table only contains zeros.
        unsafe {
            ptr::write_bytes(
                (phys_addr + phys_offset) as *mut u8,
                0,
                <MemCell as MemZoneExt>::SIZE,
            )
        };
        *cell = VirtualMemCell::table(phys_addr);
    }

    // SAFETY: the cell is present. It comes from an address space, so it points to a valid table.
    Ok(unsafe { cell.table_mut(phys_offset) })
}

/// Clears an entry and returns the physical address it was pointing to, or `None` if it wasn't present.
fn take_entry<Inner: VirtualMemCellExt>(entry: &mut VirtualMemCell<Inner>) -> Option<usize> {
    let phys_addr = entry.is_present().then(|| entry.phys_addr());
    *entry = VirtualMemCell::EMPTY;
    phys_addr
}

/// A virtual address space, defined by its P4 table.
pub struct AddressSpace {
    p4_table: *mut X86P4,
    /// The difference between the virtual and the physical addresses of the page tables.
    phys_offset: usize,
    /// The virtual memory in which we can map pages.
    range: Range<usize>,
    /// Removes a virtual address from the cache of the CPU (the TLB).
    flush: fn(usize),
}

// SAFETY: the address space owns its page tables.
unsafe impl Send for AddressSpace {}

impl AddressSpace {
    /// Creates an address space from the physical address of a P4 table.
    ///
    /// # Safety
    /// - The physical memory used by the tables has to be mapped at `phys_offset`.
    /// - The tables have to be valid. Nothing else can change them, and nothing can be mapped in `range` yet.
    /// - If the address space is in use, `flush` has to remove the address from the TLB. It also has to prevent the
    ///   compiler from moving memory accesses across it.
    pub unsafe fn new(
        p4_addr: usize,
        phys_offset: usize,
        range: Range<usize>,
        flush: fn(usize),
    ) -> Self {
        Self {
            p4_table: (p4_addr + phys_offset) as *mut X86P4,
            phys_offset,
            range,
            flush,
        }
    }

    /// Checks that a page can be mapped at a virtual address, in the range of the address space.
    fn check_addr<P: Page>(&self, virt_addr: usize) -> Result<(), MapError> {
        let Range { start, end } = self.range;
        let is_in_range = (start..end).contains(&virt_addr) && end - virt_addr >= P::SIZE;
        if is_in_range && virt_addr & P::SIZE_MASK == 0 {
            Ok(())
        } else {
            Err(MapError::InvalidAddress)
        }
    }

    /// Same as [`Self::check_addr`], for the memory outside of the range.
    fn check_addr_outside<P: Page>(&self, virt_addr: usize) -> Result<(), MapError> {
        let is_outside =
            virt_addr >= self.range.end || virt_addr.saturating_add(P::SIZE) <= self.range.start;
        if is_outside && virt_addr & P::SIZE_MASK == 0 {
            Ok(())
        } else {
            Err(MapError::InvalidAddress)
        }
    }

    fn p4_table(&mut self) -> &mut X86P4 {
        // SAFETY: the table is valid, and we have exclusive access to it.
        unsafe { &mut *self.p4_table }
    }

    fn p2_table(&mut self, virt_addr: usize) -> Option<&mut X86P2> {
        let phys_offset = self.phys_offset;
        let p3_table = find_table(self.p4_table().entry_mut(virt_addr), phys_offset)?;
        find_table(p3_table.entry_mut(virt_addr), phys_offset)
    }

    fn create_p2_table(
        &mut self,
        allocator: &mut impl FrameAllocator<MemCell>,
        virt_addr: usize,
    ) -> Result<&mut X86P2, MapError> {
        let phys_offset = self.phys_offset;
        let p3_table = create_table(self.p4_table().entry_mut(virt_addr), allocator, phys_offset)?;
        create_table(p3_table.entry_mut(virt_addr), allocator, phys_offset)
    }

    fn set_page<P: Page>(
        &mut self,
        allocator: &mut impl FrameAllocator<MemCell>,
        virt_addr: usize,
        phys_addr: usize,
        flags: PageFlags,
    ) -> Result<(), MapError> {
        P::set(self, allocator, virt_addr, phys_addr, flags)?;
        (self.flush)(virt_addr);
        Ok(())
    }

    fn remove_page<P: Page>(&mut self, virt_addr: usize) -> Result<usize, MapError> {
        let phys_addr = P::remove(self, virt_addr).ok_or(MapError::NotMapped)?;
        // This has to be done before using the memory for something else.
        (self.flush)(virt_addr);
        Ok(phys_addr)
    }

    /// Maps a page at a virtual address. The address space owns the frame until the page is unmapped.
    ///
    /// The allocator is used to create the missing page tables. The frame is returned if there is an error.
    pub fn map<P: Page>(
        &mut self,
        allocator: &mut impl FrameAllocator<MemCell>,
        virt_addr: usize,
        frame: Frame<P>,
        flags: PageFlags,
    ) -> Result<(), (MapError, Frame<P>)> {
        let result = self
            .check_addr::<P>(virt_addr)
            .and_then(|()| self.set_page::<P>(allocator, virt_addr, frame.addr(), flags));

        match result {
            Ok(()) => {
                // The page tables own the memory now.
                let _ = frame.into_addr();
                Ok(())
            }
            Err(error) => Err((error, frame)),
        }
    }

    /// Unmaps a page, and returns the frame that it was using.
    ///
    /// The page tables aren't freed, they will be used again for the next pages at the same place.
    ///
    /// # Safety
    /// Nothing can use the memory of the page anymore.
    pub unsafe fn unmap<P: Page>(&mut self, virt_addr: usize) -> Result<Frame<P>, MapError> {
        self.check_addr::<P>(virt_addr)?;
        let phys_addr = self.remove_page::<P>(virt_addr)?;

        // SAFETY: the entry was created by `map`, from a frame of the same size.
        Ok(unsafe { Frame::from_addr(phys_addr) })
    }

    /// Maps physical memory that the address space doesn't own, for example to access all of the physical memory.
    ///
    /// This has to be outside of the range used by [`Self::map`].
    ///
    /// # Safety
    /// The physical address has to be aligned to the size of the page, and the virtual address can't be used by
    /// something else.
    pub unsafe fn map_unowned<P: Page>(
        &mut self,
        allocator: &mut impl FrameAllocator<MemCell>,
        virt_addr: usize,
        phys_addr: usize,
        flags: PageFlags,
    ) -> Result<(), MapError> {
        self.check_addr_outside::<P>(virt_addr)?;
        self.set_page::<P>(allocator, virt_addr, phys_addr, flags)
    }

    /// Unmaps a page outside of the range used by [`Self::map`].
    ///
    /// # Safety
    /// Nothing can use this virtual memory anymore.
    pub unsafe fn unmap_unowned<P: Page>(&mut self, virt_addr: usize) -> Result<(), MapError> {
        self.check_addr_outside::<P>(virt_addr)?;
        self.remove_page::<P>(virt_addr).map(|_| ())
    }

    /// Replaces a large page by small ones that map the same memory, to choose what is allowed for each of them.
    ///
    /// `flags` is called with the virtual address of each small page. The page isn't mapped anymore if it returns
    /// `None`. This has to be outside of the range used by [`Self::map`].
    ///
    /// # Safety
    /// The code that uses this memory has to respect the new flags.
    pub unsafe fn split_unowned(
        &mut self,
        allocator: &mut impl FrameAllocator<MemCell>,
        virt_addr: usize,
        flags: impl Fn(usize) -> Option<PageFlags>,
    ) -> Result<(), MapError> {
        self.check_addr_outside::<MemZone512>(virt_addr)?;
        let AddressSpace {
            phys_offset, flush, ..
        } = *self;
        let cell = self
            .p2_table(virt_addr)
            .ok_or(MapError::NotMapped)?
            .entry_mut(virt_addr);
        let phys_addr = match cell.get() {
            TableOrLargePage::LargePage(page) => page.phys_addr(),
            TableOrLargePage::PageTable(_) => return Err(MapError::NotMapped),
        };
        let small_pages = (0..<MemZone512 as MemZoneExt>::SIZE)
            .step_by(<MemCell as MemZoneExt>::SIZE)
            .map(|offset| (virt_addr + offset, phys_addr + offset));

        // Fill the table before using it, because the page may contain this code.
        let mut table = VirtualMemCell::<X86P1>::EMPTY;
        let p1_table = create_table(&mut table, allocator, phys_offset)?;
        for (virt_addr, phys_addr) in small_pages.clone() {
            if let Some(flags) = flags(virt_addr) {
                p1_table.set_entry(virt_addr, VirtualMemCell::page(phys_addr, flags))?;
            }
        }
        *cell = VirtualMemCell::from_table(table);

        // The CPU is allowed to store a large page as several small ones.
        for (virt_addr, _) in small_pages {
            flush(virt_addr);
        }
        Ok(())
    }

    /// Translates a virtual address into a physical address.
    ///
    /// This also works outside of the range in which we can map pages.
    pub fn translate(&self, virt_addr: usize) -> Result<usize, AddressTranslationError> {
        // SAFETY: the tables are valid.
        unsafe { (*self.p4_table).translate_addr(virt_addr, self.phys_offset) }
    }
}
