//! The interrupt descriptor table, which contains the address of the code to run for each fault and interrupt.

use core::marker::PhantomData;

use spin::Once;

use crate::{
    controller::{
        FIRST_VECTOR, Interrupt, InterruptController, InterruptEntry, InterruptHandler, LoadedIdt,
        Timer, UnexpectedStub, check_interrupts, line_entries,
    },
    cpu,
    faults::{Fault, FaultHandlers, FaultInfo},
    frame::FaultFrame,
    segments::{CODE_SELECTOR, Ist, StackFor},
};

/// Handles the faults that don't need anything special, which are usually most of them.
///
/// Each fault still has to be handled explicitly, see [`Handler`].
pub trait DefaultHandler: 'static {
    /// Same as [`Handler::handle`], for any fault.
    fn handle_default<F: Fault>(frame: &FaultFrame, info: F::Info) -> F::Output;
}

/// Handles the fault `F`. This is implemented for an empty type, which has to handle all of the faults.
///
/// The faults that use the [`DefaultHandler`] don't need a function, see
/// [`use_default_handler`](crate::use_default_handler).
///
/// The types have to match the fault. A double fault can't return, for example:
/// ```compile_fail,E0053
/// use pelu_interrupts::{DefaultHandler, FaultFrame, Handler, faults::{DoubleFault, DoubleFaultInfo, Fault}};
///
/// struct Faults;
/// # impl DefaultHandler for Faults {
/// #     fn handle_default<F: Fault>(_frame: &FaultFrame, _info: F::Info) -> F::Output {
/// #         loop {}
/// #     }
/// # }
/// impl Handler<DoubleFault> for Faults {
///     fn handle(_frame: &FaultFrame, _info: DoubleFaultInfo) {}
/// }
/// ```
///
/// And the CPU doesn't push an error code for all of them:
/// ```compile_fail,E0053
/// use pelu_interrupts::{DefaultHandler, FaultFrame, Handler, faults::{DivideError, ErrorCode, Fault}};
///
/// struct Faults;
/// # impl DefaultHandler for Faults {
/// #     fn handle_default<F: Fault>(_frame: &FaultFrame, _info: F::Info) -> F::Output {
/// #         loop {}
/// #     }
/// # }
/// impl Handler<DivideError> for Faults {
///     fn handle(_frame: &FaultFrame, _info: ErrorCode) {}
/// }
/// ```
pub trait Handler<F: Fault>: DefaultHandler {
    /// The CPU runs the instruction again if this returns, except for the breakpoints.
    ///
    /// This can interrupt any code, so waiting for a lock that the code is holding never ends.
    fn handle(frame: &FaultFrame, info: F::Info) -> F::Output {
        Self::handle_default::<F>(frame, info)
    }
}

/// Chooses the faults for which a type uses its [`DefaultHandler`].
///
/// ```
/// use pelu_interrupts::{
///     DefaultHandler, FaultFrame, Handler, faults::{Breakpoint, Fault, NoInfo}, use_default_handler,
/// };
///
/// struct Faults;
/// impl DefaultHandler for Faults {
///     fn handle_default<F: Fault>(_frame: &FaultFrame, _info: F::Info) -> F::Output {
///         loop {}
///     }
/// }
/// impl Handler<Breakpoint> for Faults {
///     fn handle(_frame: &FaultFrame, _info: NoInfo) {}
/// }
/// use_default_handler!(Faults: DivideError, PageFault);
/// ```
///
/// A fault can't have two handlers:
/// ```compile_fail,E0119
/// # use pelu_interrupts::{
/// #     DefaultHandler, FaultFrame, Handler, faults::{Breakpoint, Fault, NoInfo}, use_default_handler,
/// # };
/// #
/// # struct Faults;
/// # impl DefaultHandler for Faults {
/// #     fn handle_default<F: Fault>(_frame: &FaultFrame, _info: F::Info) -> F::Output {
/// #         loop {}
/// #     }
/// # }
/// impl Handler<Breakpoint> for Faults {
///     fn handle(_frame: &FaultFrame, _info: NoInfo) {}
/// }
/// use_default_handler!(Faults: DivideError, Breakpoint);
/// ```
#[macro_export]
macro_rules! use_default_handler {
    ($handlers:ty: $($fault:ident),* $(,)?) => {
        $(impl $crate::Handler<$crate::faults::$fault> for $handlers {})*
    };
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

/// The interrupt descriptor table. It's created and used by [`Idt::load`].
///
/// It takes exactly one page of memory, so that the kernel can make it read-only after this.
#[repr(C, align(4096))]
pub struct Idt(pub(crate) [Entry; 256]);

const _: () = assert!(size_of::<Idt>() == 4096);

impl Idt {
    /// Creates the table, and starts using it.
    ///
    /// The handlers are:
    /// - `F` for the faults.
    /// - `T` for the timer of the controller `C`.
    /// - The functions given to [`Interrupts::enable`](crate::Interrupts::enable) for the devices.
    ///
    /// The interrupts are still disabled after this. Use the returned value to set up the controller, with
    /// [`Interrupts::new`](crate::Interrupts::new).
    ///
    /// The table is stored in a static, because the CPU reads it for each fault and interrupt. It can't be changed
    /// afterwards. The static is always empty before: there is only one [`Ist`], so there is only one table.
    ///
    /// This needs the proof that the backup stack is ready, because some of the faults use it:
    /// ```compile_fail,E0061
    /// use pelu_interrupts::{Idt, InterruptController, InterruptHandler, faults::FaultHandlers};
    ///
    /// static IDT: spin::Once<Idt> = spin::Once::new();
    ///
    /// fn without_backup_stack<C: InterruptController, F: FaultHandlers, T: InterruptHandler<C::Timer>>() {
    ///     let _ = Idt::load::<C, F, T>(&IDT);
    /// }
    /// ```
    ///
    /// All of the faults need a handler:
    /// ```compile_fail,E0277
    /// use pelu_interrupts::{
    ///     DefaultHandler, FaultFrame, Idt, InterruptController, InterruptHandler, Ist, faults::Fault,
    ///     use_default_handler,
    /// };
    ///
    /// static IDT: spin::Once<Idt> = spin::Once::new();
    ///
    /// struct Faults;
    /// impl DefaultHandler for Faults {
    ///     fn handle_default<F: Fault>(_frame: &FaultFrame, _info: F::Info) -> F::Output {
    ///         loop {}
    ///     }
    /// }
    /// use_default_handler!(Faults: DivideError, Breakpoint);
    ///
    /// fn missing_faults<C: InterruptController, T: InterruptHandler<C::Timer>>(backup_stack: Ist<1>) {
    ///     let _ = Idt::load::<C, Faults, T>(&IDT, backup_stack);
    /// }
    /// ```
    ///
    /// The table can't be freed:
    /// ```compile_fail,E0597
    /// use pelu_interrupts::{Idt, InterruptController, InterruptHandler, Ist, faults::FaultHandlers};
    ///
    /// fn local_table<C: InterruptController, F: FaultHandlers, T: InterruptHandler<C::Timer>>(
    ///     backup_stack: Ist<1>,
    /// ) {
    ///     let idt = spin::Once::new();
    ///     let _ = Idt::load::<C, F, T>(&idt, backup_stack);
    /// }
    /// ```
    ///
    /// Two interrupts can't have the same vector:
    /// ```compile_fail,E0080
    /// use core::{convert::Infallible, time::Duration};
    /// use pelu_interrupts::{
    ///     Idt, Interrupt, InterruptController, InterruptEntry, InterruptHandler, Ist, Line, Platform, Timer,
    ///     UnavailableLine, UnsupportedPeriod, faults::FaultHandlers,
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
    ///     fn end_unexpected() {}
    /// }
    ///
    /// struct Tick;
    /// impl InterruptHandler<Clock> for Tick {
    ///     fn handle() {}
    /// }
    ///
    /// static IDT: spin::Once<Idt> = spin::Once::new();
    ///
    /// fn load<F: FaultHandlers>(backup_stack: Ist<1>) {
    ///     let _ = Idt::load::<Controller, F, Tick>(&IDT, backup_stack);
    /// }
    /// # // This is only checked for the functions that are used.
    /// # struct Faults;
    /// # impl pelu_interrupts::DefaultHandler for Faults {
    /// #     fn handle_default<F: pelu_interrupts::faults::Fault>(
    /// #         _frame: &pelu_interrupts::FaultFrame,
    /// #         _info: F::Info,
    /// #     ) -> F::Output {
    /// #         loop {}
    /// #     }
    /// # }
    /// # impl<F: pelu_interrupts::faults::Fault> pelu_interrupts::Handler<F> for Faults {}
    /// # let _: fn(Ist<1>) = load::<Faults>;
    /// ```
    pub fn load<C: InterruptController, F: FaultHandlers, T: InterruptHandler<C::Timer>>(
        storage: &'static Once<Self>,
        backup_stack: Ist<1>,
    ) -> LoadedIdt<C> {
        let idt = storage.call_once(|| Self::new::<C, F, T>(backup_stack));
        cpu::load_idt(idt);
        LoadedIdt(PhantomData)
    }

    /// Creates the table. All of the entries are set once.
    pub(crate) fn new<C: InterruptController, F: FaultHandlers, T: InterruptHandler<C::Timer>>(
        _backup_stack: Ist<1>,
    ) -> Self {
        let mut idt = Self([Entry::EMPTY; 256]);
        idt.set_faults::<F>();
        idt.set_interrupts::<C, T>();
        idt
    }

    /// Sets the handler of a fault.
    pub(crate) fn set_fault<F: Fault, H: Handler<F>>(&mut self) {
        let addr = cpu::stub::<FaultStub<F, H>> as *const ();
        self.set(
            F::VECTOR,
            Entry::new(addr as u64, <F::Stack as StackFor<F>>::IST),
        );
    }

    /// Sets the handlers of all the interrupts that the controller `C` can send. `T` handles the timer. The interrupts
    /// with another vector are ignored.
    fn set_interrupts<C: InterruptController, T: InterruptHandler<C::Timer>>(&mut self) {
        const {
            check_interrupts(
                <C::Timer as Interrupt>::VECTOR,
                <C::Timer as Timer>::LINE,
                C::FIRST_LINE_VECTOR,
                C::INTERNAL_INTERRUPTS,
            )
        };
        let timer = InterruptEntry::new::<C::Timer, T>();
        // If the timer is connected to a line, it uses the vector of this line.
        let lines = line_entries::<C>()
            .into_iter()
            .filter(|line| line.vector != timer.vector);
        for interrupt in lines
            .chain(C::INTERNAL_INTERRUPTS.iter().copied())
            .chain([timer])
        {
            let addr = interrupt.stub as *const ();
            self.set(interrupt.vector, Entry::new(addr as u64, 0));
        }

        // A vector without an entry would cause a fault.
        let unexpected = cpu::stub::<UnexpectedStub<C>> as *const ();
        for vector in FIRST_VECTOR..=u8::MAX {
            if self.0[vector as usize] == Entry::EMPTY {
                self.set(vector, Entry::new(unexpected as u64, 0));
            }
        }
    }

    fn set(&mut self, vector: u8, entry: Entry) {
        let previous = &mut self.0[vector as usize];
        // The vectors are checked at compile time.
        debug_assert_eq!(*previous, Entry::EMPTY, "the entry is already set");
        *previous = entry;
    }
}
