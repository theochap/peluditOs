//! The interface between the kernel and what sends the interrupts of the devices to the CPU.
//!
//! The kernel chooses an [`InterruptController`], and [`Interrupts::new`] does the rest. To support other hardware,
//! implement the traits of this module and choose this controller instead.

use core::{
    fmt,
    marker::PhantomData,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use crate::{
    cpu,
    lock::{InterruptMutex, InterruptsDisabled},
    platform::Platform,
};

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
    /// The line that the timer is connected to, or `None` if it doesn't use one. It has to use the vector of this line,
    /// which can't be used for something else.
    const LINE: Option<Line> = None;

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

/// One of the 16 lines of the original PC, to which the devices like the keyboard are still connected.
///
/// ```compile_fail,E0080
/// const LINE: pelu_interrupts::Line = pelu_interrupts::Line::new(16);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line(u8);

impl Line {
    /// The number of lines.
    pub const COUNT: u8 = 16;

    pub const TIMER: Self = Self::new(0);
    pub const KEYBOARD: Self = Self::new(1);

    pub const fn new(number: u8) -> Self {
        assert!(number < Self::COUNT, "there are only 16 lines");
        Self(number)
    }

    pub const fn number(self) -> u8 {
        self.0
    }

    pub fn all() -> impl Iterator<Item = Self> {
        (0..Self::COUNT).map(Self)
    }
}

/// The controller can't receive the interrupts of this line, or it's already in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnavailableLine(pub Line);

impl fmt::Display for UnavailableLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the interrupt line {} isn't available", self.0.number())
    }
}

/// The function to call for each line, or `None` if the line isn't in use.
type LineHandlers = [Option<fn()>; Line::COUNT as usize];

/// This is global because the stubs don't have any argument.
static LINE_HANDLERS: InterruptMutex<LineHandlers> =
    InterruptMutex::new([None; Line::COUNT as usize]);

/// Sends the interrupts of the devices to the CPU.
pub trait InterruptController: Sized + 'static {
    /// The timer that the kernel should use with this controller.
    type Timer: Timer;
    type Error: fmt::Display;

    /// The interrupts that the controller handles itself, such as the ones that it sends by mistake.
    const INTERNAL_INTERRUPTS: &'static [InterruptEntry] = &[];

    /// The vector of the first line. The next ones have the next vectors.
    const FIRST_LINE_VECTOR: u8 = FIRST_VECTOR;

    /// Sets up the controller. The interrupts are disabled during this function, and enabled after it.
    ///
    /// All of the lines have to be disabled, and the timer can't be started yet.
    fn new(platform: &mut impl Platform) -> Result<(Self, Self::Timer), Self::Error>;

    /// Starts to send the interrupts of a line.
    fn enable(&mut self, line: Line) -> Result<(), UnavailableLine>;

    /// Stops sending the interrupts of a line.
    fn disable(&mut self, line: Line);

    /// Same as [`Interrupt::end`], for the interrupt of a line.
    fn end(line: Line);

    /// Same as [`Interrupt::end`], for a vector that we don't use. This happens if the firmware didn't handle all of its
    /// interrupts before starting the kernel.
    fn end_unexpected();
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

/// The interrupt of the line `LINE`, sent by the controller `C`.
struct LineInterrupt<C, const LINE: u8>(PhantomData<C>);

impl<C: InterruptController, const LINE: u8> Interrupt for LineInterrupt<C, LINE> {
    const VECTOR: u8 = C::FIRST_LINE_VECTOR + LINE;

    fn end() {
        C::end(const { Line::new(LINE) });
    }
}

/// Calls the function given to [`Interrupts::enable`].
struct CallLineHandler;

impl<C: InterruptController, const LINE: u8> InterruptHandler<LineInterrupt<C, LINE>>
    for CallLineHandler
{
    fn handle() {
        // Unlock the handlers before calling this one.
        let handler = LINE_HANDLERS.lock()[LINE as usize];
        // An interrupt can still arrive right after the line was disabled.
        if let Some(handler) = handler {
            handler();
        }
    }
}

/// Creates the entries of all the lines. They are the same for all of the kernels, see [`LINE_HANDLERS`].
pub(crate) const fn line_entries<C: InterruptController>() -> [InterruptEntry; Line::COUNT as usize]
{
    macro_rules! entries {
        ($($line:literal)*) => {
            [$(InterruptEntry::new::<LineInterrupt<C, $line>, CallLineHandler>()),*]
        };
    }
    entries!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15)
}

/// The number of interrupts with a vector that we don't use.
static NUM_UNEXPECTED: AtomicUsize = AtomicUsize::new(0);

/// Returns the number of interrupts that were ignored, because nothing uses their vector.
///
/// There can be some of them right after [`Interrupts::new`], if the firmware didn't handle all of its interrupts. After
/// that, a device uses the wrong vector.
pub fn num_unexpected_interrupts() -> usize {
    NUM_UNEXPECTED.load(Ordering::Relaxed)
}

/// The code to run for all of the vectors that nothing uses.
pub(crate) struct UnexpectedStub<C>(PhantomData<C>);

impl<C: InterruptController> cpu::Stub for UnexpectedStub<C> {
    const HAS_ERROR_CODE: bool = false;

    extern "C" fn handle(_frame: &crate::FaultFrame) {
        NUM_UNEXPECTED.fetch_add(1, Ordering::Relaxed);
        C::end_unexpected();
    }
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
pub(crate) const fn check_interrupts(
    timer: u8,
    timer_line: Option<Line>,
    first_line: u8,
    internal: &[InterruptEntry],
) {
    /// Whether this is the vector of a line.
    const fn is_line(vector: u8, first_line: u8) -> bool {
        vector >= first_line && vector - first_line < Line::COUNT
    }

    match timer_line {
        Some(line) => assert!(
            is_line(timer, first_line) && timer - first_line == line.number(),
            "the timer doesn't have the vector of its line"
        ),
        None => assert!(
            !is_line(timer, first_line),
            "the timer has the same vector as a line"
        ),
    }
    let mut i = 0;
    while i < internal.len() {
        assert!(
            internal[i].vector != timer,
            "the timer has the same vector as another interrupt"
        );
        assert!(
            !is_line(internal[i].vector, first_line),
            "a line has the same vector as another interrupt"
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
/// This can only be created by [`Idt::load`](crate::Idt::load):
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
    /// This is private because the lines need a handler, see [`Self::enable`].
    controller: C,
    pub timer: C::Timer,
}

impl<C: InterruptController> Interrupts<C> {
    /// Sets up the controller and enables the interrupts.
    ///
    /// The IDT has to contain the handlers for this controller:
    /// ```compile_fail,E0308
    /// use pelu_interrupts::{InterruptController, Interrupts, LoadedIdt, Platform};
    ///
    /// fn wrong_controller<A: InterruptController, B: InterruptController>(
    ///     idt: LoadedIdt<A>,
    ///     platform: &mut impl Platform,
    /// ) -> Result<Interrupts<B>, B::Error> {
    ///     Interrupts::<B>::new(idt, platform)
    /// }
    /// ```
    ///
    /// And this can only be done once:
    /// ```compile_fail,E0382
    /// use pelu_interrupts::{InterruptController, Interrupts, LoadedIdt, Platform};
    ///
    /// fn twice<C: InterruptController>(idt: LoadedIdt<C>, platform: &mut impl Platform) {
    ///     let _ = Interrupts::new(idt, platform);
    ///     let _ = Interrupts::new(idt, platform);
    /// }
    /// ```
    pub fn new(_idt: LoadedIdt<C>, platform: &mut impl Platform) -> Result<Self, C::Error> {
        let disabled = InterruptsDisabled::new();
        let (controller, timer) = C::new(platform)?;
        disabled.enable();
        Ok(Self { controller, timer })
    }

    /// Calls a function for each interrupt of a line. This returns an error if the line already has a handler.
    ///
    /// The function has the same constraints as [`InterruptHandler::handle`]. It has to handle the device: some of them
    /// send the same interrupt again until this is done.
    ///
    /// The handler can't be forgotten:
    /// ```compile_fail,E0061
    /// use pelu_interrupts::{InterruptController, Interrupts, Line};
    ///
    /// fn without_handler<C: InterruptController>(interrupts: &mut Interrupts<C>) {
    ///     let _ = interrupts.enable(Line::KEYBOARD);
    /// }
    /// ```
    /// ```compile_fail,E0616
    /// use pelu_interrupts::{InterruptController, Interrupts, Line};
    ///
    /// fn without_handler<C: InterruptController>(interrupts: &mut Interrupts<C>) {
    ///     let _ = interrupts.controller.enable(Line::KEYBOARD);
    /// }
    /// ```
    pub fn enable(&mut self, line: Line, handler: fn()) -> Result<(), UnavailableLine> {
        // The interrupts are disabled until the end of this function, so the handler is always there for the first one.
        let mut handlers = LINE_HANDLERS.lock();
        let line_handler = &mut handlers[line.number() as usize];
        if line_handler.is_some() || <C::Timer as Timer>::LINE == Some(line) {
            return Err(UnavailableLine(line));
        }
        self.controller.enable(line)?;
        *line_handler = Some(handler);
        Ok(())
    }

    /// Stops calling the handler of a line. The line can then be used for something else.
    pub fn disable(&mut self, line: Line) {
        let mut handlers = LINE_HANDLERS.lock();
        // Do nothing if the line isn't in use: it may be the one of the timer.
        if handlers[line.number() as usize].take().is_some() {
            self.controller.disable(line);
        }
    }
}
