/// The I/O ports that this crate uses. None of these devices can access the memory, so writing to them is always safe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub(crate) enum Port {
    FirstPicCommand = 0x20,
    FirstPicData = 0x21,
    PitChannel2 = 0x42,
    PitCommand = 0x43,
    /// Controls the second channel of the PIT, which is connected to the speaker.
    Speaker = 0x61,
    SecondPicCommand = 0xa0,
    SecondPicData = 0xa1,
}
