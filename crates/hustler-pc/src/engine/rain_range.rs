//! A mistake of the engine's in the rain: the ground's fog jumped for a frame whenever the camera changed its height.
//!
//! In rain it draws how far everything is from high above, and makes heights of that: top + distance * (bottom - top). Its tick writes the view from
//! above together with top and bottom. The view is copied for the thread that records the drawing; top and bottom were not, so that one read them when
//! the next tick may have written the next frame's. Here they are copied where the view is, and read from the copy.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};

use larp_game::hooks::Hooks;

/// Where both numbers are in the engine's object.
static AT: OnceLock<usize> = OnceLock::new();
/// Top and bottom (the bits of floats), side by side as there: the engine's two loads read them here.
static RANGE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
/// The engine's function that copies the view.
static COPY: AtomicUsize = AtomicUsize::new(0);

extern "system" fn copied(object: usize) -> u64 {
    // SAFETY: the function whose place this took, and the engine's object.
    unsafe {
        let answer = std::mem::transmute::<usize, extern "system" fn(usize) -> u64>(COPY.load(Acquire))(object);
        if let Some(at) = AT.get() {
            let now = ((object + at) as *const [u32; 2]).read_unaligned();
            RANGE[0].store(now[0], Relaxed);
            RANGE[1].store(now[1], Relaxed);
        }
        answer
    }
}

/// In place of the engine's "where is the object?" right before it reads one of the two: an address from which the same step leads to the copy.
extern "system" fn of_the_copy() -> usize {
    (RANGE.as_ptr() as usize).wrapping_sub(AT.get().copied().unwrap_or(0))
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the rain's heights";
    let r = super::known(hooks.rain_height_range.as_ref(), WHAT)?;
    AT.set(r.range_at).map_err(|_| format!("the engine: {WHAT} are changed already"))?;
    // SAFETY: by contract; the calls' bytes are compared.
    unsafe {
        super::before(base, &r.prepare, copied as *const () as usize, &COPY, WHAT)?;
        for site in &r.reads {
            larp_loader::call_site(base + site.rva, &site.bytes, of_the_copy as *const () as usize)
                .map_err(|e| format!("the engine: {WHAT} at +{:#x}: {e}", site.rva))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_heights_are_those_of_the_view_that_was_copied() {
        extern "system" fn engines(object: usize) -> u64 {
            object as u64 + 1
        }
        COPY.store(engines as *const () as usize, Release);
        let at = *AT.get_or_init(|| 12);
        let mut object = vec![0u8; at + 8];
        let of = object.as_ptr() as usize;
        object[at..].copy_from_slice(&[1, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(copied(of), of as u64 + 1);
        object[at..].fill(9);
        // SAFETY: the copy, as the engine's code reads it.
        let read = unsafe { ((of_the_copy() + at) as *const [u32; 2]).read() };
        assert_eq!(read, [1, 2]);
    }
}
