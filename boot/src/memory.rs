//! Physical memory and heap of the kernel.
//!
//! The first GiB of physical memory is mapped at [`KERNEL_VMA`], see `boot/paging.s`. We don't use the
//! memory after that for now, since the kernel can't access it.
//!
//! The kernel is loaded at 2MiB. The first zone of the buddy allocator, from 2MiB to 4MiB, contains the
//! kernel followed by the bootstrap allocator, which holds the data structures of the buddy allocator. The rest
//! of the zone is given to the buddy allocator.
//!
//! The types of the `alloc` crate (`String`, `Vec`, `Box`...) can be used after calling [`init`].

use alloc::{boxed::Box, string::String, vec::Vec};
use core::{
    alloc::{GlobalAlloc, Layout},
    fmt::Write,
    ops::Range,
    ptr::{self, NonNull},
};

use pelu_alloc::{
    heap::Heap,
    physical_alloc::{
        buddy::{BuddyAllocator, BuddyAllocatorError},
        frame::Frame,
        memmap::{MemoryMap, MemoryMapEntry, MemoryMapKind},
        memzone::{MemCell, MemZone512, MemZoneExt},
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
const PAGE_SIZE: usize = <MemCell as MemZoneExt>::SIZE;
/// The physical memory that contains the kernel and the bootstrap allocator.
const KERNEL_ZONE: Range<usize> = 2 << 20..4 << 20;

unsafe extern "C" {
    /// The end of the kernel, defined in `link.ld`.
    static __kernel_end: u8;
}

struct Memory {
    buddy_allocator: BuddyAllocator,
    heap: Heap,
}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

/// The allocator used by the `alloc` crate.
struct KernelAllocator;

#[global_allocator]
static GLOBAL_ALLOCATOR: KernelAllocator = KernelAllocator;

// SAFETY: the blocks of the heap are valid for their layout, and they don't overlap.
unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // This isn't allowed to panic, so return a null pointer if the memory isn't initialized.
        MEMORY
            .lock()
            .as_mut()
            .and_then(|memory| memory.heap.alloc(&mut memory.buddy_allocator, layout))
            .map_or(ptr::null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if let Some(memory) = MEMORY.lock().as_mut()
            && let Some(ptr) = NonNull::new(ptr)
        {
            unsafe {
                memory
                    .heap
                    .dealloc(&mut memory.buddy_allocator, ptr, layout)
            };
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller guarantees that the new size is valid for this alignment.
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };

        // The blocks are often bigger than what was requested.
        if Heap::block_size(new_layout) == Heap::block_size(layout) {
            return ptr;
        }

        unsafe {
            let new_ptr = self.alloc(new_layout);
            if !new_ptr.is_null() {
                ptr::copy_nonoverlapping(ptr, new_ptr, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
            new_ptr
        }
    }
}

/// Returns the address at which the kernel can access the given physical address.
pub fn phys_to_virt(phys_addr: usize) -> *mut u8 {
    assert!(
        phys_addr < MAPPED_MEMORY,
        "physical address {phys_addr:#x} isn't mapped"
    );
    (KERNEL_VMA + phys_addr) as *mut u8
}

/// Initializes the physical memory allocator and the heap with the memory map from the bootloader.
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

    let mut buddy_allocator =
        BuddyAllocator::new(&mut kmalloc, memmap).expect("cannot create the buddy allocator");

    // The bootstrap allocator isn't needed anymore, so give the pages it didn't use to the buddy allocator.
    let unused_start = KERNEL_ZONE.end - kmalloc.remaining();
    for page in (unused_start.next_multiple_of(PAGE_SIZE)..KERNEL_ZONE.end).step_by(PAGE_SIZE) {
        // SAFETY: the page is in the zone that was reserved for the kernel, and nothing uses it.
        buddy_allocator
            .free(unsafe { Frame::<MemCell>::from_addr(page) })
            .expect("the kernel zone isn't reserved");
    }

    *MEMORY.lock() = Some(Memory {
        buddy_allocator,
        heap: Heap::new(KERNEL_VMA),
    });
}

/// Allocates a zone of physical memory.
///
/// The memory isn't initialized. Use [`phys_to_virt`] to access it.
pub fn alloc<Zone: MemZoneExt>() -> Result<Frame<Zone>, BuddyAllocatorError> {
    MEMORY
        .lock()
        .as_mut()
        .expect("the memory isn't initialized")
        .buddy_allocator
        .alloc()
}

/// Frees a zone of physical memory that was allocated with [`alloc`].
pub fn free<Zone: MemZoneExt>(frame: Frame<Zone>) {
    MEMORY
        .lock()
        .as_mut()
        .expect("the memory isn't initialized")
        .buddy_allocator
        .free(frame)
        .expect("the frame wasn't allocated by the buddy allocator");
}

/// Checks that we can allocate, access and free physical memory.
pub fn self_test() {
    /// The addresses of all the words of a frame.
    fn words<Zone: MemZoneExt>(frame: &Frame<Zone>) -> impl Iterator<Item = usize> + use<Zone> {
        (frame.addr()..frame.addr() + Zone::SIZE).step_by(size_of::<usize>())
    }

    /// Fills a frame with values that depend on their address.
    fn fill<Zone: MemZoneExt>(frame: &Frame<Zone>) {
        for addr in words(frame) {
            unsafe { phys_to_virt(addr).cast::<usize>().write_volatile(!addr) };
        }
    }

    fn check<Zone: MemZoneExt>(frame: &Frame<Zone>) {
        for addr in words(frame) {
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
    kprintln!(
        "Allocated pages at {:#x}, {:#x} and {:#x} (2MiB)",
        page.addr(),
        other_page.addr(),
        large_page.addr()
    );

    // Fill all of them before checking them, to make sure that they don't overlap.
    fill(&page);
    fill(&other_page);
    fill(&large_page);
    check(&page);
    check(&other_page);
    check(&large_page);

    // A page that was freed can be allocated again, but the other one is still in use.
    let addr = page.addr();
    free(page);
    let page = alloc::<MemCell>().unwrap();
    assert_eq!(page.addr(), addr);

    free(page);
    free(other_page);
    free(large_page);
}

/// Checks that the types of the `alloc` crate can be used.
pub fn heap_self_test() {
    let boxed = Box::new(0x1234_u64);

    // This is reallocated several times, first from the free lists and then from the buddy allocator.
    let numbers: Vec<usize> = {
        let mut numbers = Vec::new();
        numbers.extend(0..10);
        (10..100_000).for_each(|number| numbers.push(number));
        numbers
    };
    let mut text = String::new();
    for number in &numbers[..1000] {
        write!(text, "{number},").expect("cannot write to a string");
    }

    assert!(numbers.iter().copied().eq(0..100_000));
    assert!(
        text.split_terminator(',')
            .map(|number| number.parse::<usize>())
            .eq((0..1000).map(Ok))
    );
    assert_eq!(*boxed, 0x1234);

    // The memory that is freed is used again.
    let addr = &raw const *boxed;
    drop(boxed);
    assert_eq!(&raw const *Box::new(0_u64), addr);
}
