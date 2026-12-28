use crate::address_translator::virtual_mem_table::{
    VirtualBasePage, VirtualMemCellOrLargePage, VirtualMemTable,
};

/// 512 entries per table on x86-64
const ENTRIES_PER_TABLE: usize = 1 << 9;
/// 4kB base page size by default on x86
const BASE_PAGE_SIZE: usize = 1 << 12;
/// 2MB large page size on x86
const LARGE_PAGE_SIZE: usize = 1 << 21;

pub type X86P4 = VirtualMemTable<ENTRIES_PER_TABLE, X86P3>;

pub type X86P3 = VirtualMemTable<ENTRIES_PER_TABLE, X86P2>;

pub type X86P2 =
    VirtualMemTable<ENTRIES_PER_TABLE, VirtualMemCellOrLargePage<LARGE_PAGE_SIZE, X86P1>>;

pub type X86P1 = VirtualMemTable<ENTRIES_PER_TABLE, VirtualBasePage<BASE_PAGE_SIZE>>;

// The size of a table has to be the size of a page.
const _: () = assert!(size_of::<X86P4>() == BASE_PAGE_SIZE);
