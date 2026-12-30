//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

pub mod mip_limits;

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);
/// Final spin-wait margin before a frame-wait deadline (`1.5 ms`), absorbing
/// Windows `sleep()` timer overshoot (~0.5–1.5 ms) for smooth 30/40/60 FPS cap
/// frame pacing.
const SPIN_MARGIN: Duration = Duration::from_micros(1500);

/// Splits a wait duration into `(coarse_sleep, spin_tail)`: sleeps up to
/// [`SPIN_MARGIN`] before the deadline and spins the remaining tail.
fn sleep_spin_split(wait: Duration) -> (Duration, Duration) {
    if wait.is_zero() {
        return (Duration::ZERO, Duration::ZERO);
    }
    if wait > SPIN_MARGIN {
        (wait - SPIN_MARGIN, SPIN_MARGIN)
    } else {
        (Duration::ZERO, wait)
    }
}

/// Hybrid sleep + `SPIN_MARGIN` spin tail wait; returns immediately when
/// `wait` is zero.
fn sleep_then_spin(wait: Duration) {
    if wait.is_zero() {
        return;
    }
    let Some(deadline) = Instant::now().checked_add(wait) else {
        return;
    };
    let (coarse, _) = sleep_spin_split(wait);
    if !coarse.is_zero() {
        std::thread::sleep(coarse);
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

// Change the cap and restart the clock under the same lock. A concurrent
// SetFrameIntervalX must not restore an interval chosen before an F10 edit.
#[derive(Default)]
struct FrameClock {
    timer: Option<Clock>,
    configured_fps: Option<u32>,
    live: Option<(Duration, u64)>,
    mip_sample: Option<mip_limits::Sample>,
}

static CLOCK: Mutex<FrameClock> = Mutex::new(FrameClock {
    timer: None,
    configured_fps: None,
    live: None,
    mip_sample: None,
});
static FRAME: AtomicU64 = AtomicU64::new(0);

/// The title's frame number (the origin events counted so far).
pub(crate) fn number() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Remember the effective setting at boot without starting the title's clock.
pub fn configure_fps(fps: Option<u32>) {
    clock().configured_fps = fps;
}

/// Apply a live F10 cap immediately, including the title's commit window.
pub fn apply_live_fps(fps: Option<u32>) {
    clock().apply(fps, None, current());
}

/// Returning to the title's own value still needs the brief commit
/// protection, but must not leave a configured cap behind.
pub fn restore_title_fps(fps: Option<u32>) {
    clock().apply(None, fps, current());
}

impl FrameClock {
    fn apply(&mut self, configured: Option<u32>, title: Option<u32>, frame: u64) {
        self.configured_fps = configured;
        let Some(fps) = configured.or(title).filter(|&f| f > 0) else {
            self.live = None;
            return;
        };
        let us = (1_000_000u64 + u64::from(fps) / 2) / u64::from(fps);
        let interval = Duration::from_micros(us);
        // The title reads the previous value just before committing the
        // changed settings block. Absorb stale requests for four frames (#219).
        self.live = Some((interval, frame.saturating_add(4)));
        self.restart(interval);
        tracing::info!(fps, ?interval, "frame interval: applied live frame_rate setting");
    }

    fn restart(&mut self, interval: Duration) {
        // A new interval starts from now, after the last tick handed out.
        let first = LAST.iter().map(|t| t.load(Ordering::Relaxed)).max().unwrap_or(0);
        self.timer = Some(Clock { start: Instant::now(), interval, first });
    }

    fn effective_interval_us(&self, asked_us: u32, frame: u64) -> Duration {
        if let Some((interval, until)) = self.live && frame <= until {
            return interval;
        }
        // Adapted from @Anon0ne's #1073. Series S can request 60 Hz for a
        // configured 40 FPS at boot and on later display commits (#1023).
        let asked = match asked_us {
            16_667 if self.configured_fps == Some(40) => Duration::from_micros(25_000),
            0 => SIXTIETH,
            us => Duration::from_micros(u64::from(us)),
        };
        // The title takes its interval from a table of its display modes, the
        // shortest of the 60 Hz one being a sixtieth: no cap above 60 reached
        // this clock (12-14, the user: "im at a locked 60"; the same in every
        // build, LARP_FRAME_RATE=140 or 240). A cap above 60 shortens it here,
        // as larp-frontier (`wanted_interval`) and Revive (`selected_interval`)
        // do; longer intervals the title asks for (a 30 Hz sequence) stay.
        match self.configured_fps {
            Some(fps @ 61..=1000) if asked <= SIXTIETH => asked.min(Duration::from_secs(1) / fps),
            _ => asked,
        }
    }
}

fn clock() -> std::sync::MutexGuard<'static, FrameClock> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let interval = {
        let mut clock = clock();
        let interval = clock.effective_interval_us(length, current());
        clock.restart(interval);
        interval
    };
    tracing::info!(?interval, asked_us = length, "frame interval: asked by the title");
    S_OK
}

/// The clock's interval now (a sixtieth before the title set one).
fn clock_interval() -> Duration {
    clock().timer.as_ref().map_or(SIXTIETH, |c| c.interval)
}

// The title can request 16,667 us even with a higher frame_rate override.
// Measure host headroom without changing its settings or simulation step.
// Only full waits are synthetic. Polls keep their original timeout and
// TOKEN_ON_TIMEOUT behavior, and a successful wait still consumes one tick.
#[cfg(feature = "replay")]
fn diagnostic_wait(unpaced: bool, blocking: bool, wait: Duration) -> Duration {
    if unpaced && blocking { Duration::ZERO } else { wait }
}

#[cfg(feature = "replay")]
fn unpaced() -> bool {
    static ACTIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ACTIVE.get_or_init(|| {
        let active = std::env::var("LARP_REPLAY_UNPACED").as_deref() == Ok("1");
        if active {
            tracing::warn!("CPU diagnostic: bypassing blocking frame-event waits, title simulation unchanged");
        }
        active
    })
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// A frame of the title's begins by the clock of a renderer that paces it itself, which has one every `interval`: its number. What counts by
/// frames here goes on.
pub fn began(interval: Duration) -> u64 {
    {
        let mut clock = clock();
        if clock.timer.as_ref().is_none_or(|c| c.interval != interval) {
            clock.restart(interval);
        }
    }
    let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
    larp_tracy::frame_mark_named!("title frame (origin event)");
    crate::host::tick();
    crate::cardmem::pressure_tick(frame);
    mip_limits::frame();
    crate::stall::start();
    frame
}

/// The most frames a second the player wants, if there is such a setting.
pub fn cap() -> Option<u32> {
    clock().configured_fps
}

/// Draws a presented frame needs to count as the world's: the boot screens,
/// menus and the loading screen draw a few dozen, a frame of the city
/// thousands (12-18: 20 in the menus, 4,800 in the first world frame).
pub const WORLD_DRAWS: u64 = 1000;

/// Whether a frame with the world in it has been presented ([`WORLD_DRAWS`]),
/// once and for good: what an input script's menu presses stop at.
static WORLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Notes a presented frame of `draws` draws.
pub fn presented_draws(draws: u64) {
    if draws >= WORLD_DRAWS && !WORLD.load(Ordering::Relaxed) {
        WORLD.store(true, Ordering::Relaxed);
        tracing::info!(draws, frame = current(), "the first frame of the world was presented");
    }
}

/// Whether the world has been drawn yet ([`presented_draws`]).
pub fn world_drawn() -> bool {
    WORLD.load(Ordering::Relaxed)
}

/// `LARP_REAL_FLIP`: the most presents that may still be on the card when
/// the title's flip wait ends; unset, the flip is the clock's tick alone.
fn real_flip() -> Option<usize> {
    static MOST: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let most = std::env::var("LARP_REAL_FLIP").ok().and_then(|v| v.trim().parse::<usize>().ok()).map(|n| n.min(4));
        if let Some(most) = most {
            tracing::info!(most, "frame events: the flip waits for the card (LARP_REAL_FLIP), presents still on it at most");
        }
        most
    })
}

/// The longest a flip wait holds for the card ([`real_flip`]).
const REAL_FLIP_MOST_WAIT: Duration = Duration::from_millis(100);

/// [`real_flip`]'s waits since the last line: count, microseconds held,
/// ended by [`REAL_FLIP_MOST_WAIT`] rather than the card, waits that found
/// a queue holding a submission, microseconds spent on those.
static REAL_FLIP: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// `LARP_PRESENT_BEHIND`: the longest the real flip waits for a held
/// present before forcing out what holds it.
const HELD_PRESENT_MOST_WAIT: Duration = Duration::from_millis(40);

/// Whether the real flip is on (`LARP_REAL_FLIP`).
pub(crate) fn real_flip_on() -> bool {
    real_flip().is_some()
}

/// Every 600th frame with the real flip on: how long it held the title.
fn real_flip_line() {
    if crate::queue::present_behind() {
        let (n, ms) = crate::queue::held_present_line();
        let forced = REAL_FLIP[5].swap(0, Ordering::Relaxed);
        tracing::info!(
            "frame events: presents held behind the queues (LARP_PRESENT_BEHIND), last 600 frames: {n}, {ms:.2} ms \
             each from the title's present to the card; {forced} forced out after {} ms",
            HELD_PRESENT_MOST_WAIT.as_millis()
        );
    }
    if crate::host::fence_on_card() {
        let [card, held] = std::array::from_fn(|i| crate::host::FENCE_ON_CARD[i].swap(0, Ordering::Relaxed));
        tracing::info!(
            "frame events: title fence waits not reached at the call, last 600 frames: {card} waited on the card \
             (LARP_FENCE_ON_CARD), {held} held by the layer (no signal on the card yet)"
        );
    }
    if real_flip().is_none() {
        return;
    }
    let [n, us, cut, holding, holding_us] = std::array::from_fn(|i| REAL_FLIP[i].swap(0, Ordering::Relaxed));
    if n > 0 {
        tracing::info!(
            "frame events: the real flip held the title {:.2} ms a wait on average ({} waits, {} ended by the {} ms \
             limit); {} found a queue holding a submission, {:.2} ms each on average until none did",
            us as f64 / n as f64 / 1e3,
            n,
            cut,
            REAL_FLIP_MOST_WAIT.as_millis(),
            holding,
            if holding > 0 { holding_us as f64 / holding as f64 / 1e3 } else { 0.0 }
        );
    }
}

/// The first wait for each event kind, said once: which kinds the title
/// waits for, blocking or polling, and with what time-out.
fn note_kind(kind: u32, timeout_ms: u32, poll: bool) {
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let bit = 1u64 << (kind.min(31) * 2 + u32::from(poll));
    if SEEN.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        tracing::info!(kind, timeout_ms, poll, "frame events: the title's first wait of this kind");
    }
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), and how long until it.
fn next_tick(kind: u32) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.timer.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: SIXTIETH,
        first: 0,
    });
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
    )
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    larp_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // A poll: its time is up before the clock's next tick can come.
    let poll = limit < clock_interval();
    // `LARP_NATIVE_PRESENT` (12-20): the title's blocking wait for the flip
    // (any event but the frame origin) is the swap chain's frame latency
    // waitable object, not our clock's tick: it ends when the swap chain can
    // take another frame. Until the swap chain is made the clock paces, as
    // before. The origin event stays the clock's: it starts the title's frames
    // and makes their tokens, which the swap chain has no part in.
    if !origin && !poll && crate::native_present::on() {
        let held = Instant::now();
        let _timed = crate::framewaits::call(crate::framewaits::Call::EventWait);
        if let Some(met) = crate::native_present::flip_wait(limit) {
            let us = held.elapsed().as_micros() as u64;
            crate::framewaits::slept(us);
            crate::host::note_hitch_us(crate::host::HITCH_FRAME_WAIT, us);
            note_kind(kind, timeout_ms, poll);
            return if met { S_OK } else { TIMEOUT };
        }
    }
    let (mut tick, mut wait) = next_tick(kind);
    let _timed = crate::framewaits::call(if poll {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    if limit >= wait
        && tick > last(kind).load(Ordering::Relaxed) + 1
    {
        tick -= 1;
        wait = Duration::ZERO;
    }
    #[cfg(feature = "replay")]
    let wait = diagnostic_wait(unpaced(), !poll, wait);
    let wait_us = wait.min(limit).as_micros() as u64;
    crate::framewaits::slept(wait_us);
    crate::host::note_hitch_us(crate::host::HITCH_FRAME_WAIT, wait_us);
    let hr = if wait > limit {
        sleep_then_spin(limit);
        TIMEOUT
    } else {
        sleep_then_spin(wait);
        last(kind).fetch_max(tick, Ordering::Relaxed);
        S_OK
    };
    note_kind(kind, timeout_ms, poll);
    // `LARP_REAL_FLIP=n` (12-18): a blocking wait for an event other than
    // the origin (the flip the title waits for before each present) ends
    // only once at most `n` presents are still on the card, as the
    // console's flip is the display's: the title's frame heaps and rings,
    // reused on that event, are then never rewritten under a frame the card
    // still draws (with them written in place, `LARP_HEAP_DIRECT`, that was
    // a one-frame flash). At most [`REAL_FLIP_MOST_WAIT`], so a stuck flight
    // cannot hang the title.
    if hr == S_OK && !origin && !poll && let Some(most) = real_flip() {
        let held = Instant::now();
        let cap = REAL_FLIP_MOST_WAIT.min(limit);
        // First what the layer still holds back of the title's submissions
        // (parts behind a wait on another queue, sent later by the threads
        // that release them): on the console they are on the card already,
        // ahead of the present the flip follows (12-18 heap check: the
        // parts that read rewritten bytes were held parts sent a flip late).
        let mut reached = true;
        if crate::queue::present_behind() {
            // `LARP_PRESENT_BEHIND`: the layer's holds are not waited for
            // here; a present held behind them counts as on the card in the
            // wait below. A held present still not made by
            // [`HELD_PRESENT_MOST_WAIT`] (a gate that does not open) is
            // forced out with what holds it, the old way.
            // Presents queued behind the frame's submissions
            // (`LARP_PRESENT_AHEAD`) count too; only those held behind the
            // queues can be forced out.
            if crate::queue::held_presents() > 0 {
                REAL_FLIP[3].fetch_add(1, Ordering::Relaxed);
                if !crate::host::wait_presents_in_flight(most, HELD_PRESENT_MOST_WAIT.min(cap))
                    && crate::queue::held_behind() > 0
                {
                    REAL_FLIP[5].fetch_add(1, Ordering::Relaxed);
                    crate::queue::release_held(true, crate::queue::Releaser::Present);
                }
                REAL_FLIP[4].fetch_add(held.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        } else if crate::queue::queues_holding() > 0 {
            REAL_FLIP[3].fetch_add(1, Ordering::Relaxed);
            while crate::queue::queues_holding() > 0 {
                if held.elapsed() >= cap {
                    reached = false;
                    break;
                }
                std::thread::sleep(Duration::from_micros(200));
            }
            REAL_FLIP[4].fetch_add(held.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        // Then the presents still on the card.
        if reached {
            reached = crate::host::wait_presents_in_flight(most, cap.saturating_sub(held.elapsed()));
        }
        let us = held.elapsed().as_micros() as u64;
        REAL_FLIP[0].fetch_add(1, Ordering::Relaxed);
        REAL_FLIP[1].fetch_add(us, Ordering::Relaxed);
        if !reached {
            REAL_FLIP[2].fetch_add(1, Ordering::Relaxed);
        }
        crate::host::note_hitch_us(crate::host::HITCH_FRAME_WAIT, us);
    }
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        crate::draw::native::frame(frame - 1);
        if frame % 600 == 0 {
            real_flip_line();
        }
        // The title's frame as it begins one: the origin event's new token.
        larp_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::cardmem::pressure_tick(frame);
        mip_limits::frame();
        crate::stall::start();
        crate::reflex::submit_begin();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "replay")]
    #[test]
    fn unpaced_probe_leaves_poll_timeouts_and_normal_waits_alone() {
        for wait in [Duration::ZERO, Duration::from_nanos(100), SIXTIETH, Duration::from_secs(2)] {
            assert_eq!(diagnostic_wait(false, false, wait), wait);
            assert_eq!(diagnostic_wait(false, true, wait), wait);
            assert_eq!(diagnostic_wait(true, false, wait), wait);
            assert_eq!(diagnostic_wait(true, true, wait), Duration::ZERO);
        }
    }

    #[test]
    fn sleep_spin_split_keeps_zero_overhead_and_caps_spin_tail_at_1500us() {
        assert_eq!(sleep_spin_split(Duration::ZERO), (Duration::ZERO, Duration::ZERO));
        assert_eq!(
            sleep_spin_split(Duration::from_micros(500)),
            (Duration::ZERO, Duration::from_micros(500))
        );
        assert_eq!(
            sleep_spin_split(Duration::from_micros(1500)),
            (Duration::ZERO, Duration::from_micros(1500))
        );
        assert_eq!(
            sleep_spin_split(Duration::from_micros(1501)),
            (Duration::from_micros(1), Duration::from_micros(1500))
        );
        assert_eq!(
            sleep_spin_split(SIXTIETH),
            (Duration::from_micros(16_667 - 1500), Duration::from_micros(1500))
        );

        let t0 = Instant::now();
        sleep_then_spin(Duration::ZERO);
        assert!(t0.elapsed() < Duration::from_millis(5));

        sleep_then_spin(Duration::MAX);
    }

    #[test]
    fn live_fps_override_absorbs_stale_title_set_interval_during_commit() {
        let mut clock = FrameClock::default();
        clock.apply(Some(60), None, 100);
        assert_eq!(clock.effective_interval_us(33_333, 100), SIXTIETH);
        clock.apply(Some(30), None, 100);
        assert_eq!(clock.effective_interval_us(16_667, 104), Duration::from_micros(33_333));
        assert_eq!(clock.effective_interval_us(25_000, 105), Duration::from_millis(25));
    }

    #[test]
    fn configured_40_corrects_only_the_reported_interval_at_boot_and_later() {
        let clock = FrameClock { configured_fps: Some(40), ..Default::default() };
        assert!(clock.timer.is_none());
        assert_eq!(clock.effective_interval_us(16_667, 0), Duration::from_millis(25));
        assert_eq!(clock.effective_interval_us(0, 1), SIXTIETH);
        for us in [8_333, 16_666, 20_000, 25_000, 33_333, 50_000] {
            assert_eq!(clock.effective_interval_us(us, 100), Duration::from_micros(u64::from(us)));
        }
        assert_eq!(clock.effective_interval_us(16_667, 200), Duration::from_millis(25));
        for configured_fps in [None, Some(0), Some(20), Some(30), Some(45), Some(60)] {
            let clock = FrameClock { configured_fps, ..Default::default() };
            assert_eq!(clock.effective_interval_us(16_667, 0), SIXTIETH);
        }
    }

    #[test]
    fn a_cap_above_60_shortens_the_titles_sixtieth_and_nothing_longer() {
        for fps in [61, 120, 144, 240, 1000] {
            let clock = FrameClock { configured_fps: Some(fps), ..Default::default() };
            let capped = Duration::from_secs(1) / fps;
            assert_eq!(clock.effective_interval_us(16_667, 0), capped);
            assert_eq!(clock.effective_interval_us(0, 1), capped);
            for us in [20_000, 25_000, 33_333, 50_000] {
                assert_eq!(clock.effective_interval_us(us, 100), Duration::from_micros(u64::from(us)));
            }
        }
        // A shorter interval the title asks for itself is never made longer.
        let clock = FrameClock { configured_fps: Some(72), ..Default::default() };
        assert_eq!(clock.effective_interval_us(8_333, 0), Duration::from_micros(8_333));
        // A cap changed live holds when the title asks for its sixtieth again.
        let mut clock = FrameClock::default();
        clock.apply(Some(120), None, 100);
        assert_eq!(clock.effective_interval_us(16_667, 200), Duration::from_secs(1) / 120);
    }

    #[test]
    fn live_40_survives_display_commits_until_changed_or_cleared() {
        let mut clock = FrameClock::default();
        clock.apply(Some(40), None, 100);
        assert_eq!(clock.timer.as_ref().unwrap().interval, Duration::from_millis(25));
        assert_eq!(clock.effective_interval_us(33_333, 104), Duration::from_millis(25));
        assert_eq!(clock.effective_interval_us(33_333, 105), Duration::from_micros(33_333));
        assert_eq!(clock.effective_interval_us(16_667, 200), Duration::from_millis(25));
        clock.apply(Some(60), None, 201);
        assert_eq!(clock.effective_interval_us(25_000, 201), SIXTIETH);
        assert_eq!(clock.effective_interval_us(16_667, 300), SIXTIETH);
        clock.apply(Some(40), None, 301);
        clock.apply(None, None, 302);
        assert_eq!(clock.effective_interval_us(16_667, 302), SIXTIETH);
        clock.apply(Some(40), None, 303);
        clock.apply(None, Some(40), 304);
        assert_eq!(clock.effective_interval_us(16_667, 304), Duration::from_millis(25));
        assert_eq!(clock.effective_interval_us(16_667, 309), SIXTIETH);
    }
}
