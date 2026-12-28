//! Physical memory of the kernel.
//!
//! The first GiB of physical memory is mapped at [`KERNEL_VMA`], see `boot/paging.s`. We don't use the
//! memory after that for now, since the kernel can't access it.
//!
//! The kernel is loaded at 2MiB. The first zone of the buddy allocator, from 2MiB to 4MiB, contains the
//! kernel followed by the bootstrap allocator, which holds the data structures of the buddy allocator. When
//! the bootstrap allocator runs out of memory, it gets more from the buddy allocator.

use core::{fmt::Write, ops::Range, ptr};

use pelu_alloc::{
    physical_alloc::{
        buddy::{BuddyAllocator, BuddyAllocatorError},
        memmap::{MemoryMap, MemoryMapEntry, MemoryMapKind},
        memzone::MemZoneExt,
    },
    structs::kmalloc::KMalloc,
};
use pelu_graphics::kprintln;
use pelu_multiboot::MultibootInfo;
use spin::Mutex;

/// The virtual address at which the physical memory is mapped. Has to match `link.ld`.
const KERNEL_VMA: usize = 0xffff_ffff_8000_0000;
/// The amount of physical memory that is mapped at `KERNEL_VMA`. Has to match `boot/paging.s`.
const MAPPED_MEMORY: usize = 1 << 30;
/// The physical memory that contains the kernel and the bootstrap allocator.
const KERNEL_ZONE: Range<usize> = 2 << 20..4 << 20;

unsafe extern "C" {
    /// The end of the kernel, defined in `link.ld`.
    static __kernel_end: u8;
}

struct PhysicalMemory {
    kmalloc: KMalloc,
    buddy_allocator: BuddyAllocator,
}

static PHYSICAL_MEMORY: Mutex<Option<PhysicalMemory>> = Mutex::new(None);

/// Returns the address at which the kernel can access the given physical address.
pub fn phys_to_virt(phys_addr: usize) -> *mut u8 {
    assert!(
        phys_addr < MAPPED_MEMORY,
        "physical address {phys_addr:#x} isn't mapped"
    );
    (KERNEL_VMA + phys_addr) as *mut u8
}

/// Initializes the physical memory allocator with the memory map from the bootloader.
///
/// # Safety
/// `multiboot_info` has to be the physical address of the multiboot2 information. This function has to
/// be called only once, since it overwrites the memory between the end of the kernel and 4MiB.
pub unsafe fn init(multiboot_info: usize) {
    let info = unsafe { MultibootInfo::from_ptr(phys_to_virt(multiboot_info)) }
        .expect("invalid multiboot information");
    let regions = info
        .memory_map()
        .expect("the bootloader didn't provide a memory map");

    // The bootstrap allocator uses the memory between the end of the kernel and the end of its zone.
    let heap_start = &raw const __kernel_end as usize;
    let heap_end = phys_to_virt(KERNEL_ZONE.end) as usize;
    assert!(heap_start < heap_end, "the kernel is too big");

    let info_range = info.as_bytes().as_ptr_range();
    assert!(
        info_range.end as usize <= heap_start || info_range.start as usize >= heap_end,
        "the multiboot information overlaps with the bootstrap allocator"
    );

    // The allocator drops the previous value of the memory it initializes, so it has to be zeroed.
    unsafe { ptr::write_bytes(heap_start as *mut u8, 0, heap_end - heap_start) };
    let mut kmalloc = KMalloc::new(heap_start, heap_end);

    let mut memmap = MemoryMap::default();
    let mut kernel_region = None;

    kprintln!("Usable memory:");
    for region in regions.filter(|region| region.usable) {
        let base_addr = region.base_addr as usize;
        let end_addr = base_addr.saturating_add(region.length as usize);
        kprintln!(
            "  {base_addr:#011x} - {end_addr:#011x} ({} KiB)",
            region.length / 1024
        );

        if base_addr >= MAPPED_MEMORY {
            continue;
        }

        let entry = MemoryMapEntry {
            base_addr,
            length: end_addr.min(MAPPED_MEMORY) - base_addr,
            kind: MemoryMapKind::Usable,
        };

        if base_addr <= KERNEL_ZONE.start && end_addr >= KERNEL_ZONE.end {
            kernel_region = Some(entry);
        } else {
            memmap
                .push(&mut kmalloc, entry)
                .expect("the memory map is too big");
        }
    }

    // The buddy allocator reserves the first zone of the region at the top of the memory map, so it has
    // to be the one that contains the kernel.
    let kernel_region = kernel_region.expect("the kernel isn't in usable memory");
    assert!(
        kernel_region.base_addr.next_multiple_of(KERNEL_ZONE.start) <= KERNEL_ZONE.start,
        "the kernel isn't in the first zone of its memory region"
    );
    memmap
        .push(&mut kmalloc, kernel_region)
        .expect("the memory map is too big");

    let buddy_allocator =
        BuddyAllocator::new(&mut kmalloc, memmap).expect("cannot create the buddy allocator");

    *PHYSICAL_MEMORY.lock() = Some(PhysicalMemory {
        kmalloc,
        buddy_allocator,
    });
}

/// Allocates a zone of physical memory, and returns its physical address.
///
/// The memory isn't initialized. Use [`phys_to_virt`] to access it.
pub fn alloc<Zone: MemZoneExt>() -> Result<usize, BuddyAllocatorError> {
    let mut memory = PHYSICAL_MEMORY.lock();
    let PhysicalMemory {
        kmalloc,
        buddy_allocator,
    } = memory.as_mut().expect("the memory isn't initialized");

    buddy_allocator.refill_bootstrap_allocator(kmalloc, phys_to_virt);
    buddy_allocator.alloc::<Zone>(kmalloc)
}

/// Frees a zone of physical memory that was allocated with [`alloc`].
pub fn free<Zone: MemZoneExt>(phys_addr: usize) -> Result<(), BuddyAllocatorError> {
    let mut memory = PHYSICAL_MEMORY.lock();
    let PhysicalMemory {
        kmalloc,
        buddy_allocator,
    } = memory.as_mut().expect("the memory isn't initialized");

    // Freeing a part of a zone can split it, which needs memory.
    buddy_allocator.refill_bootstrap_allocator(kmalloc, phys_to_virt);
    buddy_allocator.free::<Zone>(kmalloc, phys_addr)
}

/// Checks that we can allocate, access and free physical memory.
pub fn self_test() {
    use pelu_alloc::physical_alloc::memzone::{MemCell, MemZone512};

    /// Fills a zone with values that depend on their address.
    fn fill<Zone: MemZoneExt>(phys_addr: usize) {
        for addr in (phys_addr..phys_addr + Zone::SIZE).step_by(size_of::<usize>()) {
            unsafe { phys_to_virt(addr).cast::<usize>().write_volatile(!addr) };
        }
    }

    fn check<Zone: MemZoneExt>(phys_addr: usize) {
        for addr in (phys_addr..phys_addr + Zone::SIZE).step_by(size_of::<usize>()) {
            let value = unsafe { phys_to_virt(addr).cast::<usize>().read_volatile() };
            assert_eq!(
                value, !addr,
                "wrong value at the physical address {addr:#x}"
            );
        }
    }

    let page = alloc::<MemCell>().unwrap();
    let other_page = alloc::<MemCell>().unwrap();
    let large_page = alloc::<MemZone512>().unwrap();
    kprintln!("Allocated pages at {page:#x}, {other_page:#x} and {large_page:#x} (2MiB)");

    // Fill all of them before checking them, to make sure that they don't overlap.
    fill::<MemCell>(page);
    fill::<MemCell>(other_page);
    fill::<MemZone512>(large_page);
    check::<MemCell>(page);
    check::<MemCell>(other_page);
    check::<MemZone512>(large_page);

    // A page that was freed can be allocated again, but the other one is still in use.
    free::<MemCell>(page).unwrap();
    assert_eq!(alloc::<MemCell>(), Ok(page));

    free::<MemCell>(page).unwrap();
    free::<MemCell>(other_page).unwrap();
    free::<MemZone512>(large_page).unwrap();
}
