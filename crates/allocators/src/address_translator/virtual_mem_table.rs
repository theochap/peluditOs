use core::marker::PhantomData;

#[derive(Debug, PartialEq, Eq)]
pub enum AddressTranslationError {
    /// The entry at this index isn't present in one of the tables.
    PageTableEntryNotFound(usize),
}

/// What a cell points to: a page, or another table.
pub trait VirtualMemCellExt: 'static {
    /// The number of bits of the virtual address that are translated by this level and the next ones.
    const VIRTUAL_ADDRESS_BIT_OFFSET: usize;

    /// Translates a virtual address into a physical address, starting from a cell that points to this level.
    ///
    /// # Safety
    /// The physical memory has to be mapped at `phys_offset`, and the cells have to point to valid tables.
    unsafe fn translate(
        cell: &VirtualMemCell<Self>,
        virtual_addr: usize,
        phys_offset: usize,
    ) -> Result<usize, AddressTranslationError>
    where
        Self: Sized;
}

/// A page of memory.
pub struct VirtualBasePage<const SIZE: usize>;

impl<const SIZE: usize> VirtualMemCellExt for VirtualBasePage<SIZE> {
    const VIRTUAL_ADDRESS_BIT_OFFSET: usize = SIZE.ilog2() as usize;

    unsafe fn translate(
        cell: &VirtualMemCell<Self>,
        virtual_addr: usize,
        _phys_offset: usize,
    ) -> Result<usize, AddressTranslationError> {
        Ok(cell.phys_addr() | virtual_addr & (SIZE - 1))
    }
}

/// What the code is allowed to do with a page. All of the pages are readable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageFlags {
    pub writable: bool,
    pub executable: bool,
    /// Whether the CPU can keep a copy of the memory in its caches. This has to be false for the registers of the devices:
    /// every access has to reach them, in the same order as in the code.
    pub cached: bool,
}

impl PageFlags {
    pub const READ_ONLY: Self = Self {
        writable: false,
        executable: false,
        cached: true,
    };
    pub const READ_WRITE: Self = Self {
        writable: true,
        executable: false,
        cached: true,
    };
    /// The code of the kernel.
    pub const READ_EXECUTE: Self = Self {
        writable: false,
        executable: true,
        cached: true,
    };
    /// The registers of a device.
    pub const REGISTERS: Self = Self {
        writable: true,
        executable: false,
        cached: false,
    };
}

/// An entry of a page table, in the format used by the CPU.
#[repr(transparent)]
pub struct VirtualMemCell<Inner: VirtualMemCellExt>(u64, PhantomData<Inner>);

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
/// Both of the bits that change how the page is cached (`PWT` and `PCD`). This selects the entry 3 of the page attribute
/// table, which means "uncached" by default.
const UNCACHED: u64 = 0b11 << 3;
/// Set if a cell that can point to a table or to a large page points to a large page.
const LARGE_PAGE: u64 = 1 << 7;
const NO_EXECUTE: u64 = 1 << 63;
/// Bits 12 to 51.
const PHYS_ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;

impl<Inner: VirtualMemCellExt> VirtualMemCell<Inner> {
    pub(super) const EMPTY: Self = Self(0, PhantomData);

    pub(super) fn is_present(&self) -> bool {
        self.0 & PRESENT != 0
    }

    /// The physical address of the page or of the table.
    pub(super) fn phys_addr(&self) -> usize {
        (self.0 & PHYS_ADDR_MASK) as usize
    }
}

fn page_bits(phys_addr: usize, flags: PageFlags) -> u64 {
    let mut bits = phys_addr as u64 | PRESENT;
    if flags.writable {
        bits |= WRITABLE;
    }
    if !flags.executable {
        bits |= NO_EXECUTE;
    }
    if !flags.cached {
        bits |= UNCACHED;
    }
    bits
}

impl<const SIZE: usize> VirtualMemCell<VirtualBasePage<SIZE>> {
    pub(super) fn page(phys_addr: usize, flags: PageFlags) -> Self {
        Self(page_bits(phys_addr, flags), PhantomData)
    }
}

impl<const NUM_ENTRIES: usize, Inner: VirtualMemCellExt>
    VirtualMemCell<VirtualMemTable<NUM_ENTRIES, Inner>>
{
    /// The flags of the pages restrict what is allowed, so the tables allow everything.
    pub(super) fn table(phys_addr: usize) -> Self {
        Self(phys_addr as u64 | PRESENT | WRITABLE, PhantomData)
    }

    /// Returns the table that the cell points to.
    ///
    /// # Safety
    /// The cell has to be present, and to point to a valid table. The physical memory has to be mapped at `phys_offset`.
    pub(super) unsafe fn table_mut(
        &mut self,
        phys_offset: usize,
    ) -> &mut VirtualMemTable<NUM_ENTRIES, Inner> {
        unsafe { &mut *((self.phys_addr() + phys_offset) as *mut _) }
    }
}

/// Another table, or a large page.
pub struct VirtualMemCellOrLargePage<const LARGE_PAGE_SIZE: usize, Inner: VirtualMemCellExt>(
    PhantomData<Inner>,
);

/// What a cell that can point to a table or to a large page contains.
pub(super) enum TableOrLargePage<'a, const LARGE_PAGE_SIZE: usize, Inner: VirtualMemCellExt> {
    LargePage(&'a VirtualMemCell<VirtualBasePage<LARGE_PAGE_SIZE>>),
    PageTable(&'a VirtualMemCell<Inner>),
}

impl<const LARGE_PAGE_SIZE: usize, Inner: VirtualMemCellExt>
    VirtualMemCell<VirtualMemCellOrLargePage<LARGE_PAGE_SIZE, Inner>>
{
    pub(super) fn large_page(phys_addr: usize, flags: PageFlags) -> Self {
        Self(page_bits(phys_addr, flags) | LARGE_PAGE, PhantomData)
    }

    pub(super) fn from_table(cell: VirtualMemCell<Inner>) -> Self {
        Self(cell.0, PhantomData)
    }

    pub(super) fn get(&self) -> TableOrLargePage<'_, LARGE_PAGE_SIZE, Inner> {
        // SAFETY: the cells have the same layout, whatever they point to.
        unsafe {
            if self.0 & LARGE_PAGE != 0 {
                TableOrLargePage::LargePage(&*(&raw const *self).cast())
            } else {
                TableOrLargePage::PageTable(&*(&raw const *self).cast())
            }
        }
    }

    /// Use the cell as the cell of a table. It can't contain a large page.
    pub(super) fn as_table_mut(&mut self) -> Option<&mut VirtualMemCell<Inner>> {
        match self.get() {
            TableOrLargePage::LargePage(_) => None,
            // SAFETY: same as `get`.
            TableOrLargePage::PageTable(_) => Some(unsafe { &mut *(&raw mut *self).cast() }),
        }
    }
}

impl<const LARGE_PAGE_SIZE: usize, Inner: VirtualMemCellExt> VirtualMemCellExt
    for VirtualMemCellOrLargePage<LARGE_PAGE_SIZE, Inner>
{
    const VIRTUAL_ADDRESS_BIT_OFFSET: usize = Inner::VIRTUAL_ADDRESS_BIT_OFFSET;

    unsafe fn translate(
        cell: &VirtualMemCell<Self>,
        virtual_addr: usize,
        phys_offset: usize,
    ) -> Result<usize, AddressTranslationError> {
        unsafe {
            match cell.get() {
                TableOrLargePage::LargePage(page) => {
                    VirtualBasePage::translate(page, virtual_addr, phys_offset)
                }
                TableOrLargePage::PageTable(table) => {
                    Inner::translate(table, virtual_addr, phys_offset)
                }
            }
        }
    }
}

/// A page table, in the format used by the CPU.
#[repr(C, align(4096))]
pub struct VirtualMemTable<const NUM_ENTRIES: usize, Inner: VirtualMemCellExt>(
    [VirtualMemCell<Inner>; NUM_ENTRIES],
);

#[derive(Debug, PartialEq, Eq)]
pub enum SetEntryError {
    AlreadyPresent { index: usize },
}

impl<const NUM_ENTRIES: usize, Inner: VirtualMemCellExt> VirtualMemTable<NUM_ENTRIES, Inner> {
    /// Returns the index of the entry used for a virtual address.
    fn index(virtual_addr: usize) -> usize {
        (virtual_addr >> Inner::VIRTUAL_ADDRESS_BIT_OFFSET) % NUM_ENTRIES
    }

    /// Returns the entry used for a virtual address.
    pub(super) fn entry_mut(&mut self, virtual_addr: usize) -> &mut VirtualMemCell<Inner> {
        &mut self.0[Self::index(virtual_addr)]
    }

    /// Sets the entry used for a virtual address, if there isn't one yet.
    pub(super) fn set_entry(
        &mut self,
        virtual_addr: usize,
        new_entry: VirtualMemCell<Inner>,
    ) -> Result<(), SetEntryError> {
        let entry = self.entry_mut(virtual_addr);
        if entry.is_present() {
            return Err(SetEntryError::AlreadyPresent {
                index: Self::index(virtual_addr),
            });
        }

        *entry = new_entry;
        Ok(())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.iter().all(|entry| !entry.is_present())
    }

    /// Translates a virtual address into a physical address.
    ///
    /// # Safety
    /// The physical memory has to be mapped at `phys_offset`, and the entries have to point to valid tables.
    pub(super) unsafe fn translate_addr(
        &self,
        virtual_addr: usize,
        phys_offset: usize,
    ) -> Result<usize, AddressTranslationError> {
        let index = Self::index(virtual_addr);
        let entry = &self.0[index];
        if !entry.is_present() {
            return Err(AddressTranslationError::PageTableEntryNotFound(index));
        }

        unsafe { Inner::translate(entry, virtual_addr, phys_offset) }
    }
}

impl<const NUM_ENTRIES: usize, Inner: VirtualMemCellExt> VirtualMemCellExt
    for VirtualMemTable<NUM_ENTRIES, Inner>
{
    const VIRTUAL_ADDRESS_BIT_OFFSET: usize =
        Inner::VIRTUAL_ADDRESS_BIT_OFFSET + NUM_ENTRIES.ilog2() as usize;

    unsafe fn translate(
        cell: &VirtualMemCell<Self>,
        virtual_addr: usize,
        phys_offset: usize,
    ) -> Result<usize, AddressTranslationError> {
        let table = (cell.phys_addr() + phys_offset) as *const Self;
        unsafe { (*table).translate_addr(virtual_addr, phys_offset) }
    }
}
