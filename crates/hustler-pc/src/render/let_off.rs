// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Bounded, self-expiring exception tracker (`LetOff`).
//!
//! Adapted from LarpSandwich Native `render/let_off.rs` (GPL-3.0-or-later):
//! when a shared picture is unexpectedly read after its heap was reused, it is granted its own VRAM
//! for a bounded number of starts (doubling up to 16x if it recurs), capped at `most` active exceptions
//! so one anomalous diagnostic pass can never permanently disable aliasing.
use std::collections::HashMap;
use std::hash::Hash;

/// Outcome of requesting an exception.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Off {
    /// Already exempted.
    Was,
    /// Exempted starting now for this span.
    For(u64),
    /// Too many active exceptions; refuse to persist more.
    TooMany,
}

/// Active exceptions indexed by key, expiring by caller-defined time units (starts or frames).
pub(super) struct LetOff<K> {
    span: u64,
    most: usize,
    all: HashMap<K, (u64, u32)>,
}

impl<K: Copy + Eq + Hash> LetOff<K> {
    pub(super) fn new(span: u64, most: usize) -> LetOff<K> {
        LetOff { span, most, all: HashMap::new() }
    }

    pub(super) fn is(&self, k: &K, now: u64) -> bool {
        self.all.get(k).is_some_and(|&(until, _)| until > now)
    }

    /// Grants an exception if under the cap, doubling span each repeat (up to 16x).
    pub(super) fn lets(&mut self, k: K, now: u64) -> Off {
        if self.is(&k, now) {
            return Off::Was;
        }
        if self.all.values().filter(|(until, _)| *until > now).count() >= self.most {
            return Off::TooMany;
        }
        let (until, times) = self.all.entry(k).or_default();
        let span = self.span << (*times).min(4);
        (*until, *times) = (now + span, *times + 1);
        Off::For(span)
    }

    /// Loads a persisted exception record.
    pub(super) fn knows(&mut self, k: K, until: u64, times: u32) {
        self.all.insert(k, (until, times));
    }

    /// Current `(until, times)` record for `k`.
    pub(super) fn of(&self, k: &K) -> Option<(u64, u32)> {
        self.all.get(k).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exception_ends_by_itself_and_lasts_longer_each_time_and_there_are_only_so_many() {
        let mut off = LetOff::new(10, 2);
        assert_eq!((off.lets('a', 0), off.lets('a', 9), off.is(&'a', 9)), (Off::For(10), Off::Was, true));
        assert_eq!((off.is(&'a', 10), off.lets('a', 10), off.is(&'a', 29), off.is(&'a', 30)), (false, Off::For(20), true, false));
        assert_eq!((off.lets('b', 29), off.lets('c', 29), off.is(&'c', 29), off.lets('c', 30)), (Off::For(10), Off::TooMany, false, Off::For(10)));
        let mut now = 1000;
        let spans = [(); 7].map(|_| {
            let Off::For(span) = off.lets('d', now) else { panic!("it was over") };
            now += span;
            span
        });
        assert_eq!(spans, [10, 20, 40, 80, 160, 160, 160]);
    }
}
