use core::{ptr::NonNull, time::Duration};
use std::{boxed::Box, format, vec, vec::Vec};

use pelu_acpi::{IoApicInfo, Madt};
use pelu_interrupts::{
    Interrupt, InterruptController, Line, Platform, Register, Registers, Timer, UnavailableLine,
    UnsupportedPeriod,
};

use crate::{
    Apic, ApicError, LocalTimer,
    controller::registers_addr,
    cpu::{APIC_BASE, CPUID, CYCLES_PER_COUNT, ON_PIT_DONE, WRITES, cycles},
    crystal::{estimated_frequency, reported_frequency},
    io::{self, IoApic, IoRegisters},
    local::{DIVIDE_BY_16, ENABLED, MASKED, PERIODIC, cpu_number, enable, register},
    pit::{Countdown, MAX_CYCLES, MIN_CYCLES_PER_COUNT},
    port::Port,
};

const JUNK: u32 = 0xdead_beef;

/// Returns normal memory instead of the registers.
#[expect(unsafe_code)]
fn fake_registers() -> Registers {
    #[repr(align(4096))]
    struct Page(#[expect(unused)] [u32; Registers::SIZE / 4]);
    let page = Box::leak(Box::new(Page([JUNK; Registers::SIZE / 4])));
    // SAFETY: the memory is never freed.
    unsafe { Registers::new(NonNull::from_mut(page).cast()) }
}

/// The registers that were changed, with their offset.
fn changed(registers: &Registers) -> Vec<(usize, u32)> {
    (0..Registers::SIZE)
        .step_by(4)
        .map(|offset| (offset, registers.read(Register::new(offset))))
        .filter(|(_, value)| *value != JUNK)
        .collect()
}

/// Simulates a timer that counts this many times during each countdown of the PIT.
fn set_elapsed(registers: &'static Registers, elapsed: impl IntoIterator<Item = u32>) {
    let mut elapsed: Vec<u32> = elapsed.into_iter().collect();
    elapsed.reverse();
    ON_PIT_DONE.set(Box::new(move || {
        // It has to be started before the countdown, without any interrupt.
        assert_eq!(registers.read(register::TIMER_INITIAL_COUNT), u32::MAX);
        assert_ne!(registers.read(register::TIMER) & MASKED, 0);
        let elapsed = elapsed.pop().expect("measured too many times");
        registers.write(register::TIMER_CURRENT_COUNT, u32::MAX - elapsed);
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

/// Returns fake registers, and a reference to the same memory.
fn shared_registers() -> (Registers, &'static Registers) {
    let registers = fake_registers();
    #[expect(unsafe_code)]
    // SAFETY: the memory is never freed.
    let copy = unsafe { core::ptr::read(&registers) };
    (registers, Box::leak(Box::new(copy)))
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
    APIC_BASE.set(0xfee0_0d00);
    let error = Apic::new(&mut platform).err();
    assert_eq!(error, Some(ApicError::X2ApicMode));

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
    let (io_registers, io) = shared_registers();
    set_elapsed(local, [625_000; 3]);
    platform.registers = vec![io_registers, registers];
    let (mut apic, _) = Apic::new(&mut platform).ok().unwrap();
    assert_eq!(platform.requests, [0xfee0_0000, 0xfec0_0000]);

    let writes = WRITES.take();
    assert_eq!(writes[..10], PIC_WRITES);
    assert_eq!(writes[10..], PIT_WRITES.repeat(3));
    let mut expected = vec![
        (0x80, 0),
        (0xf0, 0x1ff),
        (0x320, 0x1_0030),
        (0x380, 0),
        (0x390, u32::MAX - 625_000),
        (0x3e0, 3),
    ];
    assert_eq!(changed(local), expected);
    // Only the last write is visible.
    assert_eq!(changed(io)[1], (0x10, 0x1_0000));

    expected.insert(1, (0xb0, 0));
    for end in [LocalTimer::end, || Apic::end(Line::KEYBOARD)] {
        local.write(register::END_OF_INTERRUPT, JUNK);
        end();
        assert_eq!(changed(local), expected);
    }

    // The keyboard is connected to the input 1.
    assert_eq!(apic.enable(Line::KEYBOARD), Ok(()));
    assert_eq!(changed(io), [(0, 0x12), (0x10, 33)]);
    apic.disable(Line::KEYBOARD);
    assert_eq!(changed(io), [(0, 0x12), (0x10, 0x1_0000)]);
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
    assert_eq!(changed(copy), [(0, 0x12), (0x10, 0x1234)]);
    assert_eq!(IoRegisters::read(&mut registers, 1), 0x1234);
    assert_eq!(changed(copy), [(0, 1), (0x10, 0x1234)]);
}

#[test]
fn test_cpu_number() {
    let registers = fake_registers();
    assert_eq!(cpu_number(&registers), 0xde);
}

#[test]
fn test_registers_addr() {
    assert_eq!(registers_addr(0xfee0_0900), Ok(0xfee0_0000));
    assert_eq!(registers_addr(0xfee0_0800), Ok(0xfee0_0000));
    // The other bits are reserved.
    let addr = 0x000f_ffff_ffff_f000_usize;
    assert_eq!(registers_addr(!(1 << 10)), Ok(addr));
    assert_eq!(registers_addr(0xfee0_0c00), Err(ApicError::X2ApicMode));
}

#[test]
fn test_enable() {
    let registers = fake_registers();
    enable(&registers);
    let timer = MASKED | LocalTimer::VECTOR as u32;
    let expected = [(0x80, 0), (0xf0, ENABLED | 255), (0x320, timer), (0x380, 0)];
    assert_eq!(changed(&registers), expected);
}

/// Creates a timer that counts this many times during each countdown.
fn new_timer(elapsed: impl IntoIterator<Item = u32>) -> (Option<LocalTimer>, &'static Registers) {
    let registers = Box::leak(Box::new(fake_registers()));
    enable(registers);
    set_elapsed(registers, elapsed);
    (LocalTimer::new(registers), registers)
}

#[test]
fn test_timer() {
    // The slowest measures are wrong.
    let (timer, registers) = new_timer([700_000, 625_000, 625_010]);
    let mut timer = timer.unwrap();
    assert_eq!(registers.read(register::TIMER_DIVIDE), DIVIDE_BY_16);
    assert_eq!(registers.read(register::TIMER_INITIAL_COUNT), 0);
    let masked = MASKED | LocalTimer::VECTOR as u32;
    assert_eq!(registers.read(register::TIMER), masked);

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
        assert_eq!(registers.read(register::TIMER_INITIAL_COUNT) as u64, count);
        let periodic = PERIODIC | LocalTimer::VECTOR as u32;
        assert_eq!(registers.read(register::TIMER), periodic);
    }

    // The timer isn't changed if there is an error.
    let previous = changed(registers);
    for period in [
        Duration::ZERO,
        Duration::from_nanos(15),
        Duration::from_secs(70),
        Duration::MAX,
    ] {
        assert_eq!(timer.start(period), Err(UnsupportedPeriod(period)));
    }
    assert_eq!(changed(registers), previous);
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
    let count = |timer: Option<LocalTimer>, registers: &Registers| {
        timer.unwrap().start(second).unwrap();
        registers.read(register::TIMER_INITIAL_COUNT)
    };

    // The PIT isn't used if the CPU reports the speed.
    CPUID.set(intel([2, 188, 38_400_000, 0], [3600, 5000, 100, 0]));
    let (timer, registers) = new_timer([]);
    assert!(WRITES.take().is_empty());
    assert_eq!(registers.read(register::TIMER_DIVIDE), DIVIDE_BY_16);
    assert_eq!(count(timer, registers), 2_400_000);

    // The PIT is more precise than the estimate.
    CPUID.set(core_i7_7700());
    let (timer, registers) = new_timer([14_998; 3]);
    let measured = 14_998 * 1_193_182 / 11_931_u64;
    assert_eq!(count(timer, registers) as u64, measured);

    // The estimate is used if the PIT doesn't work.
    CYCLES_PER_COUNT.set(None);
    let (timer, registers) = new_timer([]);
    assert_eq!(registers.read(register::TIMER_INITIAL_COUNT), 0);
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
    assert_eq!(registers.read(register::TIMER_INITIAL_COUNT), 0);
    CPUID.set(core_i7_7700());
    let (timer, registers) = new_timer([1]);
    assert_eq!(timer.unwrap().start(Duration::from_secs(1)), Ok(()));
    let count = registers.read(register::TIMER_INITIAL_COUNT);
    assert_eq!(count, 1_500_000);
}

#[test]
fn test_error_messages() {
    let error = ApicError::NotMapped(0xfee0_0000);
    let message = "cannot map the registers of the APIC at 0xfee00000";
    assert_eq!(format!("{error}"), message);
}
