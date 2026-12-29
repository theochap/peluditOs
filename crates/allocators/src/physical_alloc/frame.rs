use core::marker::PhantomData;

use crate::physical_alloc::buddy::BuddyAllocatorError;

/// An allocator of physical memory, for the memzones of type `T`.
///
/// The buddy allocator implements this for all of the memzones. The other allocators can support some of them only, so
/// using the wrong size doesn't compile:
/// ```compile_fail,E0277
/// use pelu_alloc::physical_alloc::{
///     buddy::BuddyAllocatorError,
///     frame::{Frame, FrameAllocator},
///     memzone::{MemCell, MemZone512},
/// };
///
/// struct Pages;
///
/// impl FrameAllocator<MemCell> for Pages {
///     fn alloc(&mut self) -> Result<Frame<MemCell>, BuddyAllocatorError> {
///         Err(BuddyAllocatorError::OutOfPhysicalMemoryPages)
///     }
///
///     fn free(&mut self, _frame: Frame<MemCell>) -> Result<(), BuddyAllocatorError> {
///         Ok(())
///     }
/// }
///
/// fn alloc_large_page(allocator: &mut impl FrameAllocator<MemZone512>) {
///     let _ = allocator.alloc();
/// }
///
/// alloc_large_page(&mut Pages);
/// ```
pub trait FrameAllocator<T> {
    fn alloc(&mut self) -> Result<Frame<T>, BuddyAllocatorError>;

    fn free(&mut self, frame: Frame<T>) -> Result<(), BuddyAllocatorError>;
}

/// Physical memory that was allocated by the buddy allocator. `T` is the type of the memzone it uses.
///
/// This owns the memory, so it can't be copied. The memory is leaked if the frame is dropped without being freed.
///
/// A frame can't be freed twice:
/// ```compile_fail,E0382
/// use pelu_alloc::physical_alloc::{buddy::BuddyAllocator, memzone::MemCell};
///
/// fn double_free(buddy_allocator: &mut BuddyAllocator) {
///     let page = buddy_allocator.alloc::<MemCell>().unwrap();
///     buddy_allocator.free(page).unwrap();
///     buddy_allocator.free(page).unwrap();
/// }
/// ```
///
/// Or with a different size:
/// ```compile_fail,E0308
/// use pelu_alloc::physical_alloc::{buddy::BuddyAllocator, memzone::{MemCell, MemZone512}};
///
/// fn wrong_size(buddy_allocator: &mut BuddyAllocator) {
///     let page = buddy_allocator.alloc::<MemCell>().unwrap();
///     buddy_allocator.free::<MemZone512>(page).unwrap();
/// }
/// ```
#[derive(Debug, PartialEq, Eq)]
#[must_use = "the memory is leaked if the frame isn't freed"]
pub struct Frame<T> {
    addr: usize,
    memzone: PhantomData<T>,
}

impl<T> Frame<T> {
    /// The physical address of the memory.
    pub fn addr(&self) -> usize {
        self.addr
    }

    /// Returns the physical address of the memory without freeing it. This is useful to store it in a page table.
    pub fn into_addr(self) -> usize {
        self.addr
    }

    /// Takes back the ownership of the memory.
    ///
    /// # Safety
    /// The address has to come from [`Self::into_addr`], called on a frame of the same type. It can only be used once.
    /// It can also be the address of memory that the buddy allocator reserved, once nothing uses it anymore.
    pub unsafe fn from_addr(addr: usize) -> Self {
        Self {
            addr,
            memzone: PhantomData,
        }
    }
}
