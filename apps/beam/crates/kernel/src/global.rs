//! Large memory for one owner, too large for the stack.

use core::cell::UnsafeCell;

pub struct Global<T>(UnsafeCell<T>);

// SAFETY: only core 0 runs, without interrupts, and `get` leaves uniqueness to its caller.
unsafe impl<T> Sync for Global<T> {}

impl<T> Global<T> {
    pub const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    /// # Safety
    /// The reference must be the only one while it lives: usually, call once per global.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn get(&'static self) -> &'static mut T {
        // SAFETY: as above.
        unsafe { &mut *self.0.get() }
    }
}
