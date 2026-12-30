//! Where the engine's update of a frame begins, for Reflex and frame generation ([`crate::render::reflex`]). (Where its render thread begins one,
//! [`super::upscaler`] hears already.)
use larp_game::hooks::Hooks;

use crate::render::{reflex, streamline, xefg};

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &Hooks) -> Result<(), String> {
    if !streamline::reflex_ready() && !xefg::on() {
        return Ok(());
    }
    let tick = super::known(hooks.ingame_tick, "the game's tick")?;
    // SAFETY: the caller's; it has this signature.
    unsafe { super::before(base, &tick, reflex::tick as *const () as usize, &reflex::TICKS, "the game's tick") }
}
