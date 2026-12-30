//! Fault and interrupt handling for x86-64 kernels.
//!
//! # Faults
//! The mistakes that would normally crash the computer when a fault happens don't compile:
//! - Each fault is a type (see [`faults`]), which defines what its [`Handler`] receives, if it can return, and which
//!   stack it uses.
//! - An [`Idt`] always has a handler for every fault.
//! - An [`Ist`] is the proof that a backup stack is ready. It's required to create an [`Idt`].
//!
//! This doesn't depend on the rest of the kernel. The unsafe code is isolated in the `cpu` and `registers` modules.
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
//!
//! # Interrupts
//! The interrupts of the devices are sent by an [`InterruptController`], which is chosen at compile time. This crate
//! doesn't contain any: they are drivers, which can be in other crates.
//! - [`Idt::load_with_interrupts`] adds the handlers for a controller, and returns the proof that they are ready.
//! - [`Interrupts::new`] needs this proof. It sets up the controller, and enables the interrupts.
//! - The data that is also used by the handlers has to be in an [`InterruptMutex`].
//!
//! ```no_run
//! use core::time::Duration;
//! use pelu_interrupts::{
//!     Idt, InterruptController, InterruptHandler, Interrupts, Line, LineHandler, Platform, Timer,
//! };
//!
//! struct Handlers;
//!
//! /// Runs for each tick of the timer.
//! impl<T: Timer> InterruptHandler<T> for Handlers {
//!     fn handle() {}
//! }
//!
//! /// Runs for each interrupt of a device.
//! impl LineHandler for Handlers {
//!     fn handle(line: Line) {
//!         if line == Line::KEYBOARD {
//!             // Read the key
//!         }
//!     }
//! }
//!
//! fn init<C: InterruptController>(
//!     idt: &'static mut Idt,
//!     platform: &mut impl Platform,
//! ) -> Result<Interrupts<C>, C::Error> {
//!     let idt = idt.load_with_interrupts::<C, Handlers>();
//!     let mut interrupts = Interrupts::new(idt, platform)?;
//!     interrupts.timer.start(Duration::from_millis(10)).expect("unsupported period");
//!     interrupts.controller.enable(Line::KEYBOARD).expect("no keyboard");
//!     Ok(interrupts)
//! }
//! ```
#![no_std]
#![cfg(target_arch = "x86_64")]
#![deny(unsafe_code)]

#[cfg(test)]
extern crate std;

mod controller;
#[expect(unsafe_code)]
mod cpu;
pub mod faults;
mod frame;
mod idt;
mod lock;
#[expect(unsafe_code)]
mod platform;
#[expect(unsafe_code)]
mod registers;
mod segments;

#[cfg(test)]
#[expect(unsafe_code, reason = "the tests do the same things as the CPU")]
mod tests;

pub use controller::{
    FIRST_VECTOR, Interrupt, InterruptController, InterruptEntry, InterruptHandler, Interrupts,
    Line, LineHandler, LoadedIdt, Timer, UnavailableLine, UnsupportedPeriod,
};
pub use cpu::{breakpoint, halt, wait_for_interrupt};
pub use frame::FaultFrame;
pub use idt::{Handler, Idt};
pub use lock::{InterruptMutex, InterruptMutexGuard, InterruptsDisabled};
pub use platform::Platform;
pub use registers::{Register, Registers};
pub use segments::{BackupStack, CurrentStack, Ist, Segments, StackFor};
