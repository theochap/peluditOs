use core::ptr::{self, NonNull};

use crate::{free_list::FreeList, kbox::KBox, kcell::KCell, krc::KRc, utils::NonZero};

/// The size of the blocks is a multiple of this value.
const BLOCK_ALIGN: usize = FreeList::MIN_BLOCK_SIZE;
/// There is a free list for each block size, up to 128 bytes. The bigger blocks aren't used again.
const NUM_FREE_LISTS: usize = 16;

#[derive(Debug)]
pub struct KMalloc {
    /// The virtual start address of the allocation space.
    pub(crate) start_addr: usize,

    /// The current offset of the allocation space.
    pub(crate) offset: usize,

    /// The virtual end address of the allocation space.
    pub(crate) end_addr: usize,

    /// The blocks that were freed. The list at index `i` contains the blocks of `(i + 1) * BLOCK_ALIGN` bytes.
    free_lists: [FreeList; NUM_FREE_LISTS],
}

/// The error returned when the allocator runs out of memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    OutOfMemory,
}

impl KMalloc {
    pub fn new(kalloc_start: usize, end_addr: usize) -> Self {
        Self {
            start_addr: kalloc_start,
            offset: 0,
            end_addr,
            free_lists: [const { FreeList::new() }; NUM_FREE_LISTS],
        }
    }

    /// The amount of memory left in the allocation space, without the blocks that were freed.
    pub fn remaining(&self) -> usize {
        self.end_addr - self.start_addr - self.offset
    }

    /// Replaces the allocation space, once there isn't enough memory left in the current one.
    ///
    /// What was allocated stays valid, and the blocks that were freed can still be used. The memory
    /// remaining in the previous allocation space is lost.
    pub fn grow(&mut self, start_addr: usize, end_addr: usize) {
        self.start_addr = start_addr;
        self.offset = 0;
        self.end_addr = end_addr;
    }

    /// Reserves memory at the end of the allocation space, and returns its address.
    #[inline(always)]
    fn bump(&mut self, size: usize, align: usize) -> Result<usize, Error> {
        // Get the next available address that is aligned.
        let next_addr = (self.start_addr + self.offset).next_multiple_of(align);

        // If the next address is greater than the end of the allocation space, return an error.
        // The allocator should then bump the memory map to make more space.
        if next_addr + size > self.end_addr {
            return Err(Error::OutOfMemory);
        }

        // Update the current offset, including the padding that was added to align the address.
        self.offset = next_addr + size - self.start_addr;

        Ok(next_addr)
    }

    /// Reserves memory for an array of the provided type and of size `num_elems`.
    #[inline(always)]
    pub fn reserve_array<T>(&mut self, num_elems: usize) -> Result<&'static mut [T], Error> {
        let addr = self.bump(size_of::<T>() * num_elems, align_of::<T>())?;

        let fat: *mut [T] = ptr::slice_from_raw_parts_mut(addr as *mut T, num_elems);
        Ok(unsafe { &mut *fat })
    }

    /// The size of the block that contains a value of the given type.
    const fn block_size<T>() -> usize {
        let size = size_of::<T>().next_multiple_of(BLOCK_ALIGN);
        if size == 0 { BLOCK_ALIGN } else { size }
    }

    /// The free list for the blocks that contain a value of the given type, if they aren't too big.
    #[inline(always)]
    fn free_list<T>(&mut self) -> Option<&mut FreeList> {
        self.free_lists
            .get_mut(Self::block_size::<T>() / BLOCK_ALIGN - 1)
    }

    /// Reserves memory for the given type but doesn't initialize it.
    #[inline(always)]
    fn reserve<T>(&mut self) -> Result<&'static mut T, Error> {
        let size = Self::block_size::<T>();
        let align = align_of::<T>().max(BLOCK_ALIGN);

        // Use a block that was freed, if there is one. They are only aligned to `BLOCK_ALIGN`.
        if align == BLOCK_ALIGN
            && let Some(block) = self.free_list::<T>().and_then(FreeList::pop)
        {
            // SAFETY: nothing else uses the block, and it has the right size and alignment for `T`.
            // It has to be zeroed, since `alloc` drops the previous value.
            unsafe {
                block.write_bytes(0, size);
                return Ok(block.cast().as_mut());
            }
        }

        let addr = self.bump(size, align)?;
        Ok(unsafe { &mut *(addr as *mut T) })
    }

    /// Allocates memory for the given type and initializes it with the given value.
    #[inline(always)]
    fn alloc<T: 'static>(&mut self, val: T) -> Result<&'static mut T, Error> {
        let ptr = self.reserve::<T>()?;

        *ptr = val;

        Ok(ptr)
    }

    /// Allocates a kbox that holds the given type at bootstrap time.
    ///
    /// This uses the initial bump allocator to put the kbox at a constant offset from the start of the bootstrap allocation space.
    pub fn new_box<T: 'static>(&mut self, addr: T) -> Result<KBox<T>, Error> {
        let ptr: &'static mut NonZero<T> = self.alloc(NonZero::NonZero(addr))?;

        // Return the kbox.
        Ok(KBox(ptr))
    }

    /// Frees a kbox and returns the value it contained.
    ///
    /// The memory can be used again by the next allocations of the same size.
    pub fn free_box<T: 'static>(&mut self, kbox: KBox<T>) -> T {
        let KBox(ptr) = kbox;
        let value = ptr.take();

        // Go through the address, because the block can be bigger than the value.
        let block = NonNull::new(ptr as *mut NonZero<T> as usize as *mut u8);

        if let Some(list) = self.free_list::<NonZero<T>>()
            && let Some(block) = block
        {
            // SAFETY: the block was allocated by `reserve`, so its size and alignment are valid for the
            // list. We own the kbox, so nothing else can access it.
            unsafe { list.push(block) };
        }

        value
    }

    pub fn new_rc<T: 'static>(&mut self, addr: T) -> Result<KRc<T>, Error> {
        let ptr: *mut NonZero<T> = self.alloc(NonZero::NonZero(addr))?;

        let ref_count = KCell::new(1);
        let ref_ptr: &'static KCell<usize> = self.alloc(ref_count)?;

        Ok(KRc {
            inner: ptr,
            ref_count: ref_ptr,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The padding added to align an allocation has to be accounted for, otherwise the next
    /// allocation overlaps with it.
    #[test]
    fn test_allocations_do_not_overlap() {
        let mut mem = vec![0_u64; 64];
        let start = mem.as_mut_ptr() as usize;
        let mut kmalloc = KMalloc::new(start, start + 512);

        let _ = kmalloc.reserve_array::<u8>(1).unwrap();
        let word = kmalloc.reserve_array::<u64>(1).unwrap().as_ptr() as usize;
        let byte = kmalloc.reserve_array::<u8>(1).unwrap().as_ptr() as usize;
        assert_eq!(word, start + 8);
        assert_eq!(byte, start + 16);

        let word = kmalloc.reserve::<u64>().unwrap() as *const u64 as usize;
        let byte = kmalloc.reserve::<u8>().unwrap() as *const u8 as usize;
        assert_eq!(word, start + 24);
        assert_eq!(byte, start + 32);
    }

    fn addr<T>(kbox: &KBox<T>) -> usize {
        &raw const **kbox as usize
    }

    #[test]
    fn test_free_box_reuses_memory() {
        let mut mem = vec![0_u64; 64];
        let start = mem.as_mut_ptr() as usize;
        let mut kmalloc = KMalloc::new(start, start + 512);

        // These boxes need blocks of 8 and 24 bytes.
        let bytes = [1_u8, 2, 3].map(|value| kmalloc.new_box(value).unwrap());
        let words = [[4_u64; 2], [5; 2]].map(|value| kmalloc.new_box(value).unwrap());
        let byte_addrs = bytes.each_ref().map(addr);
        let word_addrs = words.each_ref().map(addr);
        let offset = kmalloc.offset;

        assert_eq!(bytes.map(|kbox| kmalloc.free_box(kbox)), [1, 2, 3]);
        assert_eq!(words.map(|kbox| kmalloc.free_box(kbox)), [[4; 2], [5; 2]]);

        // The last blocks that were freed are used first, and only for the values that have the same size.
        let words = [[6_u64; 2], [7; 2]].map(|value| kmalloc.new_box(value).unwrap());
        let bytes = [8_u8, 9, 10].map(|value| kmalloc.new_box(value).unwrap());
        assert!(word_addrs.iter().rev().eq(&words.each_ref().map(addr)));
        assert!(byte_addrs.iter().rev().eq(&bytes.each_ref().map(addr)));
        assert_eq!(kmalloc.offset, offset);

        assert_eq!(words.map(|kbox| *kbox), [[6; 2], [7; 2]]);
        assert_eq!(bytes.map(|kbox| *kbox), [8, 9, 10]);

        // There aren't any free blocks left.
        let _ = kmalloc.new_box(11_u8).unwrap();
        assert_eq!(kmalloc.offset, offset + 8);
    }

    /// The free blocks are only aligned to 8 bytes.
    #[test]
    fn test_free_blocks_are_aligned() {
        #[repr(align(32))]
        struct Aligned(#[expect(unused)] u8);

        let mut mem = vec![0_u64; 64];
        let start = (mem.as_mut_ptr() as usize).next_multiple_of(32);
        let mut kmalloc = KMalloc::new(start, start + 256);

        // `NonZero<Aligned>` needs 64 bytes, the same as `NonZero<[u64; 7]>`.
        let _ = kmalloc.new_box(0_u8).unwrap();
        let words = kmalloc.new_box([1_u64; 7]).unwrap();
        assert_ne!(addr(&words) % 32, 0);
        kmalloc.free_box(words);

        let aligned = kmalloc.new_box(Aligned(2)).unwrap();
        assert_eq!(addr(&aligned) % 32, 0);
    }

    /// Allocating a block again shouldn't drop what it contained before.
    #[test]
    fn test_free_blocks_are_zeroed() {
        let mut mem = vec![0_u64; 64];
        let start = mem.as_mut_ptr() as usize;
        let mut kmalloc = KMalloc::new(start, start + 512);

        // Once they are freed, both words of the last block (the link to the other block, and `count`) are
        // valid addresses, so it looks like a `KRc`.
        let count = &*kmalloc.alloc(KCell::new(1000_usize)).unwrap();
        let rc = kmalloc.new_rc(1_u8).unwrap();
        let blocks = [(); 2].map(|_| kmalloc.new_box([&raw const *count as usize]).unwrap());
        for kbox in blocks {
            kmalloc.free_box(kbox);
        }

        let offset = kmalloc.offset;
        let _rc = kmalloc.new_box(rc).unwrap();
        assert_eq!(kmalloc.offset, offset, "the block wasn't used again");
        assert_eq!(count.get(), &1000);
    }

    #[test]
    fn test_grow() {
        let mut mem = vec![0_u64; 4];
        let start = mem.as_mut_ptr() as usize;
        let mut kmalloc = KMalloc::new(start, start + 16);

        let first = kmalloc.new_box(1_u8).unwrap();
        let second = kmalloc.new_box(2_u8).unwrap();
        assert_eq!(kmalloc.remaining(), 0);
        assert_eq!(kmalloc.new_box(3_u8), Err(Error::OutOfMemory));

        kmalloc.grow(start + 16, start + 32);
        assert_eq!(kmalloc.remaining(), 16);
        let third = kmalloc.new_box(3_u8).unwrap();
        assert_eq!([*first, *second, *third], [1, 2, 3]);
    }
}
