//! The interrupt descriptor table, which contains the address of the code to run for each fault and interrupt.

use core::marker::PhantomData;

use crate::{
    controller::{
        Interrupt, InterruptController, InterruptEntry, InterruptHandler, LineHandler, LoadedIdt,
        Timer, check_interrupts, line_entries,
    },
    cpu,
    faults::{DefaultHandler, Fault, FaultInfo},
    frame::FaultFrame,
    segments::{CODE_SELECTOR, Ist, StackFor},
};

/// Handles a fault. This is usually implemented for an empty type, which is given to [`Idt::set`].
///
/// The types have to match the fault. A double fault can't return, for example:
/// ```compile_fail,E0053
/// use pelu_interrupts::{FaultFrame, Handler, faults::{DoubleFault, DoubleFaultInfo}};
///
/// struct Continue;
/// impl Handler<DoubleFault> for Continue {
///     fn handle(_frame: &FaultFrame, _info: DoubleFaultInfo) {}
/// }
/// ```
///
/// And the CPU doesn't push an error code for all of them:
/// ```compile_fail,E0053
/// use pelu_interrupts::{FaultFrame, Handler, faults::{DivideError, ErrorCode}};
///
/// struct Continue;
/// impl Handler<DivideError> for Continue {
///     fn handle(_frame: &FaultFrame, _info: ErrorCode) {}
/// }
/// ```
pub trait Handler<F: Fault> {
    /// The CPU runs the instruction again if this returns, except for the breakpoints.
    ///
    /// This can interrupt any code, so waiting for a lock that the code is holding never ends.
    fn handle(frame: &FaultFrame, info: F::Info) -> F::Output;
}

/// The code to run for the fault `F`.
pub(crate) struct FaultStub<F, H>(PhantomData<(F, H)>);

impl<F: Fault, H: Handler<F>> cpu::Stub for FaultStub<F, H> {
    const HAS_ERROR_CODE: bool = F::Info::HAS_ERROR_CODE;

    extern "C" fn handle(frame: &FaultFrame) {
        // Do this first, another page fault would overwrite the address of this one.
        let info = F::Info::read(frame.error_code);
        H::handle(frame, info);
    }
}

/// The present bit, and the type of an interrupt gate: the other interrupts are disabled during the handler.
const PRESENT_INTERRUPT_GATE: u8 = 1 << 7 | 0xe;

/// An entry of the table, in the format used by the CPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub(crate) struct Entry {
    addr_low: u16,
    segment: u16,
    /// The backup stack to use, or 0 for the current stack.
    ist: u8,
    flags: u8,
    addr_middle: u16,
    addr_high: u32,
    reserved: u32,
}

const _: () = assert!(size_of::<Entry>() == 16);

impl Entry {
    pub(crate) const EMPTY: Self = Self {
        addr_low: 0,
        segment: 0,
        ist: 0,
        flags: 0,
        addr_middle: 0,
        addr_high: 0,
        reserved: 0,
    };

    pub(crate) const fn new(addr: u64, ist: u8) -> Self {
        Self {
            addr_low: addr as u16,
            segment: CODE_SELECTOR,
            ist,
            flags: PRESENT_INTERRUPT_GATE,
            addr_middle: (addr >> 16) as u16,
            addr_high: (addr >> 32) as u32,
            reserved: 0,
        }
    }
}

/// The interrupt descriptor table.
///
/// The backup stack has to be ready before creating it:
/// ```compile_fail,E0061
/// use pelu_interrupts::{Idt, faults::DefaultHandler};
///
/// fn without_backup_stack<H: DefaultHandler>() -> Idt {
///     Idt::new::<H>()
/// }
/// ```
///
/// The default handler has to support every fault:
/// ```compile_fail,E0277
/// use pelu_interrupts::{FaultFrame, Handler, Idt, Ist, faults::{Breakpoint, NoInfo}};
///
/// struct OnlyBreakpoints;
/// impl Handler<Breakpoint> for OnlyBreakpoints {
///     fn handle(_frame: &FaultFrame, _info: NoInfo) {}
/// }
///
/// fn missing_faults(backup_stack: Ist<1>) -> Idt {
///     Idt::new::<OnlyBreakpoints>(backup_stack)
/// }
/// ```
#[repr(C, align(16))]
pub struct Idt(pub(crate) [Entry; 256]);

impl Idt {
    pub(crate) const fn empty() -> Self {
        Self([Entry::EMPTY; 256])
    }

    /// Creates a table that uses the same handler for every fault. Use [`Self::set`] to change some of them.
    ///
    /// This needs the proof that the backup stack is ready, because some of the faults use it.
    pub fn new<H: DefaultHandler>(_backup_stack: Ist<1>) -> Self {
        let mut idt = Self::empty();
        idt.set_all::<H>();
        idt
    }

    /// Sets the handler of a fault.
    ///
    /// It has to be a handler for this fault:
    /// ```compile_fail,E0277
    /// use pelu_interrupts::{FaultFrame, Handler, Idt, faults::{Breakpoint, NoInfo, PageFault}};
    ///
    /// struct Continue;
    /// impl Handler<Breakpoint> for Continue {
    ///     fn handle(_frame: &FaultFrame, _info: NoInfo) {}
    /// }
    ///
    /// fn wrong_handler(idt: &mut Idt) {
    ///     idt.set::<PageFault, Continue>();
    /// }
    /// ```
    pub fn set<F: Fault, H: Handler<F>>(&mut self) {
        let addr = cpu::stub::<FaultStub<F, H>> as *const ();
        self.0[F::VECTOR as usize] = Entry::new(addr as u64, <F::Stack as StackFor<F>>::IST);
    }

    /// Sets the handler of an interrupt.
    pub(crate) fn set_interrupt(&mut self, entry: InterruptEntry) {
        let addr = entry.stub as *const ();
        self.0[entry.vector as usize] = Entry::new(addr as u64, 0);
    }

    /// Sets the handlers of all the interrupts that the controller `C` can send.
    pub(crate) fn set_interrupts<
        C: InterruptController,
        H: InterruptHandler<C::Timer> + LineHandler,
    >(
        &mut self,
    ) {
        const {
            check_interrupts(
                <C::Timer as Interrupt>::VECTOR,
                <C::Timer as Timer>::LINE,
                C::FIRST_LINE_VECTOR,
                C::INTERNAL_INTERRUPTS,
            )
        };
        for entry in C::INTERNAL_INTERRUPTS {
            self.set_interrupt(*entry);
        }
        for entry in line_entries::<C, H>() {
            self.set_interrupt(entry);
        }
        // The timer can be connected to a line, so this has to be after them.
        self.set_interrupt(InterruptEntry::new::<C::Timer, H>());
    }

    /// Adds the handlers of the interrupts of the controller `C`, and starts using this table.
    ///
    /// `H` handles the timer and the devices. Use the returned value to set up the controller, with
    /// [`Interrupts::new`](crate::Interrupts::new).
    ///
    /// Two interrupts can't have the same vector:
    /// ```compile_fail,E0080
    /// use core::{convert::Infallible, time::Duration};
    /// use pelu_interrupts::{
    ///     Idt, Interrupt, InterruptController, InterruptEntry, InterruptHandler, Line, LineHandler, Platform,
    ///     Timer, UnavailableLine, UnsupportedPeriod,
    /// };
    ///
    /// struct Clock;
    /// impl Interrupt for Clock {
    ///     const VECTOR: u8 = 48;
    ///     fn end() {}
    /// }
    /// impl Timer for Clock {
    ///     fn start(&mut self, _period: Duration) -> Result<(), UnsupportedPeriod> {
    ///         Ok(())
    ///     }
    /// }
    ///
    /// struct Controller;
    /// impl InterruptController for Controller {
    ///     type Timer = Clock;
    ///     type Error = Infallible;
    ///     const INTERNAL_INTERRUPTS: &'static [InterruptEntry] = &[InterruptEntry::ignored::<48>()];
    ///
    ///     fn new(_platform: &mut impl Platform) -> Result<(Self, Clock), Infallible> {
    ///         Ok((Self, Clock))
    ///     }
    ///     fn enable(&mut self, _line: Line) -> Result<(), UnavailableLine> {
    ///         Ok(())
    ///     }
    ///     fn disable(&mut self, _line: Line) {}
    ///     fn end(_line: Line) {}
    /// }
    ///
    /// struct Handlers;
    /// impl InterruptHandler<Clock> for Handlers {
    ///     fn handle() {}
    /// }
    /// impl LineHandler for Handlers {
    ///     fn handle(_line: Line) {}
    /// }
    ///
    /// fn load(idt: &'static mut Idt) {
    ///     let _ = idt.load_with_interrupts::<Controller, Handlers>();
    /// }
    /// # // This is only checked for the functions that are used.
    /// # let _: fn(&'static mut Idt) = load;
    /// ```
    pub fn load_with_interrupts<
        C: InterruptController,
        H: InterruptHandler<C::Timer> + LineHandler,
    >(
        &'static mut self,
    ) -> LoadedIdt<C> {
        self.set_interrupts::<C, H>();
        self.load();
        LoadedIdt(PhantomData)
    }

    /// Starts using this table, without any interrupt.
    ///
    /// It can't be changed or freed afterwards:
    /// ```compile_fail,E0597
    /// use pelu_interrupts::{Idt, Ist, faults::DefaultHandler};
    ///
    /// fn local_table<H: DefaultHandler>(backup_stack: Ist<1>) {
    ///     let idt = Idt::new::<H>(backup_stack);
    ///     idt.load();
    /// }
    /// ```
    pub fn load(&'static self) {
        cpu::load_idt(self);
    }
}
