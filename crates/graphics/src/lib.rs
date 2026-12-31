#![no_std]

//! Graphics library for peluditOS

mod font;
mod vga;
mod write;

pub use vga::{VGA_BUFFER_ADDRESS, VGA_STATE};
pub use write::clear_screen;
