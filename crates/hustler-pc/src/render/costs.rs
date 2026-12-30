//! What is left to compile before play, by what it took so far on this PC.
//!
//! [`Pipelines::work`](super::pipelines::Pipelines::work) says beforehand what a pipeline costs, from one PC. How pipelines compare is not the same
//! everywhere: where neither the driver nor Windows keeps anything (Windows set up for developers), one whose programs were just compiled takes as long
//! as the first with them, not 3 ms, and a start that was "99 % done" had eight minutes to go. So those that are left are counted by what others
//! of their kind took here: of the same sort ([`Kind`]) and about as large. For that to be known early, some of each go first ([`some_first`]).
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// Whether the driver has just had the programs, and whether the first half is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Kind {
    pub again: bool,
    pub rest: bool,
}

/// Sizes that are told apart: each twice the one before.
const SIZES: usize = 16;
const KINDS: usize = 4;
/// So many of a group have to be done before it speaks for itself.
const ENOUGH: u32 = 4;
/// So many of each group go first, when there is more to do than [`MANY`].
const FIRST: usize = 8;
const MANY: usize = 4000;

/// One to compile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Turn {
    /// Its place in the list of all.
    pub i: usize,
    /// What it is expected to cost, in milliseconds of a thread.
    pub work: u32,
    pub kind: Kind,
    /// What all of it would cost, were its programs new.
    pub whole: u32,
}

impl Turn {
    fn group(&self) -> usize {
        let size = (u32::BITS - self.whole.leading_zeros()) as usize;
        (usize::from(self.kind.again) * 2 + usize::from(self.kind.rest)) * SIZES + size.min(SIZES - 1)
    }
}

#[derive(Default)]
struct Group {
    all: u32,
    /// What all of them are expected to cost together.
    work: u64,
    /// And what they would, were their programs new: a group is done the largest first, so what is left of it is smaller than what was done.
    whole: u64,
    done: AtomicU32,
    whole_done: AtomicU64,
    /// Microseconds.
    took: AtomicU64,
}

pub(super) struct Costs(Vec<Group>);

impl Costs {
    pub(super) fn of(turn: &[Turn]) -> Costs {
        let mut groups: Vec<Group> = (0..KINDS * SIZES).map(|_| Group::default()).collect();
        for t in turn {
            let g = &mut groups[t.group()];
            g.all += 1;
            g.work += u64::from(t.work);
            g.whole += u64::from(t.whole.max(1));
        }
        Costs(groups)
    }

    pub(super) fn done(&self, t: &Turn, took: Duration) {
        let g = &self.0[t.group()];
        g.took.fetch_add(took.as_micros() as u64, Relaxed);
        g.whole_done.fetch_add(t.whole.max(1).into(), Relaxed);
        g.done.fetch_add(1, Relaxed);
    }

    /// Milliseconds of threads: what it took so far, and what the rest will.
    pub(super) fn far(&self) -> (u32, u32) {
        // How this PC does against what was expected, of some groups together.
        let against = |groups: &[Group]| {
            let (mut expected, mut took) = (0.0, 0.0);
            for g in groups.iter().filter(|g| g.all > 0) {
                expected += g.work as f64 / f64::from(g.all) * f64::from(g.done.load(Relaxed));
                took += g.took.load(Relaxed) as f64 / 1000.0;
            }
            (expected > 0.0).then_some(took / expected)
        };
        let whole = against(&self.0).unwrap_or(1.0);
        let (mut so_far, mut left) = (0.0, 0.0);
        for kind in self.0.chunks(SIZES) {
            let of_kind = against(kind).unwrap_or(whole);
            for g in kind.iter().filter(|g| g.all > 0) {
                let (done, took) = (g.done.load(Relaxed), g.took.load(Relaxed) as f64 / 1000.0);
                so_far += took;
                left += if done >= ENOUGH {
                    let whole = g.whole_done.load(Relaxed);
                    g.whole.saturating_sub(whole) as f64 * took / whole as f64
                } else {
                    f64::from(g.all.saturating_sub(done)) * g.work as f64 / f64::from(g.all) * of_kind
                };
            }
        }
        (so_far as u32, left.ceil() as u32)
    }
}

/// `turn` with some of each group in front, spread over it; behind them the others as they were. `programs`: what the driver has to have had for the
/// next one with the same to be one "again" (those go behind the first ones with them, which are taken to the front, too).
pub(super) fn some_first<P: Hash + Eq>(turn: Vec<Turn>, programs: &dyn Fn(usize) -> P) -> Vec<Turn> {
    if turn.len() < MANY {
        return turn;
    }
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    turn.iter().enumerate().for_each(|(at, t)| groups.entry(t.group()).or_default().push(at));
    let picked = groups.values().flat_map(|g| (0..FIRST.min(g.len())).map(move |n| g[n * g.len() / FIRST.min(g.len())]));
    let (again, new): (Vec<usize>, Vec<usize>) = picked.partition(|&at| turn[at].kind.again);
    let firsts: HashMap<P, usize> = turn.iter().enumerate().filter(|(_, t)| !t.kind.again).map(|(at, t)| (programs(t.i), at)).collect();
    // First those that others need, then the other new ones, so that nobody compiles the same twice at once.
    let needed: Vec<usize> = again.iter().filter_map(|&at| firsts.get(&programs(turn[at].i)).copied()).collect();
    let in_order = |mut some: Vec<usize>| {
        some.sort_unstable();
        some
    };
    let mut taken = HashSet::new();
    let mut order: Vec<usize> = [needed, new, again].into_iter().flat_map(in_order).filter(|&at| taken.insert(at)).collect();
    order.extend((0..turn.len()).filter(|at| !taken.contains(at)));
    order.into_iter().map(|at| turn[at]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A first start as on a real PC: 12,000 programs' pairs of all sizes, the large ones first, and behind them 28,000 pipelines with the same.
    fn first_start() -> Vec<Turn> {
        let whole = |pair: usize| 20 + (60_000 / (pair + 20)) as u32;
        let new = (0..12_000).map(|p| Turn { i: p, work: whole(p), kind: Kind { again: false, rest: false }, whole: whole(p) });
        let again = (0..28_000).map(|n| Turn { i: 12_000 + n, work: 3, kind: Kind { again: true, rest: false }, whole: whole(n * 7 % 12_000) });
        new.chain(again).collect()
    }

    fn pair(i: usize) -> usize {
        if i < 12_000 { i } else { (i - 12_000) * 7 % 12_000 }
    }

    /// What is said to be left and what is, as parts of the whole time that `takes` milliseconds each need: after a twentieth of it, a tenth later,
    /// and so on.
    fn left(turn: &[Turn], said: &dyn Fn(&Costs, usize) -> f64, takes: &dyn Fn(&Turn) -> f64) -> Vec<(f64, f64)> {
        let costs = Costs::of(turn);
        let all: f64 = turn.iter().map(takes).sum();
        let (mut so_far, mut left) = (0.0, Vec::new());
        for (n, t) in turn.iter().enumerate() {
            if so_far >= all * (left.len() as f64 + 0.5) / 10.0 && left.len() < 10 {
                left.push((said(&costs, n) / all, 1.0 - so_far / all));
            }
            costs.done(t, Duration::from_secs_f64(takes(t) / 1000.0));
            so_far += takes(t);
        }
        left
    }

    #[test]
    fn what_is_left_is_within_a_tenth_from_early_on() {
        let said = |c: &Costs, _: usize| f64::from(c.far().1);
        // Some are quicker and some slower than others of their size.
        let uneven = |t: &Turn| 0.6 + (t.i * 37 % 100) as f64 / 125.0;
        let slow = |t: &Turn| (15.0 + f64::from(t.whole) * 1.7) * uneven(t);
        // Where the driver knows its programs again, and where nobody keeps anything.
        let knows = |t: &Turn| if t.kind.again { 2.0 * uneven(t) } else { slow(t) };
        let turn = some_first(first_start(), &pair);
        for (name, takes) in [("knows", &knows as &dyn Fn(&Turn) -> f64), ("forgets", &slow)] {
            let left = left(&turn, &said, takes);
            // (Of the last bit a hundredth of the whole is near enough: seconds.)
            assert!(left.len() == 10 && left.iter().all(|(said, is)| (said - is).abs() <= (is / 10.0).max(0.01)), "{name}: {left:.3?}");
        }
        // A mistake this has to show: what was expected beforehand, in the order there was.
        let turn = first_start();
        let expected = |_: &Costs, n: usize| turn[n..].iter().map(|t| f64::from(t.work)).sum::<f64>();
        let before = left(&turn, &expected, &slow);
        assert!(before.iter().skip(5).all(|(said, is)| *said < is / 2.0), "{before:.3?}");
    }

    #[test]
    fn some_of_each_go_first_and_none_is_lost() {
        let was = first_start();
        let turn = some_first(was.clone(), &pair);
        let mut sorted: Vec<usize> = turn.iter().map(|t| t.i).collect();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..was.len()).collect::<Vec<_>>());
        // Nobody is "again" before the first one with its programs, and there are others between them.
        let at: HashMap<usize, usize> = turn.iter().enumerate().map(|(at, t)| (t.i, at)).collect();
        assert!(turn.iter().filter(|t| t.kind.again).all(|t| at[&t.i] > at[&pair(t.i)]));
        let front = turn.iter().rposition(|t| t.kind.again && at[&t.i] < 1000).unwrap();
        assert!((20..400).contains(&front), "{front}");
        // The others stay in their order: the largest first.
        assert!(turn[front + 1..].iter().map(|t| t.i).is_sorted());
        // With little to do nothing changes.
        assert_eq!(some_first(was[..MANY - 1].to_vec(), &pair), was[..MANY - 1]);
    }

    #[test]
    fn it_ends_at_nothing_left() {
        let turn = first_start();
        let costs = Costs::of(&turn);
        let expected: u32 = turn.iter().map(|t| t.work).sum();
        let (done, left) = costs.far();
        assert!(done == 0 && left.abs_diff(expected) <= 64, "nobody knows better yet: {left} of {expected}");
        turn.iter().for_each(|t| costs.done(t, Duration::from_millis(2)));
        assert_eq!(costs.far(), (2 * turn.len() as u32, 0));
        assert_eq!(Costs::of(&[]).far(), (0, 0));
    }
}
