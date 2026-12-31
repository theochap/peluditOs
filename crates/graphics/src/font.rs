//! The characters of the font that is built into the graphics card.

/// The second half of the font, which is called "code page 437". The first half is ASCII.
const SECOND_HALF: &str = "\
    ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒ\
    áíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐\
    └┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀\
    αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

/// The first characters of ASCII can't be printed, so the font has symbols instead. This is the only one that we use.
const SECTION_SIGN: u8 = 0x15;

/// Returns the position of a character in the font, or `None` if it isn't there.
pub(crate) fn index(char: char) -> Option<u8> {
    match char {
        '\x20'..='\x7f' => Some(char as u8),
        '§' => Some(SECTION_SIGN),
        _ => {
            let position = SECOND_HALF.chars().position(|other| other == char)?;
            u8::try_from(0x80 + position).ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_index() {
        assert_eq!(SECOND_HALF.chars().count(), 128);
        for (char, expected) in [
            (' ', 0x20),
            ('A', 0x41),
            ('~', 0x7e),
            ('Ç', 0x80),
            ('é', 0x82),
            ('ù', 0x97),
            ('█', 0xdb),
            ('µ', 0xe6),
            ('°', 0xf8),
            ('²', 0xfd),
            ('\u{a0}', 0xff),
            ('§', 0x15),
        ] {
            assert_eq!(index(char), Some(expected), "{char}");
        }
        for char in ['\0', '\n', '\x1f', '\u{80}', '€', 'Ê', '\u{302}', '😀'] {
            assert_eq!(index(char), None, "{char:?}");
        }
    }

    /// Every position is only used by one character.
    #[test]
    fn test_all_characters() {
        let mut is_used = [false; 256];
        for position in ('\0'..='\u{ffff}').filter_map(index) {
            assert!(!is_used[position as usize]);
            is_used[position as usize] = true;
        }
        let num_used = is_used.iter().filter(|is_used| **is_used).count();
        assert_eq!(num_used, 96 + 128 + 1);
    }
}
