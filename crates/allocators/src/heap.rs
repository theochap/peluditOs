//! The heap of the kernel, for objects of any size.
//!
//! The size of the blocks is a power of two. The ones that are smaller than a page come from free lists, and the other
//! ones from the buddy allocator.

use core::{alloc::Layout, ptr::NonNull};

use crate::{
    free_list::FreeList,
    physical_alloc::{
        buddy::BuddyAllocator,
        frame::Frame,
        memzone::{DEFAULT_MEM_CELL_SIZE, MemCell},
    },
};

const PAGE_SIZE: usize = DEFAULT_MEM_CELL_SIZE;
/// There is a free list for each block size, from 8 bytes to half a page.
const NUM_FREE_LISTS: usize = (PAGE_SIZE / FreeList::MIN_BLOCK_SIZE).ilog2() as usize;

#[derive(Debug)]
pub struct Heap {
    /// The list at index `i` contains the blocks of `FreeList::MIN_BLOCK_SIZE << i` bytes.
    free_lists: [FreeList; NUM_FREE_LISTS],
    /// The difference between the virtual and the physical address of the memory.
    phys_offset: usize,
}

impl Heap {
    /// Creates an empty heap. It uses the memory of the buddy allocator, which has to be mapped at `phys_offset`.
    pub const fn new(phys_offset: usize) -> Self {
        Self {
            free_lists: [const { FreeList::new() }; NUM_FREE_LISTS],
            phys_offset,
        }
    }

    /// Returns the size of the block used for the given layout. The blocks are aligned to their size.
    pub fn block_size(layout: Layout) -> usize {
        layout
            .size()
            .max(layout.align())
            .max(FreeList::MIN_BLOCK_SIZE)
            .next_power_of_two()
    }

    /// Returns the free list for a block size, or `None` if the blocks aren't smaller than a page.
    fn free_list(&mut self, block_size: usize) -> Option<&mut FreeList> {
        let index = (block_size / FreeList::MIN_BLOCK_SIZE).ilog2() as usize;
        self.free_lists.get_mut(index)
    }

    /// Allocates memory for the given layout. The memory isn't initialized.
    ///
    /// Returns `None` if there isn't enough memory, or if the layout is bigger than 2MB.
    pub fn alloc(
        &mut self,
        buddy_allocator: &mut BuddyAllocator,
        layout: Layout,
    ) -> Option<NonNull<u8>> {
        let phys_offset = self.phys_offset;
        let size = Self::block_size(layout);

        let Some(free_list) = self.free_list(size) else {
            let addr = buddy_allocator.alloc_size(size).ok()?;
            return NonNull::new((addr + phys_offset) as *mut u8);
        };

        if let Some(block) = free_list.pop() {
            return Some(block);
        }

        // Split a new page in blocks. Use the first one, and add the other ones to the list.
        let page = buddy_allocator.alloc::<MemCell>().ok()?.into_addr() + phys_offset;
        for block in (page..page + PAGE_SIZE).step_by(size).skip(1).rev() {
            if let Some(block) = NonNull::new(block as *mut u8) {
                // SAFETY: we own the page. Its blocks are aligned to their size, and don't overlap.
                unsafe { free_list.push(block) };
            }
        }
        NonNull::new(page as *mut u8)
    }

    /// Frees memory that was allocated with [`Self::alloc`].
    ///
    /// The pages that were split in blocks are never given back to the buddy allocator.
    ///
    /// # Safety
    /// The memory has to come from this heap, with the same layout and the same buddy allocator. It can't be used
    /// after this.
    pub unsafe fn dealloc(
        &mut self,
        buddy_allocator: &mut BuddyAllocator,
        ptr: NonNull<u8>,
        layout: Layout,
    ) {
        let phys_offset = self.phys_offset;
        let size = Self::block_size(layout);

        match self.free_list(size) {
            Some(free_list) => unsafe { free_list.push(ptr) },
            None => unsafe {
                buddy_allocator
                    .free_size(ptr.as_ptr() as usize - phys_offset, size)
                    .expect("the memory wasn't allocated by the heap")
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        kmalloc::KMalloc,
        physical_alloc::memmap::{MemoryMap, MemoryMapEntry, MemoryMapKind},
    };

    const MB: usize = 1 << 20;

    /// Memory for `num_zones` zones of 2MB. The first zone is reserved, it contains the state of the zones.
    struct Memory {
        _memory: Vec<u64>,
        buddy_allocator: BuddyAllocator,
        heap: Heap,
    }

    impl Memory {
        fn new(num_zones: usize) -> Self {
            // The heap accesses the memory, so we can't use made up addresses. Use an offset to check that the virtual and
            // the physical addresses aren't mixed up.
            let mut memory = vec![0_u64; (num_zones + 1) * 2 * MB / size_of::<u64>()];
            let start = (memory.as_mut_ptr() as usize).next_multiple_of(2 * MB);
            let base_addr = 2 * MB;

            let mut kmalloc = KMalloc::new(start, start + 2 * MB);
            let entry = MemoryMapEntry {
                base_addr,
                length: num_zones * 2 * MB,
                kind: MemoryMapKind::Usable,
            };
            let memmap = MemoryMap::new(entry, &mut kmalloc).unwrap();

            Self {
                _memory: memory,
                buddy_allocator: BuddyAllocator::new(&mut kmalloc, memmap).unwrap(),
                heap: Heap::new(start - base_addr),
            }
        }

        fn alloc(&mut self, size: usize, align: usize) -> Option<Block> {
            let layout = Layout::from_size_align(size, align).unwrap();
            let ptr = self.heap.alloc(&mut self.buddy_allocator, layout)?;
            assert_eq!(ptr.as_ptr() as usize % align, 0);
            Some(Block { ptr, layout })
        }

        fn free(&mut self, block: Block) {
            unsafe {
                self.heap
                    .dealloc(&mut self.buddy_allocator, block.ptr, block.layout)
            };
        }
    }

    struct Block {
        ptr: NonNull<u8>,
        layout: Layout,
    }

    impl Block {
        /// The first and the last bytes of the block. This is enough to find the blocks that overlap.
        fn bytes(&mut self) -> [*mut u8; 2] {
            let ptr = self.ptr.as_ptr();
            [ptr, unsafe { ptr.add(self.layout.size() - 1) }]
        }

        fn fill(&mut self, value: u8) {
            for byte in self.bytes() {
                unsafe { byte.write(value) };
            }
        }

        fn check(&mut self, value: u8) {
            for byte in self.bytes() {
                assert_eq!(unsafe { byte.read() }, value);
            }
        }
    }

    #[test]
    fn test_block_size() {
        let block_size =
            |size, align| Heap::block_size(Layout::from_size_align(size, align).unwrap());

        assert_eq!(block_size(1, 1), 8);
        assert_eq!(block_size(8, 8), 8);
        assert_eq!(block_size(9, 1), 16);
        assert_eq!(block_size(4, 64), 64);
        assert_eq!(block_size(2049, 1), 4096);
        assert_eq!(block_size(2 * MB, 1), 2 * MB);
    }

    /// The memory that is freed has to be used again, for all of the sizes.
    #[test]
    fn test_memory_is_reused() {
        let mut memory = Memory::new(2);

        for size in [1, 24, 128, 2048, 2049, 4096, 10_000, MB] {
            let block = memory.alloc(size, 1).unwrap();
            let ptr = block.ptr;
            memory.free(block);

            let block = memory.alloc(size, 1).unwrap();
            assert_eq!(block.ptr, ptr, "size {size}");
            memory.free(block);
        }
    }

    #[test]
    fn test_out_of_memory() {
        let mut memory = Memory::new(2);
        assert!(memory.alloc(2 * MB + 1, 1).is_none());

        let block = memory.alloc(2 * MB, 1).unwrap();
        assert!(memory.alloc(1, 1).is_none());
        assert!(memory.alloc(4096, 1).is_none());

        memory.free(block);
        assert!(memory.alloc(1, 1).is_some());
    }

    /// Allocates and frees blocks randomly, and checks that they don't overlap.
    #[test]
    fn test_random_allocations() {
        let mut memory = Memory::new(3);

        // Xorshift, to always run the same test.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |max: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as usize % max
        };

        let mut blocks = Vec::new();
        for i in 0..20_000 {
            if random(5) < 3 {
                // Use as many small blocks as big ones.
                let max_size = 1 << random(17);
                let size = 1 + random(max_size);
                let align = 1 << random(8);
                if let Some(mut block) = memory.alloc(size, align) {
                    block.fill(i as u8);
                    blocks.push((block, i as u8));
                }
            } else if !blocks.is_empty() {
                let (mut block, value) = blocks.swap_remove(random(blocks.len()));
                block.check(value);
                memory.free(block);
            }
        }

        assert!(blocks.len() > 100);
        for (mut block, value) in blocks {
            block.check(value);
            memory.free(block);
        }
    }
}
