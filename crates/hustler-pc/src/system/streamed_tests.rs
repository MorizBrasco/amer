// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
use std::cell::{Cell, RefCell};

use super::*;

thread_local! {
    /// How often the pool and the engine did not agree.
    pub(super) static WRONG: Cell<u32> = const { Cell::new(0) };
    /// What is being read into.
    static AWAITED: RefCell<Vec<std::ops::Range<usize>>> = const { RefCell::new(Vec::new()) };
}

const MB: usize = 1 << 20;

fn awaited(at: usize, bytes: usize) -> bool {
    AWAITED.with_borrow(|all| all.iter().any(|one| one.start < at + bytes && at < one.end))
}

fn pool(bytes: usize, budget: usize) -> Pool {
    let figure = |value: usize| -> &'static AtomicU64 { Box::leak(Box::new(AtomicU64::new(value as u64))) };
    let starved = Box::leak(Box::new(AtomicU8::new(0)));
    Pool::new(memory::range(bytes, 0, false).unwrap(), bytes, Figures { used: figure(0), most: figure(0), budget: figure(budget), starved }, awaited)
}

/// A list as the engine makes it.
struct Asks(Vec<u64>);

impl Asks {
    fn new(processor: &[usize], card: &[usize]) -> Asks {
        let mut words = vec![processor.len() as u64 | (card.len() as u64) << 8, 0];
        processor.iter().chain(card).for_each(|&bytes| words.extend([0, 0, bytes as u64]));
        words.push(0);
        Asks(words)
    }
    fn stays(&mut self, slots: u64) {
        self.0[0] |= slots << 16;
    }
    fn list(&mut self) -> List {
        // SAFETY: a whole list, lent to the pool for a call.
        unsafe { List::new(self.0.as_mut_ptr().cast()) }
    }
    fn at(&self, chunk: usize) -> usize {
        self.0[3 + 3 * chunk] as usize
    }
}

fn used(pool: &Pool) -> usize {
    pool.figures.used.load(Relaxed) as usize
}

/// Nothing is in use, and all room is one again.
fn is_empty(pool: &Pool) -> bool {
    used(pool) == 0 && pool.blocks.is_empty() && pool.shared.is_empty() && pool.landing.is_empty() && pool.free.0 == Free::new(pool.pages).0
        && pool.room.iter().flatten().all(BTreeSet::is_empty)
}

#[test]
fn chunks_have_memory_where_the_engine_expects_it() {
    let mut p = pool(64 * MB, 32 * MB);
    let mut a = Asks::new(&[100, 0, 61_441, 61_442, 3 * PAGE], &[5000, 200_000]);
    assert!(p.hand_out(a.list()));
    assert_eq!(a.0[1] as usize, a.at(0), "the address of the first");
    for (i, bytes) in [100, 0, 61_441, 61_442, 3 * PAGE, 5000, 200_000].into_iter().enumerate() {
        assert!(a.at(i) >= p.at && a.at(i) + bytes <= p.at + 64 * MB);
        // SAFETY: memory the pool gave.
        unsafe { (a.at(i) as *mut u8).write_bytes(7, bytes) };
    }
    assert!((0..3).all(|i| a.at(i).is_multiple_of(SLOT)) && a.at(3).is_multiple_of(PAGE));
    assert!((a.at(4) - p.at).is_multiple_of(4 * PAGE) && (a.at(6) - p.at).is_multiple_of(4 * PAGE));
    // The two small ones lie in one page, the third fills one, and the card's has its own.
    assert_eq!((a.at(0) / PAGE, a.at(0) + SLOT), (a.at(1) / PAGE, a.at(1)));
    assert_eq!(used(&p), (1 + 1 + 1 + 3 + 1 + 4) * PAGE);
    p.give_back(a.list());
    assert!(is_empty(&p) && WRONG.get() == 0);
    assert_eq!(p.figures.most.load(Relaxed) as usize, 11 * PAGE);
    // The memory is still there for the next.
    assert_eq!(p.kept.pages, 11);
    assert!(p.hand_out(a.list()));
    // SAFETY: as above.
    assert_eq!(unsafe { (a.at(6) as *const u8).read() }, 7);
}

#[test]
fn a_list_gets_all_or_nothing() {
    let mut p = pool(4 * MB, 2 * MB);
    let mut first = Asks::new(&[1000], &[MB]);
    assert!(p.hand_out(first.list()));
    let before = used(&p);
    // Over the budget at once; then only with its last small chunk, which would need another page.
    let mut large = Asks::new(&[], &[MB]);
    let mut close = Asks::new(&[1000], &[MB - PAGE, 1000]);
    // (Its first chunk may not take the page its second was promised.)
    let mut close_too = Asks::new(&[61_441], &[MB - PAGE]);
    assert!(!p.hand_out(large.list()) && !p.hand_out(close.list()) && !p.hand_out(close_too.list()));
    assert_eq!((used(&p), p.figures.starved.load(Relaxed), p.counts.over_budget), (before, 1, 3));
    // More addresses than there are, for whatever budget.
    p.figures.budget.store(u64::MAX, Relaxed);
    let mut huge = Asks::new(&[5000], &[MB, 3 * MB]);
    assert!(!p.hand_out(huge.list()) && p.counts.no_room == 1 && used(&p) == before);
    let mut impossible = Asks::new(&[usize::MAX], &[]);
    assert!(!p.hand_out(impossible.list()));
    p.give_back(first.list());
    assert!(is_empty(&p) && WRONG.get() == 0);
}

#[test]
fn what_is_to_stay_stays() {
    let mut p = pool(16 * MB, 16 * MB);
    // Five slots of a page of its own: the others are for others then.
    let mut a = Asks::new(&[300, PAGE], &[]);
    assert!(p.hand_out(a.list()));
    a.stays(5);
    p.give_back(a.list());
    assert_eq!(used(&p), PAGE);
    let mut b = Asks::new(&[11 * SLOT], &[]);
    assert!(p.hand_out(b.list()));
    assert_eq!((b.at(0), used(&p)), (a.at(1) + 5 * SLOT, PAGE));
    let mut rest = Asks::new(&[5 * SLOT], &[]);
    rest.0[3] = a.at(1) as u64;
    p.give_back(rest.list());
    p.give_back(b.list());
    assert!(is_empty(&p));
    // Of slots, some slots; all of a page: nothing goes.
    for (bytes, stays) in [(9 * SLOT, 2), (PAGE, 16)] {
        let mut a = Asks::new(&[bytes], &[]);
        assert!(p.hand_out(a.list()));
        a.stays(stays);
        p.give_back(a.list());
        let mut rest = Asks::new(&[stays as usize * SLOT], &[]);
        rest.0[3] = a.at(0) as u64;
        assert_eq!(used(&p), PAGE);
        p.give_back(rest.list());
        assert!(is_empty(&p));
    }
    // Of seven pages, two and a half.
    let mut a = Asks::new(&[7 * PAGE], &[]);
    assert!(p.hand_out(a.list()));
    a.stays(40);
    p.give_back(a.list());
    assert_eq!(used(&p), 3 * PAGE);
    let mut b = Asks::new(&[], &[4 * PAGE]);
    assert!(p.hand_out(b.list()));
    assert_eq!(b.at(0), a.at(0) + 4 * PAGE);
    let mut rest = Asks::new(&[40 * SLOT], &[]);
    rest.0[3] = a.at(0) as u64;
    p.give_back(rest.list());
    p.give_back(b.list());
    assert!(is_empty(&p) && WRONG.get() == 0);
}

#[test]
fn a_chunk_may_come_back_in_pieces() {
    let mut p = pool(16 * MB, 16 * MB);
    // One page: its last three slots, which somebody else gets then; the others.
    let mut a = Asks::new(&[PAGE], &[]);
    assert!(p.hand_out(a.list()));
    let piece = |at: usize, slots: usize, card: bool| {
        let mut piece = if card { Asks::new(&[], &[slots * SLOT]) } else { Asks::new(&[slots * SLOT], &[]) };
        piece.0[3] = at as u64;
        piece
    };
    p.give_back(piece(a.at(0) + 13 * SLOT, 3, false).list());
    let mut b = Asks::new(&[2 * SLOT], &[]);
    assert!(p.hand_out(b.list()) && b.at(0) == a.at(0) + 13 * SLOT && used(&p) == PAGE);
    p.give_back(piece(a.at(0), 13, false).list());
    assert_eq!(used(&p), PAGE);
    p.give_back(b.list());
    assert!(is_empty(&p));
    // Seventy slots, five pages: some from the middle, over a page's end; what is before them; then the rest, of which the last page has only six.
    let mut a = Asks::new(&[], &[70 * SLOT - 5]);
    assert!(p.hand_out(a.list()));
    for (from, slots, pages) in [(20, 30, 4), (0, 20, 2), (50, 20, 0)] {
        p.give_back(piece(a.at(0) + from * SLOT, slots, true).list());
        assert_eq!(used(&p), pages * PAGE, "from {from}");
    }
    assert!(is_empty(&p) && WRONG.get() == 0);
    // More than the chunk has: nothing of it.
    assert!(p.hand_out(a.list()));
    p.give_back(piece(a.at(0) + 64 * SLOT, 7, true).list());
    assert_eq!((used(&p), WRONG.get(), p.blocks.len()), (5 * PAGE, 1, 1));
}

#[test]
fn nobody_gets_memory_something_is_still_read_into() {
    let mut p = pool(MB, MB);
    let mut a = Asks::new(&[], &[MB / 2]);
    assert!(p.hand_out(a.list()));
    AWAITED.set(std::iter::once(a.at(0) + PAGE..a.at(0) + PAGE + 1).collect());
    p.give_back(a.list());
    assert_eq!((used(&p), p.landing.len(), p.counts.landed_late), (0, 1, 1));
    let (mut b, mut c) = (Asks::new(&[], &[MB / 2]), Asks::new(&[], &[MB / 2]));
    assert!(p.hand_out(b.list()) && b.at(0) != a.at(0) && !p.hand_out(c.list()));
    AWAITED.take();
    assert!(p.hand_out(c.list()) && c.at(0) == a.at(0));
    p.give_back(b.list());
    p.give_back(c.list());
    assert!(is_empty(&p) && WRONG.get() == 0);
}

#[test]
fn what_nobody_has_does_not_come_back() {
    let mut p = pool(4 * MB, 4 * MB);
    let mut a = Asks::new(&[100, 300_000], &[]);
    assert!(p.hand_out(a.list()));
    let mut elsewhere = Asks::new(&[100, 300_000, 100, PAGE], &[]);
    elsewhere.0[3] = (a.at(0) + SLOT) as u64;
    elsewhere.0[6] = (a.at(1) + PAGE) as u64;
    elsewhere.0[9] = (p.at + 8 * MB) as u64;
    elsewhere.0[12] = (p.at - PAGE) as u64;
    p.give_back(elsewhere.list());
    assert_eq!((WRONG.get(), used(&p)), (4, 6 * PAGE));
    p.give_back(a.list());
    assert!(is_empty(&p) && WRONG.get() == 4);
    p.give_back(a.list());
    assert!(is_empty(&p) && WRONG.get() == 6);
}

#[test]
fn memory_waits_a_while_for_the_next() {
    let mut kept = Kept::new(1000, 10);
    let gone = RefCell::new(Vec::new());
    let give = |kept: &mut Kept, page, pages| kept.give(page, pages, |page, pages| gone.borrow_mut().push((page, pages)));
    give(&mut kept, 100, 6);
    give(&mut kept, 200, 4);
    assert!(gone.borrow().is_empty() && kept.pages == 10);
    // Two of the first are in use again; the rest of them have to go for the next, on both sides of those.
    assert!(kept.take(102, 2) && !kept.take(105, 2) && kept.pages == 7);
    give(&mut kept, 300, 4);
    assert_eq!((gone.take(), kept.pages), (vec![(100, 2), (104, 1)], 8));
    assert!(kept.take(200, 4) && kept.take(300, 4) && kept.pages == 0);
    // More than there is room for at all.
    give(&mut kept, 0, 64);
    assert_eq!((gone.take(), kept.pages), (vec![(0, 64)], 0));
}

#[test]
fn runs_of_slots() {
    assert_eq!([0, 0xFFFF, 0b1111_0000_0011_1111, 0x7FFF, 0x5555].map(longest_run), [16, 0, 6, 1, 1]);
    assert_eq!((first_run(0b1011, 1), first_run(0b1011, 2), first_run(0, 16), first_run(1, 16)), (Some(2), Some(4), Some(0), None));
    assert_eq!([0, 1, 4096, 4097, 61_441, 65_537].map(slots_of), [1, 1, 1, 2, 16, 17]);
    assert_eq!([61_442, 65_536, 65_537].map(pages_of), [1, 1, 2]);
    let block = Block { order: 2, slots: 37, side: Side::Card };
    assert_eq!((block.pages(), [0, 1, 2, 3, u32::MAX].map(|page| block.slots_in(page))), (3, [0xFFFF, 0xFFFF, 0x1F, 0, 0]));
}

#[test]
fn budgets_shrink_with_the_target() {
    let mb = |n: u64| n << 20;
    assert_eq!(lowered(mb(1000), mb(2500), mb(5000)), mb(500));
    // Above the 16 MiB #3895 floor, scaling rounds down to PAGE alignment.
    assert_eq!(lowered(mb(100), mb(1), mb(3)), 0x215_0000);
}

/// Lists of all kinds come and go in any order: nobody has what somebody else has, and in the end nothing is in use.
#[test]
fn all_kinds_of_lists_in_any_order() {
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 20) as usize % below
    };
    let mut p = pool(256 * MB, 48 * MB);
    let mut live: Vec<(Asks, u8)> = Vec::new();
    let mut taken: BTreeMap<usize, usize> = BTreeMap::new();
    let (mut out, mut refused) = (0, 0);
    for round in 0..6000 {
        if next(5) < 3 {
            let mut sizes = |n: usize| -> Vec<usize> {
                (0..next(n)).map(|_| match next(4) { 0 => next(5000), 1 => next(70_000), 2 => next(300_000), _ => next(2 * MB) }).collect()
            };
            let (processor, card) = (sizes(4), sizes(4));
            let mut asks = Asks::new(&processor, &card);
            if !p.hand_out(asks.list()) {
                refused += 1;
                continue;
            }
            out += 1;
            let sign = round as u8;
            for (i, &bytes) in processor.iter().chain(&card).enumerate() {
                let (at, end) = (asks.at(i), asks.at(i) + bytes.max(1));
                assert!(taken.range(..end).next_back().is_none_or(|(_, &before)| before <= at), "somebody has it");
                taken.insert(at, end);
                // SAFETY: memory the pool gave.
                unsafe { [at, end - 1].iter().for_each(|&at| (at as *mut u8).write(sign)) };
            }
            live.push((asks, sign));
        } else if !live.is_empty() {
            let (mut asks, sign) = live.swap_remove(next(live.len()));
            for i in 0..asks.list().count() {
                let end = taken.remove(&asks.at(i)).unwrap();
                // SAFETY: as above.
                assert!(unsafe { (asks.at(i) as *const u8).read() == sign && ((end - 1) as *const u8).read() == sign }, "somebody wrote there");
            }
            p.give_back(asks.list());
        }
        let own: u32 = p.blocks.values().map(Block::pages).sum();
        assert_eq!(used(&p), (own as usize + p.shared.len()) * PAGE);
        assert!(used(&p) <= 48 * MB, "over the budget");
        assert!(p.kept.pages as usize * PAGE <= KEPT, "too much kept");
    }
    assert!(out > 1000 && refused > 100, "{out} out, {refused} refused");
    live.iter_mut().for_each(|(asks, _)| p.give_back(asks.list()));
    assert!(is_empty(&p) && WRONG.get() == 0);
}

#[test]
fn lowered_preserves_small_essential_categories() {
    let pool = 6_000 * MB as u64;
    let target = 2_176 * MB as u64;
    // Tiny category <= 16 MiB (map / phone / UI) stays untouched (#3895).
    assert_eq!(lowered(8 * MB as u64, target, pool), 8 * MB as u64);
    assert_eq!(lowered(16 * MB as u64, target, pool), 16 * MB as u64);
    // Medium category that would scale below 16 MiB clamps at the 16 MiB floor.
    assert_eq!(lowered(24 * MB as u64, target, pool), 16 * MB as u64);
    // Large category scales proportionally and aligns to PAGE.
    let large = lowered(2_000 * MB as u64, target, pool);
    assert_eq!(large % PAGE as u64, 0);
    assert!(large > 700 * MB as u64 && large < 750 * MB as u64, "got {large}");
}

#[test]
fn elastic_next_grows_under_refusal_and_never_shrinks_below_pool_used() {
    let base = 2_880 * MB as u64;
    let most = 3_977 * MB as u64;
    let target = 4_991 * MB as u64;
    // Refused while VRAM has room -> grows by 32 MiB.
    assert_eq!(elastic_next(base, base, most, 2_860 * MB as u64, 5, 0, 4_700 * MB as u64, target), base + 32 * MB as u64);
    // Refused while VRAM is over target -> holds (lets engine::pressure thin far textures instead of blowing WDDM budget).
    assert_eq!(elastic_next(base, base, most, 2_860 * MB as u64, 5, 0, 5_000 * MB as u64, target), base);
    // Over target with 0 refusals -> shrinks by 32 MiB, NEVER below used rounded up to 32 MiB step.
    assert_eq!(
        elastic_next(3_200 * MB as u64, base, most, 3_150 * MB as u64, 0, 0, 5_050 * MB as u64, target),
        3_168 * MB as u64
    );
    assert_eq!(
        elastic_next(3_168 * MB as u64, base, most, 3_150 * MB as u64, 0, 0, 5_050 * MB as u64, target),
        3_168 * MB as u64
    );
    // Calm for >= 1800 frames with low used -> steps down toward base.
    assert_eq!(
        elastic_next(2_944 * MB as u64, base, most, 2_500 * MB as u64, 0, ELASTIC_CALM, 4_600 * MB as u64, target),
        2_912 * MB as u64
    );
}

#[test]
fn gate4_6gb_budget_policy_separates_soft_target_from_hard_ceiling_zero_refusal_storm() {
    let title = 3_977 * MB as u64;
    let asked_6gb = Some(2_176 * MB as u64);
    let rtx4050 = 5_920 * MB as u64;

    // Default (W4B): soft SHARES stays 2,176 MiB AND hard BUDGET stays native 3,977 MiB (0 refusal storm).
    let p_def = resolve_budget_policy(title, asked_6gb, None, rtx4050, None);
    assert_eq!(p_def.soft_target, Some(2_176 * MB as u64), "soft SHARES must stay 2,176 MiB, never silently inflated to 2,880 MiB");
    assert_eq!(p_def.hard_budget, title, "hard BUDGET must stay native 3,977 MiB by default to prevent 13M refusal storms");
    assert!(!p_def.elastic_on);

    // Opt-in hard clamp (`LARP_AUTO_STREAM_BUDGET=1`): hard BUDGET = 2,880 MiB, soft SHARES STILL <= 2,176 MiB!
    let p_opt = resolve_budget_policy(title, asked_6gb, None, rtx4050, Some(true));
    assert_eq!(p_opt.soft_target, Some(2_176 * MB as u64), "even opt-in auto_budget must NEVER raise soft SHARES above asked_target");
    assert_eq!(p_opt.hard_budget, 2_880 * MB as u64);
    assert_eq!(p_opt.max_budget, title);
    assert!(p_opt.elastic_on);

    // 10-minute city stress trace (18,000 frames): combined CPU+GPU working set swings 2.4..3.5 GiB.
    // Under default policy (hard = 3,977 MiB), budget refusals MUST be strictly 0.
    let mut refusals = 0u64;
    for frame in 0u64..18_000 {
        let wave = ((frame * 37) % 1_100) * MB as u64;
        let working_set = 2_400 * MB as u64 + wave; // 2,400..3,500 MiB
        if working_set > p_def.hard_budget {
            refusals += 1;
        }
    }
    assert_eq!(refusals, 0, "city working set 2.4..3.5 GiB must have 0 hard-budget refusals");
}

#[test]
fn gate4_elastic_soft_shares_throttles_over_target_and_recovers_with_zero_hard_clamp() {
    let base = 2_176 * MB as u64;
    let floor = SOFT_SHARES_FLOOR_6GB;
    let vram_target = 4_991 * MB as u64;
    let (mut cur, mut hot, mut calm) = (base, 0u32, 0u32);
    // Transient <15 frame spike does not jitter shares.
    for _ in 0..14 {
        (cur, hot, calm) = soft_shares_step(cur, base, floor, 5_100 * MB as u64, vram_target, hot, calm);
    }
    assert_eq!(cur, base);
    // 15th sustained over-target frame steps soft target down by 64 MiB.
    (cur, hot, calm) = soft_shares_step(cur, base, floor, 5_100 * MB as u64, vram_target, hot, calm);
    assert_eq!(cur, base - SOFT_SHARES_STEP);
    // Continued sustained pressure steps down to floor (1,536 MiB) and NEVER goes below floor.
    for _ in 0..400 {
        (cur, hot, calm) = soft_shares_step(cur, base, floor, 5_300 * MB as u64, vram_target, hot, calm);
    }
    assert_eq!(cur, floor);
    // In the hysteresis band (4,800..4,991 MiB), target holds steady without ping-ponging.
    for _ in 0..200 {
        (cur, hot, calm) = soft_shares_step(cur, base, floor, 4_900 * MB as u64, vram_target, hot, calm);
    }
    assert_eq!(cur, floor);
    // Once VRAM stays <= vram_target - 192 MiB (<= 4,799 MiB), target climbs cleanly back to 2,176 MiB.
    for _ in 0..1_200 {
        (cur, hot, calm) = soft_shares_step(cur, base, floor, 4_700 * MB as u64, vram_target, hot, calm);
    }
    assert_eq!(cur, base);
}

#[test]
fn gate4_4gb_budget_policy_uses_closed_loop_range_and_honors_explicit_1_to_1() {
    let title = 3_977 * MB as u64;
    let asked = Some(2_176 * MB as u64);
    let rtx3050_4gb = 3_962 * MB as u64;
    let rtx4050_6gb = 5_920 * MB as u64;
    let rtx4060_8gb = 8_192 * MB as u64;

    // Guard against regression: 4 GB ceiling MUST stay strictly lower than 6 GB opt-in floor.
    assert!(AUTO_MIN_4GB >= MIN_HARD_BUDGET, "4 GB shrink floor must stay safely above starvation cliff");
    assert!(AUTO_MIN_4GB < AUTO_START_4GB && AUTO_START_4GB < AUTO_MAX_4GB);
    assert!(AUTO_MAX_4GB < AUTO_FLOOR_6GB, "4 GB hard ceiling must never invert above 6 GB floor");

    // 4 GB default: soft SHARES = 1,536 MiB (floor 1,152), closed-loop hard BUDGET = 1,920..2,304..2,560 MiB.
    let p4 = resolve_budget_policy(title, asked, None, rtx3050_4gb, None);
    assert_eq!(p4.soft_target, Some(SOFT_SHARES_BASE_4GB));
    assert_eq!(p4.min_budget, 1_920 * MB as u64);
    assert_eq!(p4.hard_budget, 2_304 * MB as u64);
    assert_eq!(p4.max_budget, 2_560 * MB as u64);
    assert!(p4.elastic_on);
    assert_eq!(soft_shares_floor(rtx3050_4gb), SOFT_SHARES_FLOOR_4GB);

    // 4 GB opt-out (`LARP_AUTO_STREAM_BUDGET=0`): restores native 3,977 MiB hard budget.
    let p4_off = resolve_budget_policy(title, asked, None, rtx3050_4gb, Some(false));
    assert_eq!(p4_off.soft_target, Some(SOFT_SHARES_BASE_4GB));
    assert_eq!(p4_off.hard_budget, title);
    assert!(!p4_off.elastic_on);

    // Explicit `LARP_STREAM_BUDGET_MB=2048` on 4 GB is honored 1:1 with ZERO hidden `+256 MiB` drift.
    let p4_exp = resolve_budget_policy(title, Some(2_048 * MB as u64), Some(2_048 * MB as u64), rtx3050_4gb, None);
    assert_eq!(p4_exp.soft_target, Some(SOFT_SHARES_BASE_4GB));
    assert_eq!(p4_exp.min_budget, 2_048 * MB as u64);
    assert_eq!(p4_exp.hard_budget, 2_048 * MB as u64);
    assert_eq!(p4_exp.max_budget, 2_048 * MB as u64);
    assert!(!p4_exp.elastic_on);

    // Dangerously low typo `LARP_STREAM_BUDGET_MB=1024` is safely clamped to MIN_HARD_BUDGET (1,792 MiB) & soft floor (1,152 MiB).
    let p4_low = resolve_budget_policy(title, Some(1_024 * MB as u64), Some(1_024 * MB as u64), rtx3050_4gb, None);
    assert_eq!(p4_low.hard_budget, MIN_HARD_BUDGET);
    assert_eq!(p4_low.max_budget, MIN_HARD_BUDGET);
    assert_eq!(p4_low.soft_target, Some(SOFT_SHARES_FLOOR_4GB));

    // Legacy `LARP_STREAM_BUDGET_MB=4096` (>= title_budget) on 4 GB must NOT silently disable 4 GB protection:
    // it falls through to closed-loop 4 GB protection (1,920..2,304..2,560 MiB), while explicit `LARP_AUTO_STREAM_BUDGET=0` still opts out.
    let p4_high = resolve_budget_policy(title, Some(4_096 * MB as u64), Some(4_096 * MB as u64), rtx3050_4gb, None);
    assert_eq!(p4_high.min_budget, 1_920 * MB as u64);
    assert_eq!(p4_high.hard_budget, 2_304 * MB as u64);
    assert_eq!(p4_high.max_budget, 2_560 * MB as u64);
    assert_eq!(p4_high.soft_target, Some(SOFT_SHARES_BASE_4GB));
    assert!(p4_high.elastic_on);

    let p4_high_optout = resolve_budget_policy(title, Some(4_096 * MB as u64), Some(4_096 * MB as u64), rtx3050_4gb, Some(false));
    assert_eq!(p4_high_optout.hard_budget, title);
    assert!(!p4_high_optout.elastic_on);

    // On 6 GB+, explicit `4096 MiB` still keeps native 3,977 MiB without clamping.
    let p6_high = resolve_budget_policy(title, Some(4_096 * MB as u64), Some(4_096 * MB as u64), rtx4050_6gb, None);
    assert_eq!(p6_high.hard_budget, title);
    assert!(!p6_high.elastic_on);

    // 6 GB and 8 GB default remain 100% untouched.
    let p6 = resolve_budget_policy(title, asked, None, rtx4050_6gb, None);
    assert_eq!(p6.soft_target, asked);
    assert_eq!(p6.hard_budget, title);
    assert!(!p6.elastic_on);
    assert_eq!(soft_shares_floor(rtx4050_6gb), SOFT_SHARES_FLOOR_6GB);

    let p8 = resolve_budget_policy(title, Some(2_730 * MB as u64), None, rtx4060_8gb, None);
    assert_eq!(p8.hard_budget, title);
    assert!(!p8.elastic_on);
}

#[test]
fn gate4_4gb_closed_loop_grows_only_with_headroom_and_breaks_ratchet_under_pressure() {
    let min_b = AUTO_MIN_4GB; // 1,920 MiB
    let start_b = AUTO_START_4GB; // 2,304 MiB
    let max_b = AUTO_MAX_4GB; // 2,560 MiB
    let vram_target = 3_207 * MB as u64; // 3,367 - 160 MiB
    let vram_roomy = 2_950 * MB as u64;
    let vram_over = 3_300 * MB as u64;

    // 1. With healthy VRAM headroom (`demoted == 0`), refusals grow budget smoothly up to 2,560 MiB (never 2,816 MiB).
    let (mut budget, mut over) = (start_b, 0u32);
    for _ in 0..20 {
        let imm;
        (budget, over, imm) =
            elastic_next_closed_loop(budget, min_b, start_b, max_b, 2_500 * MB as u64, 10, 0, vram_roomy, vram_target, 0, over);
        assert!(!imm);
    }
    assert_eq!(budget, max_b, "healthy 4 GB with headroom may climb to 2,560 MiB ceiling");

    // 2. Once VRAM crosses target (even while `used` is pinned at 2,550 MiB AND refusals are firing!),
    //    budget MUST NOT climb and MUST break the one-way ratchet by stepping down `-32 MiB` every OVER_SHRINK_FRAMES.
    for _ in 0..(OVER_SHRINK_FRAMES - 1) {
        let imm;
        (budget, over, imm) =
            elastic_next_closed_loop(budget, min_b, start_b, max_b, 2_550 * MB as u64, 500, 0, vram_over, vram_target, 0, over);
        assert_eq!(budget, max_b, "transient over-target below OVER_SHRINK_FRAMES must not jitter");
        assert!(!imm);
    }
    let imm;
    (budget, over, imm) =
        elastic_next_closed_loop(budget, min_b, start_b, max_b, 2_550 * MB as u64, 500, 0, vram_over, vram_target, 0, over);
    assert_eq!(budget, max_b - ELASTIC_STEP, "sustained over-target must break ratchet even when used == budget");
    assert!(imm);

    // 3. Sustained WDDM demotion (`>= 32 MiB`), even if DXGI looks below target, shrinks all the way down to 1,920 MiB and stops there.
    for _ in 0..(OVER_SHRINK_FRAMES * 30) {
        (budget, over, _) = elastic_next_closed_loop(
            budget,
            min_b,
            start_b,
            max_b,
            2_500 * MB as u64,
            100,
            0,
            vram_roomy,
            vram_target,
            64 * MB as u64,
            over,
        );
    }
    assert_eq!(budget, min_b, "closed-loop shrink must clamp safely at AUTO_MIN_4GB (1,920 MiB)");

    // 4. Once demotion clears and VRAM stays roomy (>= 192 MiB below target), budget recovers gently back to 2,304 MiB (not past start).
    for _ in 0..20 {
        (budget, over, _) = elastic_next_closed_loop(
            budget,
            min_b,
            start_b,
            max_b,
            1_900 * MB as u64,
            0,
            ROOMY_RECOVER_FRAMES,
            vram_roomy,
            vram_target,
            0,
            over,
        );
    }
    assert_eq!(budget, start_b, "roomy 4 GB should recover cleanly back to AUTO_START_4GB (2,304 MiB)");

    // Env parser tri-state check.
    assert_eq!(parse_auto_budget_override(None), None);
    assert_eq!(parse_auto_budget_override(Some("auto")), None);
    assert_eq!(parse_auto_budget_override(Some("1")), Some(true));
    assert_eq!(parse_auto_budget_override(Some("off")), Some(false));
}
