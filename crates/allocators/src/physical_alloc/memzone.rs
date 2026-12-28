pub const DEFAULT_MEM_CELL_SIZE: usize = 1 << 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocError {
    MemZoneNotFree,
    MemZoneTooSmall {
        required_size: usize,
        available_size: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreeError {
    ZoneAlreadyFree,
    InvalidOffset,
}

pub trait MemZoneExt<const BASE: usize = DEFAULT_MEM_CELL_SIZE>: 'static {
    const SIZE: usize;

    /// Returns a mask that can be used to get the offset of a chunk of memory from the start of the memzone.
    const SIZE_MASK: usize = Self::SIZE - 1;

    /// Creates a new memzone with the given value.
    fn new(is_free: bool) -> Self;

    fn size(&self) -> usize {
        Self::SIZE
    }

    fn is_free(&self) -> bool;

    fn is_full(&self) -> bool;

    fn is_partial(&self) -> bool {
        !self.is_free() && !self.is_full()
    }

    /// Allocates a chunk of memory from the memzone.
    ///
    /// Returns the offset of the allocated chunk compared to the start of the memzone.
    fn alloc<T: MemZoneExt<BASE>>(&mut self) -> Result<usize, AllocError>;

    /// Frees a chunk of memory from the memzone.
    ///
    /// Is going to try to free the chunk of memory located at "offset".
    /// The offset is relative to the start of the memzone.
    ///
    /// ## Invariant
    /// This chunk of memory should always be full. We should traverse the memory zones down
    /// until we find a fully allocated chunk of memory.
    fn free<M: MemZoneExt<BASE>>(&mut self, offset: usize) -> Result<(), FreeError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemCell<const SIZE: usize = DEFAULT_MEM_CELL_SIZE> {
    Free,
    Full,
}

impl<const SIZE: usize> MemZoneExt<SIZE> for MemCell<SIZE> {
    const SIZE: usize = SIZE;

    fn new(free: bool) -> Self {
        if free { Self::Free } else { Self::Full }
    }

    fn is_free(&self) -> bool {
        matches!(self, Self::Free)
    }

    fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }

    fn alloc<T: MemZoneExt<SIZE>>(&mut self) -> Result<usize, AllocError> {
        if self.is_full() {
            return Err(AllocError::MemZoneNotFree);
        }

        if T::SIZE > Self::SIZE {
            return Err(AllocError::MemZoneTooSmall {
                required_size: T::SIZE,
                available_size: Self::SIZE,
            });
        }

        *self = Self::Full;

        Ok(0)
    }

    /// Frees a chunk of memory from the memzone.
    ///
    /// In this case, offset is always 0.
    fn free<M: MemZoneExt<SIZE>>(&mut self, offset: usize) -> Result<(), FreeError> {
        if offset != 0 || M::SIZE > Self::SIZE {
            return Err(FreeError::InvalidOffset);
        }

        if self.is_free() {
            return Err(FreeError::ZoneAlreadyFree);
        }

        *self = Self::Free;
        Ok(())
    }
}

/// A memzone that contains 64 cells. Each of them uses a single bit, which is set if the cell is full.
///
/// This is equivalent to splitting a [`MemZone`] into cells, but it's a lot smaller and faster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemCells64<const SIZE: usize = DEFAULT_MEM_CELL_SIZE>(u64);

impl<const SIZE: usize> MemCells64<SIZE> {
    /// Returns a mask with the bits used by the first chunk of memory of the given type.
    const fn mask<T: MemZoneExt<SIZE>>() -> u64 {
        u64::MAX >> (u64::BITS as usize - T::SIZE / SIZE)
    }
}

impl<const SIZE: usize> MemZoneExt<SIZE> for MemCells64<SIZE> {
    const SIZE: usize = 64 * SIZE;

    fn new(free: bool) -> Self {
        Self(if free { 0 } else { u64::MAX })
    }

    fn is_free(&self) -> bool {
        self.0 == 0
    }

    fn is_full(&self) -> bool {
        self.0 == u64::MAX
    }

    fn alloc<T: MemZoneExt<SIZE>>(&mut self) -> Result<usize, AllocError> {
        if T::SIZE > Self::SIZE {
            return Err(AllocError::MemZoneTooSmall {
                required_size: T::SIZE,
                available_size: Self::SIZE,
            });
        }

        // The chunks have to be aligned to their size.
        for offset in (0..Self::SIZE).step_by(T::SIZE) {
            let mask = Self::mask::<T>() << (offset / SIZE);
            if self.0 & mask == 0 {
                self.0 |= mask;
                return Ok(offset);
            }
        }

        Err(AllocError::MemZoneNotFree)
    }

    fn free<M: MemZoneExt<SIZE>>(&mut self, offset: usize) -> Result<(), FreeError> {
        if offset + M::SIZE > Self::SIZE || offset & M::SIZE_MASK != 0 {
            return Err(FreeError::InvalidOffset);
        }

        let mask = Self::mask::<M>() << (offset / SIZE);
        if self.0 & mask != mask {
            return Err(FreeError::ZoneAlreadyFree);
        }

        self.0 &= !mask;
        Ok(())
    }
}

/// A memzone that can be split into two smaller ones.
///
/// Both sides are stored inside of the memzone, so splitting it doesn't need to allocate memory.
#[derive(Debug, PartialEq, Eq)]
pub enum MemZone<const BASE: usize, T: MemZoneExt<BASE>> {
    Free,
    Full,
    Partial { left: T, right: T },
}

// 8 words for the cells, and 4 for the variants of the zones: the compiler stores the variants of the bigger zones in
// the unused values of the smaller ones. This isn't guaranteed, so check it.
const _: () = assert!(size_of::<MemZone512>() == 96);

impl<const BASE: usize, T: MemZoneExt<BASE>> MemZone<BASE, T> {
    fn split(&mut self) {
        let is_free = self.is_free();
        *self = Self::Partial {
            left: T::new(is_free),
            right: T::new(is_free),
        };
    }

    /// Merges both sides of the memzone if they are free, or if they are full.
    fn consolidate(&mut self) {
        match self {
            Self::Partial { left, right } if left.is_free() && right.is_free() => {
                *self = Self::Free;
            }

            Self::Partial { left, right } if left.is_full() && right.is_full() => {
                *self = Self::Full;
            }

            _ => {
                // Do nothing.
            }
        }
    }
}

impl<const BASE: usize, T: MemZoneExt<BASE>> MemZoneExt<BASE> for MemZone<BASE, T> {
    const SIZE: usize = 2 * T::SIZE;

    fn new(free: bool) -> Self {
        if free {
            MemZone::<BASE, T>::Free
        } else {
            MemZone::<BASE, T>::Full
        }
    }

    fn is_free(&self) -> bool {
        matches!(self, Self::Free)
    }

    fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }

    fn alloc<M: MemZoneExt<BASE>>(&mut self) -> Result<usize, AllocError> {
        if M::SIZE > Self::SIZE {
            return Err(AllocError::MemZoneTooSmall {
                required_size: M::SIZE,
                available_size: Self::SIZE,
            });
        }

        match self {
            Self::Full => Err(AllocError::MemZoneNotFree),

            Self::Partial { left, right } => {
                let offset = match left.alloc::<M>() {
                    Ok(offset) => offset,
                    Err(_) => {
                        // If the left side failed, we need to allocate on the right side.
                        // We need to add the size of the left side to the offset to get the correct offset on the right side.
                        T::SIZE + right.alloc::<M>()?
                    }
                };

                // We need to consolidate the memzone to ensure that the left and right sides are not split.
                self.consolidate();

                Ok(offset)
            }

            // If the memzone is free and the size is the same as the required size, we can allocate the whole memzone.
            Self::Free if M::SIZE == Self::SIZE => {
                *self = Self::Full;
                Ok(0)
            }

            // If the memzone is free, we need to split it and try again.
            Self::Free => {
                self.split();
                self.alloc::<M>()
            }
        }
    }

    fn free<M: MemZoneExt<BASE>>(&mut self, offset: usize) -> Result<(), FreeError> {
        match self {
            // If the memzone is free, we can't free anything.
            Self::Free => Err(FreeError::ZoneAlreadyFree),

            // The chunk to free has to fit in the memzone, and to be aligned to its size.
            _ if offset + M::SIZE > Self::SIZE || offset & M::SIZE_MASK != 0 => {
                Err(FreeError::InvalidOffset)
            }

            // If the memzone is full and has the size of the chunk to free, we should free the whole memzone.
            Self::Full if M::SIZE == Self::SIZE => {
                *self = Self::Free;
                Ok(())
            }

            Self::Partial { left, right } => {
                if offset < T::SIZE {
                    left.free::<M>(offset)?;
                } else {
                    right.free::<M>(offset - T::SIZE)?;
                }

                self.consolidate();

                Ok(())
            }

            // If the chunk to free is smaller than the memzone, we should split the memzone and free the chunk of memory that matches the offset.
            Self::Full => {
                self.split();
                self.free::<M>(offset)
            }
        }
    }
}

macro_rules! define_memzone_types {
    (
        base: $base_name:ident<$base_type:ident>,
        types: [
            $($name:ident<$inner:ident>),* $(,)?
        ]
    ) => {
        pub type $base_name<const SIZE: usize = DEFAULT_MEM_CELL_SIZE> = MemZone<SIZE, $base_type<SIZE>>;
        $(
            pub type $name<const SIZE: usize = DEFAULT_MEM_CELL_SIZE> = MemZone<SIZE, $inner<SIZE>>;
        )*
    };
}

/// The smallest zone that is stored. The types of the smaller ones are only used for their sizes.
pub type MemZone64<const SIZE: usize = DEFAULT_MEM_CELL_SIZE> = MemCells64<SIZE>;

define_memzone_types! {
    base: MemZone2<MemCell>,
    types: [
        MemZone4<MemZone2>,
        MemZone8<MemZone4>,
        MemZone16<MemZone8>,
        MemZone32<MemZone16>,
        MemZone128<MemZone64>,
        MemZone256<MemZone128>,
        MemZone512<MemZone256>
    ]
}
