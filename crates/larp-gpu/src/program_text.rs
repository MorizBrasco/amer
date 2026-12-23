// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp, Darner (TrustNo1), and AURA contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
// AURA: ported from Darner (TrustNo1, git.gtahub.st/TrustNo1/Darner, GPL-3.0-or-later),
// adapted to the AURA engine (vodka base) and its software ray tracing (`LARP_SOFT_RT`).
//! Finding the title's programs by a text their containers hold, without
//! that text in our source (Rule #1: nothing from the game in the
//! repository, the names of its programs included).
//!
//! A text is kept as its length and a 64-bit hash ([`hash`]) under a label
//! of our own; [`Text::any_at`] hashes every window of that length in one
//! pass (a rolling hash). It matches where the text itself would, short of a
//! 64-bit collision: over a whole cache of the title's shaders (its
//! `known-shaders.bin`), every label here matched the same programs as its
//! text did (the `local_cache` tests of `make.rs` and `ambient.rs`). What
//! each program does is said where its label is defined.

/// The multiplier of [`hash`]: odd, so every byte counts at every place.
const BASE: u64 = 0x0000_0100_0000_01B3;

/// `b[0]*BASE^(n-1) + b[1]*BASE^(n-2) + ... + b[n-1]`, wrapping at 2^64.
pub(crate) const fn hash(bytes: &[u8]) -> u64 {
    let mut h = 0u64;
    let mut i = 0;
    while i < bytes.len() {
        h = h.wrapping_mul(BASE).wrapping_add(bytes[i] as u64);
        i += 1;
    }
    h
}

/// A text a program's container holds, as its length and [`hash`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Text {
    len: usize,
    hash: u64,
}

impl Text {
    pub(crate) const fn new(len: usize, hash: u64) -> Self {
        Self { len, hash }
    }

    /// The text of `bytes` (tests, with texts of their own).
    #[cfg(test)]
    pub(crate) const fn of(bytes: &[u8]) -> Self {
        Self { len: bytes.len(), hash: hash(bytes) }
    }

    pub(crate) const fn len(self) -> usize {
        self.len
    }

    /// Whether `bytes` hold the text.
    pub(crate) fn is_in(self, bytes: &[u8]) -> bool {
        self.any_at(bytes, |_| true)
    }

    /// Whether `bytes` hold the text at a place where `at` (given where the
    /// text starts) says yes; every place is offered, first to last.
    pub(crate) fn any_at(self, bytes: &[u8], mut at: impl FnMut(usize) -> bool) -> bool {
        let n = self.len;
        if n == 0 || bytes.len() < n {
            return false;
        }
        // BASE^(n-1): the weight of the byte that leaves the window.
        let top = (1..n).fold(1u64, |p, _| p.wrapping_mul(BASE));
        let mut h = hash(&bytes[..n]);
        if h == self.hash && at(0) {
            return true;
        }
        for i in n..bytes.len() {
            h = h
                .wrapping_sub((bytes[i - n] as u64).wrapping_mul(top))
                .wrapping_mul(BASE)
                .wrapping_add(bytes[i] as u64);
            if h == self.hash && at(i + 1 - n) {
                return true;
            }
        }
        false
    }
}

/// Each shader of a local `known-shaders.bin` (stage, hash, length,
/// container; never in the repository), named by `LARP_KNOWN_SHADERS`:
/// `f(first 16 hex digits of its hash, container)`. False when unset.
#[cfg(test)]
pub(crate) fn each_known(mut f: impl FnMut(&str, &[u8])) -> bool {
    let Some(path) = std::env::var_os("LARP_KNOWN_SHADERS") else {
        eprintln!("LARP_KNOWN_SHADERS not set: skipped");
        return false;
    };
    let bytes = std::fs::read(&path).expect("the shader cache");
    let mut pos = 0;
    while pos + 37 <= bytes.len() {
        let hash: String = bytes[pos + 1..pos + 9].iter().map(|b| format!("{b:02x}")).collect();
        let len = u32::from_le_bytes(bytes[pos + 33..pos + 37].try_into().expect("4 bytes")) as usize;
        pos += 37;
        let Some(container) = bytes.get(pos..pos + len) else { break };
        pos += len;
        f(&hash, container);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_found_where_it_is_and_nowhere_else() {
        let t = Text::of(b"ExampleProgram");
        assert!(t.is_in(b"ExampleProgram"));
        assert!(t.is_in(b"..\0xx_ExampleProgram_0a1b2c3d_Wrapped\0.."));
        assert!(!t.is_in(b"..ExampleProgra.."));
        assert!(!t.is_in(b"..ExampleProgrem.."));
        assert!(!t.is_in(b""));
        assert!(!Text::of(b"").is_in(b"anything"));
    }

    /// The rolling hash agrees with [`hash`] of each window, at every place.
    #[test]
    fn every_place_is_offered_in_order() {
        let bytes = b"abcabcabXabc";
        let mut seen = Vec::new();
        assert!(!Text::of(b"abc").any_at(bytes, |at| {
            seen.push(at);
            false
        }));
        assert_eq!(seen, [0, 3, 9]);
        let windows: Vec<usize> = (0..=bytes.len() - 3).filter(|&i| &bytes[i..i + 3] == b"abc").collect();
        assert_eq!(seen, windows);
        assert!(Text::of(b"abc").any_at(bytes, |at| at == 9));
    }

    #[test]
    fn the_hash_is_the_polynomial_it_says() {
        assert_eq!(hash(b""), 0);
        assert_eq!(hash(b"a"), 97);
        assert_eq!(hash(b"ab"), 97u64.wrapping_mul(BASE).wrapping_add(98));
        assert_eq!(Text::of(b"ab"), Text::new(2, hash(b"ab")));
    }
}
