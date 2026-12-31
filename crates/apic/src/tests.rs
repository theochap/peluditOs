use core::{ops::Range, ptr::NonNull, time::Duration};
use std::{boxed::Box, format, vec, vec::Vec};

use pelu_acpi::{IoApicInfo, Madt};
use pelu_interrupts::{
    Interrupt, InterruptController, Line, Platform, Register, Registers, Timer, UnavailableLine,
    UnsupportedPeriod,
};

use crate::{
    Apic, ApicError, LocalTimer,
    controller::io_apic_destination,
    cpu::{APIC_BASE, CPUID, CYCLES_PER_COUNT, ON_PIT_DONE, WRITES, X2APIC, cycles},
    crystal::{estimated_frequency, reported_frequency},
    io::{self, IoApic, IoRegisters},
    local::{DIVIDE_BY_16, ENABLED, MASKED, PERIODIC, enable},
    pit::{Countdown, MAX_CYCLES, MIN_CYCLES_PER_COUNT},
    port::Port,
    registers::{LocalRegister, LocalRegisters},
};

const JUNK: u32 = 0xdead_beef;

/// Returns normal memory instead of the registers.
#[expect(unsafe_code)]
fn fake_registers() -> Registers {
    #[repr(align(4096))]
    struct Page(#[expect(unused)] [u32; Registers::SIZE / 4]);
    let page = Box::leak(Box::new(Page([JUNK; Registers::SIZE / 4])));
    // SAFETY: the memory is never freed.
    let registers = unsafe { Registers::new(NonNull::from_mut(page).cast()) };
    // No interrupt is being handled.
    for offset in IN_SERVICE.step_by(16) {
        registers.write(Register::new(offset), 0);
    }
    registers
}

/// The offsets of the registers that contain the interrupts that are being handled.
const IN_SERVICE: Range<usize> = 0x100..0x180;

/// The registers that were changed, with their offset.
fn changed(registers: &Registers) -> Vec<(usize, u32)> {
    (0..Registers::SIZE)
        .step_by(4)
        .map(|offset| (offset, registers.read(Register::new(offset))))
        .filter(|(offset, value)| {
            let is_in_service = IN_SERVICE.contains(offset) && offset % 16 == 0;
            *value != if is_in_service { 0 } else { JUNK }
        })
        .collect()
}

/// Same as [`changed`], for the registers of the local APIC in any mode. The offsets are always the ones in the memory.
fn changed_local(registers: &LocalRegisters) -> Vec<(usize, u32)> {
    match registers {
        LocalRegisters::Memory(registers) => changed(registers),
        LocalRegisters::X2Apic => {
            let registers = X2APIC.with_borrow(|registers| registers.clone());
            let offset = |msr| (msr - 0x800) as usize * 16;
            registers
                .into_iter()
                .map(|(msr, value)| (offset(msr), value))
                .filter(|(offset, value)| !IN_SERVICE.contains(offset) || *value != 0)
                .collect()
        }
    }
}

/// Runs a test in both modes, with registers that weren't used yet.
fn in_both_modes(test: impl Fn(&'static LocalRegisters)) {
    for registers in [
        LocalRegisters::Memory(fake_registers()),
        LocalRegisters::X2Apic,
    ] {
        X2APIC.set(
            LocalRegister::IN_SERVICE
                .map(|register| (register.msr(), 0))
                .into(),
        );
        test(Box::leak(Box::new(registers)));
    }
}

/// Simulates a timer that counts this many times during each countdown of the PIT.
fn set_elapsed(registers: &'static LocalRegisters, elapsed: impl IntoIterator<Item = u32>) {
    let mut elapsed: Vec<u32> = elapsed.into_iter().collect();
    elapsed.reverse();
    ON_PIT_DONE.set(Box::new(move || {
        // It has to be started before the countdown, without any interrupt.
        assert_eq!(registers.read(LocalRegister::TimerInitialCount), u32::MAX);
        assert_ne!(registers.read(LocalRegister::Timer) & MASKED, 0);
        let elapsed = elapsed.pop().expect("measured too many times");
        registers.write(LocalRegister::TimerCurrentCount, u32::MAX - elapsed);
    }));
}

/// What is written to turn off the PIC.
const PIC_WRITES: [(Port, u8); 10] = [
    (Port::FirstPicCommand, 0x11),
    (Port::FirstPicData, 224),
    (Port::FirstPicData, 0x04),
    (Port::FirstPicData, 0x01),
    (Port::FirstPicData, 0xff),
    (Port::SecondPicCommand, 0x11),
    (Port::SecondPicData, 232),
    (Port::SecondPicData, 0x02),
    (Port::SecondPicData, 0x01),
    (Port::SecondPicData, 0xff),
];

/// What is written to wait for 10ms with the PIT. 11931 is 0x2e9b.
const PIT_WRITES: [(Port, u8); 4] = [
    (Port::Speaker, 0b0000_1101),
    (Port::PitCommand, 0b1011_0000),
    (Port::PitChannel2, 0x9b),
    (Port::PitChannel2, 0x2e),
];

/// The table that QEMU creates, with an I/O APIC at 0xfec00000. The line 0 is connected to the input 2.
const MADT: &[u8] = include_bytes!("../../acpi/testdata/qemu-madt.bin");

struct FakePlatform {
    /// The registers to return, in the reverse order.
    registers: Vec<Registers>,
    requests: Vec<usize>,
    madt: Option<&'static [u8]>,
}

impl Platform for FakePlatform {
    #[expect(unsafe_code)]
    unsafe fn map_registers(&mut self, phys_addr: usize) -> Option<Registers> {
        self.requests.push(phys_addr);
        self.registers.pop()
    }

    fn acpi_table(&mut self, signature: &[u8; 4]) -> Option<&'static [u8]> {
        assert_eq!(signature, b"APIC");
        self.madt
    }
}

/// Returns two values that use the same fake registers.
fn shared_registers() -> (Registers, Registers) {
    let registers = fake_registers();
    #[expect(unsafe_code)]
    // SAFETY: the memory is never freed.
    let copy = unsafe { core::ptr::read(&registers) };
    (registers, copy)
}

/// There is only one test for this, because the registers are global.
#[test]
fn test_controller() {
    let mut platform = FakePlatform {
        registers: vec![],
        requests: vec![],
        madt: Some(MADT),
    };

    for features in [vec![], vec![(1, [0, 0, 0, !(1 << 9)])]] {
        CPUID.set(features);
        let error = Apic::new(&mut platform).err();
        assert_eq!(error, Some(ApicError::NotFound));
    }
    CPUID.set(vec![(1, [0, 0, 0, 1 << 9])]);

    // There is no table, it's another table, or it doesn't contain an I/O APIC.
    APIC_BASE.set(0x12_3456_7900);
    for madt in [None, Some(&MADT[1..]), Some(&MADT[..60])] {
        platform.madt = madt;
        let error = Apic::new(&mut platform).err();
        assert_eq!(error, Some(ApicError::NoIoApic));
    }
    platform.madt = Some(MADT);
    assert!(platform.requests.is_empty());

    let error = ApicError::NotMapped(0x12_3456_7000);
    assert_eq!(Apic::new(&mut platform).err(), Some(error));
    assert_eq!(platform.requests, [0x12_3456_7000]);
    // Nothing was changed until now.
    assert!(WRITES.take().is_empty());
    // This does nothing if there is no APIC.
    LocalTimer::end();

    APIC_BASE.set(0xfee0_0900);
    platform.requests.clear();
    let (registers, local) = shared_registers();
    let local: &LocalRegisters = Box::leak(Box::new(LocalRegisters::Memory(local)));
    let (io_registers, io) = shared_registers();
    set_elapsed(local, [625_000; 3]);
    platform.registers = vec![io_registers, registers];
    let (mut apic, _) = Apic::new(&mut platform).ok().unwrap();
    assert_eq!(platform.requests, [0xfee0_0000, 0xfec0_0000]);

    let writes = WRITES.take();
    assert_eq!(writes[..10], PIC_WRITES);
    assert_eq!(writes[10..], PIT_WRITES.repeat(3));
    let mut expected = vec![
        (0x80, 0x10),
        (0xf0, 0x1ff),
        (0x320, 0x1_0030),
        (0x380, 0),
        (0x390, u32::MAX - 625_000),
        (0x3e0, 3),
    ];
    assert_eq!(changed_local(local), expected);
    // Only the last write is visible.
    assert_eq!(changed(&io)[1], (0x10, 0x1_0000));

    expected.insert(1, (0xb0, 0));
    for end in [LocalTimer::end, || Apic::end(Line::KEYBOARD)] {
        local.write(LocalRegister::EndOfInterrupt, JUNK);
        end();
        assert_eq!(changed_local(local), expected);
    }

    // The keyboard is connected to the input 1.
    assert_eq!(apic.enable(Line::KEYBOARD), Ok(()));
    assert_eq!(changed(&io), [(0, 0x12), (0x10, 33)]);
    apic.disable(Line::KEYBOARD);
    assert_eq!(changed(&io), [(0, 0x12), (0x10, 0x1_0000)]);
    let unused = Line::new(2);
    assert_eq!(apic.enable(unused), Err(UnavailableLine(unused)));

    let error = Apic::new(&mut platform).err();
    assert_eq!(error, Some(ApicError::AlreadyInUse));
    assert!(WRITES.take().is_empty());
}

/// The registers of an I/O APIC, and the ones that were written.
struct FakeIoRegisters {
    values: [u32; 0x40],
    writes: Vec<(u32, u32)>,
}

impl IoRegisters for &mut FakeIoRegisters {
    fn read(&mut self, number: u32) -> u32 {
        self.values[number as usize]
    }

    fn write(&mut self, number: u32, value: u32) {
        self.values[number as usize] = value;
        self.writes.push((number, value));
    }
}

/// Creates the registers of an I/O APIC with 24 inputs, like most of them.
fn io_registers() -> FakeIoRegisters {
    let mut values = [0; 0x40];
    values[1] = 0x0017_0020;
    FakeIoRegisters {
        values,
        writes: vec![],
    }
}

#[test]
fn test_io_apic() {
    let mut registers = io_registers();
    let madt = Madt::new(MADT).unwrap();
    let info = io::find(&madt).unwrap();
    let mut io_apic = IoApic::new(&mut registers, info, &madt);

    // The timer, the keyboard, and lines that keep their value.
    for (line, vector, cpu) in [(0, 32, 0), (1, 33, 0), (5, 37, 3), (11, 43, 255)] {
        assert_eq!(io_apic.enable(Line::new(line), vector, cpu), Some(()));
    }
    io_apic.disable(Line::new(5));
    // Nothing is connected to this line.
    assert_eq!(io_apic.enable(Line::new(2), 34, 0), None);
    io_apic.disable(Line::new(2));

    // All of the inputs are disabled first.
    let disabled: Vec<_> = (0..24).map(|input| (0x10 + 2 * input, 1 << 16)).collect();
    assert_eq!(registers.writes[..24], disabled);
    // The CPU is always written before enabling the input.
    let expected = [
        (0x15, 0),
        (0x14, 32),
        (0x13, 0),
        (0x12, 33),
        (0x1b, 3 << 24),
        (0x1a, 0x8000 | 37),
        (0x27, 255 << 24),
        (0x26, 0x8000 | 43),
        (0x1a, 1 << 16),
    ];
    assert_eq!(registers.writes[24..], expected);
}

/// Creates a table with these lines, and I/O APICs that start at these inputs.
fn madt(lines: &[(u8, u8, u8)], io_apics: &[u8]) -> Madt<'static> {
    let mut table = MADT[..44].to_vec();
    for (i, first_input) in io_apics.iter().enumerate() {
        table.extend([
            1,
            12,
            0,
            0,
            0,
            0x10 * i as u8,
            0xc0,
            0xfe,
            *first_input,
            0,
            0,
            0,
        ]);
    }
    for (line, input, flags) in lines {
        table.extend([2, 10, 0, *line, *input, 0, 0, 0, *flags, 0]);
    }
    Madt::new(table.leak()).unwrap()
}

#[test]
fn test_io_apic_lines() {
    let enable = |madt: Madt, first_input, line| {
        let mut registers = io_registers();
        let info = IoApicInfo {
            phys_addr: 0,
            first_input,
        };
        let result = IoApic::new(&mut registers, info, &madt).enable(Line::new(line), 40, 1);
        assert_eq!(
            registers.writes.len(),
            if result.is_some() { 26 } else { 24 }
        );
        result.map(|()| registers.writes[25])
    };

    // Active at 0, and keeps its value.
    let flags = |flags| enable(madt(&[(9, 9, flags)], &[0]), 0, 9);
    assert_eq!(flags(0b0000), Some((0x22, 40)));
    assert_eq!(flags(0b0011), Some((0x22, 40 | 1 << 13)));
    assert_eq!(flags(0b1100), Some((0x22, 40 | 1 << 15)));
    assert_eq!(flags(0b1111), Some((0x22, 40 | 1 << 13 | 1 << 15)));

    // The last input, and the ones that are in another I/O APIC.
    assert_eq!(enable(madt(&[(9, 23, 0)], &[0]), 0, 9), Some((0x3e, 40)));
    assert_eq!(enable(madt(&[(9, 24, 0)], &[0]), 0, 9), None);
    assert_eq!(enable(madt(&[], &[0]), 10, 9), None);
    assert_eq!(enable(madt(&[], &[0]), 9, 9), Some((0x10, 40)));

    // Two lines that were moved to the same input. The original line of this input can't be used.
    let shared = || madt(&[(9, 7, 0), (10, 7, 0)], &[0]);
    assert_eq!(enable(shared(), 0, 9), Some((0x1e, 40)));
    assert_eq!(enable(shared(), 0, 10), Some((0x1e, 40)));
    assert_eq!(enable(shared(), 0, 7), None);

    // We use the I/O APIC with the first inputs.
    let find = |io_apics: &[u8]| io::find(&madt(&[], io_apics)).map(|info| info.phys_addr);
    assert_eq!(find(&[]), None);
    assert_eq!(find(&[0, 24]), Some(0xfec0_0000));
    assert_eq!(find(&[24, 0, 48]), Some(0xfec0_1000));
}

#[test]
fn test_io_registers() {
    let (mut registers, copy) = shared_registers();
    IoRegisters::write(&mut registers, 0x12, 0x1234);
    assert_eq!(changed(&copy), [(0, 0x12), (0x10, 0x1234)]);
    assert_eq!(IoRegisters::read(&mut registers, 1), 0x1234);
    assert_eq!(changed(&copy), [(0, 1), (0x10, 0x1234)]);
}

#[test]
fn test_local_registers() {
    let mut platform = FakePlatform {
        registers: vec![],
        requests: vec![],
        madt: None,
    };
    let mut new = |apic_base| LocalRegisters::new(apic_base, &mut platform).map(|_| ());

    // The registers aren't in the memory in the x2APIC mode.
    assert_eq!(new(0xfee0_0d00), Ok(()));
    assert_eq!(new(0xfee0_0900), Err(ApicError::NotMapped(0xfee0_0000)));
    // The other bits are reserved.
    let addr = 0x000f_ffff_ffff_f000;
    assert_eq!(new(!(1 << 10)), Err(ApicError::NotMapped(addr)));
    assert_eq!(platform.requests, [0xfee0_0000, addr]);

    let (registers, copy) = shared_registers();
    platform.registers = vec![registers];
    let registers = LocalRegisters::new(0x12_3456_7900, &mut platform)
        .ok()
        .unwrap();
    assert_eq!(platform.requests[2], 0x12_3456_7000);
    registers.write(LocalRegister::Timer, 7);
    assert_eq!(changed(&copy), [(0x320, 7)]);
}

#[test]
fn test_access() {
    // The numbers from the manual, for both modes.
    let all = [
        (LocalRegister::Id, 0x20, 0x802),
        (LocalRegister::TaskPriority, 0x80, 0x808),
        (LocalRegister::EndOfInterrupt, 0xb0, 0x80b),
        (LocalRegister::SpuriousInterrupt, 0xf0, 0x80f),
        (LocalRegister::Timer, 0x320, 0x832),
        (LocalRegister::TimerInitialCount, 0x380, 0x838),
        (LocalRegister::TimerCurrentCount, 0x390, 0x839),
        (LocalRegister::TimerDivide, 0x3e0, 0x83e),
    ];
    for (register, _, msr) in all {
        assert_eq!(register.msr(), msr);
    }
    in_both_modes(|registers| {
        for (i, (register, _, _)) in all.into_iter().enumerate() {
            registers.write(register, 100 + i as u32);
            assert_eq!(registers.read(register), 100 + i as u32);
        }
        let expected = (100..)
            .zip(all)
            .map(|(value, (_, offset, _))| (offset, value));
        assert!(changed_local(registers).into_iter().eq(expected));
    });
}

#[test]
fn test_cpu_number() {
    in_both_modes(|registers| {
        registers.write(LocalRegister::Id, 0x1234_5678);
        let expected = match registers {
            LocalRegisters::Memory(_) => 0x12,
            LocalRegisters::X2Apic => 0x1234_5678,
        };
        assert_eq!(registers.cpu_number(), expected);
    });

    for number in [0, 1, 254] {
        assert_eq!(io_apic_destination(number), Ok(number as u8));
    }
    for number in [255, 256, u32::MAX] {
        let error = ApicError::UnsupportedCpu(number);
        assert_eq!(io_apic_destination(number), Err(error));
    }
}

#[test]
fn test_enable() {
    in_both_modes(|registers| {
        enable(registers);
        let timer = MASKED | LocalTimer::VECTOR as u32;
        let expected = [
            (0x80, 0x10),
            (0xf0, ENABLED | 255),
            (0x320, timer),
            (0x380, 0),
        ];
        assert_eq!(changed_local(registers), expected);
    });
}

/// Counts the ends of interrupts that are needed to turn on the APIC.
#[test]
fn test_previous_interrupts() {
    let vectors = |registers: &LocalRegisters| -> Vec<u32> {
        let has_vector = |vector: &u32| {
            let register = LocalRegister::IN_SERVICE[*vector as usize / 32];
            registers.read(register) & 1 << (vector % 32) != 0
        };
        (0..256).filter(has_vector).collect()
    };
    for previous in [
        vec![],
        vec![255],
        vec![33, 48, 63, 64, 231],
        (16..256).collect(),
    ] {
        X2APIC.set(
            LocalRegister::IN_SERVICE
                .map(|register| (register.msr(), 0))
                .into(),
        );
        let registers = &LocalRegisters::X2Apic;
        for vector in &previous {
            let register = LocalRegister::IN_SERVICE[*vector as usize / 32];
            registers.write(register, registers.read(register) | 1 << (vector % 32));
        }
        assert_eq!(vectors(registers), previous);

        enable(registers);
        assert!(vectors(registers).is_empty());
        // Nothing is written if it isn't needed.
        let has_ended = changed_local(registers).contains(&(0xb0, 0));
        assert_eq!(has_ended, !previous.is_empty());
    }

    // This stops even if the registers never change.
    let registers = LocalRegisters::Memory(fake_registers());
    registers.write(LocalRegister::InService3, 1);
    enable(&registers);
    assert_eq!(registers.read(LocalRegister::SpuriousInterrupt), 0x1ff);
}

/// Creates a timer that counts this many times during each countdown.
fn new_timer(
    elapsed: impl IntoIterator<Item = u32>,
) -> (Option<LocalTimer>, &'static LocalRegisters) {
    let registers = Box::leak(Box::new(LocalRegisters::Memory(fake_registers())));
    (new_timer_with(registers, elapsed), registers)
}

fn new_timer_with(
    registers: &'static LocalRegisters,
    elapsed: impl IntoIterator<Item = u32>,
) -> Option<LocalTimer> {
    enable(registers);
    set_elapsed(registers, elapsed);
    LocalTimer::new(registers)
}

#[test]
fn test_timer() {
    in_both_modes(check_timer);
}

fn check_timer(registers: &'static LocalRegisters) {
    // The slowest measures are wrong.
    let timer = new_timer_with(registers, [700_000, 625_000, 625_010]);
    let mut timer = timer.unwrap();
    assert_eq!(registers.read(LocalRegister::TimerDivide), DIVIDE_BY_16);
    assert_eq!(registers.read(LocalRegister::TimerInitialCount), 0);
    let masked = MASKED | LocalTimer::VECTOR as u32;
    assert_eq!(registers.read(LocalRegister::Timer), masked);

    // The PIT counted 11931 times, which is slightly less than 10ms.
    let frequency = 625_000 * 1_193_182 / 11_931_u64;
    for (period, count) in [
        (Duration::from_secs(1), frequency),
        (Duration::from_millis(10), frequency / 100),
        (Duration::from_micros(1), 62),
        (Duration::from_nanos(16), 1),
        (Duration::from_secs(60), frequency * 60),
    ] {
        assert_eq!(timer.start(period), Ok(()));
        assert_eq!(
            registers.read(LocalRegister::TimerInitialCount) as u64,
            count
        );
        let periodic = PERIODIC | LocalTimer::VECTOR as u32;
        assert_eq!(registers.read(LocalRegister::Timer), periodic);
    }

    // The timer isn't changed if there is an error.
    let previous = changed_local(registers);
    for period in [
        Duration::ZERO,
        Duration::from_nanos(15),
        Duration::from_secs(70),
        Duration::MAX,
    ] {
        assert_eq!(timer.start(period), Err(UnsupportedPeriod(period)));
    }
    assert_eq!(changed_local(registers), previous);
}

#[test]
fn test_timer_not_working() {
    // The APIC timer doesn't count.
    assert!(new_timer([0; 3]).0.is_none());

    // The PIT doesn't work.
    CYCLES_PER_COUNT.set(None);
    let start = cycles();
    assert!(new_timer([]).0.is_none());
    let duration = cycles() - start;
    assert!(duration > MAX_CYCLES && duration < MAX_CYCLES + 10_000);
}

/// What an Intel CPU returns for `cpuid`, with these values for the leaves 0x15 and 0x16.
fn intel(ratio: [u32; 4], speed: [u32; 4]) -> Vec<(u32, [u32; 4])> {
    vec![
        (0, [0x16, 0x756e_6547, 0x6c65_746e, 0x4965_6e69]),
        (1, [0, 0, 0x7fff_ffff, 1 << 9]),
        (0x15, ratio),
        (0x16, speed),
    ]
}

/// The values of a Core i7-7700: the clock is at 24MHz, but it isn't reported.
fn core_i7_7700() -> Vec<(u32, [u32; 4])> {
    intel([2, 300, 0, 0], [3600, 4200, 100, 0])
}

#[test]
fn test_crystal() {
    CPUID.set(core_i7_7700());
    assert_eq!(reported_frequency(), None);
    assert_eq!(estimated_frequency(), Some(24_000_000));

    // The speed of the CPU is rounded, so this isn't exactly 24MHz.
    CPUID.set(intel([2, 334, 0, 0], [4000, 4200, 100, 0]));
    assert_eq!(estimated_frequency(), Some(23_952_095));

    let recent = || intel([2, 188, 38_400_000, 0], [3600, 5000, 100, 0]);
    CPUID.set(recent());
    assert_eq!(reported_frequency(), Some(38_400_000));

    // This is only valid for the Intel CPUs, outside of a virtual machine.
    let mut other_vendor = recent();
    other_vendor[0].1 = [0x16, 0x6874_7541, 0x444d_4163, 0x6974_6e65];
    let mut virtual_machine = recent();
    virtual_machine[1].1[2] |= 1 << 31;
    // The values are missing.
    let old = recent()[..2].to_vec();
    let no_ratio = intel([0, 188, 38_400_000, 0], [3600, 5000, 100, 0]);
    let half_ratio = intel([2, 0, 38_400_000, 0], [3600, 5000, 100, 0]);
    for leaves in [
        vec![],
        other_vendor,
        virtual_machine,
        old,
        no_ratio,
        half_ratio,
    ] {
        CPUID.set(leaves);
        assert_eq!((reported_frequency(), estimated_frequency()), (None, None));
    }

    let no_speed = [
        recent()[..3].to_vec(),
        intel([2, 188, 38_400_000, 0], [0; 4]),
    ];
    for leaves in no_speed {
        CPUID.set(leaves);
        assert_eq!(estimated_frequency(), None);
        assert_eq!(reported_frequency(), Some(38_400_000));
    }
}

#[test]
fn test_timer_with_crystal() {
    let second = Duration::from_secs(1);
    let count = |timer: Option<LocalTimer>, registers: &LocalRegisters| {
        timer.unwrap().start(second).unwrap();
        registers.read(LocalRegister::TimerInitialCount)
    };

    // The PIT isn't used if the CPU reports the speed.
    CPUID.set(intel([2, 188, 38_400_000, 0], [3600, 5000, 100, 0]));
    let (timer, registers) = new_timer([]);
    assert!(WRITES.take().is_empty());
    assert_eq!(registers.read(LocalRegister::TimerDivide), DIVIDE_BY_16);
    assert_eq!(count(timer, registers), 2_400_000);

    // The PIT is more precise than the estimate.
    CPUID.set(core_i7_7700());
    let (timer, registers) = new_timer([14_998; 3]);
    let measured = 14_998 * 1_193_182 / 11_931_u64;
    assert_eq!(count(timer, registers) as u64, measured);

    // The estimate is used if the PIT doesn't work.
    CYCLES_PER_COUNT.set(None);
    let (timer, registers) = new_timer([]);
    assert_eq!(registers.read(LocalRegister::TimerInitialCount), 0);
    assert_eq!(count(timer, registers), 1_500_000);
}

#[test]
fn test_countdown() {
    for count in [1, 0xff, 0x100, 0x1234, u16::MAX] {
        CYCLES_PER_COUNT.set(Some(5000));
        ON_PIT_DONE.set(Box::new(|| {}));
        WRITES.take();
        let countdown = Countdown::new(count);
        assert_eq!(WRITES.with_borrow(Vec::len), 3);

        let start = cycles();
        assert_eq!(countdown.run(), Some(()));
        let duration = cycles() - start;
        let expected = count as u64 * 5000;
        assert!(duration >= expected && duration < expected + 5000);

        let [low, high] = count.to_le_bytes();
        let mut expected = PIT_WRITES;
        expected[2].1 = low;
        expected[3].1 = high;
        assert_eq!(WRITES.take(), expected);
    }
}

#[test]
fn test_missing_pit() {
    // The slowest CPU that we support.
    CYCLES_PER_COUNT.set(Some(MIN_CYCLES_PER_COUNT));
    assert_eq!(Countdown::new(10_000).run(), Some(()));

    // The countdown can't be this fast.
    for cycles_per_count in [MIN_CYCLES_PER_COUNT - 1, 1, 0] {
        CYCLES_PER_COUNT.set(Some(cycles_per_count));
        assert_eq!(Countdown::new(10_000).run(), None);
    }

    // The timer doesn't use this measure.
    let (timer, registers) = new_timer([1]);
    assert!(timer.is_none());
    assert_eq!(registers.read(LocalRegister::TimerInitialCount), 0);
    CPUID.set(core_i7_7700());
    let (timer, registers) = new_timer([1]);
    assert_eq!(timer.unwrap().start(Duration::from_secs(1)), Ok(()));
    let count = registers.read(LocalRegister::TimerInitialCount);
    assert_eq!(count, 1_500_000);
}

#[test]
fn test_error_messages() {
    let error = ApicError::NotMapped(0xfee0_0000);
    let message = "cannot map the registers of the APIC at 0xfee00000";
    assert_eq!(format!("{error}"), message);
}
