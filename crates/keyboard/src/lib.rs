//! Driver for the PS/2 keyboards. Many computers also emulate one from an USB keyboard.
//!
//! - [`init`] sets up the controller. It then sends an interrupt for each byte.
//! - [`read_scancode`] returns the next byte. The handler of the interrupt has to call it until there is nothing left:
//!   the controller doesn't send another interrupt before that.
//! - [`Decoder`] converts these bytes into characters, with the [`Layout`] of the keyboard. This doesn't have to be
//!   done in the handler.
#![no_std]
#![cfg(target_arch = "x86_64")]
#![deny(unsafe_code)]

#[cfg(test)]
extern crate std;

mod accent;
mod controller;
#[cfg_attr(not(test), expect(unsafe_code))]
#[cfg_attr(test, path = "fake_cpu.rs")]
mod cpu;
mod decoder;
mod layout;

pub use controller::{KeyboardNotFound, init, read_scancode};
pub use decoder::Decoder;
pub use layout::{Layout, Rows};
