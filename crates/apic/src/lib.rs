//! Driver for the APIC, the interrupt controller of the x86-64 computers.
//!
//! There are two parts: each CPU has a local APIC, which contains a timer, and the devices are connected to an I/O
//! APIC. We only use the first CPU, and the first I/O APIC.
//!
//! The local APIC also supports the x2APIC mode, if the firmware turned it on.
//!
//! [`Apic`] implements the interface of `pelu_interrupts`, so this is all that a kernel needs to use it:
//! ```no_run
//! # use pelu_interrupts::{Idt, InterruptHandler, Ist, Platform, faults::FaultHandlers};
//! use pelu_apic::Apic;
//! use pelu_interrupts::Interrupts;
//!
//! # static IDT: spin::Once<Idt> = spin::Once::new();
//! # fn init<Faults: FaultHandlers, Tick: InterruptHandler<pelu_apic::LocalTimer>>(
//! #     backup_stack: Ist<1>,
//! #     platform: &mut impl Platform,
//! # ) -> Result<(), pelu_apic::ApicError> {
//! let idt = Idt::load::<Apic, Faults, Tick>(&IDT, backup_stack);
//! let interrupts = Interrupts::new(idt, platform)?;
//! # Ok(())
//! # }
//! ```
#![no_std]
#![cfg(target_arch = "x86_64")]
#![deny(unsafe_code)]

#[cfg(test)]
extern crate std;

mod controller;
#[cfg_attr(not(test), expect(unsafe_code))]
#[cfg_attr(test, path = "fake_cpu.rs")]
mod cpu;
mod crystal;
mod io;
mod local;
mod pic;
mod pit;
mod port;
mod registers;

#[cfg(test)]
mod tests;

pub use controller::{Apic, ApicError};
pub use local::LocalTimer;
