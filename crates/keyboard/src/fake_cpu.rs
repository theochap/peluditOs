//! Replaces `cpu.rs` in the tests. This simulates the PS/2 controller.

use core::cell::RefCell;
use std::{collections::VecDeque, thread_local, vec::Vec};

use crate::controller::*;

pub(crate) struct FakeController {
    /// Whether all of the ports return only ones, because there is no controller.
    pub(crate) is_missing: bool,
    /// Whether the controller stops reading what we send.
    pub(crate) is_stuck: bool,
    /// The bytes to read, and whether they come from the mouse.
    pub(crate) output: VecDeque<(u8, bool)>,
    pub(crate) config: u8,
    pub(crate) commands: Vec<u8>,
    /// The number of times that we have to read the status before the controller reads what we sent.
    busy_reads: u32,
}

thread_local! {
    pub(crate) static CONTROLLER: RefCell<FakeController> = const { RefCell::new(FakeController {
        is_missing: false,
        is_stuck: false,
        output: VecDeque::new(),
        config: 0,
        commands: Vec::new(),
        busy_reads: 0,
    }) };
}

pub(crate) fn read_port(port: Port) -> u8 {
    CONTROLLER.with_borrow_mut(|controller| {
        if controller.is_missing {
            return 0xff;
        }
        match port {
            Port::Data => controller.output.pop_front().expect("nothing to read").0,
            Port::Command => {
                let is_busy = controller.is_stuck || controller.busy_reads > 0;
                controller.busy_reads = controller.busy_reads.saturating_sub(1);
                let mut status = if is_busy { INPUT_FULL } else { 0 };
                // The answers are only there when the controller has read the command.
                if !is_busy && let Some((_, is_from_mouse)) = controller.output.front() {
                    status |= OUTPUT_FULL;
                    status |= if *is_from_mouse { FROM_MOUSE } else { 0 };
                }
                // The other bits don't matter.
                status | 0b0001_0100
            }
        }
    })
}

pub(crate) fn write_port(port: Port, value: u8) {
    CONTROLLER.with_borrow_mut(|controller| {
        assert_eq!(controller.busy_reads, 0, "the controller isn't ready");
        controller.busy_reads = 3;
        match port {
            Port::Data => {
                assert_eq!(controller.commands.last(), Some(&WRITE_CONFIG));
                controller.config = value;
            }
            Port::Command => {
                controller.commands.push(value);
                if value == READ_CONFIG {
                    let config = controller.config;
                    controller.output.push_back((config, false));
                }
            }
        }
    });
}
