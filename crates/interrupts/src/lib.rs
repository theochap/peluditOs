//! Fault and interrupt handling for x86-64 kernels.
//!
//! [`Idt::load`] sets all of the handlers at once, and [`Interrupts::new`] enables the interrupts:
//! ```no_run
//! use core::time::Duration;
//! use pelu_interrupts::{
//!     BackupStack, DefaultHandler, FaultFrame, Handler, Idt, InterruptController, InterruptHandler, Interrupts, Line,
//!     Platform, Segments, Timer, faults::{Breakpoint, Fault, NoInfo}, use_default_handler,
//! };
//!
//! struct Faults;
//!
//! /// Stops the kernel, for most of the faults.
//! impl DefaultHandler for Faults {
//!     fn handle_default<F: Fault>(_frame: &FaultFrame, _info: F::Info) -> F::Output {
//!         loop {}
//!     }
//! }
//!
//! /// Continues after a breakpoint.
//! impl Handler<Breakpoint> for Faults {
//!     fn handle(_frame: &FaultFrame, _info: NoInfo) {}
//! }
//!
//! use_default_handler!(
//!     Faults: DivideError, Debug, NonMaskable, Overflow, BoundRange, InvalidOpcode, DeviceNotAvailable, DoubleFault,
//!     InvalidTss, SegmentNotPresent, StackSegment, GeneralProtection, PageFault, X87FloatingPoint, AlignmentCheck,
//!     MachineCheck, SimdFloatingPoint, Virtualization, ControlProtection, HypervisorInjection, VmmCommunication,
//!     Security,
//! );
//!
//! /// Runs for each tick of the timer.
//! struct Tick;
//! impl<T: Timer> InterruptHandler<T> for Tick {
//!     fn handle() {}
//! }
//!
//! /// Runs for each interrupt of the keyboard.
//! fn read_key() {}
//!
//! /// The CPU reads the table at this address.
//! static IDT: spin::Once<Idt> = spin::Once::new();
//!
//! fn init<C: InterruptController>(
//!     segments: &'static mut Segments,
//!     stack: &'static mut BackupStack<16384>,
//!     platform: &mut impl Platform,
//! ) -> Result<Interrupts<C>, C::Error> {
//!     let backup_stack = segments.load(stack).expect("already loaded");
//!     let idt = Idt::load::<C, Faults, Tick>(&IDT, backup_stack);
//!     // The faults are handled from here.
//!
//!     let mut interrupts = Interrupts::new(idt, platform)?;
//!     interrupts.timer.start(Duration::from_millis(10)).expect("unsupported period");
//!     interrupts.enable(Line::KEYBOARD, read_key).expect("no keyboard");
//!     Ok(interrupts)
//! }
//! ```
//!
//! # Faults
//! The mistakes that would normally crash the computer when a fault happens don't compile:
//! - Each fault is a type (see [`faults`]), which defines what its [`Handler`] receives, if it can return, and which
//!   stack it uses.
//! - All of the faults have a handler. Most of them can share the [`DefaultHandler`].
//! - An [`Ist`] is the proof that a backup stack is ready. It's required to create an [`Idt`].
//!
//! # Interrupts
//! The interrupts of the devices are sent by an [`InterruptController`], which is chosen at compile time. This crate
//! doesn't contain any: they are drivers, which can be in other crates.
//! - [`Idt::load`] returns the proof that the handlers for this controller are ready.
//! - [`Interrupts::new`] needs this proof. It sets up the controller, and enables the interrupts.
//! - The data that is also used by the handlers has to be in an [`InterruptMutex`].
//!
//! This doesn't depend on the rest of the kernel. The unsafe code is isolated in the `cpu` and `registers` modules.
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
    Line, LoadedIdt, Timer, UnavailableLine, UnsupportedPeriod, num_unexpected_interrupts,
};
pub use cpu::{breakpoint, halt, wait_for_interrupt};
pub use frame::FaultFrame;
pub use idt::{DefaultHandler, Handler, Idt};
pub use lock::{InterruptMutex, InterruptMutexGuard, InterruptsDisabled};
pub use platform::Platform;
pub use registers::{Register, Registers};
pub use segments::{BackupStack, CurrentStack, Ist, Segments, StackFor};
