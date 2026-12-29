use core::{
    arch::{asm, naked_asm},
    cell::Cell,
    hint::black_box,
    mem::{offset_of, transmute},
};
use std::{format, panic::catch_unwind, string::String, thread_local, vec::Vec};

use crate::{
    FaultFrame, Handler, Idt, Ist, Segments, cpu,
    faults::*,
    idt::Entry,
    segments::{CODE_DESCRIPTOR, CODE_SELECTOR, TSS_SELECTOR, Tss, tss_descriptor},
};

struct Stop;

impl<F: Fault> Handler<F> for Stop {
    fn handle(_frame: &FaultFrame, _info: F::Info) -> F::Output {
        unreachable!()
    }
}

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
    struct Other;
    impl Handler<PageFault> for Other {
        fn handle(_frame: &FaultFrame, _info: PageFaultInfo) {}
    }

    let mut idt = Idt::new::<Stop>(Ist::FAKE);
    assert_eq!((&raw const idt).addr() % 16, 0);
    assert_eq!(size_of::<Idt>(), 4096);

    // All of the faults have an entry, and there is nothing else.
    for (vector, entry) in idt.0.iter().enumerate() {
        match FAULTS.iter().find(|fault| fault.vector as usize == vector) {
            Some(fault) => {
                let (addr, segment, ist, flags) = decode(*entry);
                assert_ne!(addr, 0);
                assert_eq!((segment, ist, flags), (CODE_SELECTOR, fault.ist, 0x8e));
            }
            None => assert_eq!(*entry, Entry::EMPTY),
        }
    }
    let stub = cpu::stub::<DoubleFault, Stop> as *const ();
    assert_eq!(decode(idt.0[8]).0, stub.addr() as u64);

    // This only changes one of them.
    let previous = idt.0;
    idt.set::<PageFault, Other>();
    let stub = cpu::stub::<PageFault, Other> as *const ();
    assert_eq!(decode(idt.0[14]).0, stub.addr() as u64);
    let changed: Vec<usize> = (0..256).filter(|&i| idt.0[i] != previous[i]).collect();
    assert_eq!(changed, [14]);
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
type Registers = [u64; 20];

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
    registers: &mut Registers,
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
fn raise_and_check<F: Fault, H: Handler<F>>(error_code: u64) -> Registers {
    let mut registers = Registers::default();
    for (i, register) in registers[..15].iter_mut().enumerate() {
        *register = 0x0101_0101_0101_0101 * (i as u64 + 1) + F::VECTOR as u64;
    }
    let before = registers;

    let stub = cpu::stub::<F, H> as *const ();
    // SAFETY: we have the same type for the fault and for the error code.
    unsafe {
        raise(
            &mut registers,
            stub,
            F::Info::HAS_ERROR_CODE.into(),
            error_code,
        )
    };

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
fn check_call(call: &Call, vector: u8, registers: &Registers, error_code: u64) {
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
