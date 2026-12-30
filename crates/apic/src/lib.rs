//! Driver for the APIC, the interrupt controller of the x86-64 computers.
//!
//! There are two parts: each CPU has a local APIC, which contains a timer, and the devices are connected to an I/O
//! APIC. Only the local APIC is supported for now.
//!
//! [`Apic`] implements the interface of `pelu_interrupts`, so this is all that a kernel needs to use it:
//! ```no_run
//! # use pelu_interrupts::{Idt, InterruptHandler, MapRegisters, Timer};
//! use pelu_apic::Apic;
//! use pelu_interrupts::Interrupts;
//!
//! # struct Tick;
//! # impl<T: Timer> InterruptHandler<T> for Tick {
//! #     fn handle() {}
//! # }
//! # fn init(idt: &'static mut Idt, memory: &mut impl MapRegisters) -> Result<(), pelu_apic::ApicError> {
//! let idt = idt.load_with_interrupts::<Apic, Tick>();
//! let interrupts = Interrupts::new(idt, memory)?;
//! # Ok(())
//! # }
//! ```
#![no_std]
#![cfg(target_arch = "x86_64")]
#![deny(unsafe_code)]

#[cfg(test)]
extern crate std;

#[cfg_attr(not(test), expect(unsafe_code))]
#[cfg_attr(test, path = "fake_cpu.rs")]
mod cpu;
mod crystal;
mod local;
mod pic;
mod pit;
mod port;

#[cfg(test)]
mod tests;

pub use local::{Apic, ApicError, LocalTimer};
