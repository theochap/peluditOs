//! Turns off the PIC, the interrupt controller that was used before the APIC. The computers still emulate it.

use crate::{
    cpu::write_port,
    port::Port::{FirstPicCommand, FirstPicData, SecondPicCommand, SecondPicData},
};

/// The first vectors of the two parts of the PIC, which have 8 interrupts each. Nothing else uses these vectors.
const FIRST_VECTORS: [u8; 2] = [224, 232];

/// The vectors of the last interrupt of each part. They can still be sent by mistake when the PIC is turned off.
pub(crate) const FALSE_INTERRUPTS: [u8; 2] = [FIRST_VECTORS[0] + 7, FIRST_VECTORS[1] + 7];

/// Disables all of the interrupts of the PIC.
///
/// Its default vectors are also used by the faults, so this changes them for the interrupts that are sent by mistake.
pub(crate) fn disable() {
    const START_SETUP: u8 = 0x11;
    const MODE_8086: u8 = 0x01;
    const ALL: u8 = 0xff;

    for (command, data, first_vector, connection) in [
        // The second part is connected to the interrupt 2 of the first one: this is a mask for the first part, and a
        // number for the second one.
        (FirstPicCommand, FirstPicData, FIRST_VECTORS[0], 1 << 2),
        (SecondPicCommand, SecondPicData, FIRST_VECTORS[1], 2),
    ] {
        write_port(command, START_SETUP);
        write_port(data, first_vector);
        write_port(data, connection);
        write_port(data, MODE_8086);
        write_port(data, ALL);
    }
}
