//! Views of the files' textures, handed over: with a renderer of our own in the engine's place it writes the records itself
//! (`docs/PC_RENDER.md`, "Records"). Its device writes those the title makes with it; these are the ones that the functions in place of the
//! title's streaming write without a device (`crate::mips`).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

use super::View;

/// Writes the 32 bytes at an address, which the title keeps for a view of memory without an object: whether shaders write it, what lies there, and
/// the view, with the address (or the name of a file's texture) in words 10 and 11.
pub type Placed = Box<dyn Fn(u64, bool, &[u32; 14], &[u32; 16]) + Send + Sync>;

static OWN: OnceLock<Placed> = OnceLock::new();

/// From here on `views` writes them. `false`: somebody does already.
pub(crate) fn hand_over(views: Placed) -> bool {
    OWN.set(views).is_ok()
}

/// Whether the view is somebody else's to write. (A panic does not go on into the title: its record stays as it was.)
pub(super) fn takes_placed(record: u64, view: &View) -> bool {
    match (OWN.get(), view) {
        (Some(own), View::Placed(unordered, resource, desc)) if record != 0 => {
            if catch_unwind(AssertUnwindSafe(|| own(record, *unordered, resource, desc))).is_err() {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| tracing::error!("descriptors: whoever writes the views of the files' textures panicked (said once)"));
            }
            true
        }
        _ => false,
    }
}
