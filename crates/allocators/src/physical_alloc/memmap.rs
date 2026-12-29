/// A region of the physical memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryMapEntry {
    pub base_addr: usize,
    pub length: usize,
    pub kind: MemoryMapKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryMapKind {
    Usable,
    Reserved,
}
