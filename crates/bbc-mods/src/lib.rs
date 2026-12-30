//! Pause-menu entries that open the title's own Settings screen with rows of ours: from fxceless's
//! bbc-mods (github.com/fxceless/bbc-mods, GPL-3.0-or-later; `LICENSE`), by way of `prior-base`,
//! without its gameplay mods. What a host puts on such a screen ([`switches::HostScreen`]), its
//! *Apply* and *Restore All* are larp frontier's.
//!
//! Every module is opt-in: nothing happens unless the host calls its `install`.

pub mod host;
pub mod native_screen;
pub mod pause_entries;
pub mod switches;
