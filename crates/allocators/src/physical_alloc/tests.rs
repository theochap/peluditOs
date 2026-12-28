use crate::kmalloc::KMalloc;
use crate::physical_alloc::buddy::{BuddyAllocator, BuddyAllocatorError};
use crate::physical_alloc::memmap::{MemoryMap, MemoryMapEntry, MemoryMapKind};
use crate::physical_alloc::memzone::{
    AllocError, FreeError, MemCell, MemZone, MemZone2, MemZone128, MemZone256, MemZone512,
    MemZoneExt, SplitError,
};
use crate::utils::NonZero;

// Let's allocate a 4KB memzone.
const MEMZONE_SIZE: usize = 4096;
const NUM_PAGES: usize = 4 * 512 * MEMZONE_SIZE;
/// The size of the zones handled by the buddy allocator (2MB).
const ZONE_SIZE: usize = 512 * MEMZONE_SIZE;

/// Returns `size` bytes of memory along with their start address, aligned to `ZONE_SIZE`.
///
/// The buddy allocator expects aligned physical memory, which the host allocator doesn't guarantee.
/// The vector has to be kept alive for as long as the address is used.
fn aligned_memory(size: usize) -> (Vec<u8>, usize) {
    let mut mem = vec![0_u8; size + ZONE_SIZE];
    let addr = (mem.as_mut_ptr() as usize).next_multiple_of(ZONE_SIZE);
    (mem, addr)
}

/// Tries to allocate a kbox on an existing memzone. Ensure that the kbox is
/// allocated in the memzone and that the data is stored correctly.
#[test]
fn test_allocate_memzone() {
    let mut mem = vec![0_u8; MEMZONE_SIZE];

    // Let's get the address of the memzone.
    let memzone_addr = mem.as_mut_ptr() as usize;

    // Let's create the kernel memory allocator and set it for the memzone.
    let mut kmalloc = KMalloc::new(memzone_addr, memzone_addr + MEMZONE_SIZE);

    let initial_addr = kmalloc.start_addr;
    let final_addr = memzone_addr + MEMZONE_SIZE;
    assert_eq!(initial_addr, memzone_addr);
    assert_eq!(final_addr, initial_addr + MEMZONE_SIZE);

    let string = "hello world!";
    let expected_value = NonZero::NonZero(string);

    let value_size = core::mem::size_of::<NonZero<&str>>();
    let align = core::mem::align_of::<NonZero<&str>>();

    // Let's allocate a kernel box with some data in it.
    let kbox = kmalloc.new_box(string).unwrap();

    assert_eq!(kmalloc.offset, value_size);
    assert_eq!(kmalloc.offset % align, 0);

    assert_eq!(initial_addr, kmalloc.start_addr);
    assert_eq!(final_addr, kmalloc.end_addr);

    let mem_ptr = mem.as_ptr() as *const NonZero<&str>;
    let mem_bytes: &NonZero<&str> = unsafe { &*mem_ptr };

    assert_eq!(mem_bytes, &expected_value);
    assert_eq!(kbox.inner(), &expected_value);
}

pub struct BuddyAllocatorSetup {
    pub buddy_allocator: BuddyAllocator<4096>,
    pub kmalloc: KMalloc,
    pub mem: Vec<u8>,
}

/// Note: we have to return the last parameter because we need to keep the heap
/// allocated for the test.
fn setup_buddy_allocator() -> BuddyAllocatorSetup {
    let (mem, memzone_addr) = aligned_memory(NUM_PAGES * MEMZONE_SIZE);

    // Let's create the kernel memory allocator and set it for the memzone.
    let mut kmalloc = KMalloc::new(memzone_addr, memzone_addr + MEMZONE_SIZE);

    let memmap = MemoryMap::new(
        MemoryMapEntry {
            base_addr: memzone_addr,
            length: NUM_PAGES * MEMZONE_SIZE,
            kind: MemoryMapKind::Usable,
        },
        &mut kmalloc,
    )
    .unwrap();

    // Now create a buddy allocator. It should be able to hold 4 full zones.
    let buddy_allocator = BuddyAllocator::<MEMZONE_SIZE>::new(&mut kmalloc, memmap).unwrap();

    BuddyAllocatorSetup {
        buddy_allocator,
        kmalloc,
        mem,
    }
}

#[test]
fn memmap_structure() {
    let BuddyAllocatorSetup {
        buddy_allocator,
        kmalloc,
        mem: _mem,
    } = setup_buddy_allocator();

    assert_eq!(buddy_allocator.memmap_cursor, 512 * MEMZONE_SIZE);

    assert_eq!(
        buddy_allocator.memmap.head().unwrap().base_addr,
        kmalloc.start_addr
    );
    assert_eq!(
        buddy_allocator.memmap.head().unwrap().length,
        NUM_PAGES * MEMZONE_SIZE
    );
    assert_eq!(
        buddy_allocator.memmap.head().unwrap().kind,
        MemoryMapKind::Usable
    );

    assert_eq!(
        buddy_allocator.pages.head().unwrap().start_addr,
        kmalloc.start_addr
    );
    assert_eq!(
        buddy_allocator.pages.head().unwrap().zone.size(),
        512 * MEMZONE_SIZE
    );
    assert!(buddy_allocator.pages.head().unwrap().zone.is_full());
}

/// Tries to allocate a memzone using the buddy allocator.
#[test]
fn test_buddy_allocator_alloc() {
    let BuddyAllocatorSetup {
        mut buddy_allocator,
        mut kmalloc,
        mem: _mem,
    } = setup_buddy_allocator();

    assert_eq!(buddy_allocator.memmap_cursor, 512 * MEMZONE_SIZE);

    let mut iterator = buddy_allocator.pages.iter();
    let first_page = iterator.next().unwrap();
    assert!(first_page.zone.is_full());
    assert_eq!(first_page.zone.size(), 512 * MEMZONE_SIZE);
    assert_eq!(first_page.start_addr, kmalloc.start_addr);

    assert_eq!(iterator.next(), None);

    // Let's allocate the full second zone.
    let addr = buddy_allocator
        .alloc::<MemZone512<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();

    assert_eq!(buddy_allocator.memmap_cursor, 1024 * MEMZONE_SIZE);

    // Iterate over the pages and ensure that the new page is full.
    // We are currently using a stack and not a queue, so the first page is the one
    // that was allocated last.
    let mut iterator = buddy_allocator.pages.iter();
    let first_page = iterator.next().unwrap();
    assert!(first_page.zone.is_full());
    assert_eq!(first_page.zone.size(), 512 * MEMZONE_SIZE);
    assert_eq!(
        first_page.start_addr,
        kmalloc.start_addr + 512 * MEMZONE_SIZE
    );

    let second_page = iterator.next().unwrap();
    assert!(second_page.zone.is_full());
    assert_eq!(second_page.zone.size(), 512 * MEMZONE_SIZE);
    assert_eq!(second_page.start_addr, kmalloc.start_addr);

    assert_eq!(iterator.next(), None);
}

#[test]
fn test_buddy_allocator_split() {
    let BuddyAllocatorSetup {
        mut buddy_allocator,
        mut kmalloc,
        mem: _mem,
    } = setup_buddy_allocator();

    // Let's allocate half a full zone.
    let addr = buddy_allocator
        .alloc::<MemZone256<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();

    // Iterate over the pages and ensure that the second page is only half full.
    let mut iterator = buddy_allocator.pages.iter();

    let second_page = iterator.next().unwrap();

    match &second_page.zone {
        MemZone::Partial { left, right } => {
            assert!(left.is_full());
            assert!(right.is_free());
        }
        page => panic!("New page is not partial: {:?}", page),
    }

    let first_page = iterator.next().unwrap();
    assert!(first_page.zone.is_full());
    assert_eq!(first_page.zone.size(), 512 * MEMZONE_SIZE);
}

#[test]
fn test_buddy_alloc_free_with_consolidate() {
    let BuddyAllocatorSetup {
        mut buddy_allocator,
        mut kmalloc,
        mem: _mem,
    } = setup_buddy_allocator();

    // Let's allocate half a full zone.
    let half_full_addr = buddy_allocator
        .alloc::<MemZone256<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();

    // Let's allocate a quarter full zone
    let quarter_addr = buddy_allocator
        .alloc::<MemZone128<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();

    // Ensure the top zone is double splitted
    let mut iterator = buddy_allocator.pages.iter();

    let second_page = iterator.next().unwrap();

    match &second_page.zone {
        MemZone::Partial { left, right } => {
            assert!(left.is_full());

            match &**right {
                MemZone::Partial {
                    left: inner_left,
                    right: inner_right,
                } => {
                    assert!(inner_left.is_full());
                    assert!(inner_right.is_free());
                }
                _ => {
                    panic!("Inner memzone should be partial");
                }
            }
        }
        page => panic!("New page is not partial: {page:?}"),
    }

    // Free the half full zone
    buddy_allocator
        .free::<MemZone256<MEMZONE_SIZE>>(&mut kmalloc, half_full_addr)
        .unwrap();

    // Let's check that only the right zone is allocated
    let mut iterator = buddy_allocator.pages.iter();

    let second_page = iterator.next().unwrap();

    match &second_page.zone {
        MemZone::Partial { left, right } => {
            assert!(left.is_free());

            match &**right {
                MemZone::Partial {
                    left: inner_left,
                    right: inner_right,
                } => {
                    assert!(inner_left.is_full());
                    assert!(inner_right.is_free());
                }
                _ => {
                    panic!("Inner memzone should be partial");
                }
            }
        }
        page => panic!("New page is not partial: {page:?}"),
    }

    // Free both zones
    buddy_allocator
        .free::<MemZone128<MEMZONE_SIZE>>(&mut kmalloc, quarter_addr)
        .unwrap();

    // The first zone should be free
    let mut iterator = buddy_allocator.pages.iter();

    let second_page = iterator.next().unwrap();
    assert!(second_page.zone.is_free());
}

/// Two pages that fill a zone get consolidated. Freeing one of them shouldn't free the other.
#[test]
fn test_free_keeps_consolidated_neighbour() {
    let BuddyAllocatorSetup {
        mut buddy_allocator,
        mut kmalloc,
        mem: _mem,
    } = setup_buddy_allocator();

    let first = buddy_allocator
        .alloc::<MemCell<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();
    let second = buddy_allocator
        .alloc::<MemCell<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();
    assert_eq!(second, first + MEMZONE_SIZE);

    buddy_allocator
        .free::<MemCell<MEMZONE_SIZE>>(&mut kmalloc, first)
        .unwrap();

    // The second page is still allocated, so the two pages can't be handed out together.
    let pair = buddy_allocator
        .alloc::<MemZone2<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();
    assert_eq!(pair, first + 2 * MEMZONE_SIZE);

    // The first page is free again.
    let page = buddy_allocator
        .alloc::<MemCell<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();
    assert_eq!(page, first);
}

#[test]
fn test_free_rejects_zone_larger_than_allocation() {
    let BuddyAllocatorSetup {
        mut buddy_allocator,
        mut kmalloc,
        mem: _mem,
    } = setup_buddy_allocator();

    let page = buddy_allocator
        .alloc::<MemCell<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();

    assert_eq!(
        buddy_allocator.free::<MemZone2<MEMZONE_SIZE>>(&mut kmalloc, page),
        Err(BuddyAllocatorError::FreeError(FreeError::InvalidOffset))
    );

    // The page is still allocated, so it can be freed with the right size.
    buddy_allocator
        .free::<MemCell<MEMZONE_SIZE>>(&mut kmalloc, page)
        .unwrap();
}

#[test]
fn test_double_free_is_rejected() {
    let BuddyAllocatorSetup {
        mut buddy_allocator,
        mut kmalloc,
        mem: _mem,
    } = setup_buddy_allocator();

    // Keep a neighbour allocated so that the freed page isn't consolidated.
    let _neighbour = buddy_allocator
        .alloc::<MemCell<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();
    let page = buddy_allocator
        .alloc::<MemCell<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();

    buddy_allocator
        .free::<MemCell<MEMZONE_SIZE>>(&mut kmalloc, page)
        .unwrap();
    assert_eq!(
        buddy_allocator.free::<MemCell<MEMZONE_SIZE>>(&mut kmalloc, page),
        Err(BuddyAllocatorError::FreeError(FreeError::ZoneAlreadyFree))
    );
}

/// Once a memory region is exhausted, the allocator should move on to the next usable one and
/// return an error, however many times it is called, when there are none left.
#[test]
fn test_alloc_across_memory_regions() {
    let (_mem, first_region) = aligned_memory(8 * ZONE_SIZE);
    let reserved_region = first_region + 3 * ZONE_SIZE;
    let second_region = first_region + 5 * ZONE_SIZE;

    let mut kmalloc = KMalloc::new(first_region, first_region + MEMZONE_SIZE);

    // The memory map is a stack, so the first region has to be pushed last.
    let mut memmap = MemoryMap::new(
        MemoryMapEntry {
            base_addr: second_region,
            length: 2 * ZONE_SIZE,
            kind: MemoryMapKind::Usable,
        },
        &mut kmalloc,
    )
    .unwrap();
    for (base_addr, length, kind) in [
        (reserved_region, 2 * ZONE_SIZE, MemoryMapKind::Reserved),
        (first_region, 3 * ZONE_SIZE, MemoryMapKind::Usable),
    ] {
        memmap
            .push(
                &mut kmalloc,
                MemoryMapEntry {
                    base_addr,
                    length,
                    kind,
                },
            )
            .unwrap();
    }

    let mut buddy_allocator = BuddyAllocator::<MEMZONE_SIZE>::new(&mut kmalloc, memmap).unwrap();

    // The first zone of the first region is used by the bootstrap allocator.
    for expected in [
        first_region + ZONE_SIZE,
        first_region + 2 * ZONE_SIZE,
        second_region,
        second_region + ZONE_SIZE,
    ] {
        assert_eq!(
            buddy_allocator.alloc::<MemZone512<MEMZONE_SIZE>>(&mut kmalloc),
            Ok(expected)
        );
    }

    for _ in 0..2 {
        assert_eq!(
            buddy_allocator.alloc::<MemZone512<MEMZONE_SIZE>>(&mut kmalloc),
            Err(BuddyAllocatorError::OutOfPhysicalMemoryPages)
        );
    }
}

/// Memory regions don't have to start on a 2MB boundary (on a PC, the main one starts at 1MB), but
/// the zones have to. The memory below 2MB should never be allocated.
///
/// The buddy allocator never accesses the memory it manages, so we can use made up addresses.
#[test]
fn test_zones_are_aligned_in_unaligned_regions() {
    const MB: usize = 1 << 20;
    const GB: usize = 1 << 30;

    let mut mem = vec![0_u8; MEMZONE_SIZE];
    let start = mem.as_mut_ptr() as usize;
    let mut kmalloc = KMalloc::new(start, start + MEMZONE_SIZE);

    let usable = |base_addr, length| MemoryMapEntry {
        base_addr,
        length,
        kind: MemoryMapKind::Usable,
    };

    // The memory map is a stack: the regions are used from the last one to the first one.
    let mut memmap = MemoryMap::new(usable(0, 5 * MB), &mut kmalloc).unwrap();
    memmap.push(&mut kmalloc, usable(GB + MB, 4 * MB)).unwrap();
    memmap.push(&mut kmalloc, usable(MB, 8 * MB)).unwrap();

    let mut buddy_allocator = BuddyAllocator::<MEMZONE_SIZE>::new(&mut kmalloc, memmap).unwrap();

    // The zone at 2MB is the first one of the first region, it is used by the bootstrap allocator.
    assert_eq!(buddy_allocator.pages.head().unwrap().start_addr, 2 * MB);
    let zones = [4 * MB, 6 * MB, GB + 2 * MB, 2 * MB];
    for zone in zones {
        assert_eq!(
            buddy_allocator.alloc::<MemZone512<MEMZONE_SIZE>>(&mut kmalloc),
            Ok(zone)
        );
    }
    assert_eq!(
        buddy_allocator.alloc::<MemZone512<MEMZONE_SIZE>>(&mut kmalloc),
        Err(BuddyAllocatorError::OutOfPhysicalMemoryPages)
    );

    for zone in zones {
        buddy_allocator
            .free::<MemZone512<MEMZONE_SIZE>>(&mut kmalloc, zone)
            .unwrap();
    }
}

/// Returns the memory of the bootstrap allocator, and a buddy allocator for `num_zones` zones.
///
/// The bootstrap allocator isn't in the memory managed by the buddy allocator, but its first zone is
/// still reserved.
fn setup_with_heap(
    heap_size: usize,
    base_addr: usize,
    num_zones: usize,
) -> (Vec<u64>, KMalloc, BuddyAllocator<MEMZONE_SIZE>) {
    let mut heap = vec![0_u64; heap_size / size_of::<u64>()];
    let start = heap.as_mut_ptr() as usize;
    let mut kmalloc = KMalloc::new(start, start + heap_size);

    let memmap = MemoryMap::new(
        MemoryMapEntry {
            base_addr,
            length: num_zones * ZONE_SIZE,
            kind: MemoryMapKind::Usable,
        },
        &mut kmalloc,
    )
    .unwrap();
    let buddy_allocator = BuddyAllocator::new(&mut kmalloc, memmap).unwrap();

    (heap, kmalloc, buddy_allocator)
}

/// Merging zones has to free the memory that was used to split them.
#[test]
fn test_split_memory_is_reused() {
    let (_heap, mut kmalloc, mut buddy_allocator) = setup_with_heap(MEMZONE_SIZE, ZONE_SIZE, 2);

    let mut offset = None;
    for _ in 0..1000 {
        let page = buddy_allocator
            .alloc::<MemCell<MEMZONE_SIZE>>(&mut kmalloc)
            .unwrap();
        buddy_allocator
            .free::<MemCell<MEMZONE_SIZE>>(&mut kmalloc, page)
            .unwrap();
        // Only the first allocation needs new memory.
        assert_eq!(*offset.get_or_insert(kmalloc.offset), kmalloc.offset);
    }
}

/// If there isn't enough memory to split a zone, the zones that were split have to be merged back.
#[test]
fn test_failed_split_is_reverted() {
    // Enough for the memory map and two zones, but not to split a zone down to a single page.
    let (_heap, mut kmalloc, mut buddy_allocator) = setup_with_heap(256, ZONE_SIZE, 2);

    for _ in 0..2 {
        assert_eq!(
            buddy_allocator.alloc::<MemCell<MEMZONE_SIZE>>(&mut kmalloc),
            Err(BuddyAllocatorError::AllocationFailed(
                AllocError::SplitError(SplitError::AllocError)
            ))
        );
        assert!(buddy_allocator.pages.head().unwrap().zone.is_free());
    }

    let zone = buddy_allocator
        .alloc::<MemZone512<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();

    // The same goes for `free`, the zone has to stay allocated.
    assert_eq!(
        buddy_allocator.free::<MemCell<MEMZONE_SIZE>>(&mut kmalloc, zone),
        Err(BuddyAllocatorError::FreeError(FreeError::SplitError(
            SplitError::AllocError
        )))
    );
    assert!(buddy_allocator.pages.head().unwrap().zone.is_full());
    buddy_allocator
        .free::<MemZone512<MEMZONE_SIZE>>(&mut kmalloc, zone)
        .unwrap();
}

/// The most memory that an allocation or a free can use.
#[test]
fn test_bootstrap_reserve() {
    let (_heap, mut kmalloc, mut buddy_allocator) = setup_with_heap(MEMZONE_SIZE, ZONE_SIZE, 3);
    let offset = kmalloc.offset;
    let zone = buddy_allocator
        .alloc::<MemZone512<MEMZONE_SIZE>>(&mut kmalloc)
        .unwrap();
    let new_zone = kmalloc.offset - offset;

    let offset = kmalloc.offset;
    buddy_allocator
        .free::<MemCell<MEMZONE_SIZE>>(&mut kmalloc, zone)
        .unwrap();
    let split = kmalloc.offset - offset;

    assert_eq!((new_zone, split), (40, 400));
    assert!(2 * (new_zone + split) <= BuddyAllocator::<MEMZONE_SIZE>::BOOTSTRAP_RESERVE);
}

/// Freeing pages needs memory to split the zones. This has to work even if all of the physical memory
/// was allocated, in which case the bootstrap allocator uses the pages that were just freed.
#[test]
fn test_refill_bootstrap_allocator() {
    const NUM_ZONES: usize = 4;

    let (_mem, base_addr) = aligned_memory(NUM_ZONES * ZONE_SIZE);
    let (_heap, mut kmalloc, mut buddy_allocator) =
        setup_with_heap(2 * MEMZONE_SIZE, base_addr, NUM_ZONES);
    let phys_to_virt = |addr| addr as *mut u8;

    let alloc = |kmalloc: &mut KMalloc, buddy: &mut BuddyAllocator<MEMZONE_SIZE>| {
        buddy.refill_bootstrap_allocator(kmalloc, phys_to_virt);
        buddy.alloc::<MemCell<MEMZONE_SIZE>>(kmalloc)
    };
    let write = |page: usize| unsafe { (page as *mut [usize; 512]).write([page; 512]) };
    let check = |page: usize| assert_eq!(unsafe { *(page as *const [usize; 512]) }, [page; 512]);

    // Use all of the physical memory.
    let mut pages = Vec::new();
    while let Ok(page) = alloc(&mut kmalloc, &mut buddy_allocator) {
        write(page);
        pages.push(page);
    }
    assert_eq!(pages.len(), (NUM_ZONES - 1) * 512);

    // This is the worst case: all of the zones are split, and none of them can be merged.
    let (freed, mut kept): (Vec<_>, Vec<_>) = pages.iter().partition(|&page| page / 4096 % 2 == 0);
    for &page in &freed {
        check(page);
        buddy_allocator.refill_bootstrap_allocator(&mut kmalloc, phys_to_virt);
        buddy_allocator
            .free::<MemCell<MEMZONE_SIZE>>(&mut kmalloc, page)
            .unwrap();
    }

    // Some of the pages are now used by the bootstrap allocator, the other ones can be allocated again.
    let num_kept = kept.len();
    while let Ok(page) = alloc(&mut kmalloc, &mut buddy_allocator) {
        write(page);
        kept.push(page);
    }
    let num_used = freed.len() - (kept.len() - num_kept);
    assert!((1..=16).contains(&num_used), "{num_used} pages were used");

    for &page in &kept {
        check(page);
        buddy_allocator.refill_bootstrap_allocator(&mut kmalloc, phys_to_virt);
        buddy_allocator
            .free::<MemCell<MEMZONE_SIZE>>(&mut kmalloc, page)
            .unwrap();
    }
}
