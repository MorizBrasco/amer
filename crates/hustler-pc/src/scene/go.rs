//! One `go` of a scene: the player placed by the engine's own teleport, then a
//! wait until the place has loaded.
//!
//! Ported from PengVIn, GPL-3, crates/pengvin-loader/src/route/tour.rs (its
//! `Machine`, cut to what a scene's `go` uses: no spin, no aim, no weapon
//! wheel, no route checkpoints).
//!
//! 12-20. The player is put there at once (the scene waited for the world),
//! the clock is left to the scene, and the go is done once the place has
//! loaded, or lost on the way (the scene then ends and says why).
//!
//! 12-21. The title's camera stays where the save was loaded until the player
//! first moves (the owner saw it: W had to be pressed), so a scene's picture
//! showed the old place, in the low detail the title gives what is far from
//! the player, at a frame rate of its own. A go therefore ends only when the
//! camera of the picture is by the player. If it is not, the player is walked
//! until it is, and is then put on the exact spot again.
//!
//! 12-22. A go with a heading ends with the camera straight behind the player
//! as well, so two runs of a scene look the same way.

use super::stamp;
use super::world::{World, camera_away};

/// How the Z of a `go` is read: the feet's height, or the air (`air` for 200
/// m, `air:H` for H m), from where the player falls to the ground.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Height {
    Feet(f32),
    Air(Option<f32>),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Stop {
    pub(super) name: String,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) z: Height,
    /// Degrees; `None` leaves the player facing as the engine's teleport does.
    pub(super) heading: Option<f32>,
}

/// The height of an `air` go with none given.
const AIR_M: f32 = 200.0;
/// Ticks the player's height must not change to be taken as settled.
const STILL_TICKS: u32 = 60;
/// How near, in the ground plane, counts as arrived.
const ARRIVE_M: f32 = 5.0;
/// The engine's teleport not done in this long loses the go.
const TELEPORT_WAIT_MS: u128 = 60_000;
/// A teleport that never began or ended away is asked again this often.
const TELEPORT_RETRY_TICKS: u32 = 60;
const FALL_MAX: u32 = 1800;
const FELL_THROUGH: f32 = -100.0;
/// The player's middle is this far above its feet.
const MIDDLE: f32 = 1.03;
/// After arriving the player stands still until the place has loaded:
/// collision around the player, and (when the title's count of reads of
/// texture memory not yet shown is known) fewer than `LOAD_QUIET_UNSHOWN` of
/// them in a `LOAD_WINDOW_MS` window; never less than `LOAD_LEAST_MS`, never
/// more than `LOAD_MOST_MS`.
const LOAD_LEAST_MS: u128 = 2_000;
const LOAD_MOST_MS: u128 = 20_000;
const LOAD_WINDOW_MS: u128 = 1_000;
const LOAD_QUIET_UNSHOWN: u64 = 100;
/// The picture's camera this near the player shows the player's place: on
/// foot the title keeps it a few metres behind.
pub(super) const CAMERA_M: f32 = 25.0;
/// It must be that near on this many ticks in a row.
const CAMERA_TICKS: u32 = 5;
/// The player is walked at most this long to bring the camera along.
const CAMERA_MOST_MS: u128 = 15_000;
/// What a pad's left stick or W sets to walk forward: the joaat hashes of
/// `INPUT_MOVE_UP_ONLY` (0 to 1) and `INPUT_MOVE_UD` (-1 is forward).
const WALK: [(u32, f32); 2] = [(0x8FD0_15D8, 1.0), (0xFDA8_3190, -1.0)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Loaded {
    Waiting,
    Ready,
    TimedOut,
}

/// The wait at a stop for the place to load.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Load {
    from_ms: u128,
    window_ms: u128,
    window_unshown: Option<u64>,
    /// Reads of unshown texture memory in the last closed window.
    last: Option<u64>,
    windows: u32,
    frames: u32,
}

impl Load {
    fn new(now_ms: u128, unshown: Option<u64>) -> Self {
        Load { from_ms: now_ms, window_ms: now_ms, window_unshown: unshown, last: None, windows: 0, frames: 0 }
    }

    /// One frame of the wait. Gives the reads of the window that closed on
    /// this frame (`Some(None)` when the count is unknown), and whether the
    /// place has loaded. Without the count, collision and the least wait
    /// decide.
    fn tick(&mut self, now_ms: u128, unshown: Option<u64>, collision: bool) -> (Option<Option<u64>>, Loaded) {
        self.frames += 1;
        let mut closed = None;
        if now_ms.saturating_sub(self.window_ms) >= LOAD_WINDOW_MS {
            let reads = unshown.zip(self.window_unshown).map(|(now, was)| now.saturating_sub(was));
            closed = Some(reads);
            self.last = reads;
            self.windows += 1;
            self.window_ms = now_ms;
            self.window_unshown = unshown;
        }
        let quiet = unshown.is_none() || (self.windows > 0 && self.last.is_some_and(|n| n < LOAD_QUIET_UNSHOWN));
        let waited = now_ms.saturating_sub(self.from_ms);
        let verdict = if waited >= LOAD_LEAST_MS && collision && quiet {
            Loaded::Ready
        } else if waited >= LOAD_MOST_MS {
            Loaded::TimedOut
        } else {
            Loaded::Waiting
        };
        (closed, verdict)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Teleport {
    waited: u32,
    /// The engine's teleport was seen under way.
    begun: bool,
    recovered: bool,
    /// The tick the teleport was last asked on.
    asked: u32,
    /// The scene's clock at the first ask.
    since: u128,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Fall {
    waited: u32,
    last: f32,
    still: u32,
    from: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Place,
    Teleport(Teleport),
    Fall(Fall),
    /// Arrived; standing still until the place has loaded.
    Load,
    /// Loaded; until the picture's camera is by the player.
    Camera(Camera),
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Camera {
    /// The scene's clock when the camera was first looked at.
    since: u128,
    /// Ticks in a row with the camera by the player.
    near: u32,
    /// The player was walked to bring it along.
    walked: bool,
}

fn at(p: [f32; 3]) -> String {
    format!("x={:.3} y={:.3} z={:.3}", p[0], p[1], p[2])
}

pub(super) struct Go {
    stop: Stop,
    phase: Phase,
    /// The scene's clock, in milliseconds.
    ms: fn() -> u128,
    load: Option<Load>,
    /// The player was walked off the spot and is being put back on it.
    again: bool,
    /// The camera was put behind the player (a go with a heading).
    turned: bool,
    /// The player has the controls: nobody walks them or turns their camera.
    theirs: bool,
}

impl Go {
    pub(super) fn new(stop: Stop, ms: fn() -> u128) -> Go {
        Go { stop, phase: Phase::Place, ms, load: None, again: false, turned: false, theirs: false }
    }

    fn label(&self) -> String {
        format!("scene: go {}:", self.stop.name)
    }

    /// Where the player is asked to be.
    fn target(&self) -> [f32; 3] {
        let z = match self.stop.z {
            Height::Feet(z) => z,
            Height::Air(h) => h.unwrap_or(AIR_M),
        };
        [self.stop.x, self.stop.y, z]
    }

    /// One script tick; `theirs`: the player has the controls. Gives how the go
    /// ended, once: arrived and loaded, or lost with why.
    pub(super) fn tick(&mut self, frame: u32, world: &dyn World, theirs: bool) -> Option<Result<(), String>> {
        self.theirs = theirs;
        match self.phase {
            Phase::Place => {
                self.place(frame, world);
                None
            }
            Phase::Teleport(t) => self.teleporting(t, frame, world),
            Phase::Fall(f) => self.falling(f, frame, world),
            Phase::Load => self.loading(frame, world),
            Phase::Camera(c) => self.following(c, frame, world),
            Phase::Done => Some(Ok(())),
        }
    }

    fn place(&mut self, frame: u32, world: &dyn World) {
        tracing::info!("{} placing, {}", self.label(), stamp(frame));
        let place = self.target();
        world.invincible(world.player(), true);
        world.start_teleport(place, self.stop.heading.unwrap_or(0.0).to_radians());
        tracing::info!("{} teleport started to {} heading={:?}, {}", self.label(), at(place), self.stop.heading, stamp(frame));
        self.phase = Phase::Teleport(Teleport { waited: 0, begun: false, recovered: false, asked: 0, since: (self.ms)() });
    }

    fn teleporting(&mut self, was: Teleport, frame: u32, world: &dyn World) -> Option<Result<(), String>> {
        let waited = was.waited + 1;
        let active = world.teleport_active();
        let mut t = Teleport { waited, begun: was.begun || active, ..was };
        let asked = self.target();
        let p = world.coords(world.player());
        let away = (p[0] - asked[0]).hypot(p[1] - asked[1]);
        self.phase = Phase::Teleport(t);
        if waited < 3 {
            return None;
        }
        let elapsed = (self.ms)().saturating_sub(t.since);
        let waiting = elapsed < TELEPORT_WAIT_MS;
        let there = away <= ARRIVE_M;
        // Under way, the player is at the place for a few ticks and then put
        // back, so a place reached meanwhile is not an arrival.
        if active && waiting {
            if !there && !t.recovered && elapsed >= TELEPORT_WAIT_MS / 2 {
                world.stop_teleport();
                world.request_collision(asked);
                t.recovered = true;
                t.asked = waited.saturating_sub(TELEPORT_RETRY_TICKS);
                self.phase = Phase::Teleport(t);
            }
            return None;
        }
        if there {
            let why = if active {
                world.stop_teleport();
                "still active: stopped"
            } else if t.begun {
                "the engine's teleport ended"
            } else {
                "it never began"
            };
            let done = world.teleport_done();
            match self.stop.z {
                Height::Feet(_) => {
                    tracing::info!(
                        "{} arrived after {waited} ticks ({why}; update says done {done}) at {}, {}",
                        self.label(),
                        at(p),
                        stamp(frame)
                    );
                    self.phase = Phase::Load;
                }
                Height::Air(h) => {
                    tracing::info!("{} let go after {waited} ticks ({why}) at {}, {}", self.label(), at(p), stamp(frame));
                    self.phase = Phase::Fall(Fall { waited: 0, last: p[2], still: 0, from: h.unwrap_or(AIR_M) });
                }
            }
            return None;
        }
        if waiting {
            if waited - t.asked >= TELEPORT_RETRY_TICKS {
                tracing::warn!(
                    "{} not at the place after {waited} ticks ({}): at {} asked {}; asking the engine's teleport again, {}",
                    self.label(),
                    if t.begun { "the engine's teleport ended away" } else { "it never began" },
                    at(p),
                    at(asked),
                    stamp(frame)
                );
                world.request_collision(asked);
                world.start_teleport(asked, self.stop.heading.unwrap_or(0.0).to_radians());
                t.asked = waited;
                self.phase = Phase::Teleport(t);
            }
            return None;
        }
        if active {
            world.stop_teleport();
        }
        let state = if active {
            "still moving"
        } else if t.begun {
            "stopped short"
        } else {
            "never started"
        };
        tracing::warn!(
            "{} did not arrive after {waited} ticks, {elapsed} ms: at {} asked {}; {state}, {}",
            self.label(),
            at(p),
            at(asked),
            stamp(frame)
        );
        self.phase = Phase::Done;
        Some(Err(format!("go {}: {state} after {elapsed} ms, {away:.1} m from the target", self.stop.name)))
    }

    fn falling(&mut self, was: Fall, frame: u32, world: &dyn World) -> Option<Result<(), String>> {
        let waited = was.waited + 1;
        let p = world.coords(world.player());
        let still = if (p[2] - was.last).abs() < 0.02 { was.still + 1 } else { 0 };
        self.phase = Phase::Fall(Fall { waited, last: p[2], still, from: was.from });
        if still >= STILL_TICKS && p[2] > was.from - 2.0 {
            tracing::warn!(
                "{} HELD in the air at {} for {still} ticks (no world under it?); on, {}",
                self.label(),
                at(p),
                stamp(frame)
            );
            self.phase = Phase::Done;
            return Some(Ok(()));
        }
        if waited.is_multiple_of(30) {
            world.request_collision(p);
        }
        let ended = if still >= STILL_TICKS {
            Some(format!("settled after {waited} ticks at {} (feet about z={:.3} if standing)", at(p), p[2] - MIDDLE))
        } else if p[2] < FELL_THROUGH {
            Some(format!("FELL THROUGH: at {} after {waited} ticks", at(p)))
        } else if waited >= FALL_MAX {
            Some(format!("NOT settled after {waited} ticks, at {}", at(p)))
        } else {
            None
        };
        if let Some(line) = ended {
            tracing::info!("{} {line}, {}", self.label(), stamp(frame));
            self.phase = Phase::Load;
        }
        None
    }

    fn loading(&mut self, frame: u32, world: &dyn World) -> Option<Result<(), String>> {
        let now = (self.ms)();
        let Some(mut load) = self.load else {
            self.load = Some(Load::new(now, world.unshown()));
            tracing::info!(
                "{} waits for the place to load: collision, {LOAD_LEAST_MS} to {LOAD_MOST_MS} ms, {}",
                self.label(),
                stamp(frame)
            );
            return None;
        };
        let collision = world.collision_loaded();
        let (closed, verdict) = load.tick(now, world.unshown(), collision);
        if let Some(reads) = closed {
            tracing::info!(
                "{} loading: {} reads of unshown texture memory in the last window, collision {}, {}",
                self.label(),
                reads.map_or_else(|| "?".to_owned(), |n| n.to_string()),
                if collision { "loaded" } else { "not loaded" },
                stamp(frame)
            );
        }
        self.load = Some(load);
        let done = match verdict {
            Loaded::Waiting => return None,
            Loaded::Ready => "loaded",
            Loaded::TimedOut => "NOT loaded",
        };
        tracing::info!(
            "{} {done} after {} ms over {} frames (collision {}), {}",
            self.label(),
            now.saturating_sub(load.from_ms),
            load.frames,
            if collision { "loaded" } else { "not loaded" },
            stamp(frame)
        );
        self.load = None;
        self.following(Camera { since: now, near: 0, walked: false }, frame, world)
    }

    /// The place has loaded: waits until the picture is taken from there.
    fn following(&mut self, was: Camera, frame: u32, world: &dyn World) -> Option<Result<(), String>> {
        let there = |away: Option<f32>| {
            let away = away.map_or_else(|| "unknown".to_owned(), |m| format!("{m:.1} m away"));
            tracing::info!("{} there at {}, the camera {away}, {}", self.label(), at(world.coords(world.player())), stamp(frame));
        };
        let away = camera_away(world);
        // (Where they go from here on is their affair, and the camera goes with them.)
        let Some(m) = away.filter(|_| !self.theirs) else {
            there(away);
            self.phase = Phase::Done;
            return Some(Ok(()));
        };
        let mut c = was;
        c.near = if m <= CAMERA_M { was.near + 1 } else { 0 };
        if c.near >= CAMERA_TICKS {
            if c.walked && !self.again {
                tracing::info!("{} the camera came along ({m:.1} m away); back to the exact spot, {}", self.label(), stamp(frame));
                self.again = true;
                self.phase = Phase::Place;
                return None;
            }
            if self.stop.heading.is_some() && !self.turned {
                tracing::info!("{} the camera goes behind the player, {}", self.label(), stamp(frame));
                world.camera_behind();
                self.turned = true;
                self.phase = Phase::Camera(Camera { near: 0, ..c });
                return None;
            }
            there(away);
            self.phase = Phase::Done;
            return Some(Ok(()));
        }
        let elapsed = (self.ms)().saturating_sub(c.since);
        if elapsed >= CAMERA_MOST_MS {
            self.phase = Phase::Done;
            return Some(Err(format!("go {}: the camera stayed {m:.1} m from the player for {elapsed} ms", self.stop.name)));
        }
        if c.near == 0 {
            if !c.walked {
                tracing::info!("{} the camera is {m:.1} m from the player: walking until it follows, {}", self.label(), stamp(frame));
                c.walked = true;
            }
            for (control, value) in WALK {
                world.press(control, value);
            }
        }
        self.phase = Phase::Camera(c);
        None
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::scene::world::{Fake, Ped};

    thread_local! {
        static TICK_MS: Cell<u128> = const { Cell::new(0) };
    }

    fn now() -> u128 {
        TICK_MS.with(Cell::get)
    }

    fn stop(z: Height) -> Stop {
        Stop { name: "a".into(), x: 100.0, y: 200.0, z, heading: None }
    }

    #[test]
    fn the_wait_ends_on_collision_and_a_quiet_window_not_before_the_least() {
        let mut load = Load::new(0, Some(1_000));
        assert_eq!(load.tick(500, Some(1_010), true).1, Loaded::Waiting);
        let (closed, verdict) = load.tick(1_000, Some(1_020), true);
        assert_eq!(closed, Some(Some(20)));
        // Quiet and loaded, but under the least wait.
        assert_eq!(verdict, Loaded::Waiting);
        assert_eq!(load.tick(1_999, Some(1_030), true).1, Loaded::Waiting);
        assert_eq!(load.tick(2_000, Some(1_030), true).1, Loaded::Ready);
    }

    #[test]
    fn the_wait_holds_while_textures_still_stream() {
        let mut load = Load::new(0, Some(0));
        let mut count = 0;
        let mut ms = 0;
        let ready_at = loop {
            ms += 33;
            // 1,000 reads a second for 5 s, then 10.
            count += if ms < 5_000 { 33 } else { 1 };
            if load.tick(ms, Some(count), true).1 == Loaded::Ready {
                break ms;
            }
            assert!(ms < LOAD_MOST_MS, "never ready");
        };
        assert!(ready_at >= 6_000, "ready at {ready_at} ms while still busy");
    }

    #[test]
    fn the_wait_gives_up_without_collision() {
        let mut load = Load::new(0, Some(0));
        let mut ms = 0;
        let verdict = loop {
            ms += 33;
            match load.tick(ms, Some(0), false).1 {
                Loaded::Waiting => {}
                v => break v,
            }
        };
        assert_eq!(verdict, Loaded::TimedOut);
        assert!((LOAD_MOST_MS..LOAD_MOST_MS + 33).contains(&ms));
    }

    #[test]
    fn without_the_count_collision_and_the_least_wait_decide() {
        let mut load = Load::new(0, None);
        assert_eq!(load.tick(1_000, None, true), (Some(None), Loaded::Waiting));
        assert_eq!(load.tick(2_000, None, true).1, Loaded::Ready);
    }

    /// Ticks at `ms_per_tick` until the go ends; gives its end and the ticks it took.
    fn run(go: &mut Go, world: &dyn World, ms_per_tick: u128, most: u32) -> (Option<Result<(), String>>, u32) {
        for frame in 0..most {
            TICK_MS.with(|c| c.set(u128::from(frame) * ms_per_tick));
            if let Some(end) = go.tick(frame, world, false) {
                return (Some(end), frame);
            }
        }
        (None, most)
    }

    #[test]
    fn a_go_to_the_ground_is_placed_then_waits_out_the_least_load_time() {
        TICK_MS.with(|c| c.set(0));
        let world = Fake::default();
        let mut go = Go::new(stop(Height::Feet(3.0)), now);
        let (end, frame) = run(&mut go, &world, 100, 1_000);
        assert_eq!(end, Some(Ok(())));
        assert_eq!(*world.did.borrow(), ["go 100 200"]);
        // Placed at tick 0, seen there on the third tick after, the load wait
        // begun on the next (at 400 ms) and ended 2 s on, at tick 24.
        assert_eq!(frame, 24);
    }

    #[test]
    fn a_go_into_the_air_ends_when_nothing_is_below() {
        TICK_MS.with(|c| c.set(0));
        let world = Fake::default();
        let mut go = Go::new(stop(Height::Air(None)), now);
        // The fake leaves the player at the height it was asked for: held in the air.
        let (end, frame) = run(&mut go, &world, 100, 1_000);
        assert_eq!(end, Some(Ok(())));
        assert!(frame >= STILL_TICKS, "ended at tick {frame}");
    }

    #[test]
    fn the_walk_uses_the_titles_own_names_for_forward() {
        let names = ["INPUT_MOVE_UP_ONLY", "INPUT_MOVE_UD"];
        assert_eq!(WALK.map(|(control, _)| control), names.map(crate::scene::joaat));
    }

    #[test]
    fn a_camera_left_behind_is_brought_along_and_the_player_put_back_on_the_spot() {
        TICK_MS.with(|c| c.set(0));
        let world = Fake::default();
        world.camera.set(Some([2201.7, 1547.7, 30.0]));
        world.follows_after.set(20);
        let mut go = Go::new(stop(Height::Feet(3.0)), now);
        let (end, _) = run(&mut go, &world, 100, 1_000);
        assert_eq!(end, Some(Ok(())));
        assert_eq!(*world.did.borrow(), ["go 100 200", "go 100 200"], "walked off the spot, then put back");
        assert_eq!(world.at.get(), [100.0, 200.0, 3.0]);
        assert_eq!(world.presses.get(), 20, "no press once the camera follows");
        assert!(camera_away(&world).is_some_and(|m| m < CAMERA_M));
    }

    #[test]
    fn a_camera_already_by_the_player_costs_no_walk() {
        TICK_MS.with(|c| c.set(0));
        let world = Fake::default();
        world.camera.set(Some([0.0; 3]));
        let mut go = Go::new(stop(Height::Feet(3.0)), now);
        let (end, _) = run(&mut go, &world, 100, 1_000);
        assert_eq!(end, Some(Ok(())));
        assert_eq!((world.presses.get(), world.did.borrow().len()), (0, 1));
    }

    /// With a heading the camera is put behind the player, once, when the player stands on the spot for good.
    #[test]
    fn a_heading_turns_the_camera_too() {
        TICK_MS.with(|c| c.set(0));
        let world = Fake::default();
        world.camera.set(Some([2201.7, 1547.7, 30.0]));
        world.follows_after.set(20);
        let mut go = Go::new(Stop { heading: Some(90.0), ..stop(Height::Feet(3.0)) }, now);
        let (end, _) = run(&mut go, &world, 100, 1_000);
        assert_eq!(end, Some(Ok(())));
        assert_eq!(*world.did.borrow(), ["go 100 200", "go 100 200", "camera behind"]);
    }

    #[test]
    fn a_camera_that_never_follows_loses_the_go() {
        TICK_MS.with(|c| c.set(0));
        let world = Fake::default();
        world.camera.set(Some([5000.0, 200.0, 3.0]));
        world.follows_after.set(u32::MAX);
        let mut go = Go::new(stop(Height::Feet(3.0)), now);
        let (end, _) = run(&mut go, &world, 100, 1_000);
        let why = end.and_then(Result::err).expect("lost");
        assert!(why.starts_with("go a: the camera stayed "), "{why}");
    }

    /// An engine teleport that stays active and never moves the player.
    struct Away;

    impl World for Away {
        fn player(&self) -> Ped {
            [1, 2]
        }
        fn coords(&self, _: Ped) -> [f32; 3] {
            [0.0; 3]
        }
        fn request_collision(&self, _: [f32; 3]) {}
        fn max_wanted_level(&self, _: i32) {}
        fn invincible(&self, _: Ped, _: bool) {}
        fn teleport_active(&self) -> bool {
            true
        }
    }

    #[test]
    fn the_teleport_deadline_is_independent_of_tick_rate() {
        let cases = [(10, 4_501, false), (10, 6_000, false), (10, 6_001, true), (100, 600, false), (100, 601, true)];
        for (ms_per_tick, ticks, ended) in cases {
            let mut go = Go::new(stop(Height::Feet(30.0)), now);
            let (end, _) = run(&mut go, &Away, ms_per_tick, ticks);
            assert_eq!(end.is_some(), ended, "{ms_per_tick} ms x {ticks}: {end:?}");
            if let Some(end) = end {
                assert!(end.is_err(), "{end:?}");
            }
        }
    }

    #[test]
    fn a_lost_go_says_how_far_off_it_was() {
        let mut go = Go::new(stop(Height::Feet(30.0)), now);
        let (end, _) = run(&mut go, &Away, 100, 700);
        let why = end.and_then(Result::err).expect("lost");
        assert!(why.starts_with("go a: still moving after "), "{why}");
        assert!(why.contains("223.6 m"), "{why}");
    }
}
