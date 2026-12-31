use std::{cell::RefCell, collections::HashMap};

use super::*;
use crate::physical_alloc::{buddy::BuddyAllocatorError, memzone::MemZone512};

const KB: usize = 1 << 10;
const MB: usize = 1 << 20;
const GB: usize = 1 << 30;

const PAGE_SIZE: usize = 4 * KB;
/// The physical address of the first page table.
const TABLES: usize = PAGE_SIZE;

/// A simple allocator for the page tables. The rest of the physical memory is never accessed, so we can use made up
/// addresses for it.
struct TableAllocator {
    memory: Vec<[u64; 512]>,
    used: Vec<bool>,
}

impl TableAllocator {
    fn new(num_tables: usize) -> Self {
        // Not zeroed, the page tables have to be initialized. One more table to be able to align them.
        Self {
            memory: vec![[u64::MAX; 512]; num_tables + 1],
            used: vec![false; num_tables],
        }
    }

    fn phys_offset(&mut self) -> usize {
        (self.memory.as_mut_ptr() as usize).next_multiple_of(PAGE_SIZE) - TABLES
    }

    fn num_used(&self) -> usize {
        self.used.iter().filter(|used| **used).count()
    }
}

impl FrameAllocator<MemCell> for TableAllocator {
    fn alloc(&mut self) -> Result<Frame<MemCell>, BuddyAllocatorError> {
        let index = self
            .used
            .iter()
            .position(|used| !used)
            .ok_or(BuddyAllocatorError::OutOfPhysicalMemoryPages)?;
        self.used[index] = true;
        Ok(unsafe { Frame::from_addr(TABLES + index * PAGE_SIZE) })
    }

    fn free(&mut self, frame: Frame<MemCell>) -> Result<(), BuddyAllocatorError> {
        let index = (frame.into_addr() - TABLES) / PAGE_SIZE;
        assert!(self.used[index]);
        self.used[index] = false;
        // Nothing should read a table that was freed.
        let table = (TABLES + index * PAGE_SIZE + self.phys_offset()) as *mut [u64; 512];
        unsafe { table.write([u64::MAX; 512]) };
        Ok(())
    }
}

thread_local! {
    /// The addresses that were removed from the TLB.
    static FLUSHED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

fn take_flushed() -> Vec<usize> {
    FLUSHED.take()
}

struct Setup {
    allocator: TableAllocator,
    address_space: AddressSpace,
    p4_addr: usize,
}

impl Setup {
    fn new(num_tables: usize, range: Range<usize>) -> Self {
        let mut allocator = TableAllocator::new(num_tables);
        let phys_offset = allocator.phys_offset();
        let p4_addr = allocator.alloc().unwrap().into_addr();

        let address_space = unsafe {
            ((p4_addr + phys_offset) as *mut [u64; 512]).write([0; 512]);
            AddressSpace::new(p4_addr, phys_offset, range, |addr| {
                FLUSHED.with_borrow_mut(|flushed| flushed.push(addr))
            })
        };
        take_flushed();

        Self {
            allocator,
            address_space,
            p4_addr,
        }
    }

    /// Maps a page to a made up physical address.
    fn map<P: Page>(
        &mut self,
        virt_addr: usize,
        phys_addr: usize,
        flags: PageFlags,
    ) -> Result<(), MapError> {
        let frame = unsafe { Frame::<P>::from_addr(phys_addr) };
        let result = self
            .address_space
            .map(&mut self.allocator, virt_addr, frame, flags);
        result.map_err(|(error, frame)| {
            assert_eq!(frame.addr(), phys_addr);
            error
        })
    }

    fn unmap<P: Page>(&mut self, virt_addr: usize) -> Result<usize, MapError> {
        unsafe { self.address_space.unmap::<P>(virt_addr) }.map(Frame::into_addr)
    }

    /// Reads the tables in the same way as the CPU. Doesn't use any code from the module.
    fn walk(&mut self, virt_addr: usize) -> Option<(usize, PageFlags)> {
        let phys_offset = self.allocator.phys_offset();
        let mut table = self.p4_addr;
        let mut flags = PageFlags {
            writable: true,
            executable: true,
            cached: true,
        };

        for shift in [39, 30, 21, 12] {
            let index = (virt_addr >> shift) & 0x1ff;
            let entry = unsafe { ((table + phys_offset) as *const u64).add(index).read() };
            if entry & 1 == 0 {
                return None;
            }
            // The page can only be written if all of the levels allow it.
            flags.writable &= entry & 0b10 != 0;
            flags.executable &= entry >> 63 == 0;

            let addr = entry as usize & 0x000f_ffff_ffff_f000;
            let is_large_page = shift == 21 && entry & 0x80 != 0;
            if shift == 12 || is_large_page {
                // Nothing else can be set in the entry.
                assert_eq!(entry & !(0x000f_ffff_ffff_f09b | 1 << 63), 0);
                flags.cached = match entry >> 3 & 0b11 {
                    0b00 => true,
                    0b11 => false,
                    _ => panic!("the other types of cache aren't used"),
                };
                return Some((addr | virt_addr & ((1 << shift) - 1), flags));
            }
            assert_eq!(entry & !0x000f_ffff_ffff_f003, 0);
            table = addr;
        }
        unreachable!()
    }
}

/// The virtual memory that the kernel can use to map pages.
const KERNEL_RANGE: Range<usize> = 0xffff_ff00_0000_0000..0xffff_ff80_0000_0000;

#[test]
fn test_map() {
    let start = KERNEL_RANGE.start;
    let mut setup = Setup::new(16, KERNEL_RANGE);
    let executable = PageFlags {
        writable: false,
        executable: true,
        cached: true,
    };
    assert_eq!(PageFlags::READ_EXECUTE, executable);

    let small = start + 5 * GB + 6 * MB + 7 * PAGE_SIZE;
    let large = start + 5 * GB + 8 * MB;
    setup
        .map::<MemCell>(small, 0x1234_5000, PageFlags::READ_WRITE)
        .unwrap();
    setup
        .map::<MemCell>(small + PAGE_SIZE, 0x4321_0000, PageFlags::READ_ONLY)
        .unwrap();
    setup
        .map::<MemZone512>(large, 0x7f_4000_0000, executable)
        .unwrap();
    setup
        .map::<MemCell>(small + 2 * PAGE_SIZE, 0xfee0_0000, PageFlags::REGISTERS)
        .unwrap();
    // The P4 table, and one table for each of the other levels.
    assert_eq!(setup.allocator.num_used(), 4);
    assert_eq!(
        take_flushed(),
        [small, small + PAGE_SIZE, large, small + 2 * PAGE_SIZE]
    );

    for (virt_addr, expected) in [
        (small, Some((0x1234_5000, PageFlags::READ_WRITE))),
        (small + 0xfff, Some((0x1234_5fff, PageFlags::READ_WRITE))),
        (small + 0x1234, Some((0x4321_0234, PageFlags::READ_ONLY))),
        (small + 0x2020, Some((0xfee0_0020, PageFlags::REGISTERS))),
        (large, Some((0x7f_4000_0000, executable))),
        (large + 0x12_3456, Some((0x7f_4012_3456, executable))),
        (small - 1, None),
        (small + 3 * PAGE_SIZE, None),
        (large - 1, None),
        (large + 2 * MB, None),
        (start, None),
        (0, None),
    ] {
        assert_eq!(setup.walk(virt_addr), expected, "{virt_addr:#x}");
        assert_eq!(
            setup.address_space.translate(virt_addr).ok(),
            expected.map(|(phys_addr, _)| phys_addr)
        );
    }
}

#[test]
fn test_unmap() {
    let start = KERNEL_RANGE.start;
    let mut setup = Setup::new(16, KERNEL_RANGE);
    let flags = PageFlags::READ_WRITE;

    setup.map::<MemCell>(start, 0x1000, flags).unwrap();
    setup
        .map::<MemCell>(start + PAGE_SIZE, 0x2000, flags)
        .unwrap();
    setup
        .map::<MemZone512>(start + 2 * MB, 4 * MB, flags)
        .unwrap();
    take_flushed();

    assert_eq!(setup.unmap::<MemCell>(start), Ok(0x1000));
    assert_eq!(take_flushed(), [start]);
    assert_eq!(setup.walk(start), None);
    assert_eq!(setup.walk(start + PAGE_SIZE), Some((0x2000, flags)));

    // Not mapped, or not with this size.
    assert_eq!(setup.unmap::<MemCell>(start), Err(MapError::NotMapped));
    assert_eq!(setup.unmap::<MemZone512>(start), Err(MapError::NotMapped));
    let large = start + 2 * MB;
    assert_eq!(setup.unmap::<MemCell>(large), Err(MapError::NotMapped));
    assert_eq!(setup.unmap::<MemCell>(start + GB), Err(MapError::NotMapped));
    assert_eq!(take_flushed(), []);

    assert_eq!(setup.unmap::<MemZone512>(large), Ok(4 * MB));
    assert_eq!(setup.walk(large), None);

    // The same address can be used again.
    setup.map::<MemCell>(start, 0x3000, flags).unwrap();
    assert_eq!(setup.walk(start), Some((0x3000, flags)));
}

#[test]
fn test_already_mapped() {
    let start = KERNEL_RANGE.start;
    let mut setup = Setup::new(16, KERNEL_RANGE);
    let flags = PageFlags::READ_WRITE;

    setup.map::<MemCell>(start, 0x1000, flags).unwrap();
    setup
        .map::<MemZone512>(start + 2 * MB, 4 * MB, flags)
        .unwrap();

    let error = Err(MapError::AlreadyMapped);
    assert_eq!(setup.map::<MemCell>(start, 0x5000, flags), error);
    assert_eq!(setup.map::<MemZone512>(start, 6 * MB, flags), error);
    let large = start + 2 * MB;
    assert_eq!(setup.map::<MemZone512>(large, 6 * MB, flags), error);
    assert_eq!(
        setup.map::<MemCell>(large + PAGE_SIZE, 0x5000, flags),
        error
    );
    assert_eq!(setup.walk(start), Some((0x1000, flags)));
    assert_eq!(setup.walk(large), Some((4 * MB, flags)));

    // Once the small pages are unmapped, their table is replaced by the large page.
    setup.unmap::<MemCell>(start).unwrap();
    let num_used = setup.allocator.num_used();
    take_flushed();
    setup.map::<MemZone512>(start, 6 * MB, flags).unwrap();
    // The CPU can also keep the tables in its cache, so this has to be done before freeing the table.
    assert_eq!(take_flushed(), [start, start]);
    assert_eq!(setup.walk(start + MB), Some((7 * MB, flags)));
    assert_eq!(setup.allocator.num_used(), num_used - 1);
}

#[test]
fn test_invalid_address() {
    let mut setup = Setup::new(16, 2 * MB..5 * MB);
    let flags = PageFlags::READ_WRITE;
    let error = Err(MapError::InvalidAddress);

    // Outside of the range, not aligned, and too big for the end of the range.
    for virt_addr in [
        0,
        2 * MB - PAGE_SIZE,
        5 * MB,
        2 * MB + 1,
        usize::MAX - 0xfff,
    ] {
        assert_eq!(setup.map::<MemCell>(virt_addr, 0x1000, flags), error);
        assert_eq!(
            setup.unmap::<MemCell>(virt_addr),
            Err(MapError::InvalidAddress)
        );
    }
    for virt_addr in [0, 3 * MB, 4 * MB] {
        assert_eq!(setup.map::<MemZone512>(virt_addr, 2 * MB, flags), error);
    }
    assert_eq!(setup.allocator.num_used(), 1);

    setup.map::<MemZone512>(2 * MB, 2 * MB, flags).unwrap();
    setup
        .map::<MemCell>(5 * MB - PAGE_SIZE, 0x1000, flags)
        .unwrap();
}

/// The memory that isn't owned by the address space can only be mapped outside of the range.
#[test]
fn test_unowned() {
    let range = 2 * GB..3 * GB;
    let mut setup = Setup::new(16, range.clone());
    let flags = PageFlags::READ_WRITE;
    let error = Err(MapError::InvalidAddress);

    let mut map = |virt_addr| unsafe {
        setup.address_space.map_unowned::<MemZone512>(
            &mut setup.allocator,
            virt_addr,
            4 * MB,
            flags,
        )
    };
    for virt_addr in [range.start, range.end - 2 * MB, GB + MB] {
        assert_eq!(map(virt_addr), error);
    }
    for virt_addr in [range.start - 2 * MB, range.end, usize::MAX - 2 * MB + 1] {
        assert_eq!(map(virt_addr), Ok(()));
        assert_eq!(map(virt_addr), Err(MapError::AlreadyMapped));
    }
    assert_eq!(setup.walk(range.end), Some((4 * MB, flags)));

    // It can't be used to get a frame.
    assert_eq!(
        setup.unmap::<MemZone512>(range.end),
        Err(MapError::InvalidAddress)
    );
    // The frames can't be lost.
    setup.map::<MemZone512>(range.start, 6 * MB, flags).unwrap();
    take_flushed();
    let mut unmap =
        |virt_addr| unsafe { setup.address_space.unmap_unowned::<MemZone512>(virt_addr) };
    assert_eq!(unmap(range.start), error);

    assert_eq!(unmap(range.end), Ok(()));
    assert_eq!(unmap(range.end), Err(MapError::NotMapped));
    assert_eq!(take_flushed(), [range.end]);
    assert_eq!(setup.walk(range.end), None);
}

#[test]
fn test_split() {
    let range = 2 * GB..3 * GB;
    let mut setup = Setup::new(16, range.clone());
    let (start, phys_addr) = (GB, 6 * MB);
    let read_write = PageFlags::READ_WRITE;

    /// The flags of a small page, from its position in the large page.
    fn flags(i: usize) -> Option<PageFlags> {
        match i % 5 {
            0 => Some(PageFlags::READ_WRITE),
            1 => Some(PageFlags::READ_ONLY),
            2 => Some(PageFlags::READ_EXECUTE),
            3 => Some(PageFlags::REGISTERS),
            _ => None,
        }
    }
    let split = |setup: &mut Setup, virt_addr| unsafe {
        let page_flags = |addr| flags((addr - virt_addr) / PAGE_SIZE);
        setup
            .address_space
            .split_unowned(&mut setup.allocator, virt_addr, page_flags)
    };

    // There isn't anything to split.
    assert_eq!(split(&mut setup, start), Err(MapError::NotMapped));
    for virt_addr in [start, start + 2 * MB] {
        let offset = virt_addr - start;
        unsafe {
            setup.address_space.map_unowned::<MemZone512>(
                &mut setup.allocator,
                virt_addr,
                phys_addr + offset,
                read_write,
            )
        }
        .unwrap();
    }
    assert_eq!(split(&mut setup, start + 4 * MB), Err(MapError::NotMapped));
    // The wrong addresses
    assert_eq!(
        split(&mut setup, start + PAGE_SIZE),
        Err(MapError::InvalidAddress)
    );
    assert_eq!(
        split(&mut setup, range.start),
        Err(MapError::InvalidAddress)
    );

    let num_used = setup.allocator.num_used();
    take_flushed();
    assert_eq!(split(&mut setup, start), Ok(()));
    assert_eq!(setup.allocator.num_used(), num_used + 1);
    let pages: Vec<usize> = (0..512).map(|i| start + i * PAGE_SIZE).collect();
    assert_eq!(take_flushed(), pages);

    for (i, virt_addr) in pages.into_iter().enumerate() {
        let expected = flags(i).map(|flags| (phys_addr + i * PAGE_SIZE + 0x123, flags));
        assert_eq!(setup.walk(virt_addr + 0x123), expected, "page {i}");
        let translated = setup.address_space.translate(virt_addr + 0x123).ok();
        assert_eq!(translated, expected.map(|(phys_addr, _)| phys_addr));
    }
    // The next page didn't change.
    let next = (phys_addr + 2 * MB, read_write);
    assert_eq!(setup.walk(start + 2 * MB), Some(next));

    // It can't be split twice.
    assert_eq!(split(&mut setup, start), Err(MapError::NotMapped));

    // Nothing changes if there isn't enough memory for the table.
    while setup.allocator.alloc().is_ok() {}
    assert_eq!(
        split(&mut setup, start + 2 * MB),
        Err(MapError::OutOfMemory)
    );
    assert_eq!(setup.walk(start + 2 * MB), Some(next));
}

#[test]
fn test_out_of_memory() {
    let start = KERNEL_RANGE.start;
    let flags = PageFlags::READ_WRITE;

    // There is only enough memory for the P4, P3 and P2 tables.
    let mut setup = Setup::new(3, KERNEL_RANGE);
    let result = setup.map::<MemCell>(start, 0x1000, flags);
    assert_eq!(result, Err(MapError::OutOfMemory));
    assert_eq!(setup.walk(start), None);

    // This doesn't need a P1 table.
    setup.map::<MemZone512>(start, 2 * MB, flags).unwrap();
    assert_eq!(setup.walk(start), Some((2 * MB, flags)));
}

/// Maps and unmaps pages randomly, and compares the result with a map.
#[test]
fn test_random_mappings() {
    let mut setup = Setup::new(64, 0..1 << 47);

    // Xorshift, to always run the same test.
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = |max: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 32) as usize % max
    };

    // The pages that are mapped, small and large.
    let mut small: HashMap<usize, (usize, PageFlags)> = HashMap::new();
    let mut large: HashMap<usize, (usize, PageFlags)> = HashMap::new();

    for i in 1..20_000 {
        // Only use a few addresses, but in different tables for all of the levels.
        let zone = (random(2) << 46) + random(2) * 511 * GB + random(2) * 2 * MB;
        let page = zone + random(4) * PAGE_SIZE;
        let flags = PageFlags {
            writable: random(2) == 0,
            executable: random(2) == 0,
            cached: random(2) == 0,
        };
        let has_small =
            |small: &HashMap<_, _>| (0..4).any(|i| small.contains_key(&(zone + i * PAGE_SIZE)));

        match random(4) {
            0 => {
                let result = setup.map::<MemCell>(page, i * PAGE_SIZE, flags);
                let is_free = !small.contains_key(&page) && !large.contains_key(&zone);
                assert_eq!(result.is_ok(), is_free);
                if is_free {
                    small.insert(page, (i * PAGE_SIZE, flags));
                }
            }
            1 => {
                let result = setup.map::<MemZone512>(zone, i * 2 * MB, flags);
                let is_free = !has_small(&small) && !large.contains_key(&zone);
                assert_eq!(result.is_ok(), is_free);
                if is_free {
                    large.insert(zone, (i * 2 * MB, flags));
                }
            }
            2 => {
                let expected = small.remove(&page).map(|(phys_addr, _)| phys_addr);
                assert_eq!(setup.unmap::<MemCell>(page).ok(), expected);
            }
            _ => {
                let expected = large.remove(&zone).map(|(phys_addr, _)| phys_addr);
                assert_eq!(setup.unmap::<MemZone512>(zone).ok(), expected);
            }
        }

        let offset = random(PAGE_SIZE);
        let expected = match (small.get(&page), large.get(&zone)) {
            (Some(&(phys_addr, flags)), None) => Some((phys_addr + offset, flags)),
            (None, Some(&(phys_addr, flags))) => Some((phys_addr + page - zone + offset, flags)),
            (None, None) => None,
            (Some(_), Some(_)) => unreachable!(),
        };
        assert_eq!(setup.walk(page + offset), expected);
        assert_eq!(
            setup.address_space.translate(page + offset).ok(),
            expected.map(|(phys_addr, _)| phys_addr)
        );
    }

    // The P4 table, and at most 2 P3 tables, 4 P2 tables and 8 P1 tables.
    assert!(setup.allocator.num_used() <= 15);
}
