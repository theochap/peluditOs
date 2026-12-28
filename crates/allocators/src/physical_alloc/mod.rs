//! Physical memory allocator.
//!
//! This module contains the implementation of the physical memory allocator for PeluditOS.
//!
//! We're using a buddy system to manage the allocation of physical memory pages.

pub mod buddy;
pub mod frame;
pub mod memmap;
pub mod memzone;

#[cfg(test)]
mod tests;
