//! Converts the bytes of the keyboard into characters.

use core::mem;

use crate::layout::{Layout, Modifiers};

/// Set in the byte when the key is released.
const RELEASED: u8 = 1 << 7;
const LEFT_SHIFT: u8 = 0x2a;
const RIGHT_SHIFT: u8 = 0x36;
const CAPS_LOCK: u8 = 0x3a;
/// The left alt key, or the right one if it's after [`EXTENDED`].
const ALT: u8 = 0x38;
/// The next byte has another meaning.
const EXTENDED: u8 = 0xe0;
/// The next two bytes have another meaning. This is only used by the pause key.
const EXTENDED_TWICE: u8 = 0xe1;

/// Converts the bytes of the keyboard into characters.
///
/// ```
/// use pelu_keyboard::{Decoder, Layout};
///
/// let mut decoder = Decoder::new(Layout::US);
/// assert_eq!(decoder.add(0x23), Some('h'));
/// // The key is released.
/// assert_eq!(decoder.add(0xa3), None);
/// assert_eq!(decoder.add(0x17), Some('i'));
/// ```
#[derive(Debug, Clone)]
pub struct Decoder {
    layout: Layout,
    is_left_shift_pressed: bool,
    is_right_shift_pressed: bool,
    is_alt_gr_pressed: bool,
    is_caps_lock_on: bool,
    is_caps_lock_pressed: bool,
    /// Whether the last byte was [`EXTENDED`].
    is_extended: bool,
    /// The number of bytes to ignore.
    num_ignored: u8,
}

impl Decoder {
    pub fn new(layout: Layout) -> Self {
        Self {
            layout,
            is_left_shift_pressed: false,
            is_right_shift_pressed: false,
            is_alt_gr_pressed: false,
            is_caps_lock_on: false,
            is_caps_lock_pressed: false,
            is_extended: false,
            num_ignored: 0,
        }
    }

    /// Adds the next byte of the keyboard. Returns a character if this is a key that has one, and it's pressed.
    pub fn add(&mut self, scancode: u8) -> Option<char> {
        if self.num_ignored > 0 {
            self.num_ignored -= 1;
            return None;
        }

        let is_extended = mem::take(&mut self.is_extended);
        let is_pressed = scancode & RELEASED == 0;
        match scancode {
            EXTENDED => self.is_extended = true,
            EXTENDED_TWICE => self.num_ignored = 2,
            _ => match (is_extended, scancode & !RELEASED) {
                (true, ALT) => self.is_alt_gr_pressed = is_pressed,
                // The enter key and the slash of the numeric keypad are the only other ones with a character.
                (true, _) => {}
                (false, LEFT_SHIFT) => self.is_left_shift_pressed = is_pressed,
                (false, RIGHT_SHIFT) => self.is_right_shift_pressed = is_pressed,
                (false, CAPS_LOCK) => {
                    // The keyboard sends the same byte again while the key is pressed.
                    self.is_caps_lock_on ^= is_pressed && !self.is_caps_lock_pressed;
                    self.is_caps_lock_pressed = is_pressed;
                }
                (false, key) if is_pressed => return self.layout.char(key, self.modifiers()),
                (false, _) => {}
            },
        }
        None
    }

    fn modifiers(&self) -> Modifiers {
        Modifiers {
            shift: self.is_left_shift_pressed || self.is_right_shift_pressed,
            caps_lock: self.is_caps_lock_on,
            alt_gr: self.is_alt_gr_pressed,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::string::String;

    use super::*;
    use crate::layout::tests::FRENCH;

    fn decode(scancodes: &[u8]) -> String {
        decode_with(Layout::US, scancodes)
    }

    fn decode_with(layout: Layout, scancodes: &[u8]) -> String {
        let mut decoder = Decoder::new(layout);
        scancodes
            .iter()
            .filter_map(|byte| decoder.add(*byte))
            .collect()
    }

    #[test]
    fn test_chars() {
        // The rows of the keyboard, with the number of their first key.
        for (first, chars, shift_chars) in [
            (0x02, "1234567890-=", "!@#$%^&*()_+"),
            (0x0f, "\tqwertyuiop[]\n", "\tQWERTYUIOP{}\n"),
            (0x1e, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
            (0x2b, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
            (0x56, "<", ">"),
            (0x37, "*", "*"),
            (0x39, " ", " "),
        ] {
            assert_eq!(chars.len(), shift_chars.len());
            for (i, (char, shift_char)) in chars.chars().zip(shift_chars.chars()).enumerate() {
                let key = first + i as u8;
                assert_eq!(decode(&[key, key | RELEASED]), String::from(char));
                assert_eq!(decode(&[0x2a, key]), String::from(shift_char));
            }
        }

        // All of the other keys don't have a character: escape, backspace, control, shift, alt, F1...
        let others = (0..0x80).filter(|key| decode(&[*key]).is_empty());
        let expected = [0, 1, 0x0e, 0x1d, 0x2a, 0x36, 0x38]
            .into_iter()
            .chain(0x3a..0x56)
            .chain(0x57..0x80);
        assert!(others.eq(expected));
    }

    #[test]
    fn test_shift() {
        // Each of the shift keys, then both of them. The first one that is released doesn't change anything.
        assert_eq!(decode(&[0x2a, 0x1e, 0xaa, 0x1e]), "Aa");
        assert_eq!(decode(&[0x36, 0x1e, 0xb6, 0x1e]), "Aa");
        assert_eq!(decode(&[0x2a, 0x36, 0xaa, 0x1e, 0xb6, 0x1e]), "Aa");
        assert_eq!(decode(&[0x2a, 0x36, 0xb6, 0x1e, 0xaa, 0x1e]), "Aa");
        // It's repeated while it's pressed.
        assert_eq!(decode(&[0x2a, 0x2a, 0x1e, 0xaa, 0x1e]), "Aa");
    }

    #[test]
    fn test_caps_lock() {
        let press = [0x3a, 0xba];
        let keys = [0x1e, 0x02];
        assert_eq!(decode(&[press, keys].concat()), "A1");
        assert_eq!(decode(&[press, press, keys].concat()), "a1");
        // It's repeated while it's pressed.
        assert_eq!(decode(&[0x3a, 0x3a, 0x3a, 0xba, 0x1e]), "A");
        assert_eq!(decode(&[0x3a, 0x3a, 0xba, 0x1e]), "A");
        // The shift key does the opposite, but only for the letters.
        assert_eq!(decode(&[0x3a, 0xba, 0x2a, 0x1e, 0x02, 0xaa, 0x1e]), "a!A");
    }

    #[test]
    fn test_alt_gr() {
        // The right alt key is pressed, then released.
        let keys = [0x0b, 0xe0, 0x38, 0x0b, 0x8b, 0xe0, 0xb8, 0x0b];
        assert_eq!(decode_with(FRENCH, &keys), "à@à");
        assert_eq!(decode(&keys), "000");
        // The left one doesn't change anything.
        assert_eq!(decode_with(FRENCH, &[0x38, 0x0b, 0xb8, 0x0b]), "àà");
    }

    #[test]
    fn test_layout() {
        // The same keys on both keyboards
        let keys = [
            0x1e, 0x2c, 0x32, 0x2a, 0x1e, 0x03, 0xaa, 0x3a, 0xba, 0x1e, 0x03,
        ];
        assert_eq!(decode(&keys), "azmA@A2");
        assert_eq!(decode_with(FRENCH, &keys), "qw,Q2Qé");
    }

    #[test]
    fn test_extended_keys() {
        // The keyboard adds fake shift keys around the arrows and the print screen key.
        let left = [0xe0, 0x2a, 0xe0, 0x4b, 0xe0, 0xcb, 0xe0, 0xaa];
        let print_screen = [0xe0, 0x2a, 0xe0, 0x37, 0xe0, 0xb7, 0xe0, 0xaa];
        let pause = [0xe1, 0x1d, 0x45, 0xe1, 0x9d, 0xc5];
        for keys in [&left[..], &print_screen, &pause] {
            assert_eq!(decode(&[keys, &[0x1e]].concat()), "a");
        }
    }

    #[test]
    fn test_ignored_bytes() {
        assert_eq!(decode(&[0xe0, 0x1e, 0x1f]), "s");
        assert_eq!(decode(&[0xe1, 0x1e, 0x1f, 0x20]), "d");
    }

    /// The bytes can be anything, for example if some of them are lost.
    #[test]
    fn test_any_byte() {
        for first in 0..=255 {
            for second in 0..=255 {
                let text = decode(&[first, second]);
                assert!(text.chars().all(|char| char.is_ascii() && char != '\0'));
            }
        }
    }
}
