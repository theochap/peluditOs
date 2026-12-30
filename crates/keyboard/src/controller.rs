//! The PS/2 controller, to which the keyboard is connected.

use core::fmt;

use crate::cpu::{read_port, write_port};

/// The I/O ports of the controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub(crate) enum Port {
    Data = 0x60,
    /// Returns the status when it's read, and receives the commands.
    Command = 0x64,
}

/// Set in the status when there is a byte to read.
pub(crate) const OUTPUT_FULL: u8 = 1 << 0;
/// Set in the status when the controller hasn't read the last byte that we sent yet.
pub(crate) const INPUT_FULL: u8 = 1 << 1;
/// Set in the status when the byte to read comes from the mouse.
pub(crate) const FROM_MOUSE: u8 = 1 << 5;

pub(crate) const READ_CONFIG: u8 = 0x20;
pub(crate) const WRITE_CONFIG: u8 = 0x60;
pub(crate) const DISABLE_MOUSE: u8 = 0xa7;
pub(crate) const DISABLE_KEYBOARD: u8 = 0xad;
pub(crate) const ENABLE_KEYBOARD: u8 = 0xae;

/// The bits of the configuration.
pub(crate) const KEYBOARD_INTERRUPT: u8 = 1 << 0;
pub(crate) const MOUSE_INTERRUPT: u8 = 1 << 1;
pub(crate) const KEYBOARD_DISABLED: u8 = 1 << 4;
/// Converts the bytes of the keyboard to the ones of the original PC, which [`Decoder`](crate::Decoder) uses.
pub(crate) const TRANSLATION: u8 = 1 << 6;

/// The number of times that we read the status before giving up. Reading a port takes about 1us, so this is about 0.1s.
pub(crate) const MAX_READS: u32 = 100_000;
/// The controller only stores a few bytes. If there are always more, there is no controller.
pub(crate) const MAX_PENDING: u32 = 64;

/// There is no PS/2 controller, or it doesn't answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardNotFound;

impl fmt::Display for KeyboardNotFound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cannot find a PS/2 keyboard")
    }
}

/// Waits until some bits of the status have a value.
fn wait_for_status(mask: u8, value: u8) -> Result<(), KeyboardNotFound> {
    (0..MAX_READS)
        .any(|_| read_port(Port::Command) & mask == value)
        .then_some(())
        .ok_or(KeyboardNotFound)
}

fn write(port: Port, value: u8) -> Result<(), KeyboardNotFound> {
    wait_for_status(INPUT_FULL, 0)?;
    write_port(port, value);
    Ok(())
}

/// Sets up the controller to send the interrupts of the keyboard. The mouse is disabled.
///
/// The interrupt has to be disabled during this function. Call [`read_scancode`] after enabling it, because a key may
/// have been pressed before.
pub fn init() -> Result<(), KeyboardNotFound> {
    // Nothing should send bytes while we read the configuration.
    write(Port::Command, DISABLE_KEYBOARD)?;
    write(Port::Command, DISABLE_MOUSE)?;
    // They can still send some before the last command is read.
    wait_for_status(INPUT_FULL, 0)?;
    (0..MAX_PENDING)
        .any(|_| read_byte().is_none())
        .then_some(())
        .ok_or(KeyboardNotFound)?;

    write(Port::Command, READ_CONFIG)?;
    wait_for_status(OUTPUT_FULL, OUTPUT_FULL)?;
    let config = read_port(Port::Data);

    write(Port::Command, WRITE_CONFIG)?;
    write(
        Port::Data,
        config & !(MOUSE_INTERRUPT | KEYBOARD_DISABLED) | KEYBOARD_INTERRUPT | TRANSLATION,
    )?;
    write(Port::Command, ENABLE_KEYBOARD)
}

/// Returns the next byte with its status, or `None` if there isn't any.
fn read_byte() -> Option<(u8, u8)> {
    let status = read_port(Port::Command);
    (status & OUTPUT_FULL != 0).then(|| (status, read_port(Port::Data)))
}

/// Returns the next byte of the keyboard, or `None` if there isn't any.
pub fn read_scancode() -> Option<u8> {
    // The bytes from the mouse also have to be read, to get the next ones.
    (0..MAX_PENDING)
        .map_while(|_| read_byte())
        .find(|(status, _)| status & FROM_MOUSE == 0)
        .map(|(_, scancode)| scancode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::CONTROLLER;

    #[test]
    fn test_init() {
        // The other bits don't change.
        for (before, after) in [
            (0b0000_0000, 0b0100_0001),
            (0b0011_0110, 0b0110_0101),
            (0b0110_0101, 0b0110_0101),
        ] {
            CONTROLLER.with_borrow_mut(|controller| {
                controller.config = before;
                controller.commands.clear();
                // These bytes aren't the configuration.
                controller.output.extend([(0x1e, false), (0x08, true)]);
            });
            assert_eq!(init(), Ok(()));
            CONTROLLER.with_borrow(|controller| {
                assert_eq!(controller.config, after);
                assert_eq!(controller.commands, [0xad, 0xa7, 0x20, 0x60, 0xae]);
                assert!(controller.output.is_empty());
            });
        }
    }

    #[test]
    fn test_not_found() {
        CONTROLLER.with_borrow_mut(|controller| controller.is_missing = true);
        assert_eq!(init(), Err(KeyboardNotFound));
        CONTROLLER.with_borrow_mut(|controller| {
            controller.is_missing = false;
            controller.is_stuck = true;
        });
        assert_eq!(init(), Err(KeyboardNotFound));
        CONTROLLER.with_borrow(|controller| assert!(controller.commands.is_empty()));
    }

    #[test]
    fn test_read_scancode() {
        assert_eq!(read_scancode(), None);
        CONTROLLER.with_borrow_mut(|controller| {
            let bytes = [(1, false), (2, true), (3, true), (4, false), (5, true)];
            controller.output.extend(bytes);
        });
        assert_eq!(read_scancode(), Some(1));
        assert_eq!(read_scancode(), Some(4));
        assert_eq!(read_scancode(), None);
        // The bytes of the mouse are also removed.
        CONTROLLER.with_borrow(|controller| assert!(controller.output.is_empty()));

        // This stops if there is no controller.
        CONTROLLER.with_borrow_mut(|controller| controller.is_missing = true);
        assert_eq!(read_scancode(), None);
    }
}
