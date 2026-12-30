//! Disables the interrupts while the kernel does something that a handler can't interrupt.
//!
//! The state is global, because we only support one CPU.

use core::{
    marker::PhantomData,
    ops::{Deref, DerefMut},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use spin::{Mutex, MutexGuard};

use crate::cpu;

/// The number of [`InterruptsDisabled`] that exist.
static NUM_DISABLED: AtomicUsize = AtomicUsize::new(0);
/// Whether to enable the interrupts when there isn't any [`InterruptsDisabled`] left.
static ENABLE_AT_END: AtomicBool = AtomicBool::new(false);

/// The interrupts are disabled as long as this exists.
///
/// There can be several of them, and they can be dropped in any order. The interrupts are enabled again after the last
/// one, if they were enabled before the first one.
#[must_use = "the interrupts are enabled again when this is dropped"]
pub struct InterruptsDisabled {
    /// The interrupts are only disabled on this CPU, so this can't be sent to another one.
    not_send: PhantomData<*const ()>,
}

impl InterruptsDisabled {
    #[expect(clippy::new_without_default, reason = "this has a side effect")]
    pub fn new() -> Self {
        // Nothing can interrupt us after this, so we don't need atomic operations for the rest.
        let were_enabled = cpu::disable_interrupts();
        let num_disabled = NUM_DISABLED.load(Ordering::Relaxed);
        if num_disabled == 0 {
            ENABLE_AT_END.store(were_enabled, Ordering::Relaxed);
        }
        NUM_DISABLED.store(num_disabled + 1, Ordering::Relaxed);

        Self {
            not_send: PhantomData,
        }
    }

    /// Enables the interrupts, even if they were disabled before this was created. This still waits for the other
    /// [`InterruptsDisabled`] to be dropped.
    pub(crate) fn enable(self) {
        ENABLE_AT_END.store(true, Ordering::Relaxed);
    }
}

impl Drop for InterruptsDisabled {
    fn drop(&mut self) {
        let num_disabled = NUM_DISABLED.load(Ordering::Relaxed) - 1;
        NUM_DISABLED.store(num_disabled, Ordering::Relaxed);
        if num_disabled == 0 && ENABLE_AT_END.load(Ordering::Relaxed) {
            cpu::enable_interrupts();
        }
    }
}

/// A lock that the handlers of the interrupts can also use.
///
/// The interrupts are disabled while it's locked. With another type of lock, a handler that interrupts the code that
/// holds it would wait forever.
///
/// The faults can't be disabled, so their handlers still can't wait for this lock.
pub struct InterruptMutex<T>(Mutex<T>);

impl<T> InterruptMutex<T> {
    pub const fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }

    /// Disables the interrupts, and waits until we can access the value.
    pub fn lock(&self) -> InterruptMutexGuard<'_, T> {
        let disabled = InterruptsDisabled::new();
        InterruptMutexGuard {
            guard: self.0.lock(),
            _disabled: disabled,
        }
    }

    /// Same as [`Self::lock`], but returns `None` instead of waiting.
    pub fn try_lock(&self) -> Option<InterruptMutexGuard<'_, T>> {
        let disabled = InterruptsDisabled::new();
        Some(InterruptMutexGuard {
            guard: self.0.try_lock()?,
            _disabled: disabled,
        })
    }

    /// Unlocks the value, even if something is using it. The interrupts stay disabled if it was locked.
    ///
    /// # Safety
    /// The code that locked the value can't use it anymore.
    #[expect(unsafe_code)]
    pub unsafe fn force_unlock(&self) {
        // SAFETY: guaranteed by the caller.
        unsafe { self.0.force_unlock() };
    }
}

/// Gives access to the value of an [`InterruptMutex`], and unlocks it when it's dropped.
pub struct InterruptMutexGuard<'a, T> {
    // The fields are dropped in this order: the interrupts have to stay disabled until the value is unlocked.
    guard: MutexGuard<'a, T>,
    _disabled: InterruptsDisabled,
}

impl<T> Deref for InterruptMutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for InterruptMutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}
