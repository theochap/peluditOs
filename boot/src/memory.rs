//! Physical memory and heap of the kernel.
//!
//! The virtual memory of the kernel is split in three parts:
//! - [`DIRECT_MAP`] contains all of the usable physical memory, see [`phys_to_virt`]. It also contains the registers of
//!   the devices that we use, and the tables of the firmware. See [`map_registers`] and [`map_firmware_table`].
//! - [`VIRTUAL_MEMORY`] is used to map pages, see [`map`]. It's followed by the stack of the kernel.
//! - [`KERNEL_VMA`] contains the kernel and the VGA buffer. `boot/paging.s` maps the first GiB of physical
//!   memory there, and [`init`] only keeps what the kernel uses.
//!
//! The kernel is loaded at 2MiB. It's followed by a copy of the multiboot2 information, and by the first page tables of
//! the direct map. The buddy allocator reserves the zones that contain them, see [`kernel_zones`]. The rest of the last
//! one is then given to the buddy allocator.
//!
//! Each part of the kernel only allows what it needs, see [`kernel_page_flags`]. Nothing is writable and executable.
//!
//! The types of the `alloc` crate (`String`, `Vec`, `Box`...) can be used after calling [`init`].

use alloc::{boxed::Box, string::String, vec::Vec};
use core::{
    alloc::{GlobalAlloc, Layout},
    arch::asm,
    fmt::Write,
    iter::StepBy,
    ops::Range,
    ptr::{self, NonNull},
    slice,
};

use pelu_alloc::{
    address_translator::{AddressSpace, AddressTranslationError, MapError, Page, PageFlags},
    heap::Heap,
    physical_alloc::{
        buddy::{BuddyAllocator, BuddyAllocatorError},
        frame::{Frame, FrameAllocator},
        memmap::{MemoryMapEntry, MemoryMapKind},
        memzone::{MemCell, MemZone512, MemZoneExt},
    },
};
use pelu_graphics::{VGA_BUFFER_ADDRESS, kprintln};
use pelu_interrupts::{InterruptMutex, Registers};
use pelu_multiboot::MultibootInfo;

use crate::faults;

const GIB: usize = 1 << 30;

/// The maximum amount of physical memory that the kernel can use, which has to be a power of two. The rest is ignored.
///
/// This can be changed to support bigger computers. It only reserves virtual addresses: this is the size of
/// [`DIRECT_MAP`], and of [`VIRTUAL_MEMORY`] with the stack of the kernel.
const MAX_PHYSICAL_MEMORY: usize = 256 * GIB;

/// The virtual address at which the kernel is mapped. Has to match `link.ld`.
const KERNEL_VMA: usize = 0xffff_ffff_8000_0000;
/// The amount of physical memory that is mapped at `KERNEL_VMA` during the boot. Has to match `boot/paging.s`.
const BOOT_MAPPED_MEMORY: usize = GIB;
/// The physical address at which the kernel is loaded. Has to match `link.ld`.
const KERNEL_START: usize = 2 << 20;
/// The memory needed after the kernel for the first page tables. Has to match `link.ld`.
const BOOTSTRAP_MEMORY: usize = 64 << 10;

/// The first address of the last entry of the P4 table, which maps the kernel. The other mappings are before it.
const MAPPINGS_END: usize = 0xffff_ff80_0000_0000;
/// The virtual memory in which the physical memory is mapped.
const DIRECT_MAP: Range<usize> =
    MAPPINGS_END - 2 * MAX_PHYSICAL_MEMORY..MAPPINGS_END - MAX_PHYSICAL_MEMORY;
/// The virtual memory in which the kernel can map pages.
pub const VIRTUAL_MEMORY: Range<usize> = DIRECT_MAP.end..KERNEL_STACK_GUARD.start;
/// The page below the stack of the kernel. It's never mapped, to detect the stack overflows.
pub const KERNEL_STACK_GUARD: Range<usize> = KERNEL_STACK.start - PAGE_SIZE..KERNEL_STACK.start;
const KERNEL_STACK: Range<usize> = MAPPINGS_END - KERNEL_STACK_SIZE..MAPPINGS_END;
const KERNEL_STACK_SIZE: usize = 64 << 10;

/// The first address of the second half of the virtual memory. The first half is for the user programs.
const KERNEL_HALF_START: usize = 0xffff_8000_0000_0000;
const _: () = {
    assert!(
        MAX_PHYSICAL_MEMORY.is_power_of_two(),
        "MAX_PHYSICAL_MEMORY has to be a power of two"
    );
    assert!(
        MAX_PHYSICAL_MEMORY >= 4 * GIB,
        "MAX_PHYSICAL_MEMORY has to be at least 4GiB, to access the registers of the APIC"
    );
    assert!(
        MAX_PHYSICAL_MEMORY <= (MAPPINGS_END - KERNEL_HALF_START) / 2,
        "MAX_PHYSICAL_MEMORY is too big for the kernel half of the virtual memory"
    );

    // The first page tables map the first GiB, and the state of the zones of the buddy allocator. A P2 table maps 1GiB
    // and a P3 table 512GiB. There is one more of each because the zones can cross a boundary.
    let zones_size = MAX_PHYSICAL_MEMORY / LARGE_PAGE_SIZE * size_of::<MemZone512>();
    let num_tables = 2 + zones_size.div_ceil(GIB) + 1 + zones_size.div_ceil(512 * GIB) + 1;
    assert!(
        num_tables * PAGE_SIZE <= BOOTSTRAP_MEMORY,
        "BOOTSTRAP_MEMORY is too small for the first page tables"
    );
};

const PAGE_SIZE: usize = <MemCell as MemZoneExt>::SIZE;
const LARGE_PAGE_SIZE: usize = <MemZone512 as MemZoneExt>::SIZE;

// The parts of the kernel, defined in `link.ld`. Each of them starts on its own page.
unsafe extern "C" {
    /// The boot code and its data are before this.
    static __text_start: u8;
    static __rodata_start: u8;
    static __data_start: u8;
    static __kernel_end: u8;
}

struct Memory {
    buddy_allocator: BuddyAllocator,
    heap: Heap,
    address_space: AddressSpace,
    /// The physical memory that is mapped for the kernel, see [`kernel_zones`].
    kernel_zones: Range<usize>,
    info: MultibootInfo<'static>,
}

/// The handlers of the interrupts can also allocate memory, so this has to be an [`InterruptMutex`].
static MEMORY: InterruptMutex<Option<Memory>> = InterruptMutex::new(None);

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

/// Returns the address at which the kernel can access the given physical address, which has to be in usable memory.
pub fn phys_to_virt(phys_addr: usize) -> *mut u8 {
    assert!(
        phys_addr < MAX_PHYSICAL_MEMORY,
        "physical address {phys_addr:#x} isn't mapped"
    );
    (DIRECT_MAP.start + phys_addr) as *mut u8
}

/// Initializes the physical memory allocator and the heap with the memory map from the bootloader. Returns a copy of
/// the information from the bootloader.
///
/// # Safety
/// `multiboot_info` has to be the physical address of the multiboot2 information. This function has to
/// be called only once, since it overwrites the memory after the kernel.
pub unsafe fn init(multiboot_info: usize) -> MultibootInfo<'static> {
    // SAFETY: the caller guarantees that the address is valid, and that we only call this once.
    let (info, info_end) = unsafe { copy_multiboot_info(multiboot_info) };
    let kernel_zones = kernel_zones(info_end);
    let regions = usable_regions(info);

    kprintln!("Usable memory:");
    for region in regions.clone() {
        let size = (region.end - region.start) / 1024;
        kprintln!(
            "  {:#011x} - {:#011x} ({size} KiB)",
            region.start,
            region.end
        );
    }

    // We can only use the memory that fits in the direct map.
    let regions = regions
        .map(|region| region.start..region.end.min(MAX_PHYSICAL_MEMORY))
        .filter(|region| !region.is_empty());

    let zones = zones_memory(regions.clone(), kernel_zones.end);

    // SAFETY: the tables were created by `boot/paging.s`, and they only map the kernel. The new ones come from the
    // zones of the kernel. All of them are mapped at `KERNEL_VMA`.
    let mut address_space =
        unsafe { AddressSpace::new(p4_table_addr(), KERNEL_VMA, VIRTUAL_MEMORY, flush_tlb) };

    // SAFETY: we only call this once, and we don't use the memory after the multiboot information for anything else.
    let mut bootstrap_frames = unsafe { BootstrapFrames::new(info_end..kernel_zones.end) };

    // The buddy allocator needs the direct map, and the direct map needs memory for its page tables. Start with what is
    // needed to create the buddy allocator: the memory of its zones, and the first GiB for the next page tables.
    map_physical_memory(&mut address_space, &mut bootstrap_frames, zones.clone());
    for region in regions.clone() {
        let end = region.end.min(BOOT_MAPPED_MEMORY);
        map_physical_memory(&mut address_space, &mut bootstrap_frames, region.start..end);
    }

    // SAFETY: same as above. The tables are in the zones of the kernel, which are now in the direct map.
    let mut address_space =
        unsafe { AddressSpace::new(p4_table_addr(), DIRECT_MAP.start, VIRTUAL_MEMORY, flush_tlb) };

    // SAFETY: we only call this once, and `zones` is in the direct map.
    let mut buddy_allocator =
        unsafe { create_buddy_allocator(regions.clone(), zones, kernel_zones.clone()) };

    // From now on, the page tables come from the buddy allocator. Give it the pages that we didn't use.
    while let Ok(frame) = bootstrap_frames.alloc() {
        buddy_allocator
            .free(frame)
            .expect("the zones of the kernel aren't reserved");
    }

    // Map the rest of the physical memory.
    for region in regions {
        map_physical_memory(
            &mut address_space,
            &mut LowFrames(&mut buddy_allocator),
            region,
        );
    }

    // From now on, the memory after the kernel is only accessed through the direct map.
    for phys_addr in (kernel_zones.end..BOOT_MAPPED_MEMORY).step_by(LARGE_PAGE_SIZE) {
        // SAFETY: the kernel and the copy of the multiboot information end before this.
        unsafe { address_space.unmap_unowned::<MemZone512>(KERNEL_VMA + phys_addr) }
            .expect("the physical memory wasn't mapped during the boot");
    }
    protect_kernel(
        &mut address_space,
        &mut buddy_allocator,
        kernel_zones.clone(),
        info_end,
    );

    *MEMORY.lock() = Some(Memory {
        buddy_allocator,
        heap: Heap::new(DIRECT_MAP.start),
        address_space,
        kernel_zones,
        info,
    });
    info
}

/// Returns the zones of physical memory to reserve for the kernel.
///
/// They contain everything until `used_end`, the end of the memory that is already in use, and the first page tables.
fn kernel_zones(used_end: usize) -> Range<usize> {
    KERNEL_START..(used_end + BOOTSTRAP_MEMORY).next_multiple_of(LARGE_PAGE_SIZE)
}

/// Returns what is allowed for a page of the kernel, from its physical address, or `None` if it shouldn't be mapped.
///
/// `info_end` is the end of the copy of the multiboot2 information, which is right after the kernel.
fn kernel_page_flags(phys_addr: usize, info_end: usize) -> Option<PageFlags> {
    let [text, rodata, data, kernel_end] = [
        &raw const __text_start,
        &raw const __rodata_start,
        &raw const __data_start,
        &raw const __kernel_end,
    ]
    .map(|symbol| symbol as usize - KERNEL_VMA);
    let virt_addr = KERNEL_VMA + phys_addr;

    if phys_addr < text {
        // The boot code isn't used anymore. We're still using its stack and its page tables.
        Some(PageFlags::READ_WRITE)
    } else if phys_addr < rodata {
        Some(PageFlags::READ_EXECUTE)
    } else if phys_addr < data {
        Some(PageFlags::READ_ONLY)
    } else if faults::backup_stack_guard().contains(&virt_addr) {
        None
    } else if faults::idt_page().contains(&virt_addr) {
        Some(PageFlags::READ_ONLY)
    } else if phys_addr < kernel_end {
        Some(PageFlags::READ_WRITE)
    } else if phys_addr < info_end {
        Some(PageFlags::READ_ONLY)
    } else {
        None
    }
}

/// Only allows what each part of the kernel needs. Until this, all of its memory is writable and executable.
///
/// The same memory is also in the direct map, so this has to be done twice.
fn protect_kernel(
    address_space: &mut AddressSpace,
    allocator: &mut BuddyAllocator,
    kernel_zones: Range<usize>,
    info_end: usize,
) {
    let kernel = |virt_addr| kernel_page_flags(virt_addr - KERNEL_VMA, info_end);
    let direct_map = |virt_addr| {
        let phys_addr = virt_addr - DIRECT_MAP.start;
        if phys_addr >= info_end {
            // This was given to the buddy allocator, or contains page tables.
            return Some(PageFlags::READ_WRITE);
        }
        // The code is never executed from there.
        let flags = kernel_page_flags(phys_addr, info_end)?;
        Some(PageFlags {
            executable: false,
            ..flags
        })
    };
    // The VGA buffer is the only thing that we use before the kernel.
    let before_kernel =
        |virt_addr| (virt_addr == VGA_BUFFER_ADDRESS as usize).then_some(PageFlags::READ_WRITE);

    let mut result = Ok(());
    for zone in kernel_zones.step_by(LARGE_PAGE_SIZE) {
        // SAFETY: the linker puts everything in the right part, and nothing else is used.
        result = result.and_then(|()| unsafe {
            address_space.split_unowned(allocator, KERNEL_VMA + zone, kernel)?;
            address_space.split_unowned(allocator, DIRECT_MAP.start + zone, direct_map)
        });
    }
    for zone in (0..KERNEL_START).step_by(LARGE_PAGE_SIZE) {
        // SAFETY: same as above.
        result = result.and_then(|()| unsafe {
            address_space.split_unowned(allocator, KERNEL_VMA + zone, before_kernel)
        });
    }
    result.expect("cannot protect the memory of the kernel");
}

/// Copies the multiboot2 information after the kernel, and returns it with the physical address of its end.
///
/// The bootloader can put it anywhere, including in the memory that we're about to use.
///
/// # Safety
/// `phys_addr` has to be the physical address of the multiboot2 information. This can only be called once, before using
/// the memory after the kernel.
unsafe fn copy_multiboot_info(phys_addr: usize) -> (MultibootInfo<'static>, usize) {
    assert!(
        phys_addr < BOOT_MAPPED_MEMORY,
        "the multiboot information isn't mapped"
    );
    let ptr = (KERNEL_VMA + phys_addr) as *const u8;
    // SAFETY: the address is valid, and the memory is mapped until `BOOT_MAPPED_MEMORY`.
    let info = unsafe { MultibootInfo::from_ptr(ptr, BOOT_MAPPED_MEMORY - phys_addr) }
        .expect("invalid multiboot information");

    let size = info.as_bytes().len();
    let kernel_end = &raw const __kernel_end as usize - KERNEL_VMA;

    // Check this before writing anything after the kernel.
    let kernel_zones = kernel_zones(kernel_end + size);
    assert!(
        kernel_zones.end <= BOOT_MAPPED_MEMORY,
        "the multiboot information is too big"
    );
    assert!(
        usable_regions(info)
            .any(|region| { region.start <= kernel_zones.start && region.end >= kernel_zones.end }),
        "the kernel isn't in usable memory"
    );

    let copy = (KERNEL_VMA + kernel_end) as *mut u8;
    // SAFETY: nothing else uses the memory after the kernel, and we just checked that it's mapped and usable.
    // The information may already be there, but it's allowed to overlap with its copy. We don't use `info` after this.
    unsafe { ptr::copy(ptr, copy, size) };
    // SAFETY: this is the same information. Nothing will change it, since we only use the memory after it.
    let info = unsafe { MultibootInfo::from_ptr(copy, size) }.expect("the copy is valid");
    (info, kernel_end + size)
}

/// Returns the regions of the physical memory that the kernel can use.
fn usable_regions<'a>(
    info: MultibootInfo<'a>,
) -> impl Iterator<Item = Range<usize>> + Clone + use<'a> {
    info.memory_map()
        .expect("the bootloader didn't provide a memory map")
        .filter(|region| region.usable)
        .map(|region| {
            let start = region.base_addr as usize;
            start..start.saturating_add(region.length as usize)
        })
}

/// The free pages at the end of the zones of the kernel. They are used for the page tables until the buddy allocator is
/// ready.
struct BootstrapFrames(StepBy<Range<usize>>);

impl BootstrapFrames {
    /// # Safety
    /// This can only be called once for this physical memory, and nothing else can use it. It has to end at a multiple of
    /// the size of a page.
    unsafe fn new(memory: Range<usize>) -> Self {
        Self((memory.start.next_multiple_of(PAGE_SIZE)..memory.end).step_by(PAGE_SIZE))
    }
}

impl FrameAllocator<MemCell> for BootstrapFrames {
    fn alloc(&mut self) -> Result<Frame<MemCell>, BuddyAllocatorError> {
        let addr = self
            .0
            .next()
            .ok_or(BuddyAllocatorError::OutOfPhysicalMemoryPages)?;
        // SAFETY: nothing else uses this memory, and each page is only returned once.
        Ok(unsafe { Frame::from_addr(addr) })
    }

    fn free(&mut self, _frame: Frame<MemCell>) -> Result<(), BuddyAllocatorError> {
        // Creating the direct map doesn't free anything, so we don't have to use the memory again.
        Ok(())
    }
}

/// Creates the page tables while most of the physical memory isn't mapped yet.
///
/// The buddy allocator uses the first addresses that are free, so this only fails if the first GiB is full. Each GiB of
/// physical memory only needs one page.
struct LowFrames<'a>(&'a mut BuddyAllocator);

impl FrameAllocator<MemCell> for LowFrames<'_> {
    fn alloc(&mut self) -> Result<Frame<MemCell>, BuddyAllocatorError> {
        let frame = self.0.alloc::<MemCell>()?;
        if frame.addr() + PAGE_SIZE > BOOT_MAPPED_MEMORY {
            self.0.free(frame)?;
            return Err(BuddyAllocatorError::OutOfPhysicalMemoryPages);
        }
        Ok(frame)
    }

    fn free(&mut self, frame: Frame<MemCell>) -> Result<(), BuddyAllocatorError> {
        self.0.free(frame)
    }
}

/// Maps physical memory in [`DIRECT_MAP`], if it isn't already mapped.
fn map_physical_memory(
    address_space: &mut AddressSpace,
    allocator: &mut impl FrameAllocator<MemCell>,
    memory: Range<usize>,
) {
    let start = memory.start - memory.start % LARGE_PAGE_SIZE;
    for phys_addr in (start..memory.end).step_by(LARGE_PAGE_SIZE) {
        // SAFETY: the direct map isn't used for anything else.
        let result = unsafe {
            address_space.map_unowned::<MemZone512>(
                allocator,
                DIRECT_MAP.start + phys_addr,
                phys_addr,
                PageFlags::READ_WRITE,
            )
        };
        match result {
            Ok(()) | Err(MapError::AlreadyMapped) => {}
            Err(error) => panic!("cannot map the physical memory: {error:?}"),
        }
    }
}

/// Describes usable memory for the buddy allocator.
fn memory_map_entry(region: Range<usize>) -> MemoryMapEntry {
    MemoryMapEntry {
        base_addr: region.start,
        length: region.end - region.start,
        kind: MemoryMapKind::Usable,
    }
}

/// Returns the physical memory to use for the state of the zones of the buddy allocator. This is at the end of the
/// biggest region, after `kernel_end`.
fn zones_memory(
    regions: impl Iterator<Item = Range<usize>> + Clone,
    kernel_end: usize,
) -> Range<usize> {
    let num_zones = <BuddyAllocator>::num_zones(regions.clone().map(memory_map_entry));
    let biggest_region = regions
        .max_by_key(|region| region.end - region.start)
        .expect("there is no usable memory");

    // This often fits in the memory after the last 2MiB zone of the region, which we can't use for something else.
    let end = biggest_region.end - biggest_region.end % PAGE_SIZE;
    let size = (num_zones * size_of::<MemZone512>()).next_multiple_of(PAGE_SIZE);
    let start = end.saturating_sub(size);
    assert!(
        start >= biggest_region.start.max(kernel_end),
        "there isn't enough memory for the buddy allocator"
    );
    start..end
}

/// Creates the buddy allocator, and stores the state of its zones in `zones`. It can't allocate the `reserved` memory.
///
/// # Safety
/// This can only be called once. `zones` has to be mapped in the direct map, and nothing else can use it.
unsafe fn create_buddy_allocator(
    regions: impl Iterator<Item = Range<usize>> + Clone,
    zones: Range<usize>,
    reserved: Range<usize>,
) -> BuddyAllocator {
    // Remove the memory of the zones from its region.
    let regions = regions.map(|region| {
        let end = if region.contains(&zones.start) {
            zones.start
        } else {
            region.end
        };
        memory_map_entry(region.start..end)
    });

    // SAFETY: the caller guarantees that we can use this memory. It's aligned to a page, and doesn't have to be
    // initialized.
    let zones = unsafe {
        slice::from_raw_parts_mut(
            phys_to_virt(zones.start).cast(),
            zones.len() / size_of::<MemZone512>(),
        )
    };
    BuddyAllocator::new(zones, regions, reserved).expect("cannot create the buddy allocator")
}

/// Returns the physical address of the P4 table that the CPU is using.
fn p4_table_addr() -> usize {
    let cr3: usize;
    // SAFETY: this only reads a register.
    unsafe { asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags)) };
    // The first bits are flags.
    cr3 & !(PAGE_SIZE - 1)
}

/// Removes a virtual address from the TLB. The CPU will read the page tables again the next time it's used.
fn flush_tlb(virt_addr: usize) {
    // SAFETY: this doesn't change what is mapped. The compiler assumes that this accesses the memory, so it writes the
    // page tables before this.
    unsafe { asm!("invlpg [{}]", in(reg) virt_addr, options(nostack, preserves_flags)) };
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

/// Maps a page in [`VIRTUAL_MEMORY`]. The frame is returned if there is an error.
pub fn map<P: Page>(
    virt_addr: usize,
    frame: Frame<P>,
    flags: PageFlags,
) -> Result<(), (MapError, Frame<P>)> {
    let mut memory = MEMORY.lock();
    let memory = memory.as_mut().expect("the memory isn't initialized");
    memory
        .address_space
        .map(&mut memory.buddy_allocator, virt_addr, frame, flags)
}

/// Maps the stack of the kernel and returns its top. This can only be called once.
pub fn map_kernel_stack() -> usize {
    let mut memory = MEMORY.lock();
    let memory = memory.as_mut().expect("the memory isn't initialized");
    for virt_addr in KERNEL_STACK.step_by(PAGE_SIZE) {
        let frame = memory
            .buddy_allocator
            .alloc::<MemCell>()
            .expect("there isn't enough memory for the stack");
        // SAFETY: we own the frame, and this memory is only used for the stack.
        unsafe {
            memory.address_space.map_unowned::<MemCell>(
                &mut memory.buddy_allocator,
                virt_addr,
                frame.into_addr(),
                PageFlags::READ_WRITE,
            )
        }
        .expect("cannot map the stack");
    }
    KERNEL_STACK.end
}

/// Unmaps a page that was mapped with [`map`], and returns its physical memory.
///
/// # Safety
/// Nothing can use the memory of the page anymore.
pub unsafe fn unmap<P: Page>(virt_addr: usize) -> Result<Frame<P>, MapError> {
    let mut memory = MEMORY.lock();
    let memory = memory.as_mut().expect("the memory isn't initialized");
    unsafe { memory.address_space.unmap(virt_addr) }
}

/// Maps a page of registers in [`DIRECT_MAP`]. Returns `None` if this isn't possible, for example if this is in usable
/// memory.
///
/// # Safety
/// Same as [`Platform::map_registers`](pelu_interrupts::Platform::map_registers).
pub unsafe fn map_registers(phys_addr: usize) -> Option<Registers> {
    if phys_addr >= MAX_PHYSICAL_MEMORY {
        return None;
    }
    let ptr = phys_to_virt(phys_addr);

    let mut memory = MEMORY.lock();
    let memory = memory.as_mut().expect("the memory isn't initialized");
    // SAFETY: this virtual address is only for this physical address. Both are aligned to a page, or this returns an
    // error. It also returns an error if this is in usable memory, because it's already mapped.
    unsafe {
        memory.address_space.map_unowned::<MemCell>(
            &mut memory.buddy_allocator,
            ptr as usize,
            phys_addr,
            PageFlags::REGISTERS,
        )
    }
    .ok()?;
    // SAFETY: we just mapped this page without any cache, and we never unmap it. The caller guarantees that it contains
    // registers which can't corrupt the memory.
    NonNull::new(ptr).map(|ptr| unsafe { Registers::new(ptr) })
}

/// Maps a part of a table of the firmware in [`DIRECT_MAP`]. Returns `None` if this isn't possible, or if it's in the
/// memory that the kernel uses.
///
/// # Safety
/// This has to be memory that nothing changes.
pub unsafe fn map_firmware_table(phys_addr: usize, size: usize) -> Option<&'static [u8]> {
    let end = phys_addr.checked_add(size)?;
    if end > MAX_PHYSICAL_MEMORY {
        return None;
    }

    let mut memory = MEMORY.lock();
    let memory = memory.as_mut().expect("the memory isn't initialized");
    if usable_regions(memory.info).any(|region| phys_addr < region.end && region.start < end) {
        return None;
    }

    let start = phys_addr - phys_addr % PAGE_SIZE;
    for page in (start..end).step_by(PAGE_SIZE) {
        // SAFETY: this virtual address is only for this physical address, and both are aligned to a page.
        let result = unsafe {
            memory.address_space.map_unowned::<MemCell>(
                &mut memory.buddy_allocator,
                DIRECT_MAP.start + page,
                page,
                PageFlags::READ_ONLY,
            )
        };
        match result {
            // The tables are often next to each other, or next to the usable memory.
            Ok(()) | Err(MapError::AlreadyMapped) => {}
            Err(_) => return None,
        }
    }
    // SAFETY: we just mapped this memory and we never unmap it. The caller guarantees that nothing changes it.
    Some(unsafe { slice::from_raw_parts(phys_to_virt(phys_addr), size) })
}

/// Translates a virtual address into a physical address.
pub fn translate(virt_addr: usize) -> Result<usize, AddressTranslationError> {
    MEMORY
        .lock()
        .as_ref()
        .expect("the memory isn't initialized")
        .address_space
        .translate(virt_addr)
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

/// Checks that we can change the page tables.
pub fn paging_self_test() {
    // Get two pages that aren't next to each other.
    let [first, unused, second] = [(); 3].map(|_| alloc::<MemCell>().unwrap());
    free(unused);
    let phys_addrs = [first.addr(), second.addr()];

    // Map them next to each other, and use them as a single array.
    let virt_addr = VIRTUAL_MEMORY.start;
    map(virt_addr, first, PageFlags::READ_WRITE).unwrap();
    map(virt_addr + PAGE_SIZE, second, PageFlags::READ_WRITE).unwrap();
    kprintln!(
        "Mapped the pages {:#x} and {:#x} at {virt_addr:#x}",
        phys_addrs[0],
        phys_addrs[1]
    );

    const WORDS_PER_PAGE: usize = PAGE_SIZE / size_of::<usize>();
    for i in 0..2 * WORDS_PER_PAGE {
        // SAFETY: both pages are mapped, and nothing else uses them.
        unsafe { (virt_addr as *mut usize).add(i).write_volatile(i) };
    }

    // The values should be in the physical pages.
    for i in 0..2 * WORDS_PER_PAGE {
        let phys_addr = phys_addrs[i / WORDS_PER_PAGE] + i % WORDS_PER_PAGE * size_of::<usize>();
        assert_eq!(translate(virt_addr + i * size_of::<usize>()), Ok(phys_addr));
        // SAFETY: same as above.
        let value = unsafe { phys_to_virt(phys_addr).cast::<usize>().read_volatile() };
        assert_eq!(value, i);
    }

    for (i, phys_addr) in phys_addrs.into_iter().enumerate() {
        // SAFETY: we don't use the pages anymore.
        let frame = unsafe { unmap::<MemCell>(virt_addr + i * PAGE_SIZE) }.unwrap();
        assert_eq!(frame.addr(), phys_addr);
        free(frame);
    }
    assert!(translate(virt_addr).is_err());

    // The direct map and the kernel aren't in the memory that we can change.
    for start in [DIRECT_MAP.start, KERNEL_VMA] {
        let phys_addr = KERNEL_START + 0x1234;
        assert_eq!(translate(start + phys_addr), Ok(phys_addr));
        assert_eq!(
            unsafe { unmap::<MemZone512>(start) },
            Err(MapError::InvalidAddress)
        );
    }
    // Nothing can be mapped below the stack.
    let page = alloc::<MemCell>().unwrap();
    let (error, page) = map(KERNEL_STACK_GUARD.start, page, PageFlags::READ_WRITE).unwrap_err();
    assert_eq!(error, MapError::InvalidAddress);
    assert!(translate(KERNEL_STACK_GUARD.start).is_err());
    free(page);

    // All of the kernel is mapped. The rest of the physical memory is only in the direct map.
    let memory = MEMORY.lock();
    let memory = memory.as_ref().expect("the memory isn't initialized");
    let address_space = &memory.address_space;
    let info = memory.info.as_bytes().as_ptr_range();
    let info_end = info.end as usize - KERNEL_VMA;
    assert_eq!(
        address_space.translate(info.end as usize - 1),
        Ok(info_end - 1)
    );
    for unused in [
        info_end.next_multiple_of(PAGE_SIZE),
        memory.kernel_zones.end,
    ] {
        assert!(address_space.translate(KERNEL_VMA + unused).is_err());
        assert_eq!(
            address_space.translate(DIRECT_MAP.start + unused),
            Ok(unused)
        );
    }

    // Nothing is mapped below the backup stack.
    let guard = faults::backup_stack_guard();
    let phys_addr = guard.start - KERNEL_VMA;
    for start in [KERNEL_VMA, DIRECT_MAP.start] {
        assert!(address_space.translate(start + phys_addr).is_err());
        let stack = phys_addr + PAGE_SIZE;
        assert_eq!(address_space.translate(start + stack), Ok(stack));
    }
}
