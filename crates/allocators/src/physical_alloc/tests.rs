use crate::kmalloc::{Error, KMalloc};
use crate::physical_alloc::buddy::{BuddyAllocator, BuddyAllocatorError};
use crate::physical_alloc::frame::Frame;
use crate::physical_alloc::memmap::{MemoryMap, MemoryMapEntry, MemoryMapKind};
use crate::physical_alloc::memzone::{
    AllocError, FreeError, MemCell, MemZone, MemZone2, MemZone8, MemZone64, MemZone128, MemZone256,
    MemZone512, MemZoneExt,
};
use crate::utils::NonZero;

// Let's allocate a 4KB memzone.
const MEMZONE_SIZE: usize = 4096;
/// The size of the zones handled by the buddy allocator (2MB).
const ZONE_SIZE: usize = 512 * MEMZONE_SIZE;

const MB: usize = 1 << 20;
const GB: usize = 1 << 30;

/// Tries to allocate a kbox on an existing memzone. Ensure that the kbox is
/// allocated in the memzone and that the data is stored correctly.
#[test]
fn test_allocate_memzone() {
    // The memory has to be aligned, otherwise the kbox isn't at the start of the memzone.
    let mut mem = vec![0_u64; MEMZONE_SIZE / size_of::<u64>()];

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

    assert_eq!(kbox.inner(), &expected_value);

    // The kbox has exclusive access to its memory, so we can't use it anymore after this.
    let mem_ptr = mem.as_ptr() as *const NonZero<&str>;
    let mem_bytes: &NonZero<&str> = unsafe { &*mem_ptr };
    assert_eq!(mem_bytes, &expected_value);
}

/// Creates a buddy allocator from the base address and the length of its memory regions.
///
/// The memory map is a stack: the kernel is in the first zone of the last region.
///
/// The buddy allocator never accesses the memory it manages, so we can use made up addresses. The vector contains the
/// state of the zones, it has to be kept alive for as long as the buddy allocator is used.
fn setup_buddy_allocator(
    regions: impl IntoIterator<Item = (usize, usize, MemoryMapKind)>,
) -> (Vec<u64>, BuddyAllocator<MEMZONE_SIZE>) {
    let mut heap = vec![0_u64; MB / size_of::<u64>()];
    let start = heap.as_mut_ptr() as usize;
    let mut kmalloc = KMalloc::new(start, start + MB);

    let mut memmap = MemoryMap::default();
    for (base_addr, length, kind) in regions {
        let entry = MemoryMapEntry {
            base_addr,
            length,
            kind,
        };
        memmap.push(&mut kmalloc, entry).unwrap();
    }

    let buddy_allocator = BuddyAllocator::new(&mut kmalloc, memmap).unwrap();
    (heap, buddy_allocator)
}

/// Creates a buddy allocator for a single region of 4 zones. The first one is reserved.
fn setup_single_region() -> (Vec<u64>, BuddyAllocator<MEMZONE_SIZE>) {
    setup_buddy_allocator([(ZONE_SIZE, 4 * ZONE_SIZE, MemoryMapKind::Usable)])
}

#[test]
fn test_new_buddy_allocator() {
    let (_heap, buddy_allocator) = setup_single_region();

    assert_eq!(buddy_allocator.start_addr, ZONE_SIZE);
    assert_eq!(
        *buddy_allocator.zones,
        [MemZone::Full, MemZone::Free, MemZone::Free, MemZone::Free]
    );
}

/// Tries to allocate a memzone using the buddy allocator.
#[test]
fn test_buddy_allocator_alloc() {
    let (_heap, mut buddy_allocator) = setup_single_region();

    // Let's allocate the full second zone.
    let frame = buddy_allocator.alloc::<MemZone512<MEMZONE_SIZE>>().unwrap();
    assert_eq!(frame.addr(), 2 * ZONE_SIZE);
    assert_eq!(
        *buddy_allocator.zones,
        [MemZone::Full, MemZone::Full, MemZone::Free, MemZone::Free]
    );

    buddy_allocator.free(frame).unwrap();
    assert!(buddy_allocator.zones[1].is_free());
}

#[test]
fn test_buddy_allocator_split() {
    let (_heap, mut buddy_allocator) = setup_single_region();

    // Let's allocate half a full zone, and ensure that the zone is only half full.
    let _frame = buddy_allocator.alloc::<MemZone256<MEMZONE_SIZE>>().unwrap();

    assert_eq!(
        buddy_allocator.zones[1],
        MemZone::Partial {
            left: MemZone::Full,
            right: MemZone::Free,
        }
    );
}

#[test]
fn test_buddy_alloc_free_with_consolidate() {
    let (_heap, mut buddy_allocator) = setup_single_region();

    // Let's allocate half a full zone, and a quarter full zone.
    let half = buddy_allocator.alloc::<MemZone256<MEMZONE_SIZE>>().unwrap();
    let quarter = buddy_allocator.alloc::<MemZone128<MEMZONE_SIZE>>().unwrap();

    // Ensure the zone is double splitted
    let partial = |left| MemZone::Partial {
        left,
        right: MemZone::Partial {
            left: MemZone::Full,
            right: MemZone::Free,
        },
    };
    assert_eq!(buddy_allocator.zones[1], partial(MemZone::Full));

    // Free the half full zone, only the right zone is allocated
    buddy_allocator.free(half).unwrap();
    assert_eq!(buddy_allocator.zones[1], partial(MemZone::Free));

    // Free both zones
    buddy_allocator.free(quarter).unwrap();
    assert!(buddy_allocator.zones[1].is_free());
}

/// Two pages that fill a zone get consolidated. Freeing one of them shouldn't free the other.
#[test]
fn test_free_keeps_consolidated_neighbour() {
    let (_heap, mut buddy_allocator) = setup_single_region();

    let first = buddy_allocator.alloc::<MemCell<MEMZONE_SIZE>>().unwrap();
    let second = buddy_allocator.alloc::<MemCell<MEMZONE_SIZE>>().unwrap();
    let first_addr = first.addr();
    assert_eq!(second.addr(), first_addr + MEMZONE_SIZE);

    buddy_allocator.free(first).unwrap();

    // The second page is still allocated, so the two pages can't be handed out together.
    let pair = buddy_allocator.alloc::<MemZone2<MEMZONE_SIZE>>().unwrap();
    assert_eq!(pair.addr(), first_addr + 2 * MEMZONE_SIZE);

    // The first page is free again.
    let page = buddy_allocator.alloc::<MemCell<MEMZONE_SIZE>>().unwrap();
    assert_eq!(page.addr(), first_addr);
}

/// A frame that isn't valid can only be created with `Frame::from_addr`, or with another allocator.
#[test]
fn test_free_rejects_invalid_frames() {
    let (_heap, mut buddy_allocator) = setup_single_region();

    // Keep a neighbour allocated so that the freed page isn't consolidated.
    let neighbour = buddy_allocator.alloc::<MemCell<MEMZONE_SIZE>>().unwrap();
    let page = buddy_allocator.alloc::<MemCell<MEMZONE_SIZE>>().unwrap();
    let addr = page.addr();

    // Not aligned to its size.
    for addr in [addr, addr + 1] {
        let frame = unsafe { Frame::<MemZone2<MEMZONE_SIZE>>::from_addr(addr) };
        assert_eq!(
            buddy_allocator.free(frame),
            Err(BuddyAllocatorError::FreeError(FreeError::InvalidOffset))
        );
    }

    // Larger than the allocation.
    let frame = unsafe { Frame::<MemZone8<MEMZONE_SIZE>>::from_addr(neighbour.addr()) };
    assert_eq!(
        buddy_allocator.free(frame),
        Err(BuddyAllocatorError::FreeError(FreeError::ZoneAlreadyFree))
    );

    // Double free.
    buddy_allocator.free(page).unwrap();
    let frame = unsafe { Frame::<MemCell<MEMZONE_SIZE>>::from_addr(addr) };
    assert_eq!(
        buddy_allocator.free(frame),
        Err(BuddyAllocatorError::FreeError(FreeError::ZoneAlreadyFree))
    );

    // Before the first zone, and after the last one.
    for addr in [0, 5 * ZONE_SIZE] {
        let frame = unsafe { Frame::<MemCell<MEMZONE_SIZE>>::from_addr(addr) };
        assert_eq!(
            buddy_allocator.free(frame),
            Err(BuddyAllocatorError::OffsetInvalid)
        );
    }

    // None of this changed what was allocated.
    buddy_allocator.free(neighbour).unwrap();
    assert!(buddy_allocator.zones[1].is_free());
}

/// Allocates all of the zones, checks their addresses, and frees them. The memory should then be available again.
fn check_zones(buddy_allocator: &mut BuddyAllocator<MEMZONE_SIZE>, expected: &[usize]) {
    for _ in 0..2 {
        let mut frames = Vec::new();
        while let Ok(frame) = buddy_allocator.alloc::<MemZone512<MEMZONE_SIZE>>() {
            frames.push(frame);
        }
        assert!(frames.iter().map(Frame::addr).eq(expected.iter().copied()));
        assert_eq!(
            buddy_allocator.alloc::<MemCell<MEMZONE_SIZE>>(),
            Err(BuddyAllocatorError::OutOfPhysicalMemoryPages)
        );

        // The memory that was freed is used first, wherever it is.
        for frame in frames.iter_mut().rev() {
            let addr = frame.addr();
            let zone = core::mem::replace(frame, unsafe { Frame::from_addr(0) });
            buddy_allocator.free(zone).unwrap();
            *frame = buddy_allocator.alloc().unwrap();
            assert_eq!(frame.addr(), addr);
        }

        for frame in frames {
            buddy_allocator.free(frame).unwrap();
        }
    }
}

/// The allocator should use all of the usable regions, but not the memory between them.
#[test]
fn test_alloc_across_memory_regions() {
    let (_heap, mut buddy_allocator) = setup_buddy_allocator([
        (6 * ZONE_SIZE, 2 * ZONE_SIZE, MemoryMapKind::Usable),
        (4 * ZONE_SIZE, 2 * ZONE_SIZE, MemoryMapKind::Reserved),
        (ZONE_SIZE, 3 * ZONE_SIZE, MemoryMapKind::Usable),
    ]);

    // The first zone of the last region contains the kernel.
    check_zones(&mut buddy_allocator, &[2, 3, 6, 7].map(|i| i * ZONE_SIZE));
}

/// Memory regions don't have to start on a 2MB boundary (on a PC, the main one starts at 1MB), but
/// the zones have to. The memory below 2MB should never be allocated.
#[test]
fn test_zones_are_aligned_in_unaligned_regions() {
    let (_heap, mut buddy_allocator) = setup_buddy_allocator([
        // Too small to contain a zone.
        (0, MB, MemoryMapKind::Usable),
        (GB / 2 + MB, 2 * MB, MemoryMapKind::Usable),
        (GB + MB, 4 * MB, MemoryMapKind::Usable),
        (MB, 8 * MB, MemoryMapKind::Usable),
    ]);

    assert_eq!(buddy_allocator.start_addr, 2 * MB);
    check_zones(&mut buddy_allocator, &[4 * MB, 6 * MB, GB + 2 * MB]);
}

/// The bootstrap allocator has to contain the state of all of the zones.
#[test]
fn test_new_buddy_allocator_out_of_memory() {
    let mut heap = [0_u64; 16];
    let start = heap.as_mut_ptr() as usize;
    let mut kmalloc = KMalloc::new(start, start + size_of_val(&heap));

    let entry = MemoryMapEntry {
        base_addr: ZONE_SIZE,
        length: 2 * ZONE_SIZE,
        kind: MemoryMapKind::Usable,
    };
    let memmap = MemoryMap::new(entry, &mut kmalloc).unwrap();

    let result = BuddyAllocator::<MEMZONE_SIZE>::new(&mut kmalloc, memmap);
    assert_eq!(result.err(), Some(Error::OutOfMemory));
}

/// Allocates and frees memory randomly, and compares the zone with a list of the pages that are used.
#[test]
fn test_random_allocations() {
    type Zone = MemZone512<MEMZONE_SIZE>;

    struct Size {
        pages: usize,
        alloc: fn(&mut Zone) -> Result<usize, AllocError>,
        free: fn(&mut Zone, usize) -> Result<(), FreeError>,
    }

    fn size<T: MemZoneExt<MEMZONE_SIZE>>() -> Size {
        Size {
            pages: T::SIZE / MEMZONE_SIZE,
            alloc: Zone::alloc::<T>,
            free: Zone::free::<T>,
        }
    }

    let sizes = [
        size::<MemCell<MEMZONE_SIZE>>(),
        size::<MemZone2<MEMZONE_SIZE>>(),
        size::<MemZone8<MEMZONE_SIZE>>(),
        size::<MemZone64<MEMZONE_SIZE>>(),
        size::<MemZone128<MEMZONE_SIZE>>(),
    ];

    // Xorshift, to always run the same test.
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = |max: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 32) as usize % max
    };

    let mut zone = Zone::Free;
    let mut used = [false; 512];
    let mut allocated = Vec::new();

    for i in 0..20_000 {
        // Alternate between filling the zone and emptying it.
        let is_filling = i / 1000 % 2 == 0;

        if random(4) < if is_filling { 3 } else { 1 } {
            let size = &sizes[random(sizes.len())];
            match (size.alloc)(&mut zone) {
                Ok(offset) => {
                    let page = offset / MEMZONE_SIZE;
                    assert_eq!(offset % (size.pages * MEMZONE_SIZE), 0);
                    assert!(used[page..page + size.pages].iter().all(|used| !used));
                    used[page..page + size.pages].fill(true);
                    allocated.push((offset, size));
                }
                Err(_) => assert!(
                    used.chunks(size.pages).all(|pages| pages.contains(&true)),
                    "there is enough memory for {} pages",
                    size.pages
                ),
            }
        } else if !allocated.is_empty() {
            let (offset, size) = allocated.swap_remove(random(allocated.len()));
            (size.free)(&mut zone, offset).unwrap();
            let page = offset / MEMZONE_SIZE;
            used[page..page + size.pages].fill(false);
        }

        // The zone has to be merged as soon as possible.
        assert_eq!(zone.is_full(), !used.contains(&false));
        assert_eq!(zone.is_free(), !used.contains(&true));
    }

    for (offset, size) in allocated {
        (size.free)(&mut zone, offset).unwrap();
    }
    assert!(zone.is_free());
}
