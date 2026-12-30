use core::{ptr::NonNull, time::Duration};
use std::{boxed::Box, format, vec, vec::Vec};

use pelu_interrupts::{
    Interrupt, InterruptController, MapRegisters, Register, Registers, Timer, UnsupportedPeriod,
};

use crate::{
    Apic, ApicError, LocalTimer,
    cpu::{APIC_BASE, CYCLES_PER_COUNT, HAS_APIC, ON_PIT_DONE, WRITES, cycles},
    local::{DIVIDE_BY_16, ENABLED, MASKED, PERIODIC, enable, register, registers_addr},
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
    (Port::FirstPicData, 32),
    (Port::FirstPicData, 0x04),
    (Port::FirstPicData, 0x01),
    (Port::FirstPicData, 0xff),
    (Port::SecondPicCommand, 0x11),
    (Port::SecondPicData, 40),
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

struct FakeMemory {
    registers: Option<Registers>,
    requests: Vec<usize>,
}

impl MapRegisters for FakeMemory {
    #[expect(unsafe_code)]
    unsafe fn map_registers(&mut self, phys_addr: usize) -> Option<Registers> {
        self.requests.push(phys_addr);
        self.registers.take()
    }
}

/// There is only one test for this, because the registers are global.
#[test]
fn test_controller() {
    let mut memory = FakeMemory {
        registers: None,
        requests: vec![],
    };

    HAS_APIC.set(false);
    assert_eq!(Apic::new(&mut memory).err(), Some(ApicError::NotFound));
    HAS_APIC.set(true);
    APIC_BASE.set(0xfee0_0d00);
    assert_eq!(Apic::new(&mut memory).err(), Some(ApicError::X2ApicMode));
    assert!(memory.requests.is_empty());

    APIC_BASE.set(0x12_3456_7900);
    let error = ApicError::NotMapped(0x12_3456_7000);
    assert_eq!(Apic::new(&mut memory).err(), Some(error));
    assert_eq!(memory.requests, [0x12_3456_7000]);
    // Nothing was changed until now.
    assert!(WRITES.take().is_empty());
    // This does nothing if there is no APIC.
    LocalTimer::end();

    // `memory` takes the registers, but it's the same memory.
    APIC_BASE.set(0xfee0_0900);
    let registers = fake_registers();
    #[expect(unsafe_code)]
    // SAFETY: the memory is never freed.
    let copy: &'static Registers = Box::leak(Box::new(unsafe { core::ptr::read(&registers) }));
    set_elapsed(copy, [625_000; 3]);
    memory.registers = Some(registers);
    assert!(Apic::new(&mut memory).is_ok());
    assert_eq!(memory.requests, [0x12_3456_7000, 0xfee0_0000]);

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
    assert_eq!(changed(copy), expected);

    LocalTimer::end();
    expected.insert(1, (0xb0, 0));
    assert_eq!(changed(copy), expected);

    assert_eq!(Apic::new(&mut memory).err(), Some(ApicError::AlreadyInUse));
    assert!(WRITES.take().is_empty());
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
    assert!(new_timer([1]).0.is_none());
}

#[test]
fn test_error_messages() {
    let error = ApicError::NotMapped(0xfee0_0000);
    let message = "cannot map the registers of the APIC at 0xfee00000";
    assert_eq!(format!("{error}"), message);
}
