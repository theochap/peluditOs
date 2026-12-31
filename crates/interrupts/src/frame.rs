use core::fmt;

/// The state of the CPU when a fault happened.
///
/// The handlers can't change it, because it's restored when they return:
/// ```compile_fail,E0594
/// use pelu_interrupts::{DefaultHandler, FaultFrame, Handler, faults::{Breakpoint, Fault, NoInfo}};
///
/// struct Faults;
/// # impl DefaultHandler for Faults {
/// #     fn handle_default<F: Fault>(_frame: &FaultFrame, _info: F::Info) -> F::Output {
/// #         loop {}
/// #     }
/// # }
/// impl Handler<Breakpoint> for Faults {
///     fn handle(frame: &FaultFrame, _info: NoInfo) {
///         frame.rip += 1;
///     }
/// }
/// ```
// The order has to match `cpu::stub`, followed by what the CPU pushes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct FaultFrame {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    /// This is 0 for the faults that don't have an error code.
    pub error_code: u64,
    /// The instruction that caused the fault. For the breakpoints, this is the next one.
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

impl fmt::Display for FaultFrame {
    /// Prints the registers in 6 lines, which fit in the 80 columns of the VGA buffer.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let registers = [
            [("rip", self.rip), ("rsp", self.rsp), ("rfl", self.rflags)],
            [("rax", self.rax), ("rbx", self.rbx), ("rcx", self.rcx)],
            [("rdx", self.rdx), ("rsi", self.rsi), ("rdi", self.rdi)],
            [("rbp", self.rbp), ("r8 ", self.r8), ("r9 ", self.r9)],
            [("r10", self.r10), ("r11", self.r11), ("r12", self.r12)],
            [("r13", self.r13), ("r14", self.r14), ("r15", self.r15)],
        ];
        for (i, [first, second, third]) in registers.into_iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(f, "{} {:#018x}", first.0, first.1)?;
            write!(f, "  {} {:#018x}", second.0, second.1)?;
            write!(f, "  {} {:#018x}", third.0, third.1)?;
        }
        Ok(())
    }
}
