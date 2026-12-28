//! Kernel free list.
//! Keeps track of the blocks of memory that were freed, to be able to allocate them again.

use core::ptr::NonNull;

/// The start of a free block.
struct FreeBlock {
    next: Option<NonNull<FreeBlock>>,
}

/// A list of free blocks that have the same size.
///
/// The links are stored inside of the free blocks, so the list doesn't need to allocate memory.
#[derive(Debug, Default)]
pub struct FreeList {
    head: Option<NonNull<FreeBlock>>,
}

// SAFETY: the list owns its blocks, nothing else can access them while they are in the list.
unsafe impl Send for FreeList {}

impl FreeList {
    /// The minimum size of a block, which has to be able to contain a link. This is also the alignment of the blocks.
    pub const MIN_BLOCK_SIZE: usize = size_of::<FreeBlock>();

    pub const fn new() -> Self {
        Self { head: None }
    }

    /// Adds a block to the list.
    ///
    /// # Safety
    /// The block has to be aligned to [`Self::MIN_BLOCK_SIZE`] and to contain at least as many bytes.
    /// It can't be used until it's returned by [`Self::pop`].
    pub unsafe fn push(&mut self, block: NonNull<u8>) {
        let block = block.cast::<FreeBlock>();
        unsafe { block.write(FreeBlock { next: self.head }) };
        self.head = Some(block);
    }

    /// Removes the last block that was added to the list. Its content is unspecified.
    pub fn pop(&mut self) -> Option<NonNull<u8>> {
        let block = self.head?;
        // SAFETY: the blocks of the list are valid, and start with a link that was written by `push`.
        self.head = unsafe { block.read() }.next;
        Some(block.cast())
    }
}
