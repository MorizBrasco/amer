//! When a tick of the game may begin, so that what the player does is read as late as it can be and the card still never runs dry.
//!
//! NVIDIA's own sleep lets a frame's first lists arrive as the card gets through with the frame before. But this engine's lists come over some ten
//! milliseconds, and the card is faster with the first of them than the processor is with the last: it stood for a sixth of each frame in the city. Here
//! the frame begins sooner by a lead ([`Lead::lead`]) that is as long as it takes for the card to have its next lists always, but no longer than a frame may
//! take until the card is through with it ([`LIMIT`]).
//!
//! How early the lists were is known from the batches of lists on the graphics queue: when one was given to it, and when the one before was done.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The lead goes to where a frame's lists are there this much before the card wants them (milliseconds), and so many times what that varies by; by this
/// part of what is missing with each frame, and never farther than so much.
const EARLY: f64 = 0.3;
const SPREADS: f64 = 1.25;
const STEP: f64 = 0.15;
const FARTHEST: f64 = 100.0;
/// A frame may take so many times what lies between two of them, on average, from its tick's beginning until the card is through with it: the card stands
/// rather than that what the player does is seen later still. With the driver's sleep it was 1.6 to 1.8 times, more where the processor has more to do;
/// a fixed time was too short there, and too long elsewhere.
const LIMIT: f64 = 1.75;
/// The lead gives way to that slowly, by this part of what is too much on average: one long frame is no reason for the next ones to begin late.
const GIVES: f64 = 0.01;
/// When the card will be through with a frame is reckoned from those before it, and put right by this part of what it was wrong by. Whole, one long frame
/// came back as a late tick and as another long frame three frames on, again and again.
const PUT_RIGHT: f64 = 0.25;
/// Ticks begin as far apart as the card works on a frame on average, and a tick is moved from there by this part of what it would have to be: without that
/// they came 24 to 32 milliseconds apart where the driver's sleep has them come 28, and every long gap between two was a long frame.
const PULL: f64 = 0.25;
/// So many frames' time too late is a pause. (One frame's was too little: a late tick alone makes that much, and it began anew.)
const PAUSE: f64 = 4.0;
/// The thread that draws was still at the frame before if one that is built waits longer for it, in milliseconds.
const AT_ONCE: f64 = 0.2;
/// No tick waits longer than this, whatever was expected.
const MOST: Duration = Duration::from_millis(60);
/// Slept in pieces of this, for what is known of the card changes meanwhile.
const PIECE: Duration = Duration::from_millis(2);
/// What is left of a wait that is not worth sleeping for.
const NEAR: Duration = Duration::from_micros(300);

struct Batch {
    n: u64,
    sent: Instant,
    /// The last one of a frame: its number.
    ends: Option<u64>,
}

/// Times in milliseconds.
struct Lead {
    batches: VecDeque<Batch>,
    /// When the card was through with the last batch, and what it worked and stood since the last frame's end.
    done: Option<Instant>,
    worked: f64,
    stood: f64,
    /// When the first lists of the frame the card works on were given to it, and how long after its tick's beginning that is on average.
    first: Option<Instant>,
    ready: f64,
    /// How long a frame takes from its tick's beginning until the card is through with it, on average.
    took: f64,
    /// What lies between two frames on the card, on average.
    each: f64,
    /// The last frame the card is through with, and when it was, as reckoned ([`PUT_RIGHT`]).
    last: Option<(u64, Instant)>,
    /// How long the card works on a frame, on average.
    work: f64,
    /// How long before the card is through with one frame the next one's tick begins.
    lead: f64,
    /// By how much this frame's lists were there before the card wanted them, at the least (below nought: it stood); that on average, and how far it is
    /// from that on average.
    early: f64,
    usual: f64,
    spread: f64,
    /// The frames on their way.
    frames: VecDeque<Frame>,
    /// When the thread that draws was through with the last one.
    ended: Option<Instant>,
}

struct Frame {
    n: u64,
    began: Instant,
    built: Option<Instant>,
    /// How long it lay there built while the thread that draws was still at the one before.
    waited: f64,
}

impl Frame {
    /// How much later it could have begun and been as soon on the screen, if its lists were `early` before the card wanted them (milliseconds): what it
    /// waited for the thread that draws comes on top, and where that is the slowest of all the card stands whatever a tick does.
    fn spare(&self, early: f64) -> f64 {
        if self.waited > AT_ONCE { self.waited + early.max(0.0) } else { early }
    }
}

static LEAD: Mutex<Lead> = Mutex::new(Lead::new(8.0));

/// Since the last line: frames, and in microseconds what the card worked and stood in them, how long ticks waited, the leads, and how long a frame took
/// from its tick's beginning until the card is through with it.
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn lead() -> MutexGuard<'static, Lead> {
    LEAD.lock().unwrap_or_else(PoisonError::into_inner)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// The lead would grow by `step` for the card to have its lists always. It does only as far as frames take less than they may (`room`, below nought: they
/// take longer), but is not made shorter than what the driver's own sleep has too: that the first lists are there as the card is through with the frame
/// before (`least` from the lead as it is).
fn limited(step: f64, room: f64, least: f64) -> f64 {
    step.min(GIVES * room.max(least.min(0.0)))
}

/// When the card was through with a frame, that it was at `now` and with the one before at `before`; a pause ([`PAUSE`]) is not put right in steps.
fn reckoned(before: Instant, now: Instant, work: f64) -> Instant {
    let off = ms(now.saturating_duration_since(before)) - work;
    if off >= PAUSE * work { now } else { before + Duration::from_secs_f64((work + off * PUT_RIGHT) / 1000.0) }
}

/// A tick should wait `left` for the card and `even` for the ticks to be as far apart as the card needs for a frame (`each`; below nought: that is gone
/// by). What is a frame off is no matter of pace. (Not as far apart as frames are: a tick that is late once would make all after it late.)
fn evened(left: f64, even: f64, each: f64) -> f64 {
    if (left - even).abs() >= each { left } else { (even + (left - even) * PULL).max(0.0) }
}

impl Lead {
    const fn new(lead: f64) -> Lead {
        Lead {
            batches: VecDeque::new(),
            done: None,
            worked: 0.0,
            stood: 0.0,
            first: None,
            ready: 0.0,
            took: 0.0,
            each: 0.0,
            last: None,
            work: 0.0,
            lead,
            early: f64::MAX,
            usual: 0.0,
            spread: 0.0,
            frames: VecDeque::new(),
            ended: None,
        }
    }

    fn sent(&mut self, n: u64, now: Instant) {
        // (What a batch waits for in the middle does not make it two.)
        if self.batches.back().is_none_or(|b| b.n < n) {
            self.batches.push_back(Batch { n, sent: now, ends: None });
        }
    }

    fn done(&mut self, n: u64, now: Instant) {
        while let Some(b) = self.batches.pop_front_if(|b| b.n <= n) {
            let before = self.done.unwrap_or(b.sent);
            self.first.get_or_insert(b.sent);
            self.early = self.early.min(ms(before.saturating_duration_since(b.sent)) - ms(b.sent.saturating_duration_since(before)));
            self.stood += ms(b.sent.saturating_duration_since(before));
            self.worked += ms(now.saturating_duration_since(before.max(b.sent)));
            self.done = Some(now);
            if let Some(frame) = b.ends {
                self.frame(frame, now);
            }
        }
    }

    fn frame(&mut self, frame: u64, now: Instant) {
        let (worked, stood) = (std::mem::take(&mut self.worked), std::mem::take(&mut self.stood));
        let mut early = std::mem::replace(&mut self.early, f64::MAX);
        let first = self.first.take();
        // (Those of frames that never came.)
        while self.frames.pop_front_if(|f| f.n < frame).is_some() {}
        if let Some(f) = self.frames.pop_front_if(|f| f.n == frame) {
            early = f.spare(early);
            let took = now.saturating_duration_since(f.began);
            self.took = if self.took == 0.0 { ms(took).min(FARTHEST) } else { self.took + (ms(took).min(FARTHEST) - self.took) * 0.1 };
            if let Some(first) = first {
                self.ready += (ms(first.saturating_duration_since(f.began)).min(FARTHEST) - self.ready) * 0.1;
            }
            COUNTS[5].fetch_add(took.as_micros() as u64, Relaxed);
        }
        // (Not a picture of the loading screen, and not a pause.)
        if worked > 500.0 {
            return;
        }
        self.work = if self.work == 0.0 { worked } else { self.work + (worked - self.work) * 0.125 };
        self.each = if self.each == 0.0 { worked + stood } else { self.each + ((worked + stood).min(FARTHEST) - self.each) * 0.05 };
        self.spread += ((early - self.usual).abs().min(10.0) - self.spread) * 0.05;
        self.usual += (early - self.usual) * 0.1;
        let wrong = EARLY + SPREADS * self.spread - early;
        let step = limited(STEP * wrong.clamp(-self.work, self.work), LIMIT * self.each - self.took, self.ready - self.lead);
        self.lead = (self.lead + step).clamp(0.0, FARTHEST);
        self.last = Some((frame, self.last.map_or(now, |(_, before)| reckoned(before, now, self.work))));
        for (count, us) in COUNTS.iter().zip([0.001, worked, stood]) {
            count.fetch_add((us * 1000.0) as u64, Relaxed);
        }
    }

    /// How long the tick of `frame` is still to wait, at a pace that is even ([`PULL`]).
    fn even(&self, frame: u64, now: Instant) -> Duration {
        let left = self.left(frame, now);
        let Some(before) = self.frames.back().map(|f| ms(now.saturating_duration_since(f.began))) else { return left };
        Duration::from_secs_f64(evened(ms(left), self.work - before, self.work) / 1000.0)
    }

    /// How long the tick of `frame` would have to wait for the card alone.
    fn left(&self, frame: u64, now: Instant) -> Duration {
        let Some((last, at)) = self.last else { return Duration::ZERO };
        let before = frame.saturating_sub(last + 1).min(4) as f64;
        if before == 0.0 {
            return Duration::ZERO;
        }
        let through = at + Duration::from_secs_f64(before * self.work / 1000.0);
        through.saturating_duration_since(now).saturating_sub(Duration::from_secs_f64(self.lead / 1000.0))
    }
}

/// Lists go to the graphics queue whose end will be its signal `n`.
pub(super) fn sent(n: u64) {
    lead().sent(n, Instant::now());
}

/// The card is through with signal `n` of the graphics queue.
pub(super) fn done(n: u64) {
    lead().done(n, Instant::now());
}

/// Frame `frame` was given to the card whole.
pub(super) fn whole(frame: u64) {
    if frame == 0 {
        return;
    }
    if let Some(b) = lead().batches.back_mut() {
        b.ends = Some(frame);
    }
}

/// The mode was switched on or off: what is known is of another time.
pub(super) fn anew() {
    *lead() = Lead::new(8.0);
}

/// The tick of `frame` begins now.
pub(super) fn begins(frame: u64) {
    let mut l = lead();
    l.frames.push_back(Frame { n: frame, began: Instant::now(), built: None, waited: 0.0 });
    while l.frames.len() > 16 {
        l.frames.pop_front();
    }
}

/// `frame` is built.
pub(super) fn built(frame: u64) {
    if let Some(f) = lead().frames.iter_mut().find(|f| f.n == frame) {
        f.built = Some(Instant::now());
    }
}

/// The thread that draws begins with `frame`. (From when it was built until now is no measure of its wait: some of that time goes by for every frame.)
pub(super) fn drawn(frame: u64) {
    let mut l = lead();
    let ended = l.ended;
    if let Some(f) = l.frames.iter_mut().find(|f| f.n == frame) {
        f.waited = f.built.zip(ended).map_or(0.0, |(built, ended)| ms(ended.saturating_duration_since(built)));
    }
}

/// The thread that draws is through with a frame.
pub(super) fn ended() {
    lead().ended = Some(Instant::now());
}

/// Before the tick of `frame`: sleeps until it may begin.
pub(super) fn waits(frame: u64) {
    let began = Instant::now();
    loop {
        let now = Instant::now();
        let left = lead().even(frame, now);
        if left < NEAR || now.duration_since(began) > MOST {
            break;
        }
        std::thread::sleep(left.min(PIECE));
    }
    COUNTS[3].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    COUNTS[4].fetch_add((lead().lead * 1000.0) as u64, Relaxed);
}

/// What was counted since the last line; none if there was nothing, or the wait is not ours.
pub(super) fn line() -> Option<String> {
    let [frames, worked, stood, waited, leads, late] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    let each = |us: u64| us as f64 / 1000.0 / frames.max(1) as f64;
    (frames > 0 && super::reflex::ours()).then(|| {
        format!(
            "lead: {frames} frames; in each the card worked {:.1} ms and stood {:.2}, its tick waited {:.1} ms and began {:.1} ms before the card was through with the one before, and {:.1} ms before it was through with its own",
            each(worked),
            each(stood),
            each(waited),
            each(leads),
            each(late)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_long_frame_moves_what_is_reckoned_by_a_part_and_a_pause_by_all() {
        let start = Instant::now();
        let at = |ms: f64| start + Duration::from_secs_f64(ms / 1000.0);
        let is = |t: Instant, want: f64| assert!((ms(t.duration_since(start)) - want).abs() < 0.01, "{:?} for {want}", t.duration_since(start));
        is(reckoned(start, at(20.0), 20.0), 20.0);
        is(reckoned(start, at(28.0), 20.0), 22.0);
        is(reckoned(start, at(12.0), 20.0), 18.0);
        is(reckoned(start, at(48.0), 20.0), 27.0);
        is(reckoned(start, at(110.0), 20.0), 110.0);
    }

    #[test]
    fn frames_that_take_too_long_shorten_the_lead_down_to_what_the_driver_has() {
        // Room enough, and less than the card would like.
        assert_eq!(limited(0.5, 60.0, -20.0), 0.5);
        assert_eq!(limited(0.5, 10.0, -20.0), GIVES * 10.0);
        assert_eq!(limited(-0.5, 10.0, -20.0), -0.5);
        // Too long: shorter, but no shorter than the driver's.
        assert_eq!(limited(0.5, -10.0, -20.0), GIVES * -10.0);
        assert_eq!(limited(0.5, -40.0, -5.0), GIVES * -5.0);
        assert_eq!(limited(0.5, -40.0, 5.0), 0.0);
    }

    #[test]
    fn a_tick_is_moved_to_its_time_by_a_part_and_a_frame_off_by_all() {
        // In step; and the card wants it four sooner, or later.
        assert_eq!(evened(10.0, 10.0, 25.0), 10.0);
        assert_eq!(evened(6.0, 10.0, 25.0), 9.0);
        assert_eq!(evened(14.0, 10.0, 25.0), 11.0);
        // Its time in step is gone by.
        assert_eq!(evened(0.0, -8.0, 25.0), 0.0);
        // A pause.
        assert_eq!(evened(0.0, -30.0, 25.0), 0.0);
        assert_eq!(evened(40.0, 10.0, 25.0), 40.0);
    }

    /// Frames of three batches whose processor's part takes `ready` milliseconds from the tick on, on a card that works `work` on each.
    fn runs(ready: [f64; 3], work: [f64; 3], frames: u64) -> (f64, f64) {
        let start = Instant::now();
        let at = |ms: f64| start + Duration::from_secs_f64(ms / 1000.0);
        let mut l = Lead::new(0.0);
        let (mut tick, mut card, mut n, mut ends) = (0.0f64, 0.0f64, 0, Vec::new());
        for frame in 1..=frames {
            // What the card got through with until this tick is known to it; the wait is worked out anew as more is.
            loop {
                for &(n, t) in ends.iter().filter(|&&(_, t)| t <= tick) {
                    l.done(n, at(t));
                }
                ends.retain(|&(_, t)| t > tick);
                let left = ms(l.even(frame, at(tick)));
                if left < 0.3 {
                    break;
                }
                tick += left.min(2.0);
            }
            l.frames.push_back(Frame { n: frame, began: at(tick), built: None, waited: 0.0 });
            for k in 0..3 {
                n += 1;
                let sent = tick + ready[k];
                l.sent(n, at(sent));
                card = card.max(sent) + work[k];
                ends.push((n, card));
            }
            l.batches.back_mut().unwrap().ends = Some(frame);
            // (The next tick cannot begin before this one is over.)
            tick += ready[0];
        }
        (card / frames as f64, l.lead)
    }

    #[test]
    fn the_card_does_not_run_dry() {
        // The last lists are ready late: beginning as the card is through with the frame before would leave it standing for 8 ms.
        let (each, lead) = runs([4.0, 9.0, 16.0], [6.0, 6.0, 8.0], 400);
        assert!((20.0..21.0).contains(&each) && (3.0..9.0).contains(&lead), "{each} {lead}");
        // A card that is the slower one by far: the tick begins late.
        let (each, lead) = runs([2.0, 3.0, 4.0], [10.0, 20.0, 10.0], 400);
        assert!((40.0..41.5).contains(&each) && lead < 5.0, "{each} {lead}");
    }
}
