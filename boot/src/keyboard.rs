//! The keyboard. The handler of its interrupt only stores the bytes, and [`Keyboard`] converts them into characters.
#![forbid(unsafe_code)]

use alloc::collections::VecDeque;

use pelu_interrupts::{InterruptController, InterruptMutex, Interrupts, Line};
use pelu_keyboard::{Decoder, KeyboardNotFound, Layout};

/// The number of bytes to store. The next ones are lost if nothing reads them.
const MAX_SCANCODES: usize = 256;

/// The bytes that were received and not converted yet. The memory is allocated by [`Keyboard::new`].
static SCANCODES: InterruptMutex<VecDeque<u8>> = InterruptMutex::new(VecDeque::new());

/// Stores the bytes sent by the keyboard. This is called when there is an interrupt.
fn receive() {
    let mut scancodes = SCANCODES.lock();
    // The controller only sends the next interrupt if there is nothing left to read.
    while let Some(scancode) = pelu_keyboard::read_scancode() {
        // Don't allocate memory in the handler.
        if scancodes.len() < scancodes.capacity() {
            scancodes.push_back(scancode);
        }
    }
}

/// The characters typed on the keyboard.
pub struct Keyboard {
    decoder: Decoder,
}

impl Keyboard {
    /// Sets up the keyboard and enables its interrupt.
    pub fn new<C: InterruptController>(
        interrupts: &mut Interrupts<C>,
        layout: Layout,
    ) -> Result<Self, KeyboardNotFound> {
        pelu_keyboard::init()?;
        SCANCODES.lock().reserve(MAX_SCANCODES);
        interrupts
            .enable(Line::KEYBOARD, receive)
            .map_err(|_| KeyboardNotFound)?;
        // There was no interrupt for the keys that were pressed before.
        receive();
        Ok(Self {
            decoder: Decoder::new(layout),
        })
    }

    /// Returns the next character, or `None` if there isn't any yet.
    pub fn read_char(&mut self) -> Option<char> {
        loop {
            // Unlock the bytes before converting them.
            let scancode = SCANCODES.lock().pop_front()?;
            if let Some(char) = self.decoder.add(scancode) {
                return Some(char);
            }
        }
    }
}
