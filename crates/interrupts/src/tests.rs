use core::{
    arch::{asm, naked_asm},
    cell::Cell,
    hint::black_box,
    marker::PhantomData,
    mem::{offset_of, transmute},
    ptr::NonNull,
    sync::atomic::Ordering,
    time::Duration,
};
use std::{
    boxed::Box, format, panic::catch_unwind, string::String, sync::Mutex, thread_local, vec::Vec,
};

use crate::{
    BackupStack, DefaultHandler, FaultFrame, Handler, Idt, Interrupt, InterruptController,
    InterruptEntry, InterruptHandler, InterruptMutex, Interrupts, InterruptsDisabled, Ist, Line,
    LoadedIdt, Platform, Register, Registers, Segments, Timer, UnavailableLine, UnsupportedPeriod,
    controller::{UnexpectedStub, check_interrupts, line_entries, num_unexpected_interrupts},
    cpu::{self, FAKE_INTERRUPT_FLAG},
    faults::*,
    idt::{Entry, FaultStub},
    segments::{CODE_DESCRIPTOR, CODE_SELECTOR, TSS_SELECTOR, Tss, tss_descriptor},
    use_default_handler,
};

struct Stop;

impl DefaultHandler for Stop {
    fn handle_default<F: Fault>(_frame: &FaultFrame, _info: F::Info) -> F::Output {
        unreachable!()
    }
}

impl<F: Fault> Handler<F> for Stop {}

/// The values are from the AMD64 manual, volume 2, section 8.2.
#[test]
fn test_fault_table() {
    fn check<F: Fault>(vector: u8, has_error_code: bool, ist: u8) -> u8 {
        assert_eq!(F::VECTOR, vector, "{}", F::NAME);
        assert_eq!(F::Info::HAS_ERROR_CODE, has_error_code, "{}", F::NAME);
        let fault = FAULTS.iter().find(|fault| fault.vector == vector).unwrap();
        assert_eq!(fault.ist, ist, "{}", F::NAME);
        vector
    }

    let vectors = [
        check::<DivideError>(0, false, 0),
        check::<Debug>(1, false, 0),
        check::<NonMaskable>(2, false, 0),
        check::<Breakpoint>(3, false, 0),
        check::<Overflow>(4, false, 0),
        check::<BoundRange>(5, false, 0),
        check::<InvalidOpcode>(6, false, 0),
        check::<DeviceNotAvailable>(7, false, 0),
        check::<DoubleFault>(8, true, 1),
        check::<InvalidTss>(10, true, 0),
        check::<SegmentNotPresent>(11, true, 0),
        check::<StackSegment>(12, true, 0),
        check::<GeneralProtection>(13, true, 0),
        check::<PageFault>(14, true, 0),
        check::<X87FloatingPoint>(16, false, 0),
        check::<AlignmentCheck>(17, true, 0),
        check::<MachineCheck>(18, false, 0),
        check::<SimdFloatingPoint>(19, false, 0),
        check::<Virtualization>(20, false, 0),
        check::<ControlProtection>(21, true, 0),
        check::<HypervisorInjection>(28, false, 0),
        check::<VmmCommunication>(29, true, 0),
        check::<Security>(30, true, 0),
    ];
    assert!(FAULTS.iter().map(|fault| fault.vector).eq(vectors));
}

/// These checks run at compile time, so make sure that they find the mistakes.
#[test]
fn test_check_faults() {
    fn error(faults: &'static [FaultEntry]) -> String {
        let error = catch_unwind(|| check_faults(faults)).unwrap_err();
        String::from(*error.downcast_ref::<&str>().unwrap())
    }
    const fn fault(vector: u8, has_error_code: bool, ist: u8) -> FaultEntry {
        FaultEntry {
            vector,
            has_error_code,
            ist,
        }
    }

    check_faults(&[]);
    check_faults(const { &[fault(0, false, 0), fault(8, true, 1), fault(18, false, 0)] });

    let invalid_vector = const { &[fault(0, false, 0), fault(32, false, 0)] };
    assert!(error(invalid_vector).contains("below 32"));
    let missing_error_code = const { &[fault(14, false, 0)] };
    assert!(error(missing_error_code).contains("error code"));
    let unexpected_error_code = const { &[fault(3, true, 0)] };
    assert!(error(unexpected_error_code).contains("error code"));
    let missing_stack = const { &[fault(8, true, 2)] };
    assert!(error(missing_stack).contains("doesn't exist"));
    let same_vector = const { &[fault(3, false, 0), fault(4, false, 0), fault(3, false, 0)] };
    assert!(error(same_vector).contains("same vector"));
    let same_stack = const { &[fault(8, true, 1), fault(4, false, 0), fault(18, false, 1)] };
    assert!(error(same_stack).contains("same backup stack"));
}

/// Reads an entry of the IDT like the CPU: returns its address, segment, backup stack and flags.
fn decode(entry: Entry) -> (u64, u16, u8, u8) {
    // SAFETY: the entry doesn't have any padding.
    let bits: u128 = unsafe { transmute(entry) };
    assert_eq!(bits >> 96, 0, "the reserved bits have to be 0");
    let addr = bits & 0xffff | bits >> 48 << 16;
    (
        addr as u64,
        (bits >> 16) as u16,
        (bits >> 32) as u8,
        (bits >> 40) as u8,
    )
}

#[test]
fn test_idt_entry() {
    let addr = 0xffff_ffff_8765_4321;
    assert_eq!(decode(Entry::new(addr, 0)), (addr, 0x08, 0, 0x8e));
    let addr = 0x0123_4567_89ab_cdef;
    assert_eq!(decode(Entry::new(addr, 7)), (addr, 0x08, 7, 0x8e));
    assert_eq!(decode(Entry::EMPTY), (0, 0, 0, 0));
}

#[test]
fn test_idt() {
    let idt = Idt::new::<FakeController, Stop, Tick>(Ist::FAKE);
    assert_eq!((&raw const idt).addr() % 4096, 0);

    let lines = line_entries::<FakeController>();
    let interrupts: Vec<InterruptEntry> = [InterruptEntry::new::<FakeTimer, Tick>()]
        .into_iter()
        .chain(FakeController::INTERNAL_INTERRUPTS.iter().copied())
        .chain(lines)
        .collect();
    assert_eq!(interrupts.len(), 1 + 2 + 16);
    let unexpected = cpu::stub::<UnexpectedStub<FakeController>> as *const ();

    // All of the faults and of the interrupts have their own entry.
    for (vector, entry) in idt.0.iter().enumerate() {
        let has_vector = |other: u8| other as usize == vector;
        let fault = FAULTS.iter().find(|fault| has_vector(fault.vector));
        let interrupt = interrupts.iter().find(|entry| has_vector(entry.vector));
        let (addr, segment, ist, flags) = decode(*entry);
        match (fault, interrupt) {
            (Some(fault), None) => {
                assert_ne!(addr, 0);
                assert_eq!((segment, ist, flags), (CODE_SELECTOR, fault.ist, 0x8e));
            }
            (None, Some(interrupt)) => {
                assert_eq!(addr, (interrupt.stub as *const ()).addr() as u64);
                assert_eq!((segment, ist, flags), (CODE_SELECTOR, 0, 0x8e));
            }
            // The other vectors of the faults are reserved.
            (None, None) if vector < 32 => assert_eq!(*entry, Entry::EMPTY),
            (None, None) => {
                assert_eq!(addr, unexpected.addr() as u64);
                assert_eq!((segment, ist, flags), (CODE_SELECTOR, 0, 0x8e));
            }
            (Some(_), Some(_)) => panic!("the vector {vector} is used twice"),
        }
    }
    let stub = cpu::stub::<FaultStub<DoubleFault, Stop>> as *const ();
    assert_eq!(decode(idt.0[8]).0, stub.addr() as u64);
}

/// The faults use their own handler if there is one, and the default one otherwise.
#[test]
fn test_default_handler() {
    struct Faults;

    impl DefaultHandler for Faults {
        fn handle_default<F: Fault>(_frame: &FaultFrame, info: F::Info) -> F::Output {
            add_event(&format!("default {}: {info}", F::NAME));
            // SAFETY: this is only used for the faults that can return, so the type is `()`.
            unsafe { core::mem::transmute_copy(&()) }
        }
    }

    impl Handler<Breakpoint> for Faults {
        fn handle(_frame: &FaultFrame, _info: NoInfo) {
            add_event("breakpoint");
        }
    }

    use_default_handler!(Faults: DivideError, GeneralProtection);

    raise_and_check::<DivideError, Faults>(0);
    raise_and_check::<Breakpoint, Faults>(0);
    raise_and_check::<GeneralProtection, Faults>(0x10);
    let expected = [
        "default Divide error: no error code",
        "breakpoint",
        "default General protection fault: caused by the entry 2 of the GDT",
    ];
    assert_eq!(EVENTS.take(), expected);
}

#[test]
fn test_segments() {
    // Same as `boot/gdt.s`, which is used before this one.
    assert_eq!(CODE_DESCRIPTOR, 0x0020_9800_0000_0000);
    assert_eq!((CODE_SELECTOR, TSS_SELECTOR), (0x08, 0x10));

    let mut segments = Segments::new();
    let stack_top = 0xffff_ffff_8123_4560;
    segments.set_backup_stack(stack_top);
    let tss_addr = (&raw const segments.tss).addr();

    // SAFETY: the tables don't have any padding.
    let gdt: [u64; 4] = unsafe { transmute(segments.gdt) };
    let tss: [u32; 26] = unsafe { transmute(segments.tss) };
    assert_eq!(gdt[..2], [0, CODE_DESCRIPTOR]);
    assert_eq!(gdt[2..], tss_descriptor(tss_addr as u64));

    // Everything is 0 except the first backup stack, and the offset of the I/O permissions.
    let mut expected = [0; 26];
    expected[9] = stack_top as u32;
    expected[10] = (stack_top >> 32) as u32;
    expected[25] = 104 << 16;
    assert_eq!(tss, expected);
    assert_eq!(offset_of!(Tss, ist), 9 * 4);
}

#[test]
fn test_backup_stack() {
    let stacks = Box::new([const { BackupStack::<8192>::new() }; 2]);
    let start = (&raw const stacks[0]).addr();
    assert_eq!(start % 4096, 0);
    // The stack is right after the guard page, and there is nothing else.
    assert_eq!(size_of::<BackupStack<8192>>(), 3 * 4096);
    assert_eq!(stacks[0].guard_page(), start..start + 4096);
    assert_eq!(stacks[1].guard_page().start, start + 3 * 4096);
}

#[test]
fn test_tss_descriptor() {
    let addr = 0x0123_4567_89ab_cdef;
    let [low, high] = tss_descriptor(addr);

    // Read it like the CPU.
    let limit = low & 0xffff | (low >> 48 & 0xf) << 16;
    let base = low >> 16 & 0xff_ffff | low >> 56 << 24 | high << 32;
    assert_eq!((limit, base), (103, addr));
    assert_eq!(low >> 40 & 0xff, 0x89, "present, available 64-bit TSS");
    assert_eq!(low >> 52 & 0xf, 0, "the size is in bytes");
    assert_eq!(high >> 32, 0, "the reserved bits have to be 0");
}

/// The registers before and after a fault: the 15 general purpose registers in the order of [`FaultFrame`], followed by
/// `rip`, `cs`, `rflags`, `rsp` and `ss`.
type CpuRegisters = [u64; 20];

const RFLAGS: usize = 17;
const DIRECTION_FLAG: u64 = 1 << 10;

/// Does the same thing as the CPU when there is a fault: pushes its state and jumps to the stub. The `iretq` instruction
/// also works in user mode, so the stub comes back here.
///
/// The general purpose registers are loaded from `registers` before the fault, and stored there when the stub returns.
/// The others are set to what was pushed, except `rflags`, which is read again after the fault.
///
/// # Safety
/// `stub` has to be a stub. `has_error_code` has to be 1 if its fault has an error code, and 0 otherwise.
#[unsafe(naked)]
unsafe extern "C" fn raise(
    registers: &mut CpuRegisters,
    stub: *const (),
    has_error_code: u64,
    error_code: u64,
) {
    naked_asm!(
        "push rbx",
        "push rbp",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        // The stack is aligned to 16 bytes after this, like the CPU does.
        "push rdi",
        "mov rax, rsp",
        "xor r8d, r8d",
        // The stub has to clear this flag, and to restore it at the end.
        "std",
        // This is what the CPU pushes.
        "mov r8w, ss",
        "push r8",
        "mov [rdi + 19 * 8], r8",
        "push rax",
        "mov [rdi + 18 * 8], rax",
        "pushfq",
        "mov r8, [rsp]",
        "mov [rdi + 17 * 8], r8",
        "xor r8d, r8d",
        "mov r8w, cs",
        "push r8",
        "mov [rdi + 16 * 8], r8",
        "lea r8, [rip + 2f]",
        "push r8",
        "mov [rdi + 15 * 8], r8",
        "test rdx, rdx",
        "jz 3f",
        "push rcx",
        "3:",
        // Load the registers, and jump to the stub.
        "push rsi",
        "mov rax, [rdi]",
        "mov rbx, [rdi + 1 * 8]",
        "mov rcx, [rdi + 2 * 8]",
        "mov rdx, [rdi + 3 * 8]",
        "mov rsi, [rdi + 4 * 8]",
        "mov rbp, [rdi + 6 * 8]",
        "mov r8, [rdi + 7 * 8]",
        "mov r9, [rdi + 8 * 8]",
        "mov r10, [rdi + 9 * 8]",
        "mov r11, [rdi + 10 * 8]",
        "mov r12, [rdi + 11 * 8]",
        "mov r13, [rdi + 12 * 8]",
        "mov r14, [rdi + 13 * 8]",
        "mov r15, [rdi + 14 * 8]",
        "mov rdi, [rdi + 5 * 8]",
        "ret",
        // The stub returns here. Store the registers, without changing the flags.
        "2:",
        "xchg rdi, [rsp]",
        "mov [rdi], rax",
        "mov [rdi + 1 * 8], rbx",
        "mov [rdi + 2 * 8], rcx",
        "mov [rdi + 3 * 8], rdx",
        "mov [rdi + 4 * 8], rsi",
        "mov [rdi + 6 * 8], rbp",
        "mov [rdi + 7 * 8], r8",
        "mov [rdi + 8 * 8], r9",
        "mov [rdi + 9 * 8], r10",
        "mov [rdi + 10 * 8], r11",
        "mov [rdi + 11 * 8], r12",
        "mov [rdi + 12 * 8], r13",
        "mov [rdi + 13 * 8], r14",
        "mov [rdi + 14 * 8], r15",
        "pop rax",
        "mov [rdi + 5 * 8], rax",
        "pushfq",
        "pop rax",
        "mov [rdi + 17 * 8], rax",
        "cld",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbp",
        "pop rbx",
        "ret",
    )
}

/// Raises a fault, and checks that the registers don't change.
fn raise_and_check<F: Fault, H: Handler<F>>(error_code: u64) -> CpuRegisters {
    let stub = cpu::stub::<FaultStub<F, H>> as *const ();
    // SAFETY: we have the same type for the fault and for the error code.
    unsafe { run_stub(F::VECTOR, stub, F::Info::HAS_ERROR_CODE, error_code) }
}

/// Runs a stub, and checks that the registers don't change.
///
/// # Safety
/// Same as [`raise`].
unsafe fn run_stub(
    vector: u8,
    stub: *const (),
    has_error_code: bool,
    error_code: u64,
) -> CpuRegisters {
    let mut registers = CpuRegisters::default();
    for (i, register) in registers[..15].iter_mut().enumerate() {
        *register = 0x0101_0101_0101_0101 * (i as u64 + 1) + vector as u64;
    }
    let before = registers;

    // SAFETY: guaranteed by the caller.
    unsafe { raise(&mut registers, stub, has_error_code.into(), error_code) };

    assert_eq!(registers[..15], before[..15]);
    assert_ne!(registers[RFLAGS] & DIRECTION_FLAG, 0);
    registers
}

/// What a handler has seen.
#[derive(Clone, Copy)]
struct Call {
    vector: u8,
    frame: FaultFrame,
    rflags: u64,
    is_stack_aligned: bool,
}

thread_local! {
    static CALLS: Cell<Vec<Call>> = const { Cell::new(Vec::new()) };
}

/// Stores what it receives. The handlers can't panic, because there isn't any code to unwind the stack after them.
struct Record;

impl DefaultHandler for Record {
    fn handle_default<F: Fault>(_frame: &FaultFrame, _info: F::Info) -> F::Output {
        unreachable!()
    }
}

impl<F: Fault<Output = ()>> Handler<F> for Record {
    fn handle(frame: &FaultFrame, _info: F::Info) {
        #[repr(align(16))]
        struct Aligned(#[expect(unused)] u8);

        let rflags;
        // SAFETY: this only reads the flags.
        unsafe { asm!("pushfq", "pop {}", out(reg) rflags) };
        // The compiler assumes that the stack is aligned when the function starts.
        let is_stack_aligned = black_box((&raw const *black_box(&Aligned(0))).addr()) % 16 == 0;

        let mut calls = CALLS.take();
        calls.push(Call {
            vector: F::VECTOR,
            frame: *frame,
            rflags,
            is_stack_aligned,
        });
        CALLS.set(calls);

        // Change all of the registers that a function is allowed to change.
        // SAFETY: the compiler knows that they are changed.
        unsafe {
            asm!(
                "mov rax, -1",
                "mov rcx, -1",
                "mov rdx, -1",
                "mov rsi, -1",
                "mov rdi, -1",
                "mov r8, -1",
                "mov r9, -1",
                "mov r10, -1",
                "mov r11, -1",
                clobber_abi("C"),
            )
        };
    }
}

/// Checks that a handler received the state of the CPU before the fault.
fn check_call(call: &Call, vector: u8, registers: &CpuRegisters, error_code: u64) {
    assert_eq!(call.vector, vector);
    assert_eq!(call.rflags & DIRECTION_FLAG, 0);
    assert!(call.is_stack_aligned);

    let mut expected = Vec::from(&registers[..15]);
    expected.push(error_code);
    expected.extend(&registers[15..]);
    // SAFETY: the frame only contains integers.
    let frame: [u64; 21] = unsafe { transmute(call.frame) };
    assert_eq!(frame[..], expected);
}

#[test]
fn test_stub() {
    let breakpoint = raise_and_check::<Breakpoint, Record>(0);
    let segment = raise_and_check::<GeneralProtection, Record>(0x202);
    let alignment = raise_and_check::<AlignmentCheck, Record>(u64::MAX);
    let divide = raise_and_check::<DivideError, Record>(0);

    let calls = CALLS.take();
    assert_eq!(calls.len(), 4);
    check_call(&calls[0], 3, &breakpoint, 0);
    check_call(&calls[1], 13, &segment, 0x202);
    check_call(&calls[2], 17, &alignment, u64::MAX);
    check_call(&calls[3], 0, &divide, 0);
}

#[test]
fn test_fault_in_handler() {
    struct Nested;
    impl DefaultHandler for Nested {
        fn handle_default<F: Fault>(_frame: &FaultFrame, _info: F::Info) -> F::Output {
            unreachable!()
        }
    }
    impl Handler<Breakpoint> for Nested {
        fn handle(frame: &FaultFrame, info: NoInfo) {
            raise_and_check::<GeneralProtection, Record>(8);
            <Record as Handler<Breakpoint>>::handle(frame, info);
        }
    }

    let breakpoint = raise_and_check::<Breakpoint, Nested>(0);
    let calls = CALLS.take();
    assert_eq!(calls.len(), 2);
    assert_eq!((calls[0].vector, calls[0].frame.error_code), (13, 8));
    check_call(&calls[1], 3, &breakpoint, 0);
}

#[test]
fn test_frame_fields() {
    let values: [u64; 21] = core::array::from_fn(|i| 0x1234_5678_0000_0000 + i as u64);
    // SAFETY: the frame only contains integers.
    let frame: FaultFrame = unsafe { transmute(values) };
    let fields = [
        frame.rax,
        frame.rbx,
        frame.rcx,
        frame.rdx,
        frame.rsi,
        frame.rdi,
        frame.rbp,
        frame.r8,
        frame.r9,
        frame.r10,
        frame.r11,
        frame.r12,
        frame.r13,
        frame.r14,
        frame.r15,
        frame.error_code,
        frame.rip,
        frame.cs,
        frame.rflags,
        frame.rsp,
        frame.ss,
    ];
    assert_eq!(fields, values);

    // All of the registers are printed once with their name, except the error code and the segments.
    let text = format!("{frame}");
    assert_eq!(text.lines().count(), 6);
    assert!(text.lines().all(|line| line.len() <= 80));
    let names = [
        "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "r8 ", "r9 ", "r10", "r11", "r12", "r13",
        "r14", "r15", "", "rip", "", "rfl", "rsp", "",
    ];
    for (name, value) in names.into_iter().zip(values) {
        let expected = if name.is_empty() { 0 } else { 1 };
        assert_eq!(text.matches(&format!("{value:#018x}")).count(), expected);
        if expected == 1 {
            assert!(text.contains(&format!("{name} {value:#018x}")));
        }
    }
}

#[test]
fn test_page_fault_info() {
    fn info(error_code: u64) -> PageFaultInfo {
        PageFaultInfo {
            address: 0x1000,
            error_code,
        }
    }

    assert_eq!(info(0).address(), 0x1000);
    for (error_code, access, is_mapped, message) in [
        (
            0b00000,
            Access::Read,
            false,
            "cannot read 0x1000, which isn't mapped",
        ),
        (
            0b00010,
            Access::Write,
            false,
            "cannot write 0x1000, which isn't mapped",
        ),
        (
            0b10000,
            Access::Execute,
            false,
            "cannot execute 0x1000, which isn't mapped",
        ),
        (
            0b00001,
            Access::Read,
            true,
            "cannot read 0x1000, which isn't readable",
        ),
        (
            0b00011,
            Access::Write,
            true,
            "cannot write 0x1000, which is read-only",
        ),
        (
            0b10001,
            Access::Execute,
            true,
            "cannot execute 0x1000, which isn't executable",
        ),
        (
            0b01001,
            Access::Read,
            true,
            "cannot read 0x1000, which has an invalid page table entry",
        ),
    ] {
        let info = info(error_code);
        assert_eq!((info.access(), info.is_mapped()), (access, is_mapped));
        assert_eq!(info.is_invalid_entry(), error_code & 0b1000 != 0);
        assert_eq!(format!("{info}"), message);
    }
}

#[test]
fn test_segment_info() {
    for (error_code, entry, message) in [
        (0, None, "not caused by a segment"),
        (
            0x10,
            Some((DescriptorTable::Gdt, 2)),
            "caused by the entry 2 of the GDT",
        ),
        (
            0x14,
            Some((DescriptorTable::Ldt, 2)),
            "caused by the entry 2 of the LDT",
        ),
        // The first bit is set if the fault was caused by an interrupt.
        (
            0x202,
            Some((DescriptorTable::Idt, 64)),
            "caused by the entry 64 of the IDT",
        ),
        (
            0x203,
            Some((DescriptorTable::Idt, 64)),
            "caused by the entry 64 of the IDT",
        ),
        (
            0xfff8,
            Some((DescriptorTable::Gdt, 0x1fff)),
            "caused by the entry 8191 of the GDT",
        ),
    ] {
        let info = SegmentInfo { error_code };
        assert_eq!(info.entry(), entry);
        assert_eq!(format!("{info}"), message);
    }
}

thread_local! {
    /// What the functions of the fake controller did.
    static EVENTS: Cell<Vec<String>> = const { Cell::new(Vec::new()) };
}

fn add_event(event: &str) {
    let mut events = EVENTS.take();
    events.push(event.into());
    EVENTS.set(events);
}

/// A controller that only stores what is called.
struct FakeController;
struct FakeTimer;
struct Tick;

impl InterruptController for FakeController {
    type Timer = FakeTimer;
    type Error = &'static str;

    const INTERNAL_INTERRUPTS: &'static [InterruptEntry] = &[
        InterruptEntry::ignored::<39>(),
        InterruptEntry::ignored::<255>(),
    ];
    const FIRST_LINE_VECTOR: u8 = 64;

    fn new(platform: &mut impl Platform) -> Result<(Self, Self::Timer), Self::Error> {
        assert!(!are_interrupts_enabled());
        // SAFETY: the tests don't use the registers.
        unsafe { platform.map_registers(0x1000) }.ok_or("not mapped")?;
        Ok((Self, FakeTimer))
    }

    fn enable(&mut self, line: Line) -> Result<(), UnavailableLine> {
        assert!(!are_interrupts_enabled());
        add_event(&format!("enable {}", line.number()));
        // This line doesn't exist.
        if line == Line::new(2) {
            return Err(UnavailableLine(line));
        }
        Ok(())
    }

    fn disable(&mut self, line: Line) {
        add_event(&format!("disable {}", line.number()));
    }

    fn end(line: Line) {
        add_event(&format!("end {}", line.number()));
    }

    fn end_unexpected() {
        add_event("end unexpected");
    }
}

impl Interrupt for FakeTimer {
    const VECTOR: u8 = 48;

    fn end() {
        add_event("end");
    }
}

impl Timer for FakeTimer {
    fn start(&mut self, period: Duration) -> Result<(), UnsupportedPeriod> {
        Err(UnsupportedPeriod(period))
    }
}

impl InterruptHandler<FakeTimer> for Tick {
    fn handle() {
        add_event("tick");
        // Check the state of the CPU, and change the registers. The frame isn't used.
        // SAFETY: the frame only contains integers.
        <Record as Handler<Breakpoint>>::handle(&unsafe { core::mem::zeroed() }, NoInfo);
    }
}

#[test]
fn test_interrupt_stub() {
    let timer = InterruptEntry::new::<FakeTimer, Tick>();
    assert_eq!(timer.vector, 48);
    // SAFETY: the interrupts don't have an error code.
    unsafe { run_stub(48, timer.stub as *const (), false, 0) };
    // The controller is only told after the handler.
    assert_eq!(EVENTS.take(), ["tick", "end"]);
    let calls = CALLS.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].rflags & DIRECTION_FLAG, 0);
    assert!(calls[0].is_stack_aligned);

    let ignored = InterruptEntry::ignored::<39>();
    assert_eq!(ignored.vector, 39);
    // SAFETY: same as above.
    unsafe { run_stub(39, ignored.stub as *const (), false, 0) };
    assert!(EVENTS.take().is_empty());
}

#[test]
fn test_line() {
    assert!(Line::all().eq((0..16).map(Line::new)));
    assert_eq!(Line::KEYBOARD.number(), 1);
    for number in [16, 255] {
        assert!(catch_unwind(|| Line::new(number)).is_err());
    }
}

/// These checks run at compile time, so make sure that they find the mistakes.
#[test]
fn test_check_interrupts() {
    fn check(timer: u8, first_line: u8, internal: &'static [InterruptEntry]) {
        check_interrupts(timer, None, first_line, internal);
    }
    fn error(timer: u8, first_line: u8, internal: &'static [InterruptEntry]) -> String {
        let error = catch_unwind(|| check(timer, first_line, internal)).unwrap_err();
        String::from(*error.downcast_ref::<&str>().unwrap())
    }
    const FIRST: InterruptEntry = InterruptEntry::ignored::<32>();
    const SECOND: InterruptEntry = InterruptEntry::ignored::<33>();
    const LAST: InterruptEntry = InterruptEntry::ignored::<255>();

    check(48, 64, &[]);
    check(48, 64, &[FIRST, SECOND, LAST]);
    check(34, 239, &[FIRST, SECOND, LAST]);
    assert!(error(255, 64, &[FIRST, SECOND, LAST]).contains("the timer"));
    assert!(error(32, 64, &[FIRST, SECOND, LAST]).contains("the timer"));
    assert!(error(48, 64, &[FIRST, SECOND, FIRST]).contains("two interrupts"));
    assert!(error(48, 64, &[FIRST, LAST, LAST]).contains("two interrupts"));

    // The 16 lines, starting from the vector 64
    assert!(error(64, 64, &[]).contains("the timer has the same vector as a line"));
    assert!(error(79, 64, &[]).contains("the timer has the same vector as a line"));
    check(63, 64, &[]);
    check(80, 64, &[]);
    assert!(error(50, 33, &[FIRST, SECOND]).contains("a line has"));
    assert!(error(48, 240, &[FIRST, LAST]).contains("a line has"));

    // A timer that is connected to the line 3, or to the last one
    check_interrupts(67, Some(Line::new(3)), 64, &[FIRST, SECOND, LAST]);
    check_interrupts(79, Some(Line::new(15)), 64, &[FIRST, SECOND, LAST]);
    for vector in [48, 63, 66, 68, 80, 255] {
        let line = Some(Line::new(3));
        let error = catch_unwind(|| check_interrupts(vector, line, 64, &[])).unwrap_err();
        let message = error.downcast_ref::<&str>().unwrap();
        assert!(message.contains("the vector of its line"));
    }
}

/// A controller like the PIC, with a timer that is connected to the first line.
struct OldController;
struct OldTimer;

impl InterruptController for OldController {
    type Timer = OldTimer;
    type Error = &'static str;

    fn new(_platform: &mut impl Platform) -> Result<(Self, Self::Timer), Self::Error> {
        Ok((Self, OldTimer))
    }

    fn enable(&mut self, _line: Line) -> Result<(), UnavailableLine> {
        Ok(())
    }

    fn disable(&mut self, line: Line) {
        add_event(&format!("disable {}", line.number()));
    }

    fn end(_line: Line) {}

    fn end_unexpected() {}
}

impl Interrupt for OldTimer {
    const VECTOR: u8 = 32;

    fn end() {}
}

impl Timer for OldTimer {
    const LINE: Option<Line> = Some(Line::TIMER);

    fn start(&mut self, _period: Duration) -> Result<(), UnsupportedPeriod> {
        Ok(())
    }
}

impl InterruptHandler<OldTimer> for Tick {
    fn handle() {}
}

#[test]
fn test_timer_on_a_line() {
    let idt = Idt::new::<OldController, Stop, Tick>(Ist::FAKE);

    // The timer uses the vector of its line.
    let timer = InterruptEntry::new::<OldTimer, Tick>();
    let lines = line_entries::<OldController>();
    for (i, entry) in [timer].iter().chain(&lines[1..]).enumerate() {
        let addr = (entry.stub as *const ()).addr() as u64;
        assert_eq!(decode(idt.0[32 + i]).0, addr);
    }
}

/// The state of the interrupts is global, so only one test can use it at the same time.
static INTERRUPTS_STATE: Mutex<()> = Mutex::new(());

fn are_interrupts_enabled() -> bool {
    FAKE_INTERRUPT_FLAG.load(Ordering::Relaxed)
}

fn set_interrupts_enabled(enabled: bool) {
    FAKE_INTERRUPT_FLAG.store(enabled, Ordering::Relaxed);
}

#[test]
fn test_interrupts_disabled() {
    let _state = INTERRUPTS_STATE.lock().unwrap();

    for were_enabled in [true, false] {
        set_interrupts_enabled(were_enabled);
        let first = InterruptsDisabled::new();
        assert!(!are_interrupts_enabled());
        drop(first);
        assert_eq!(are_interrupts_enabled(), were_enabled);

        // They can be dropped in any order.
        let first = InterruptsDisabled::new();
        let second = InterruptsDisabled::new();
        drop(first);
        assert!(!are_interrupts_enabled());
        let third = InterruptsDisabled::new();
        drop(third);
        assert!(!are_interrupts_enabled());
        drop(second);
        assert_eq!(are_interrupts_enabled(), were_enabled);
    }

    // Enabling them waits for the others.
    set_interrupts_enabled(false);
    let first = InterruptsDisabled::new();
    InterruptsDisabled::new().enable();
    assert!(!are_interrupts_enabled());
    drop(first);
    assert!(are_interrupts_enabled());
    set_interrupts_enabled(false);
    InterruptsDisabled::new().enable();
    assert!(are_interrupts_enabled());
}

#[test]
fn test_interrupt_mutex() {
    let _state = INTERRUPTS_STATE.lock().unwrap();
    set_interrupts_enabled(true);

    let mutex = InterruptMutex::new(1);
    let other = InterruptMutex::new(10);
    {
        let mut value = mutex.lock();
        assert!(!are_interrupts_enabled());
        *value += 1;

        // The interrupts stay disabled if this fails.
        assert!(mutex.try_lock().is_none());
        assert!(!are_interrupts_enabled());

        let mut other = other.lock();
        *other += *value;
        drop(value);
        assert!(!are_interrupts_enabled());
        assert_eq!(*other, 12);
    }
    assert!(are_interrupts_enabled());

    let value = mutex.try_lock().unwrap();
    assert!(!are_interrupts_enabled());
    assert_eq!(*value, 2);
    drop(value);
    assert!(are_interrupts_enabled());

    // The interrupts are never enabled again if the guard isn't dropped.
    core::mem::forget(mutex.lock());
    // SAFETY: the guard doesn't exist anymore.
    unsafe { mutex.force_unlock() };
    assert_eq!(*mutex.lock(), 2);
    assert!(!are_interrupts_enabled());
    // Drop the missing one, for the other tests.
    drop(unsafe {
        core::mem::transmute::<PhantomData<*const ()>, InterruptsDisabled>(PhantomData)
    });
    assert!(are_interrupts_enabled());
}

/// Gives normal memory instead of the registers of a device, or fails.
struct FakePlatform(bool);

impl Platform for FakePlatform {
    unsafe fn map_registers(&mut self, _phys_addr: usize) -> Option<Registers> {
        #[repr(align(4096))]
        struct Page(#[expect(unused)] [u8; Registers::SIZE]);
        let page = Box::leak(Box::new(Page([0; Registers::SIZE])));
        // SAFETY: the memory is never freed.
        self.0
            .then(|| unsafe { Registers::new(NonNull::from_mut(page).cast()) })
    }

    fn acpi_table(&mut self, _signature: &[u8; 4]) -> Option<&'static [u8]> {
        None
    }
}

#[test]
fn test_new_interrupts() {
    let _state = INTERRUPTS_STATE.lock().unwrap();
    let idt = || LoadedIdt::<FakeController>(PhantomData);

    set_interrupts_enabled(false);
    let result = Interrupts::new(idt(), &mut FakePlatform(false));
    assert_eq!(result.err(), Some("not mapped"));
    assert!(!are_interrupts_enabled());

    let mut interrupts = Interrupts::new(idt(), &mut FakePlatform(true))
        .ok()
        .unwrap();
    assert!(are_interrupts_enabled());
    let error = interrupts.timer.start(Duration::from_millis(3));
    assert_eq!(error, Err(UnsupportedPeriod(Duration::from_millis(3))));

    // The interrupts can't be enabled while something needs them to be disabled.
    set_interrupts_enabled(false);
    let disabled = InterruptsDisabled::new();
    assert!(Interrupts::new(idt(), &mut FakePlatform(true)).is_ok());
    assert!(!are_interrupts_enabled());
    drop(disabled);
    assert!(are_interrupts_enabled());
}

/// Simulates an interrupt of this line, and returns what was called.
fn raise_line<C: InterruptController>(line: u8) -> Vec<String> {
    let entry = line_entries::<C>()[line as usize];
    assert_eq!(entry.vector, C::FIRST_LINE_VECTOR + line);
    // SAFETY: the interrupts don't have an error code.
    unsafe { run_stub(entry.vector, entry.stub as *const (), false, 0) };
    EVENTS.take()
}

#[test]
fn test_line_handlers() {
    let _state = INTERRUPTS_STATE.lock().unwrap();
    let idt = LoadedIdt::<FakeController>(PhantomData);
    let mut interrupts = Interrupts::new(idt, &mut FakePlatform(true)).ok().unwrap();
    let [keyboard, missing, last] = [1, 2, 15].map(Line::new);

    // The lines that aren't in use are ignored, but the controller is still told that they were handled.
    for line in 0..16 {
        assert_eq!(raise_line::<FakeController>(line), [format!("end {line}")]);
    }

    assert_eq!(
        interrupts.enable(keyboard, || add_event("keyboard")),
        Ok(())
    );
    assert_eq!(interrupts.enable(last, || add_event("last")), Ok(()));
    assert_eq!(EVENTS.take(), ["enable 1", "enable 15"]);
    assert_eq!(raise_line::<FakeController>(1), ["keyboard", "end 1"]);
    assert_eq!(raise_line::<FakeController>(15), ["last", "end 15"]);
    assert_eq!(raise_line::<FakeController>(0), ["end 0"]);

    // The first handler isn't replaced.
    let result = interrupts.enable(keyboard, || add_event("other"));
    assert_eq!(result, Err(UnavailableLine(keyboard)));
    assert!(EVENTS.take().is_empty());
    assert_eq!(raise_line::<FakeController>(1), ["keyboard", "end 1"]);

    // The handler isn't stored if the controller can't use the line.
    let result = interrupts.enable(missing, || add_event("missing"));
    assert_eq!(result, Err(UnavailableLine(missing)));
    assert_eq!(EVENTS.take(), ["enable 2"]);
    assert_eq!(raise_line::<FakeController>(2), ["end 2"]);

    // Another handler can use the line after it's disabled.
    interrupts.disable(keyboard);
    interrupts.disable(keyboard);
    assert_eq!(EVENTS.take(), ["disable 1"]);
    assert_eq!(raise_line::<FakeController>(1), ["end 1"]);
    // The handlers can use the other lines.
    fn nested() {
        assert!(!are_interrupts_enabled());
        add_event("nested");
        let idt = LoadedIdt::<FakeController>(PhantomData);
        let mut interrupts = Interrupts::new(idt, &mut FakePlatform(true)).ok().unwrap();
        interrupts.disable(Line::new(15));
    }
    assert_eq!(interrupts.enable(keyboard, nested), Ok(()));
    EVENTS.take();
    set_interrupts_enabled(false);
    let disabled = InterruptsDisabled::new();
    assert_eq!(
        raise_line::<FakeController>(1),
        ["nested", "disable 15", "end 1"]
    );
    drop(disabled);
    interrupts.disable(keyboard);
    EVENTS.take();
}

#[test]
fn test_unexpected_interrupt() {
    let stub = cpu::stub::<UnexpectedStub<FakeController>> as *const ();
    let previous = num_unexpected_interrupts();
    for i in 1..=3 {
        // SAFETY: the interrupts don't have an error code.
        unsafe { run_stub(100, stub, false, 0) };
        assert_eq!(EVENTS.take(), ["end unexpected"]);
        assert_eq!(num_unexpected_interrupts(), previous + i);
    }
}

#[test]
fn test_line_of_the_timer() {
    let _state = INTERRUPTS_STATE.lock().unwrap();
    let idt = LoadedIdt::<OldController>(PhantomData);
    let mut interrupts = Interrupts::new(idt, &mut FakePlatform(true)).ok().unwrap();

    // The handler would never be called.
    let result = interrupts.enable(Line::TIMER, || {});
    assert_eq!(result, Err(UnavailableLine(Line::TIMER)));
    // This would stop the timer.
    interrupts.disable(Line::TIMER);
    assert!(EVENTS.take().is_empty());
    assert_eq!(interrupts.enable(Line::KEYBOARD, || {}), Ok(()));
    interrupts.disable(Line::KEYBOARD);
    assert_eq!(EVENTS.take(), ["disable 1"]);
}

#[test]
fn test_registers() {
    #[repr(align(4096))]
    struct Page([u32; 1024]);
    let mut page = Page(core::array::from_fn(|i| i as u32));

    // SAFETY: the page isn't used by anything else until the end of this block.
    let registers = unsafe { Registers::new(NonNull::from_mut(&mut page).cast()) };
    for (offset, value) in [(0, 0), (4, 1), (0x390, 0xe4), (0xffc, 0x3ff)] {
        assert_eq!(registers.read(Register::new(offset)), value);
    }
    registers.write(Register::new(0xb0), 0x1234_5678);
    registers.write(Register::new(0xffc), u32::MAX);

    let changed: Vec<usize> = (0..1024).filter(|&i| page.0[i] != i as u32).collect();
    assert_eq!(changed, [0xb0 / 4, 1023]);
    assert_eq!((page.0[0xb0 / 4], page.0[1023]), (0x1234_5678, u32::MAX));

    for offset in [1, 2, 0xfff, 0x1000, usize::MAX - 3] {
        assert!(catch_unwind(|| Register::new(offset)).is_err());
    }
}
