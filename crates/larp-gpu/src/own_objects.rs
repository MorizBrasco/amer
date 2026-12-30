//! The title's device, handed over: with a renderer of our own in the engine's place the title gets that one's (`docs/PC_RENDER.md`, "The
//! device"), and all it creates from there. Nothing of the emulation's is made for it.

use std::sync::OnceLock;

use crate::object::This;

static OWN: OnceLock<usize> = OnceLock::new();

/// From here on the title's device is the object at `device`, which is there for good. `false`: somebody else's is already.
pub fn hand_over(device: usize) -> bool {
    OWN.set(device).is_ok()
}

#[cfg(test)]
thread_local! {
    /// A test's own, for its thread alone.
    pub(crate) static HERE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn device() -> Option<This> {
    #[cfg(test)]
    if let Some(here) = HERE.get() {
        return Some(here as This);
    }
    OWN.get().map(|&device| device as This)
}
