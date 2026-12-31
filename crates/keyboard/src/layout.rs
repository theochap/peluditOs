//! The characters of the keys, which depend on the country.

/// The number of keys of each row.
const ROW_SIZES: [usize; 4] = [13, 12, 12, 11];
/// Used in the rows for the keys that don't have a character.
const NO_CHAR: char = ' ';

/// The characters of the 4 rows of keys, from left to right:
/// 1. From the key before `1` to the key before backspace.
/// 2. From the key after tab. This doesn't include the backslash of the US keyboards.
/// 3. From the key after caps lock. The last one is the key before enter, which is above it on the US keyboards.
/// 4. From the key after the left shift. The first one doesn't exist on the US keyboards.
///
/// Use a space for the keys that don't have a character. For the accents that are typed before their letter, use
/// `\u{302}` (circumflex) or `\u{308}` (diaeresis).
pub type Rows = [&'static str; 4];

/// The characters of the keys of a keyboard.
///
/// The rows need the right number of characters, which is checked at compile time for the constants:
/// ```compile_fail,E0080
/// use pelu_keyboard::Layout;
///
/// const MISSING_KEY: Layout = Layout::new(
///     ["`1234567890-=", "qwertyuiop[]", "asdfghjkl;'\\", "<zxcvbnm,."],
///     ["~!@#$%^&*()_+", "QWERTYUIOP{}", "ASDFGHJKL:\"|", ">ZXCVBNM<>?"],
/// );
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    normal: Rows,
    shift: Rows,
    alt_gr: Option<Rows>,
}

impl Layout {
    pub const US: Self = Self::new(
        [
            "`1234567890-=",
            "qwertyuiop[]",
            "asdfghjkl;'\\",
            "<zxcvbnm,./",
        ],
        [
            "~!@#$%^&*()_+",
            "QWERTYUIOP{}",
            "ASDFGHJKL:\"|",
            ">ZXCVBNM<>?",
        ],
    );

    /// The French layout (AZERTY). Some of its characters aren't in ASCII.
    pub const FRENCH: Self = Self::new(
        [
            "²&é\"'(-è_çà)=",
            "azertyuiop\u{302}$",
            "qsdfghjklmù*",
            "<wxcvbn,;:!",
        ],
        [
            " 1234567890°+",
            "AZERTYUIOP\u{308}£",
            "QSDFGHJKLM%µ",
            ">WXCVBN?./§",
        ],
    )
    .with_alt_gr([
        "  ~#{[|`\\^@]}",
        "  €        ¤",
        "            ",
        "           ",
    ]);

    /// Creates a layout from the characters without any other key, and the ones with shift.
    pub const fn new(normal: Rows, shift: Rows) -> Self {
        check_rows(&normal);
        check_rows(&shift);
        Self {
            normal,
            shift,
            alt_gr: None,
        }
    }

    /// Adds the characters with the right alt key, which is called AltGr on the keyboards that use it.
    pub const fn with_alt_gr(self, alt_gr: Rows) -> Self {
        check_rows(&alt_gr);
        Self {
            alt_gr: Some(alt_gr),
            ..self
        }
    }

    /// Returns the character of a key, from its number and the other keys that are pressed.
    pub(crate) fn char(&self, key: u8, modifiers: Modifiers) -> Option<char> {
        // These are the same everywhere.
        match key {
            0x0f => return Some('\t'),
            0x1c => return Some('\n'),
            0x37 => return Some('*'),
            0x39 => return Some(' '),
            _ => {}
        }

        let (row, column) = position(key)?;
        let char = |rows: &Rows| rows[row].chars().nth(column);
        let (normal, shift) = (char(&self.normal)?, char(&self.shift)?);
        // The caps lock key only changes the letters, if their uppercase is on the same key.
        let is_letter = normal.to_uppercase().eq([shift]);

        let char = match self.alt_gr {
            Some(alt_gr) if modifiers.alt_gr => char(&alt_gr)?,
            _ if modifiers.shift ^ (modifiers.caps_lock && is_letter) => shift,
            _ => normal,
        };
        (char != NO_CHAR).then_some(char)
    }
}

/// The keys that change the characters of the other ones.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Modifiers {
    pub(crate) shift: bool,
    pub(crate) caps_lock: bool,
    pub(crate) alt_gr: bool,
}

/// Returns the row of a key and its position in the row.
fn position(key: u8) -> Option<(usize, usize)> {
    let (row, column) = match key {
        0x29 => (0, 0),
        0x02..=0x0d => (0, key - 0x02 + 1),
        0x10..=0x1b => (1, key - 0x10),
        0x1e..=0x28 => (2, key - 0x1e),
        0x2b => (2, 11),
        0x56 => (3, 0),
        0x2c..=0x35 => (3, key - 0x2c + 1),
        _ => return None,
    };
    Some((row, column.into()))
}

const fn check_rows(rows: &Rows) {
    let mut i = 0;
    while i < rows.len() {
        assert!(
            num_chars(rows[i]) == ROW_SIZES[i],
            "a row doesn't have the right number of characters"
        );
        i += 1;
    }
}

/// Same as `text.chars().count()`, which can't be used at compile time.
const fn num_chars(text: &str) -> usize {
    let bytes = text.as_bytes();
    let (mut i, mut count) = (0, 0);
    while i < bytes.len() {
        // The other bytes of a character start with `10`.
        if bytes[i] >> 6 != 0b10 {
            count += 1;
        }
        i += 1;
    }
    count
}

#[cfg(test)]
mod tests {
    use std::panic::catch_unwind;

    use super::*;

    fn chars(
        layout: Layout,
        keys: &[u8],
        [shift, caps_lock, alt_gr]: [bool; 3],
    ) -> std::string::String {
        let modifiers = Modifiers {
            shift,
            caps_lock,
            alt_gr,
        };
        // Use another character for the keys that don't have one.
        let char = |key: &u8| layout.char(*key, modifiers).unwrap_or('_');
        keys.iter().map(char).collect()
    }

    const NORMAL: [bool; 3] = [false; 3];
    const SHIFT: [bool; 3] = [true, false, false];
    const CAPS_LOCK: [bool; 3] = [false, true, false];
    const SHIFT_CAPS_LOCK: [bool; 3] = [true, true, false];
    const ALT_GR: [bool; 3] = [false, false, true];

    #[test]
    fn test_positions() {
        // Each position has exactly one key.
        for (row, size) in ROW_SIZES.into_iter().enumerate() {
            for column in 0..size {
                let keys = (0..=255).filter(|key| position(*key) == Some((row, column)));
                assert_eq!(keys.count(), 1);
            }
        }
        assert_eq!((0..=255).filter_map(position).count(), 13 + 12 + 12 + 11);
    }

    #[test]
    fn test_french() {
        // The key before 1, then 1, 2, 3 and 0. Then the first letters of the other rows, and the keys at their end.
        let keys = [
            0x29, 0x02, 0x03, 0x04, 0x0b, 0x10, 0x1a, 0x1b, 0x1e, 0x28, 0x2b, 0x56, 0x2c, 0x35,
        ];
        assert_eq!(
            chars(Layout::FRENCH, &keys, NORMAL),
            "²&é\"àa\u{302}$qù*<w!"
        );
        assert_eq!(chars(Layout::FRENCH, &keys, SHIFT), "_1230A\u{308}£Q%µ>W§");
        // `É` isn't on the same key as `é`, so caps lock doesn't change it.
        assert_eq!(
            chars(Layout::FRENCH, &keys, CAPS_LOCK),
            "²&é\"àA\u{302}$Qù*<W!"
        );
        assert_eq!(
            chars(Layout::FRENCH, &keys, SHIFT_CAPS_LOCK),
            "_1230a\u{308}£q%µ>w§"
        );
        assert_eq!(chars(Layout::FRENCH, &keys, ALT_GR), "__~#@__¤______");
        assert_eq!(chars(Layout::FRENCH, &[0x12], ALT_GR), "€");
        assert_eq!(
            chars(Layout::FRENCH, &[0x0f, 0x1c, 0x37, 0x39], ALT_GR),
            "\t\n* "
        );

        // The right alt key does nothing on the US keyboards.
        assert_eq!(
            chars(Layout::US, &keys, ALT_GR),
            chars(Layout::US, &keys, NORMAL)
        );
    }

    /// These checks run at compile time, so make sure that they find the mistakes.
    #[test]
    fn test_check_rows() {
        const ROWS: Rows = [
            "1234567890123",
            "123456789012",
            "123456789012",
            "12345678901",
        ];
        check_rows(&ROWS);
        check_rows(&["é€123456789😀3", ROWS[1], ROWS[2], ROWS[3]]);
        for i in 0..4 {
            for row in ["", "1234567890", "12345678901234", "é€12345678"] {
                let mut rows = ROWS;
                rows[i] = row;
                assert!(catch_unwind(|| check_rows(&rows)).is_err());
                assert!(catch_unwind(|| Layout::new(rows, ROWS)).is_err());
                assert!(catch_unwind(|| Layout::new(ROWS, rows)).is_err());
                assert!(catch_unwind(|| Layout::new(ROWS, ROWS).with_alt_gr(rows)).is_err());
            }
        }
    }
}
