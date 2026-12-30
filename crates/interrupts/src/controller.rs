//! The interface between the kernel and what sends the interrupts of the devices to the CPU.
//!
//! The kernel chooses an [`InterruptController`], and [`Interrupts::new`] does the rest. To support other hardware,
//! implement the traits of this module and choose this controller instead.

use core::{fmt, marker::PhantomData, time::Duration};

use crate::{cpu, lock::InterruptsDisabled, registers::MapRegisters};

/// The first vector that isn't reserved for the faults.
pub const FIRST_VECTOR: u8 = 32;

/// An interrupt that doesn't come from the code, unlike a [`Fault`](crate::faults::Fault).
pub trait Interrupt: 'static {
    /// The index of the interrupt in the IDT, which has to be at least [`FIRST_VECTOR`].
    const VECTOR: u8;

    /// Tells the controller that the handler is done. It may not send other interrupts before this.
    ///
    /// This is always called after the handler, so the handler doesn't have to do it.
    fn end();
}

/// Handles an interrupt. This is usually implemented for an empty type.
pub trait InterruptHandler<I: Interrupt>: 'static {
    /// The other interrupts are disabled during this function.
    ///
    /// This can interrupt any code, except when it holds an [`InterruptMutex`](crate::InterruptMutex). Waiting for
    /// another type of lock may never end.
    fn handle();
}

/// Interrupts the CPU regularly.
pub trait Timer: Interrupt {
    /// Starts the timer, or changes its period.
    fn start(&mut self, period: Duration) -> Result<(), UnsupportedPeriod>;
}

/// The period is too short or too long for the timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnsupportedPeriod(pub Duration);

impl fmt::Display for UnsupportedPeriod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the timer doesn't support a period of {:?}", self.0)
    }
}

/// Sends the interrupts of the devices to the CPU.
pub trait InterruptController: Sized + 'static {
    /// The timer that the kernel should use with this controller.
    type Timer: Timer;
    type Error: fmt::Display;

    /// The interrupts that the controller handles itself, such as the ones that it sends by mistake.
    const INTERNAL_INTERRUPTS: &'static [InterruptEntry] = &[];

    /// Sets up the controller. The interrupts are disabled during this function, and enabled after it.
    ///
    /// Nothing should send interrupts yet, except the [`Self::INTERNAL_INTERRUPTS`].
    fn new(memory: &mut impl MapRegisters) -> Result<(Self, Self::Timer), Self::Error>;
}

/// An interrupt and its handler, to put in the IDT.
#[derive(Clone, Copy)]
pub struct InterruptEntry {
    pub(crate) vector: u8,
    pub(crate) stub: unsafe extern "custom" fn(),
}

impl InterruptEntry {
    /// The vectors of the faults can't be used:
    /// ```compile_fail,E0080
    /// use pelu_interrupts::{Interrupt, InterruptEntry, InterruptHandler};
    ///
    /// struct Device;
    /// impl Interrupt for Device {
    ///     const VECTOR: u8 = 31;
    ///     fn end() {}
    /// }
    ///
    /// struct Ignore;
    /// impl InterruptHandler<Device> for Ignore {
    ///     fn handle() {}
    /// }
    ///
    /// const ENTRY: InterruptEntry = InterruptEntry::new::<Device, Ignore>();
    /// ```
    pub const fn new<I: Interrupt, H: InterruptHandler<I>>() -> Self {
        const {
            assert!(
                I::VECTOR >= FIRST_VECTOR,
                "the first vectors are reserved for the faults"
            )
        };
        Self {
            vector: I::VECTOR,
            stub: cpu::stub::<InterruptStub<I, H>>,
        }
    }

    /// An interrupt that doesn't need anything, not even telling the controller that it was handled.
    pub const fn ignored<const VECTOR: u8>() -> Self {
        Self::new::<Ignored<VECTOR>, Ignored<VECTOR>>()
    }
}

/// See [`InterruptEntry::ignored`].
struct Ignored<const VECTOR: u8>;

impl<const VECTOR: u8> Interrupt for Ignored<VECTOR> {
    const VECTOR: u8 = VECTOR;

    fn end() {}
}

impl<const VECTOR: u8> InterruptHandler<Self> for Ignored<VECTOR> {
    fn handle() {}
}

/// The code to run for the interrupt `I`.
struct InterruptStub<I, H>(PhantomData<(I, H)>);

impl<I: Interrupt, H: InterruptHandler<I>> cpu::Stub for InterruptStub<I, H> {
    const HAS_ERROR_CODE: bool = false;

    extern "C" fn handle(_frame: &crate::FaultFrame) {
        H::handle();
        I::end();
    }
}

/// Checks that the interrupts have different vectors. This is called at compile time.
pub(crate) const fn check_interrupts(timer: u8, internal: &[InterruptEntry]) {
    let mut i = 0;
    while i < internal.len() {
        assert!(
            internal[i].vector != timer,
            "the timer has the same vector as another interrupt"
        );
        let mut j = 0;
        while j < i {
            assert!(
                internal[j].vector != internal[i].vector,
                "two interrupts have the same vector"
            );
            j += 1;
        }
        i += 1;
    }
}

/// The proof that the CPU uses an IDT with the handlers of the interrupts of the controller `C`.
///
/// This can only be created by [`Idt::load_with_interrupts`](crate::Idt::load_with_interrupts):
/// ```compile_fail,E0423
/// use pelu_interrupts::{InterruptController, LoadedIdt};
///
/// fn fake<C: InterruptController>() -> LoadedIdt<C> {
///     LoadedIdt(core::marker::PhantomData)
/// }
/// ```
#[must_use = "the interrupts are disabled until `Interrupts::new` is called"]
pub struct LoadedIdt<C>(pub(crate) PhantomData<fn() -> C>);

/// The interrupts of the devices, sent by the controller `C`.
pub struct Interrupts<C: InterruptController> {
    pub controller: C,
    pub timer: C::Timer,
}

impl<C: InterruptController> Interrupts<C> {
    /// Sets up the controller and enables the interrupts.
    ///
    /// The IDT has to contain the handlers for this controller:
    /// ```compile_fail,E0308
    /// use pelu_interrupts::{InterruptController, Interrupts, LoadedIdt, MapRegisters};
    ///
    /// fn wrong_controller<A: InterruptController, B: InterruptController>(
    ///     idt: LoadedIdt<A>,
    ///     memory: &mut impl MapRegisters,
    /// ) -> Result<Interrupts<B>, B::Error> {
    ///     Interrupts::<B>::new(idt, memory)
    /// }
    /// ```
    ///
    /// And this can only be done once:
    /// ```compile_fail,E0382
    /// use pelu_interrupts::{InterruptController, Interrupts, LoadedIdt, MapRegisters};
    ///
    /// fn twice<C: InterruptController>(idt: LoadedIdt<C>, memory: &mut impl MapRegisters) {
    ///     let _ = Interrupts::new(idt, memory);
    ///     let _ = Interrupts::new(idt, memory);
    /// }
    /// ```
    pub fn new(_idt: LoadedIdt<C>, memory: &mut impl MapRegisters) -> Result<Self, C::Error> {
        let disabled = InterruptsDisabled::new();
        let (controller, timer) = C::new(memory)?;
        disabled.enable();
        Ok(Self { controller, timer })
    }
}
