//! Switches of the faster forms, most of them for NVIDIA cards. Each form is on where it
//! applies unless its own switch says otherwise; `LARP_SPEED=0` turns off every one whose own
//! switch says nothing. All are part of a translation: the switches are in
//! [`crate::SWITCHES`], and whether the host is NVIDIA's is in the shader cache's key too.

use super::UserData;
use crate::native::RootType;

/// The most dwords of a stage's user data that a buffer of it may hold and still read list
/// words ([`super::USER_LIST_WORD`]): 256 bytes, the step a constant buffer view starts on.
pub(super) const USER_BLOCK: u32 = 64;

/// What the words of a switch ask: on, off, or nothing (not set, or no word known here).
fn asked(value: Option<&str>) -> Option<bool> {
    match value?.trim().trim_matches('"').trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Some(false),
        "1" | "on" | "true" | "yes" => Some(true),
        _ => None,
    }
}

/// [`asked`] of the environment, read once.
macro_rules! switch {
    ($name:literal) => {{
        static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
        *ASKED.get_or_init(|| asked(std::env::var($name).ok().as_deref()))
    }};
}

/// Whether the parts whose own switch says nothing are on: `LARP_SPEED`, on unless off.
pub fn speed() -> bool {
    switch!("LARP_SPEED").unwrap_or(true)
}

#[cfg(test)]
thread_local! {
    /// For tests on this thread: [`constant_buffers`] and [`user_buffer`], whatever the host.
    pub(super) static TEST_BUFFERS: std::cell::Cell<Option<(bool, bool)>> = const { std::cell::Cell::new(None) };
    /// For tests on this thread: [`graphics_words`].
    pub(super) static TEST_GRAPHICS_WORDS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// For tests on this thread: [`fast_multiplies`].
    pub(super) static TEST_FAST_MULTIPLIES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether a table's constant view read only at fixed offsets
/// ([`super::DirectConstant`]) is read as a root constant buffer, not as a root SRV:
/// `LARP_CONSTANT_BUFFERS`, on by default on NVIDIA cards, whose constant buffers are read
/// faster than raw ones. The row it is read at
/// is never one the driver can see (the host says where the constants begin,
/// [`super::USER_DIRECT_ROWS`]): at such rows that driver gave stale constants in graphics
/// stages (VODKA's #3213, flickering characters and clothes).
pub fn constant_buffers() -> bool {
    #[cfg(test)]
    if let Some((constants, _)) = TEST_BUFFERS.get() {
        return constants;
    }
    switch!("LARP_CONSTANT_BUFFERS").unwrap_or_else(|| speed() && super::host_nvidia())
}

/// Whether the host decides itself where a stage's user data lies, and reads it out of the binding data either way.
static OWN_WORDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tells the translator that the host has a place of its own for the user data of every stage (Hustler's renderer:
/// root constants, or a constant view where they do not fit), and none for the zero of [`super::SLOT_ZERO`]: then
/// [`user_buffer`] is off, whatever the card and the switches say. Before the first translation.
pub fn set_host_own_words(own: bool) {
    OWN_WORDS.store(own, std::sync::atomic::Ordering::Relaxed);
}

/// Whether a stage's user data is a root constant buffer the host fills, not root constants
/// ([`user_in_buffer`] says of which programs): `LARP_USER_BUFFER`, on by default on NVIDIA
/// cards: the root signature then holds an address in place of up to 64 values. Graphics
/// stages there still add the host's zero to their rows, a root constant of its own then
/// ([`super::SLOT_ZERO`]).
pub fn user_buffer() -> bool {
    #[cfg(test)]
    if let Some((_, user)) = TEST_BUFFERS.get() {
        return user;
    }
    if OWN_WORDS.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    switch!("LARP_USER_BUFFER").unwrap_or_else(|| speed() && super::host_nvidia())
}

/// Whether NVIDIA's graphics stages read list words ([`super::USER_LIST_WORD`]) from their
/// user data where that is a constant buffer ([`user_buffer`]), as compute stages do, not from
/// the stage's lists: `LARP_GRAPHICS_WORDS`, on by default. No effect on other stages or
/// without [`user_buffer`].
pub(super) fn graphics_words() -> bool {
    #[cfg(test)]
    if let Some(words) = TEST_GRAPHICS_WORDS.get() {
        return words;
    }
    switch!("LARP_GRAPHICS_WORDS").unwrap_or_else(speed)
}

/// `LARP_WAVE_SYNC` ([`super::wave_sync`]), on by default.
pub(super) fn wave_sync_asked() -> bool {
    switch!("LARP_WAVE_SYNC").unwrap_or_else(speed)
}

/// Whether legacy multiplies are plain ones also where that is not proven to give the same
/// (`bitcode::opt`'s `legacy::fast`): `LARP_FAST_MULTIPLY`, off by default, on NVIDIA cards
/// alone.
pub fn fast_multiplies() -> bool {
    #[cfg(test)]
    if let Some(fast) = TEST_FAST_MULTIPLIES.get() {
        return fast;
    }
    switch!("LARP_FAST_MULTIPLY").unwrap_or(false) && super::host_nvidia()
}

/// Whether the host's graphics pipelines have the zero of [`super::SLOT_ZERO`] as their first
/// root parameter.
pub fn host_zero_first() -> bool {
    user_buffer() && super::host_nvidia()
}

/// Whether the user data `user_data` of a program is bound as a root constant buffer: with
/// [`user_buffer`], unless the host writes one dword of it alone between the parts of a large
/// dispatch ([`super::USER_GROUP_BASE`]): that program keeps its root constants.
pub(super) fn user_in_buffer(user_data: &[UserData]) -> bool {
    user_buffer() && !user_data.iter().any(|u| u.root == RootType::Other(super::USER_GROUP_BASE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_asks_on_off_or_nothing() {
        for (value, want) in [
            (None, None),
            (Some(""), None),
            (Some("2"), None),
            (Some("0"), Some(false)),
            (Some(" Off "), Some(false)),
            (Some("false"), Some(false)),
            (Some("no"), Some(false)),
            (Some("1"), Some(true)),
            (Some("ON"), Some(true)),
            (Some("yes"), Some(true)),
            (Some("\"0\""), Some(false)),
        ] {
            assert_eq!(asked(value), want, "{value:?}");
        }
    }

    #[test]
    fn a_program_whose_group_base_the_host_writes_keeps_its_root_constants() {
        let dword = |index, root| UserData { index, slot: 0, root, dword: 0 };
        let plain = [dword(0, RootType::Constants), dword(1, RootType::Table)];
        let parts = [plain[0], dword(1, RootType::Other(super::super::USER_GROUP_BASE))];
        for on in [false, true] {
            TEST_BUFFERS.set(Some((false, on)));
            assert_eq!(user_in_buffer(&plain), on);
            assert!(!user_in_buffer(&parts));
        }
        TEST_BUFFERS.set(None);
    }
}
