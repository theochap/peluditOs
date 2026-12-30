//! Converts the bytes of the keyboard into characters.

/// The characters of the keys of a US keyboard, with and without shift. The position is the number of the key.
///
/// The keys that don't have a character use `\0`.
const CHARS: &[u8; 0x3a] =
    b"\0\x001234567890-=\0\tqwertyuiop[]\n\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const SHIFT_CHARS: &[u8; 0x3a] =
    b"\0\0!@#$%^&*()_+\0\tQWERTYUIOP{}\n\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";

/// Set in the byte when the key is released.
const RELEASED: u8 = 1 << 7;
const LEFT_SHIFT: u8 = 0x2a;
const RIGHT_SHIFT: u8 = 0x36;
const CAPS_LOCK: u8 = 0x3a;
/// These bytes are followed by one or two bytes, which have another meaning.
const EXTENDED: u8 = 0xe0;
const EXTENDED_TWICE: u8 = 0xe1;

/// Converts the bytes of the keyboard into the characters of a US keyboard.
///
/// ```
/// use pelu_keyboard::Decoder;
///
/// let mut decoder = Decoder::new();
/// assert_eq!(decoder.add(0x23), Some('h'));
/// // The key is released.
/// assert_eq!(decoder.add(0xa3), None);
/// assert_eq!(decoder.add(0x17), Some('i'));
/// ```
#[derive(Debug, Clone, Default)]
pub struct Decoder {
    is_left_shift_pressed: bool,
    is_right_shift_pressed: bool,
    is_caps_lock_on: bool,
    is_caps_lock_pressed: bool,
    /// The number of bytes to ignore.
    num_ignored: u8,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the next byte of the keyboard. Returns a character if this is a key that has one, and it's pressed.
    pub fn add(&mut self, scancode: u8) -> Option<char> {
        if self.num_ignored > 0 {
            self.num_ignored -= 1;
            // The enter key and the slash of the numeric keypad are the only ones with a character.
            return None;
        }

        let is_pressed = scancode & RELEASED == 0;
        match scancode {
            EXTENDED => self.num_ignored = 1,
            EXTENDED_TWICE => self.num_ignored = 2,
            _ => match scancode & !RELEASED {
                LEFT_SHIFT => self.is_left_shift_pressed = is_pressed,
                RIGHT_SHIFT => self.is_right_shift_pressed = is_pressed,
                CAPS_LOCK => {
                    // The keyboard sends the same byte again while the key is pressed.
                    self.is_caps_lock_on ^= is_pressed && !self.is_caps_lock_pressed;
                    self.is_caps_lock_pressed = is_pressed;
                }
                key if is_pressed => return self.char(key),
                _ => {}
            },
        }
        None
    }

    fn char(&self, key: u8) -> Option<char> {
        let is_shift_pressed = self.is_left_shift_pressed || self.is_right_shift_pressed;
        let is_letter = CHARS.get(key as usize)?.is_ascii_alphabetic();
        // The caps lock key only changes the letters.
        let chars = if is_shift_pressed ^ (self.is_caps_lock_on && is_letter) {
            SHIFT_CHARS
        } else {
            CHARS
        };
        Some(chars[key as usize])
            .filter(|char| *char != 0)
            .map(char::from)
    }
}

#[cfg(test)]
mod tests {
    use std::string::String;

    use super::*;

    fn decode(scancodes: &[u8]) -> String {
        let mut decoder = Decoder::new();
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
            .chain(0x3a..0x80);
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
