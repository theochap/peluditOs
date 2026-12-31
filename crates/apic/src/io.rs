//! The I/O APIC, to which the devices are connected.

use pelu_acpi::{DeviceLine, IoApicInfo, Madt};
use pelu_interrupts::{Line, Register, Registers};

/// Access to the registers of an I/O APIC, from their number. The tests replace it.
pub(crate) trait IoRegisters {
    fn read(&mut self, number: u32) -> u32;
    fn write(&mut self, number: u32, value: u32);
}

/// Only two registers are mapped: the first one selects the register to access, and the second one contains its value.
const SELECT: Register = Register::new(0x00);
const VALUE: Register = Register::new(0x10);

impl IoRegisters for Registers {
    fn read(&mut self, number: u32) -> u32 {
        Registers::write(self, SELECT, number);
        Registers::read(self, VALUE)
    }

    fn write(&mut self, number: u32, value: u32) {
        Registers::write(self, SELECT, number);
        Registers::write(self, VALUE, value);
    }
}

/// The number of the register that contains the number of inputs.
const VERSION: u32 = 1;
/// The number of the first register of the first input. Each input has two registers.
const FIRST_INPUT: u32 = 0x10;

/// The bits of the first register of an input. The first 8 bits are the vector.
const ACTIVE_LOW: u32 = 1 << 13;
const LEVEL: u32 = 1 << 15;
const MASKED: u32 = 1 << 16;
/// The position of the number of the CPU, in the second register of an input.
const CPU_SHIFT: u32 = 24;

/// The I/O APIC that the 16 lines of the original PC are connected to.
pub(crate) struct IoApic<R> {
    registers: R,
    /// The number of the first input.
    first_input: u32,
    num_inputs: u32,
    lines: [DeviceLine; Line::COUNT as usize],
}

/// Finds the I/O APIC that contains the first inputs. The computer can have other ones, for the PCI devices.
pub(crate) fn find(madt: &Madt) -> Option<IoApicInfo> {
    madt.io_apics().min_by_key(|info| info.first_input)
}

impl<R: IoRegisters> IoApic<R> {
    /// Disables all of the inputs, because the firmware may have used them.
    pub(crate) fn new(mut registers: R, info: IoApicInfo, madt: &Madt) -> Self {
        let last_input = registers.read(VERSION) >> 16 & 0xff;
        for input in 0..=last_input {
            registers.write(FIRST_INPUT + 2 * input, MASKED);
        }
        Self {
            registers,
            first_input: info.first_input,
            num_inputs: last_input + 1,
            lines: core::array::from_fn(|line| madt.device_line(line as u8)),
        }
    }

    /// Returns the number of the first register of the input that a line is connected to, and how it's connected.
    ///
    /// Returns `None` if the line can't be used. This is the case of the line 2 on most computers: nothing is connected
    /// to it, and its input is used by the timer.
    fn input(&self, line: Line) -> Option<(u32, DeviceLine)> {
        let number = line.number() as usize;
        let device_line = self.lines[number];
        let is_shared = (0..self.lines.len())
            .any(|other| other != number && self.lines[other].input == device_line.input);
        // A line that was moved to this input has the priority.
        if is_shared && device_line.input == number as u32 {
            return None;
        }

        let input = device_line.input.checked_sub(self.first_input)?;
        (input < self.num_inputs).then_some((FIRST_INPUT + 2 * input, device_line))
    }

    /// Sends the interrupts of a line to a CPU. Returns `None` if the line can't be used.
    pub(crate) fn enable(&mut self, line: Line, vector: u8, cpu: u8) -> Option<()> {
        let (register, device_line) = self.input(line)?;
        let mut value = vector as u32;
        if device_line.is_active_low {
            value |= ACTIVE_LOW;
        }
        if device_line.is_level {
            value |= LEVEL;
        }

        // The input is still disabled when we write the second register, so it can't use the wrong CPU.
        self.registers
            .write(register + 1, (cpu as u32) << CPU_SHIFT);
        self.registers.write(register, value);
        Some(())
    }

    pub(crate) fn disable(&mut self, line: Line) {
        if let Some((register, _)) = self.input(line) {
            self.registers.write(register, MASKED);
        }
    }
}
