//! The faults of the CPU.
//!
//! The table at the end of the generated types is the only place that describes them. See the volume 2 of the AMD64
//! manual, "Exceptions and Interrupts".

use core::fmt;

use crate::{
    cpu,
    idt::{Handler, Idt},
    segments::{BACKUP_STACKS, CurrentStack, Ist, StackFor},
};

mod sealed {
    pub trait Sealed {}
}

/// A fault of the CPU.
///
/// This can't be implemented outside of this crate: the memory would be corrupted if the types didn't match what the CPU
/// does.
/// ```compile_fail,E0277
/// use pelu_interrupts::{CurrentStack, faults::{Fault, NoInfo}};
///
/// struct Custom;
/// impl Fault for Custom {
///     const VECTOR: u8 = 14;
///     const NAME: &'static str = "Custom";
///     type Info = NoInfo;
///     type Output = ();
///     type Stack = CurrentStack;
/// }
/// ```
pub trait Fault: Sized + sealed::Sealed {
    /// The index of the fault in the IDT.
    const VECTOR: u8;
    const NAME: &'static str;
    /// What the handler receives.
    type Info: FaultInfo;
    /// What the handler returns. This is `!` if the CPU can't continue after the fault.
    type Output;
    /// The stack used by the handler.
    type Stack: StackFor<Self>;
}

/// What a handler knows about a fault, in addition to the registers.
pub trait FaultInfo: fmt::Display {
    /// Whether the CPU pushes an error code.
    const HAS_ERROR_CODE: bool;

    /// Called before the handler, with the error code or 0.
    fn read(error_code: u64) -> Self;
}

/// The CPU doesn't say anything else about the fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoInfo;

impl FaultInfo for NoInfo {
    const HAS_ERROR_CODE: bool = false;

    fn read(_error_code: u64) -> Self {
        Self
    }
}

impl fmt::Display for NoInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "no error code")
    }
}

/// An error code without a more precise type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorCode(pub u64);

impl FaultInfo for ErrorCode {
    const HAS_ERROR_CODE: bool = true;

    fn read(error_code: u64) -> Self {
        Self(error_code)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error code {:#x}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescriptorTable {
    Gdt,
    Ldt,
    Idt,
}

impl fmt::Display for DescriptorTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Gdt => "GDT",
            Self::Ldt => "LDT",
            Self::Idt => "IDT",
        })
    }
}

/// The entry of a descriptor table that caused a fault, if there is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentInfo {
    pub(crate) error_code: u64,
}

impl SegmentInfo {
    /// The table and the index of the entry. This is `None` if the fault wasn't caused by an entry.
    pub fn entry(&self) -> Option<(DescriptorTable, usize)> {
        let table = match self.error_code >> 1 & 0b11 {
            0b00 => DescriptorTable::Gdt,
            0b10 => DescriptorTable::Ldt,
            _ => DescriptorTable::Idt,
        };
        (self.error_code != 0).then_some((table, (self.error_code >> 3 & 0x1fff) as usize))
    }
}

impl FaultInfo for SegmentInfo {
    const HAS_ERROR_CODE: bool = true;

    fn read(error_code: u64) -> Self {
        Self { error_code }
    }
}

impl fmt::Display for SegmentInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.entry() {
            Some((table, index)) => write!(f, "caused by the entry {index} of the {table}"),
            None => write!(f, "not caused by a segment"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

/// The memory access that caused a page fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageFaultInfo {
    pub(crate) address: usize,
    pub(crate) error_code: u64,
}

impl PageFaultInfo {
    /// The virtual address that was accessed.
    pub fn address(&self) -> usize {
        self.address
    }

    pub fn access(&self) -> Access {
        if self.error_code & 1 << 4 != 0 {
            Access::Execute
        } else if self.error_code & 1 << 1 != 0 {
            Access::Write
        } else {
            Access::Read
        }
    }

    /// Whether there is a page at this address. If there is one, it doesn't allow this access.
    pub fn is_mapped(&self) -> bool {
        self.error_code & 1 != 0
    }

    /// Whether the entry of the page table is invalid, because it uses reserved bits.
    pub fn is_invalid_entry(&self) -> bool {
        self.error_code & 1 << 3 != 0
    }
}

impl FaultInfo for PageFaultInfo {
    const HAS_ERROR_CODE: bool = true;

    fn read(error_code: u64) -> Self {
        Self {
            address: cpu::page_fault_address(),
            error_code,
        }
    }
}

impl fmt::Display for PageFaultInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let access = match self.access() {
            Access::Read => "read",
            Access::Write => "write",
            Access::Execute => "execute",
        };
        let reason = match self.access() {
            _ if !self.is_mapped() => "isn't mapped",
            _ if self.is_invalid_entry() => "has an invalid page table entry",
            Access::Read => "isn't readable",
            Access::Write => "is read-only",
            Access::Execute => "isn't executable",
        };
        write!(f, "cannot {access} {:#x}, which {reason}", self.address)
    }
}

/// What is known about a double fault. Its error code is always 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoubleFaultInfo {
    page_fault_address: usize,
}

impl DoubleFaultInfo {
    /// The address of the last page fault.
    ///
    /// The most common cause of a double fault is a page fault that couldn't be handled because the stack is full. In this
    /// case, this address is right after the end of the stack.
    pub fn page_fault_address(&self) -> usize {
        self.page_fault_address
    }
}

impl FaultInfo for DoubleFaultInfo {
    const HAS_ERROR_CODE: bool = true;

    fn read(_error_code: u64) -> Self {
        Self {
            page_fault_address: cpu::page_fault_address(),
        }
    }
}

impl fmt::Display for DoubleFaultInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the last page fault was at {:#x}",
            self.page_fault_address
        )
    }
}

/// The parts of a fault that are checked by [`check_faults`].
#[derive(Clone, Copy)]
pub(crate) struct FaultEntry {
    pub(crate) vector: u8,
    pub(crate) has_error_code: bool,
    pub(crate) ist: u8,
}

/// The faults for which the CPU pushes an error code, with one bit for each of them.
const ERROR_CODES: u32 = 1 << 8 | 0b11111 << 10 | 1 << 17 | 1 << 21 | 0b11 << 29;

/// Checks the table of faults. This is called at compile time.
pub(crate) const fn check_faults(faults: &[FaultEntry]) {
    let mut i = 0;
    while i < faults.len() {
        let fault = faults[i];
        assert!(fault.vector < 32, "the vectors of the faults are below 32");
        assert!(
            fault.has_error_code == (ERROR_CODES >> fault.vector & 1 != 0),
            "the error code doesn't match what the CPU pushes"
        );
        assert!(
            fault.ist as usize <= BACKUP_STACKS,
            "this backup stack doesn't exist"
        );

        let mut j = 0;
        while j < i {
            assert!(
                faults[j].vector != fault.vector,
                "two faults have the same vector"
            );
            assert!(
                fault.ist == 0 || faults[j].ist != fault.ist,
                "two faults use the same backup stack"
            );
            j += 1;
        }
        i += 1;
    }
}

/// Creates the types of the faults, and the code that needs all of them.
macro_rules! faults {
    ($($name:ident = $vector:literal, $text:literal, $info:ty => $output:ty, $stack:ty;)*) => {
        $(
            #[doc = $text]
            pub struct $name;

            impl sealed::Sealed for $name {}

            impl Fault for $name {
                const VECTOR: u8 = $vector;
                const NAME: &'static str = $text;
                type Info = $info;
                type Output = $output;
                type Stack = $stack;
            }
        )*

        pub(crate) const FAULTS: &[FaultEntry] = &[$(FaultEntry {
            vector: $vector,
            has_error_code: <$info as FaultInfo>::HAS_ERROR_CODE,
            ist: <$stack as StackFor<$name>>::IST,
        }),*];
        const _: () = check_faults(FAULTS);

        /// A type that handles all of the faults.
        pub trait FaultHandlers: $(Handler<$name> +)* {}
        impl<H: $(Handler<$name> +)*> FaultHandlers for H {}

        impl Idt {
            /// Sets the handlers of all the faults.
            pub(crate) fn set_faults<H: FaultHandlers>(&mut self) {
                $(self.set_fault::<$name, H>();)*
            }
        }
    };
}

faults! {
    // name             = vector, description,           info            => output, stack
    DivideError         = 0,  "Divide error",             NoInfo          => (), CurrentStack;
    Debug               = 1,  "Debug",                    NoInfo          => (), CurrentStack;
    NonMaskable         = 2,  "Non-maskable interrupt",   NoInfo          => (), CurrentStack;
    Breakpoint          = 3,  "Breakpoint",               NoInfo          => (), CurrentStack;
    Overflow            = 4,  "Overflow",                 NoInfo          => (), CurrentStack;
    BoundRange          = 5,  "Bound range exceeded",     NoInfo          => (), CurrentStack;
    InvalidOpcode       = 6,  "Invalid instruction",      NoInfo          => (), CurrentStack;
    DeviceNotAvailable  = 7,  "FPU not available",        NoInfo          => (), CurrentStack;
    DoubleFault         = 8,  "Double fault",             DoubleFaultInfo => !,  Ist<1>;
    InvalidTss          = 10, "Invalid TSS",              SegmentInfo     => (), CurrentStack;
    SegmentNotPresent   = 11, "Segment not present",      SegmentInfo     => (), CurrentStack;
    StackSegment        = 12, "Stack segment fault",      SegmentInfo     => (), CurrentStack;
    GeneralProtection   = 13, "General protection fault", SegmentInfo     => (), CurrentStack;
    PageFault           = 14, "Page fault",               PageFaultInfo   => (), CurrentStack;
    X87FloatingPoint    = 16, "x87 floating point error", NoInfo          => (), CurrentStack;
    AlignmentCheck      = 17, "Alignment check",          ErrorCode       => (), CurrentStack;
    MachineCheck        = 18, "Machine check",            NoInfo          => !,  CurrentStack;
    SimdFloatingPoint   = 19, "SIMD floating point error", NoInfo         => (), CurrentStack;
    Virtualization      = 20, "Virtualization error",     NoInfo          => (), CurrentStack;
    ControlProtection   = 21, "Control protection",       ErrorCode       => (), CurrentStack;
    HypervisorInjection = 28, "Hypervisor injection",     NoInfo          => (), CurrentStack;
    VmmCommunication    = 29, "VMM communication",        ErrorCode       => (), CurrentStack;
    Security            = 30, "Security",                 ErrorCode       => (), CurrentStack;
}
