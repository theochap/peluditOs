//! The accents that are typed before their letter.
//!
//! The layouts use the "combining" characters of Unicode for them, because the same character may also exist on another
//! key without this effect.

pub(crate) const CIRCUMFLEX: char = '\u{302}';
pub(crate) const DIAERESIS: char = '\u{308}';

/// An accent, and the letters that can have it.
struct Accent {
    combining: char,
    /// The accent alone.
    char: char,
    letters: &'static str,
    /// The same letters with the accent.
    accented_letters: &'static str,
}

const ACCENTS: [Accent; 2] = [
    Accent {
        combining: CIRCUMFLEX,
        char: '^',
        letters: "aeiouAEIOU",
        accented_letters: "âêîôûÂÊÎÔÛ",
    },
    Accent {
        combining: DIAERESIS,
        char: '¨',
        letters: "aeiouyAEIOUY",
        accented_letters: "äëïöüÿÄËÏÖÜŸ",
    },
];

fn find(combining: char) -> Option<&'static Accent> {
    ACCENTS.iter().find(|accent| accent.combining == combining)
}

pub(crate) fn is_accent(char: char) -> bool {
    find(char).is_some()
}

/// Returns the accent alone.
pub(crate) fn alone(accent: char) -> char {
    find(accent).map_or(accent, |accent| accent.char)
}

/// Adds an accent to a letter. Returns `None` if the letter can't have this accent.
pub(crate) fn add_to(accent: char, letter: char) -> Option<char> {
    let accent = find(accent)?;
    let position = accent.letters.chars().position(|char| char == letter)?;
    accent.accented_letters.chars().nth(position)
}

#[cfg(test)]
mod tests {
    use std::vec::Vec;

    use super::*;

    #[test]
    fn test_accents() {
        for accent in ACCENTS {
            assert!(is_accent(accent.combining));
            assert!(!is_accent(accent.char));
            assert_eq!(alone(accent.combining), accent.char);
            let accented: Vec<char> = accent.accented_letters.chars().collect();
            assert_eq!(accent.letters.chars().count(), accented.len());

            // Upper and lowercase match.
            for letter in accent.letters.chars() {
                let accented = add_to(accent.combining, letter).unwrap();
                let uppercase = add_to(accent.combining, letter.to_ascii_uppercase()).unwrap();
                assert!(accented.to_uppercase().eq([uppercase]));
                assert_ne!(accented, letter);
            }
            assert_eq!(add_to(accent.combining, 'z'), None);
        }
        assert_eq!(add_to(CIRCUMFLEX, 'e'), Some('ê'));
        assert_eq!(add_to(CIRCUMFLEX, 'y'), None);
        assert_eq!(add_to(DIAERESIS, 'i'), Some('ï'));
        assert_eq!(add_to(DIAERESIS, 'Y'), Some('Ÿ'));
        assert_eq!(add_to('e', 'e'), None);
        assert!(!is_accent('e'));
    }
}
