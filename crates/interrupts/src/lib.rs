//! Fault handling for x86-64 kernels.
//!
//! The mistakes that would normally crash the computer when a fault happens don't compile:
//! - Each fault is a type (see [`faults`]), which defines what its [`Handler`] receives, if it can return, and which
//!   stack it uses.
//! - An [`Idt`] always has a handler for every fault.
//! - An [`Ist`] is the proof that a backup stack is ready. It's required to create an [`Idt`].
//!
//! This doesn't depend on the rest of the kernel. All of the unsafe code is in the `cpu` module.
//!
//! ```no_run
//! use pelu_interrupts::{BackupStack, FaultFrame, Handler, Idt, Segments, faults::{Breakpoint, Fault, NoInfo}};
//!
//! /// Stops the kernel, for any fault.
//! struct Stop;
//! impl<F: Fault> Handler<F> for Stop {
//!     fn handle(_frame: &FaultFrame, _info: F::Info) -> F::Output {
//!         loop {}
//!     }
//! }
//!
//! /// Continues after a breakpoint.
//! struct Continue;
//! impl Handler<Breakpoint> for Continue {
//!     fn handle(_frame: &FaultFrame, _info: NoInfo) {}
//! }
//!
//! fn init(segments: &'static mut Segments, stack: &'static mut BackupStack<16384>, idt: &'static mut Idt) {
//!     let backup_stack = segments.load(stack).expect("already loaded");
//!     *idt = Idt::new::<Stop>(backup_stack);
//!     idt.set::<Breakpoint, Continue>();
//!     idt.load();
//! }
//! ```
#![no_std]
#![cfg(target_arch = "x86_64")]
#![deny(unsafe_code)]

#[cfg(test)]
extern crate std;

#[expect(unsafe_code)]
mod cpu;
pub mod faults;
mod frame;
mod idt;
mod segments;

#[cfg(test)]
#[expect(unsafe_code, reason = "the tests do the same things as the CPU")]
mod tests;

pub use cpu::breakpoint;
pub use frame::FaultFrame;
pub use idt::{Handler, Idt};
pub use segments::{BackupStack, CurrentStack, Ist, Segments, StackFor};
