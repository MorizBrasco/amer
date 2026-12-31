// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Clancy / Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Which of the files' textures the card reads most for the memory they take, and which change places when some have to lie beside it.
//!
//! A picture is read for the pixels it covers, however large it is. So of two that are equally near, the larger one costs less over the bus for
//! each MiB it makes room for; and what is farther away covers less, and is hidden more often.
use std::cmp::Reverse;

/// The coldest there is: nobody has it.
pub(super) const NOBODYS: u32 = 15;
/// Up to here a texture is hot: it should not lie beside the card.
pub(super) const HOT: u32 = 2;
/// From here on it goes beside a full card without a look at the room there is left on it.
pub(super) const AWAY: u32 = 4;
/// One beside the card takes the place of one on it that is so much colder. (With less than this between them nothing moves: zero ping-pong.)
pub(super) const APART: u32 = 2;

/// How a texture came to be wanted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Wanted {
    /// The engine streams it, from this level of the file's on.
    From(u32),
    /// It came whole with a resource, near or far: nobody knows.
    Whole,
}

/// How cold a texture is whose finest level has so many bytes, 0 for the hottest: two for each level the engine leaves out, one for each time
/// it is four times as large as 64 KiB.
pub(super) fn cold(wanted: Wanted, finest: u64) -> u32 {
    let out = match wanted {
        Wanted::From(level) => 2 * level.min(3),
        Wanted::Whole => 1,
    };
    out + ((finest >> 16).max(1).ilog2() / 2).min(4)
}

/// About how much the card reads of so many bytes that are so cold: the same for a small one as for a large one that is as near.
pub(super) fn reads(cold: u32, bytes: u64) -> u64 {
    (bytes << 8) >> (2 * cold)
}

/// Which textures change places, as (how cold, bytes, which): those `beside` the card that come back to it, and those `on` it that leave.
///
/// The hottest comes first, the smallest of those that are equally hot; the coldest leaves first, the largest of those. `free`: bytes on the card that
/// nobody has. What finds no room there waits: colder ones leave for it now, and it comes the next time. No more than `most` textures and bytes either way.
pub(super) fn exchange<T>(mut beside: Vec<(u32, u64, T)>, mut on: Vec<(u32, u64, T)>, mut free: u64, most: (usize, u64)) -> [Vec<T>; 2] {
    beside.retain(|t| t.0 < AWAY);
    beside.sort_by_key(|t| (t.0, t.1));
    on.sort_by_key(|t| (Reverse(t.0), Reverse(t.1)));
    let mut on = on.into_iter().peekable();
    let (mut back, mut leave) = (Vec::new(), Vec::new());
    let (mut came, mut left, mut wanted) = (0, 0, 0);
    for (cold, bytes, t) in beside {
        if bytes <= free {
            if back.len() == most.0 || came + bytes > most.1 {
                break;
            }
            (free, came) = (free - bytes, came + bytes);
            back.push(t);
            continue;
        }
        wanted += bytes;
        while left < wanted
            && leave.len() < most.0
            && let Some((_, its, t)) = on.next_if(|o| o.0 >= cold + APART && left + o.1 <= most.1)
        {
            left += its;
            leave.push(t);
        }
        if left < wanted {
            break;
        }
    }
    [back, leave]
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1 << 10;
    const MIB: u64 = 1 << 20;

    #[test]
    fn what_is_near_and_small_is_hottest() {
        use Wanted::{From, Whole};
        assert_eq!([16 * KIB, 64 * KIB, 256 * KIB, MIB, 4 * MIB, 16 * MIB, 1 << 30].map(|b| cold(From(0), b)), [0, 0, 1, 2, 3, 4, 4]);
        assert_eq!([(0, 4 * MIB), (1, MIB), (2, 256 * KIB), (3, 64 * KIB), (9, 16 * KIB)].map(|(level, b)| cold(From(level), b)), [3, 4, 5, 6, 6]);
        assert!(cold(From(0), MIB) < cold(Whole, MIB) && cold(Whole, MIB) < cold(From(1), MIB));
        assert!((0..9).all(|l| cold(From(l), u64::MAX) < NOBODYS));
        const { assert!(HOT < AWAY && APART > 0) };
    }

    #[test]
    fn a_large_picture_is_read_as_much_as_a_small_one() {
        let near = |b: u64| reads(cold(Wanted::From(0), b), b);
        assert_eq!(near(64 * KIB), near(4 * MIB));
        assert!(reads(cold(Wanted::From(1), MIB), MIB) < near(MIB));
        assert!(reads(NOBODYS, 4 * MIB) <= 1);
    }

    #[test]
    fn the_hottest_come_back_and_the_coldest_leave_for_them() {
        let most = (8, 16 * MIB);
        let beside = vec![(1, 3 * MIB, "b"), (0, MIB, "a"), (1, 2 * MIB, "c"), (AWAY, MIB, "far")];
        let on = vec![(3, MIB, "z"), (5, MIB, "x"), (5, 4 * MIB, "y"), (2, 9 * MIB, "near")];
        assert_eq!(exchange(beside.clone(), on.clone(), MIB, most), [vec!["a"], vec!["y", "x"]]);
        assert_eq!(exchange(beside.clone(), on.clone(), 6 * MIB, most), [vec!["a", "c", "b"], vec![]]);
        assert_eq!(exchange(beside.clone(), on.clone(), 6 * MIB, (2, 16 * MIB)), [vec!["a", "c"], vec![]]);
        assert_eq!(exchange(beside.clone(), on.clone(), 6 * MIB, (8, 2 * MIB))[0], ["a"]);
        assert_eq!(exchange(beside, on, 0, (1, 16 * MIB)), [vec![], vec!["y"]]);
    }

    #[test]
    fn what_is_about_as_cold_stays_where_it_is() {
        let most = (8, 16 * MIB);
        assert_eq!(exchange(vec![(2, MIB, 1)], vec![(3, MIB, 2), (2, MIB, 3), (0, MIB, 4)], 0, most), [vec![], vec![]]);
        for hot in 0..=NOBODYS {
            for other in 0..=NOBODYS {
                let changes = |beside, on| !exchange(vec![(beside, MIB, ())], vec![(on, MIB, ())], 0, most)[1].is_empty();
                assert!(!(changes(hot, other) && changes(other, hot)), "{hot} and {other}");
            }
        }
    }

    #[test]
    fn places_change_until_nothing_colder_is_left_and_then_no_more() {
        let mut beside: Vec<(u32, u64, u32)> = (0..30).map(|n| (n % 3, MIB, n)).collect();
        let mut on: Vec<(u32, u64, u32)> = (30..60).map(|n| (3 + n % 3, MIB, n)).collect();
        let (mut free, mut moves) = (0, 0);
        for turn in 0..100 {
            let [back, leave] = exchange(beside.clone(), on.clone(), free, (4, 4 * MIB));
            if turn > 60 {
                assert!(back.is_empty() && leave.is_empty(), "turn {turn}");
            }
            moves += back.len() + leave.len();
            free = free + leave.len() as u64 * MIB - back.len() as u64 * MIB;
            let (came, stay): (Vec<_>, Vec<_>) = beside.into_iter().partition(|t| back.contains(&t.2));
            let (went, here): (Vec<_>, Vec<_>) = on.into_iter().partition(|t| leave.contains(&t.2));
            beside = stay.into_iter().chain(went).collect();
            on = here.into_iter().chain(came).collect();
        }
        assert!(moves <= 60, "{moves}: nobody moves twice");
        let hottest_beside = beside.iter().map(|t| t.0).min().expect("some");
        let coldest_on = on.iter().map(|t| t.0).max().expect("some");
        assert!(coldest_on < hottest_beside + APART, "{coldest_on} on the card, {hottest_beside} beside it");
    }
}
