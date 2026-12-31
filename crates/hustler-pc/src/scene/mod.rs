// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! A scene: a short file of steps run once the world is up (go to a place, set
//! the clock and the weather, wait, take a named shot), for a view that is the
//! same before and after a change: a visual bug becomes a file anyone reruns.
//! `LARP_SCENE=<file>` runs it; the grammar is at the top of
//! `docs/scenes/test-spot.txt`. It is a test harness, off unless asked for.
//!
//! Ported from PengVIn, GPL-3, crates/pengvin-loader/src/route/scene.rs (and
//! its scene/tests.rs), and from tour.rs for the number and height readers.
//! The pieces: `natives.rs` (the title's script natives and the tick they run
//! on), `world.rs` (what a scene asks of the world), `hold.rs` (the world held
//! still), `go.rs` (one `go`), `camera.rs` (a camera that stands where the
//! scene says).
//!
//! A shot is asked for here on the script tick and taken from a frame the window shows a little later
//! ([`crate::render::pictures`]), at full size; the scene waits for the file before its next step, so a
//! step after a shot never runs before the picture exists. The shots go to
//! `LARP_SCENE_SHOTS`, else the folder of `LARP_LOG_FILE`, else a `scenes`
//! folder beside the title's temp folder.
//!
//! `LARP_SCENE_END=quit` ends the title after the last step (as on a close);
//! the default, `stay`, lets the run go on with the world as it was before the
//! scene's holds.
//!
//! **Whoever sits there can take over at any time.** Pads, keys and mouse reach
//! the title while a scene runs as they always do. From the first touch to ten
//! seconds after the last one the scene lets go of the camera, of time and of
//! the player, does not mind where they are, and says so in the log: a picture
//! from then shows their view. It goes on with its steps, but the title does
//! not end under their hands: not before a minute without a touch.

mod camera;
mod go;
mod hold;
mod natives;
mod world;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use camera::Pose;
use go::{CAMERA_M, Go, Height, Stop};
use hold::Hold;
use world::{World, camera_away};

/// A shot not written in this long loses the run: the presenter stopped
/// presenting, or the picture was never read back.
const SHOT_MOST_MS: u128 = 30_000;
/// No pipeline may be asked for in this long before the PC renderer counts as ready.
const STILL_MS: u128 = 3_000;
/// Ticks the player ped must be there, and then ticks of the world after
/// that, before the first step (about eight seconds of frames).
const READY_TICKS: u32 = 60;
const AFTER_TICKS: u32 = 500;
/// The player has the controls until this long after the last touch ([`hustler_input::untouched_for`]).
const THEIRS: Duration = Duration::from_secs(10);
/// A title they have played does not end by itself before this long after it.
const STAYS: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
enum Step {
    Go(Stop),
    Clock(u32, u32),
    Weather(String),
    Wait(u128),
    Ready(u128),
    Shot(String),
    Freeze(bool),
    Empty(bool),
    HidePlayer(bool),
    /// Pictures are taken from there; none: from the title's camera, as after every `go`.
    Camera(Option<Pose>),
    /// The scene's camera goes there (X Y Z PITCH HEADING) in so many milliseconds, evenly, from where it stands; without a field of view that
    /// stays as it is. A flight is one of these after another.
    Fly(u128, [f32; 5], Option<f32>),
    /// A touch hands the controls to the player (as it does without this step), or not: a flight that is measured is not begun again.
    Touch(bool),
    /// The world is loaded around the scene's camera, wherever it is, or around the player.
    Focus(bool),
    /// What the log calls the flights from here on.
    Zone(String),
    /// Who is in the streets.
    Population(Population),
    /// A key is pressed so many times, as if the player did (for our panels, which keep it from the title once they are open).
    Key(u8, u32),
    /// One of the player's settings gets another value; their file does not hear of it.
    Set(String, String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Population {
    /// Whom the title puts there.
    Natural,
    /// Nobody.
    Off,
    /// The same as in the last run with this seed, as near as it can be had: all go, the title's random numbers begin at the seed, and the streets are
    /// filled at once. (After that everybody goes their way, by the time that passes.)
    Fixed(u64),
}

/// Before the streets are filled whoever was there has this long to go; and the filling is waited for at most so long.
const GONE_MS: u128 = 1_000;
const FILLED_MOST_MS: u128 = 11_000;

/// The keys a scene can press, by name.
const KEYS: [(&str, u8); 12] = [
    ("up", 0x26),
    ("down", 0x28),
    ("left", 0x25),
    ("right", 0x27),
    ("enter", 0x0d),
    ("escape", 0x1b),
    ("tab", 0x09),
    ("pageup", 0x21),
    ("pagedown", 0x22),
    ("delete", 0x2e),
    ("f9", 0x78),
    ("f10", 0x79),
];

/// How a scene ended.
#[derive(Debug, Clone, PartialEq)]
enum End {
    Done,
    Lost(String),
}

/// Where in the run a line of the log is, for reading it against the title's.
fn stamp(frame: u32) -> String {
    format!("title frame {frame}")
}

fn process_ms() -> u128 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis()
}

/// The number of a name, by which the title knows weathers and cameras (Jenkins' "one at a time", of small letters).
fn joaat(name: &str) -> u32 {
    let mut n = name.bytes().fold(0u32, |n, b| {
        let n = n.wrapping_add(b.to_ascii_lowercase().into());
        let n = n.wrapping_add(n << 10);
        n ^ n >> 6
    });
    n = n.wrapping_add(n << 3);
    n ^= n >> 11;
    n.wrapping_add(n << 15)
}

fn number(s: &str, what: &str) -> Result<f32, String> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite()).ok_or_else(|| format!("{what} `{s}` is not a number"))
}

fn height(s: &str) -> Result<Height, String> {
    let s = s.trim();
    match s.strip_prefix("air") {
        Some("") => Ok(Height::Air(None)),
        Some(h) => Ok(Height::Air(Some(number(h.trim_start_matches(':'), "air height")?))),
        None => Ok(Height::Feet(number(s, "z")?)),
    }
}

fn heading(s: &str) -> Result<Option<f32>, String> {
    if s.trim() == "-" {
        Ok(None)
    } else {
        number(s, "heading").map(Some)
    }
}

fn word_name(word: &str) -> bool {
    !word.is_empty() && !word.starts_with('.') && word.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn step(words: &[&str]) -> Result<Step, String> {
    let (&verb, rest) = words.split_first().ok_or("no step")?;
    let one = |what: &str| match rest {
        [word] => Ok(*word),
        _ => Err(format!("`{verb}` takes {what}, got {} words", rest.len())),
    };
    match verb {
        "go" => {
            if !(4..=5).contains(&rest.len()) {
                return Err(format!("`go` takes NAME X Y Z [HEADING|-], got {} words", rest.len()));
            }
            Ok(Step::Go(Stop {
                name: rest[0].into(),
                x: number(rest[1], "x")?,
                y: number(rest[2], "y")?,
                z: height(rest[3])?,
                heading: rest.get(4).map(|h| heading(h)).transpose()?.flatten(),
            }))
        }
        "clock" => {
            let text = one("H:MM")?;
            let (h, m) = text.split_once(':').unwrap_or((text, "0"));
            match (h.parse::<u32>(), m.parse::<u32>()) {
                (Ok(h), Ok(m)) if h < 24 && m < 60 => Ok(Step::Clock(h, m)),
                _ => Err(format!("clock `{text}` is not H:MM from 0:00 to 23:59")),
            }
        }
        "weather" => {
            let name = one("a weather's name")?;
            if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err(format!("weather `{name}` is not a name"));
            }
            if name.bytes().all(|b| b.is_ascii_digit()) && name.parse::<u32>().is_err() {
                return Err(format!("weather {name}: no hash of a weather's name is so large"));
            }
            Ok(Step::Weather(name.to_ascii_lowercase()))
        }
        "wait" => {
            let seconds = number(one("SECONDS")?, "seconds")?;
            if !(0.0..=3600.0).contains(&seconds) {
                return Err(format!("wait {seconds}: want 0 to 3600 seconds"));
            }
            Ok(Step::Wait((f64::from(seconds) * 1000.0).round() as u128))
        }
        "ready" => {
            let seconds = number(one("SECONDS")?, "seconds")?;
            if !(0.0..=3600.0).contains(&seconds) {
                return Err(format!("ready {seconds}: want 0 to 3600 seconds"));
            }
            Ok(Step::Ready((f64::from(seconds) * 1000.0).round() as u128))
        }
        "shot" => {
            let name = one("NAME")?;
            if !word_name(name) {
                return Err(format!("shot `{name}`: a name is letters, digits, `_`, `-` and `.`, not first"));
            }
            Ok(Step::Shot(name.into()))
        }
        "freeze" => match rest {
            [] | ["on"] => Ok(Step::Freeze(true)),
            ["off"] => Ok(Step::Freeze(false)),
            _ => Err("`freeze` takes nothing, on or off".into()),
        },
        "player" => match rest {
            ["hide"] => Ok(Step::HidePlayer(true)),
            ["show"] => Ok(Step::HidePlayer(false)),
            _ => Err("`player` takes hide or show".into()),
        },
        "camera" => match rest {
            ["off"] => Ok(Step::Camera(None)),
            [x, y, z, pitch, heading, fov @ ..] if fov.len() <= 1 => Ok(Step::Camera(Some(Pose {
                at: [number(x, "x")?, number(y, "y")?, number(z, "z")?],
                pitch: number(pitch, "pitch")?,
                heading: number(heading, "heading")?,
                fov: fov.first().map_or(Ok(50.0), |f| number(f, "field of view"))?,
            }))),
            _ => Err("`camera` takes X Y Z PITCH HEADING [FIELD-OF-VIEW], or off".into()),
        },
        "fly" => match rest {
            [seconds, x, y, z, pitch, heading, fov @ ..] if fov.len() <= 1 => {
                let seconds = number(seconds, "seconds")?;
                if !(0.0..=3600.0).contains(&seconds) {
                    return Err(format!("fly: {seconds} seconds, want 0 to 3600"));
                }
                let to = [number(x, "x")?, number(y, "y")?, number(z, "z")?, number(pitch, "pitch")?, number(heading, "heading")?];
                Ok(Step::Fly((f64::from(seconds) * 1000.0).round() as u128, to, fov.first().map(|f| number(f, "field of view")).transpose()?))
            }
            _ => Err("`fly` takes SECONDS X Y Z PITCH HEADING [FIELD-OF-VIEW]".into()),
        },
        "touch" => match rest {
            ["on"] => Ok(Step::Touch(true)),
            ["off"] => Ok(Step::Touch(false)),
            _ => Err("`touch` takes on or off".into()),
        },
        "focus" => match rest {
            ["on"] => Ok(Step::Focus(true)),
            ["off"] => Ok(Step::Focus(false)),
            _ => Err("`focus` takes on or off".into()),
        },
        "zone" => {
            let name = one("NAME")?;
            if !word_name(name) {
                return Err(format!("zone `{name}`: want letters, digits, _, - and ."));
            }
            Ok(Step::Zone(name.into()))
        }
        "population" => match rest {
            ["natural"] => Ok(Step::Population(Population::Natural)),
            ["off"] => Ok(Step::Population(Population::Off)),
            ["fixed"] => Ok(Step::Population(Population::Fixed(1))),
            ["fixed", seed] => Ok(Step::Population(Population::Fixed(seed.parse().map_err(|_| format!("population: the seed `{seed}` is no whole number"))?))),
            _ => Err("`population` takes natural, off or fixed [SEED]".into()),
        },
        "empty" => match rest {
            [] | ["on"] => Ok(Step::Empty(true)),
            ["off"] => Ok(Step::Empty(false)),
            _ => Err("`empty` takes nothing, on or off".into()),
        },
        "key" => {
            let (&name, times) = rest.split_first().ok_or("`key` takes NAME [TIMES]")?;
            let vk = KEYS.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).ok_or_else(|| format!("no key is called `{name}` here"))?.1;
            let times = match times {
                [] => 1,
                [n] => n.parse().ok().filter(|n| (1..=100).contains(n)).ok_or_else(|| format!("key {name}: want 1 to 100 times, not `{n}`"))?,
                _ => return Err("`key` takes NAME [TIMES]".into()),
            };
            Ok(Step::Key(vk, times))
        }
        "set" => match rest {
            // (Some values are of several words: "2 levels down".)
            [key, value @ ..] if !value.is_empty() => Ok(Step::Set((*key).into(), value.join(" "))),
            _ => Err("`set` takes KEY VALUE, as in settings.ini".into()),
        },
        _ => Err(format!("`{verb}` is not a step: go, clock, weather, wait, ready, shot, camera, fly, touch, focus, zone, population, freeze, empty, player, key or set")),
    }
}

fn parse(text: &str) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    let mut names = std::collections::HashSet::new();
    for (n, line) in text.lines().enumerate() {
        let words: Vec<&str> = line.split('#').next().unwrap_or_default().split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let at = |e: String| format!("line {}: {e}", n + 1);
        let step = step(&words).map_err(at)?;
        if let Step::Shot(name) = &step
            && !names.insert(name.clone())
        {
            return Err(at(format!("a second shot named `{name}`")));
        }
        steps.push(step);
    }
    if steps.is_empty() {
        return Err("no steps".into());
    }
    Ok(steps)
}

/// The presenter's side of a shot: asked for by path, answered when the file
/// is written.
trait Pictures: Send {
    fn ask(&mut self, path: &Path);
    /// `None` while the picture is not written; then how it went, once.
    fn answer(&mut self, path: &Path) -> Option<Result<(), String>>;
}

/// What the window shows ([`crate::render::pictures`]).
struct Screen;

impl Pictures for Screen {
    fn ask(&mut self, path: &Path) {
        let frame = crate::render::pictures::want(path);
        tracing::info!("scene: the picture will be of frame {frame}");
    }

    fn answer(&mut self, path: &Path) -> Option<Result<(), String>> {
        crate::render::pictures::there(path)
    }
}

enum Doing {
    /// The player ped is up; the world gets `AFTER_TICKS` more.
    World(u32),
    Next,
    Go(Box<Go>),
    Wait { until_ms: u128 },
    /// The streets are filled: since when, with which seed, and whether it was asked for.
    Fill { since_ms: u128, seed: u64, asked: bool },
    /// One leg of a flight: the camera is on its way.
    Fly { from: Pose, to: Pose, began_ms: u128, ms: u128 },
    /// Until the PC renderer has every pipeline it asked for, for [`STILL_MS`] together (`since_ms`), or that long.
    Ready { until_ms: u128, since_ms: Option<u128> },
    Shot { name: String, path: PathBuf, since_ms: u128 },
    Done,
}

struct Scene {
    steps: Vec<Step>,
    next: usize,
    doing: Doing,
    ready: u32,
    shots: PathBuf,
    pictures: Box<dyn Pictures>,
    ms: fn() -> u128,
    hold: Hold,
    /// A `go` of this scene has put the player somewhere.
    went: bool,
    /// Where the scene is, by its last `go`, and what time it is there.
    place: Option<go::Stop>,
    clock: Option<(u32, u32)>,
    /// The player had the controls since the scene was last at its place; and it is on its way back there.
    strayed: bool,
    returns: bool,
    /// How long ago the player last touched the controls.
    touched: fn() -> Option<Duration>,
    /// They have them.
    theirs: bool,
    /// `touch off`: a touch hands nothing over.
    deaf: bool,
    /// When the last leg of a flight was over, by the file.
    flown_ms: Option<u128>,
    /// A flight is under way: when it began, and its legs so far.
    flight: Option<(u128, u32)>,
    /// What the log calls the flights, if not by the last `go`.
    zone: Option<String>,
    score: Score,
}

/// The frames of the flights, as the title's scripts see them: one tick a frame.
#[derive(Default)]
struct Score {
    last: Option<Instant>,
    /// Of the flight under way, in milliseconds; and of all before it, and how many those were.
    frames: Vec<f32>,
    all: Vec<f32>,
    flights: u32,
    /// How often the title had taken the picture when the flight began.
    taken: u32,
}

impl Score {
    fn frame(&mut self, flying: bool) {
        let now = Instant::now();
        let was = self.last.replace(now);
        if let Some(was) = was.filter(|_| flying) {
            self.add((now - was).as_secs_f32() * 1000.0);
        }
    }

    fn add(&mut self, ms: f32) {
        self.frames.push(ms);
    }

    /// The flight is over: what is said of it.
    fn ends(&mut self) -> String {
        let said = numbers(&self.frames);
        self.all.append(&mut self.frames);
        self.flights += 1;
        said
    }
}

/// What the frames of a flight say. "1 % low": the frames a second of the slowest hundredth of the frames, together (and the slowest thousandth).
fn numbers(frames: &[f32]) -> String {
    if frames.is_empty() {
        return "no frames".into();
    }
    let mut slowest_first = frames.to_vec();
    slowest_first.sort_by(|a, b| b.total_cmp(a));
    let (count, whole) = (frames.len(), frames.iter().map(|&ms| f64::from(ms)).sum::<f64>().max(0.001));
    let low = |part: usize| {
        let n = count.div_ceil(part);
        n as f64 * 1000.0 / slowest_first[..n].iter().map(|&ms| f64::from(ms)).sum::<f64>().max(0.001)
    };
    format!(
        "{count} frames in {:.1} s, {:.1} fps, 1% low {:.1}, 0.1% low {:.1}, median {:.1} ms, 99th percentile {:.1} ms, longest {:.1} ms, over 25 ms: {}",
        whole / 1000.0,
        count as f64 * 1000.0 / whole,
        low(100),
        low(1000),
        slowest_first[count / 2],
        slowest_first[(count / 100).min(count - 1)],
        slowest_first[0],
        frames.iter().filter(|&&ms| ms > 25.0).count()
    )
}

impl Scene {
    fn new(steps: Vec<Step>, shots: &Path, pictures: Box<dyn Pictures>, ms: fn() -> u128, touched: fn() -> Option<Duration>) -> Self {
        let shots = shots.to_path_buf();
        Scene { steps, next: 0, doing: Doing::World(0), ready: 0, shots, pictures, ms, hold: Hold::default(), went: false, place: None, clock: None, strayed: false, returns: false, touched, theirs: false, deaf: false, flown_ms: None, flight: None, zone: None, score: Score::default() }
    }

    /// What the log calls the place the scene is at.
    fn here(&self) -> String {
        self.zone.clone().or_else(|| self.place.as_ref().map(|stop| stop.name.to_string())).unwrap_or_default()
    }

    /// Another leg follows. (The hour and the weather change under way: neither ends a flight.)
    fn flies_on(&self) -> bool {
        let mut next = self.steps.get(self.next..).unwrap_or_default().iter();
        next.find(|s| !matches!(s, Step::Clock(..) | Step::Weather(_))).is_some_and(|s| matches!(s, Step::Fly(..)))
    }

    /// The scene is over, and nobody plays.
    fn may_end(&self) -> bool {
        matches!(self.doing, Doing::Done) && (self.deaf || (self.touched)().is_none_or(|ago| ago >= STAYS))
    }

    /// One script tick. Gives how the scene ended, once, on the tick it ends.
    fn tick(&mut self, frame: u32, ped_exists: bool, world: &dyn World) -> Option<End> {
        self.score.frame(self.flight.is_some());
        // (The scripts that start tests read these two lines: a game that is played in is not closed.)
        let theirs = !self.deaf && (self.touched)().is_some_and(|ago| ago < THEIRS);
        if theirs != self.theirs {
            tracing::info!("scene: the player {} the controls, {}", if theirs { "takes" } else { "has left" }, stamp(frame));
            self.theirs = theirs;
        }
        self.strayed |= theirs;
        if matches!(self.doing, Doing::Done) {
            return None;
        }
        if !ped_exists {
            if self.ready >= READY_TICKS {
                tracing::info!("scene: the player ped is gone, {}; waiting for it again", stamp(frame));
            }
            self.ready = 0;
            return None;
        }
        self.ready = self.ready.saturating_add(1);
        if self.ready < READY_TICKS {
            return None;
        }
        self.come_back(frame, world);
        self.hold.set_theirs(theirs || self.returns);
        let held = self.hold.tick(world);
        let end = held.map_or_else(|why| Some(End::Lost(why)), |()| self.step(frame, world));
        if end.is_some() {
            self.hold.release(world);
            let at = world.coords(world.player());
            tracing::info!("scene: the player ends at x={:.3} y={:.3} z={:.3}, {}", at[0], at[1], at[2], stamp(frame));
            self.doing = Doing::Done;
        }
        end
    }

    /// A player who has left the controls may be anywhere, and the title's camera with them, or still where the save was loaded: the scene goes to
    /// its place again, by the title's own time and camera, before it goes on. (A wait begins again there.)
    fn come_back(&mut self, frame: u32, world: &dyn World) {
        if !self.strayed || self.theirs {
            return;
        }
        match self.doing {
            Doing::Wait { .. } | Doing::Ready { .. } if self.place.is_some() => self.next -= 1,
            Doing::Next | Doing::Wait { .. } | Doing::Ready { .. } => {}
            // (A `go` under way is done first, and a picture.)
            _ => return,
        }
        self.strayed = false;
        let Some(stop) = self.place.clone() else { return };
        tracing::info!("scene: back to {}, {}", stop.name, stamp(frame));
        if let Some((h, m)) = self.clock {
            world.set_clock(h, m);
        }
        self.returns = true;
        self.doing = Doing::Go(Box::new(Go::new(stop, self.ms)));
    }

    fn step(&mut self, frame: u32, world: &dyn World) -> Option<End> {
        loop {
            match &mut self.doing {
                Doing::World(ticks) => {
                    *ticks += 1;
                    if *ticks < AFTER_TICKS {
                        return None;
                    }
                    world.max_wanted_level(0);
                    tracing::info!("scene: the world is up, {} step(s), {}", self.steps.len(), stamp(frame));
                    self.doing = Doing::Next;
                }
                Doing::Next => {
                    let Some(step) = self.steps.get(self.next).cloned() else {
                        if self.score.flights > 0 {
                            tracing::info!("scene: score all: {}; {} flight(s)", numbers(&self.score.all), self.score.flights);
                        }
                        tracing::info!("scene: done, {}", stamp(frame));
                        return Some(End::Done);
                    };
                    self.next += 1;
                    let now = (self.ms)();
                    match step {
                        Step::Go(stop) => {
                            // (A `go` waits for the title's camera to come along.)
                            self.hold.set_camera(None);
                            self.place = Some(stop.clone());
                            self.doing = Doing::Go(Box::new(Go::new(stop, self.ms)));
                        }
                        Step::Camera(from) => self.hold.set_camera(from),
                        Step::Fly(ms, to, fov) => {
                            let Some(from) = self.hold.camera() else {
                                return Some(End::Lost("fly: the scene has no camera of its own to fly (a `camera` step comes first)".into()));
                            };
                            let to = Pose { at: [to[0], to[1], to[2]], pitch: to[3], heading: to[4], fov: fov.unwrap_or(from.fov) };
                            // (A leg begins when the one before it was over by the file, not a frame later, however long that frame was: a flight
                            // takes as long as its legs say, and after a long frame the camera is as far on as the time is.)
                            let began_ms = match (self.flight, self.flown_ms.take()) {
                                (Some(_), Some(over)) => over,
                                (None, Some(over)) if now.saturating_sub(over) <= LEG_LATE_MS => over,
                                _ => now,
                            };
                            if self.flight.is_none() {
                                tracing::info!("scene: a flight begins at {}, {}", self.here(), stamp(frame));
                                self.score.taken = camera::times_taken();
                                self.flight = Some((began_ms, 0));
                            }
                            self.doing = Doing::Fly { from, to, began_ms, ms };
                        }
                        Step::Touch(on) => {
                            tracing::info!("scene: a touch hands the controls over: {on}, {}", stamp(frame));
                            self.deaf = !on;
                        }
                        Step::Focus(on) => {
                            self.hold.set_follows(on);
                            // (The scene is where its camera is from now on: the player's place says nothing about a picture.)
                            self.went &= !on;
                        }
                        Step::Population(Population::Natural) => self.hold.set_density(None),
                        Step::Population(Population::Off) => {
                            world.clear_population();
                            self.hold.set_density(Some(0.0));
                            tracing::info!("scene: nobody in the streets, {}", stamp(frame));
                        }
                        Step::Population(Population::Fixed(seed)) => {
                            world.clear_population();
                            if !world.seed(seed) {
                                return Some(End::Lost("population: the title's random generator is not where it should be".into()));
                            }
                            self.hold.set_density(Some(1.0));
                            self.doing = Doing::Fill { since_ms: now, seed, asked: false };
                        }
                        Step::Zone(name) => {
                            tracing::info!("scene: zone {name}, {}", stamp(frame));
                            self.zone = Some(name);
                        }
                        Step::Key(vk, times) => (0..times).for_each(|_| crate::system::window::press(vk)),
                        Step::Set(key, value) => {
                            if let Err(why) = crate::settings::try_out(&key, &value) {
                                return Some(End::Lost(format!("set {key} {value}: {why}")));
                            }
                        }
                        Step::Clock(h, m) => {
                            world.set_clock(h, m);
                            self.clock = Some((h, m));
                            let (nh, nm) = world.clock();
                            tracing::info!("scene: clock set to {h:02}:{m:02}, reads {nh:02}:{nm:02}, {}", stamp(frame));
                        }
                        Step::Weather(name) => {
                            // (A number is the hash itself, as a route of the earlier layer's benchmark has it.)
                            match name.parse::<u32>() {
                                Ok(hash) => world.weather_is(hash),
                                Err(_) => world.set_weather(joaat(&name)),
                            }
                            tracing::info!("scene: weather {name}, {}", stamp(frame));
                        }
                        Step::Wait(ms) => self.doing = Doing::Wait { until_ms: now + ms },
                        Step::Ready(ms) => self.doing = Doing::Ready { until_ms: now + ms, since_ms: None },
                        // (A save that time stands still in does not come to its end, and the title says so in front of everything.)
                        Step::Freeze(true) if world.saving() => {
                            self.next -= 1;
                            return None;
                        }
                        Step::Freeze(on) => {
                            self.hold.set_frozen(on);
                            tracing::info!("scene: freeze {on}, {}", stamp(frame));
                        }
                        Step::HidePlayer(on) => {
                            self.hold.set_hidden(on);
                            tracing::info!("scene: player hidden {on}, {}", stamp(frame));
                        }
                        Step::Empty(on) => {
                            self.hold.set_empty(on);
                            tracing::info!("scene: empty streets {on}, {}", stamp(frame));
                        }
                        Step::Shot(name) => {
                            if let Some(m) = camera_away(world) {
                                let whose = if self.theirs { " (the player's own view)" } else { "" };
                                tracing::info!("scene: shot {name}: the camera is {m:.1} m from the player{whose}, {}", stamp(frame));
                                // A picture of another place than the one the scene went to measures nothing.
                                if self.went && m > CAMERA_M && !self.theirs {
                                    return Some(End::Lost(format!("shot {name}: the camera is {m:.1} m from the player")));
                                }
                            }
                            // Nor does one that the scene's own camera did not take.
                            if let (Some(own), Some(shown), false) = (self.hold.camera(), world.camera(), self.theirs)
                                && self.hold.follows()
                            {
                                let m = (0..3).map(|i| (own.at[i] - shown[i]).powi(2)).sum::<f32>().sqrt();
                                if m > CAMERA_M {
                                    return Some(End::Lost(format!("shot {name}: the picture is from {m:.1} m beside the scene's camera")));
                                }
                            }
                            let path = self.shots.join(format!("{name}.png"));
                            tracing::info!("scene: shot {name} asked for {}, {}", path.display(), stamp(frame));
                            self.pictures.ask(&path);
                            crate::render::contact_sheet(&path.with_extension(""));
                            self.doing = Doing::Shot { name, path, since_ms: now };
                        }
                    }
                }
                Doing::Go(go) => match go.tick(frame, world, self.theirs) {
                    None => return None,
                    Some(Ok(())) => {
                        self.went = true;
                        self.returns = false;
                        self.doing = Doing::Next;
                    }
                    Some(Err(why)) if self.theirs => {
                        tracing::info!("scene: {why}: the player has the controls, so on with the next step, {}", stamp(frame));
                        self.returns = false;
                        self.doing = Doing::Next;
                    }
                    Some(Err(why)) => return Some(End::Lost(why)),
                },
                Doing::Wait { until_ms } => {
                    if (self.ms)() < *until_ms {
                        return None;
                    }
                    self.doing = Doing::Next;
                }
                Doing::Fill { since_ms, seed, asked } => {
                    let went = (self.ms)().saturating_sub(*since_ms);
                    if !*asked {
                        if went >= GONE_MS {
                            // (Once more: whoever went and came meanwhile drew from the same numbers.)
                            world.seed(*seed);
                            world.fill_population();
                            *asked = true;
                        }
                        return None;
                    }
                    let filled = world.population_filled();
                    if !filled && went < FILLED_MOST_MS {
                        return None;
                    }
                    let how = if filled { "" } else { " (not said to be done; on all the same)" };
                    tracing::info!("scene: the streets are filled from seed {seed} after {:.1} s{how}, {}", went as f64 / 1000.0, stamp(frame));
                    self.doing = Doing::Next;
                }
                Doing::Fly { from, to, began_ms, ms } => {
                    let (from, to, ends, ms) = (*from, *to, *began_ms + *ms, *ms);
                    let now = (self.ms)();
                    let speed = speed(&from, &to, ms);
                    if now < ends {
                        self.hold.fly_camera(between(&from, &to, 1.0 - (ends - now) as f32 / ms as f32), speed);
                        return None;
                    }
                    let flies_on = self.flies_on();
                    if flies_on {
                        self.hold.fly_camera(to, speed);
                    } else {
                        self.hold.set_camera(Some(to));
                    }
                    self.flown_ms = Some(ends);
                    if let Some((_, legs)) = &mut self.flight {
                        *legs += 1;
                    }
                    if !flies_on
                        && let Some((began, legs)) = self.flight.take()
                    {
                        tracing::info!("scene: the flight ends: {legs} leg(s) in {:.3} s, {}", (ends - began) as f64 / 1000.0, stamp(frame));
                        let (here, taken) = (self.here(), camera::times_taken() - self.score.taken);
                        tracing::info!("scene: score {here}: {}; picture taken back {taken} time(s)", self.score.ends());
                    }
                    self.doing = Doing::Next;
                }
                Doing::Ready { until_ms, since_ms } => {
                    let (now, waiting) = ((self.ms)(), crate::render::pipelines_waiting());
                    let shown = world.shown();
                    let since = if waiting == 0 && shown { *since_ms.get_or_insert(now) } else { now };
                    if waiting != 0 || !shown {
                        *since_ms = None;
                    }
                    if now < *until_ms && now - since < STILL_MS {
                        return None;
                    }
                    let dark = if shown { "" } else { ", and the title has the screen dark" };
                    tracing::info!("scene: {waiting} pipelines still to be made{dark}, {}", stamp(frame));
                    self.doing = Doing::Next;
                }
                Doing::Shot { name, path, since_ms } => match self.pictures.answer(path) {
                    Some(Ok(())) => {
                        tracing::info!("scene: shot {name} written to {}, {}", path.display(), stamp(frame));
                        self.doing = Doing::Next;
                    }
                    Some(Err(why)) => return Some(End::Lost(format!("shot {name}: {why}"))),
                    None if (self.ms)().saturating_sub(*since_ms) >= SHOT_MOST_MS => {
                        return Some(End::Lost(format!("shot {name}: not written in {} s", SHOT_MOST_MS / 1000)));
                    }
                    None => return None,
                },
                Doing::Done => return None,
            }
        }
    }
}

/// A flight that follows another at once (a `zone` between the two) begins when that one was over, if that is no longer ago than this; else now.
const LEG_LATE_MS: u128 = 250;

/// How fast a leg is flown, in metres a second. (Faster than anything drives or flies here is a jump, and no speed.)
fn speed(from: &Pose, to: &Pose, ms: u128) -> [f32; 3] {
    let by = [0, 1, 2].map(|i| (to.at[i] - from.at[i]) / (ms.max(1) as f32 / 1000.0));
    if by.iter().any(|v| v.abs() > 150.0) { [0.0; 3] } else { by }
}

/// The pose `part` of the way (0 to 1) from one to the other; the heading turns the short way round.
fn between(from: &Pose, to: &Pose, part: f32) -> Pose {
    let mix = |a: f32, b: f32| a + (b - a) * part;
    let turn = (to.heading - from.heading + 540.0).rem_euclid(360.0) - 180.0;
    Pose { at: [0, 1, 2].map(|i| mix(from.at[i], to.at[i])), pitch: mix(from.pitch, to.pitch), heading: from.heading + turn * part, fov: mix(from.fov, to.fov) }
}

static SCENE: Mutex<Option<Scene>> = Mutex::new(None);
/// `LARP_SCENE_END=quit`: the title ends after the scene does.
static QUIT: AtomicBool = AtomicBool::new(false);

/// One tick on the title's script thread (`natives.rs`).
fn tick(frame: u32, ped_exists: bool, world: &dyn World) {
    let may_end = {
        let Ok(mut scene) = SCENE.try_lock() else { return };
        let Some(scene) = scene.as_mut() else { return };
        match scene.tick(frame, ped_exists, world) {
            Some(End::Done) => tracing::info!("scene: finished"),
            Some(End::Lost(why)) => tracing::error!("scene: lost: {why}"),
            None => {}
        }
        scene.may_end()
    };
    if may_end && QUIT.swap(false, Ordering::Relaxed) {
        tracing::info!("scene: the title ends (LARP_SCENE_END=quit)");
        crate::system::end("the scene has ended");
    }
}

/// The scene file, read (at most 1 MiB) and parsed.
fn read(file: &Path) -> Result<Vec<Step>, String> {
    use std::io::Read;
    let mut content = String::new();
    std::fs::File::open(file).map_err(|e| e.to_string())?.take(1_048_577).read_to_string(&mut content).map_err(|e| e.to_string())?;
    if content.len() > 1_048_576 {
        return Err("the scene is over 1 MiB".into());
    }
    parse(&content)
}

/// Where the shots go: `LARP_SCENE_SHOTS`; else the folder of the run's log
/// file (`LARP_LOG_FILE`); else `scenes` in `fallback`.
fn shots_folder(shots: Option<std::ffi::OsString>, log_file: Option<std::ffi::OsString>, fallback: &Path) -> PathBuf {
    if let Some(shots) = shots.filter(|s| !s.is_empty()) {
        return PathBuf::from(shots);
    }
    if let Some(parent) = log_file.as_deref().map(Path::new).and_then(Path::parent).filter(|p| !p.as_os_str().is_empty()) {
        return parent.to_path_buf();
    }
    fallback.join("scenes")
}

/// Whether the title ends with the scene: the words of `LARP_SCENE_END`.
fn quits(end: Option<&str>) -> bool {
    end == Some("quit")
}

/// With `LARP_SCENE=<file>`, puts the scene's hook in the title image at
/// `base` (of the build with this BLAKE3 hash) and starts the scene; says on
/// the log why not if it cannot (the build is not the one the addresses are
/// for, the file is not a scene). Without it nothing at all is done. Call
/// before the title runs.
pub fn install(base: usize, info: &larp_pe::ImageInfo, fallback: &Path) {
    let Some(file) = std::env::var_os("LARP_SCENE").filter(|v| !v.is_empty()).map(PathBuf::from) else {
        return;
    };
    let steps = match read(&file) {
        Ok(steps) => steps,
        Err(why) => {
            tracing::error!("scene: not run: {}: {why}", file.display());
            return;
        }
    };
    let camera = || if steps.iter().any(|s| matches!(s, Step::Camera(Some(_)))) { camera::install(base, info.size_of_image as usize) } else { Ok(()) };
    if let Err(why) = natives::install(crate::title::BUILD, base, info).and_then(|()| camera()) {
        tracing::error!("scene: refused, not run: {why}");
        return;
    }
    let shots = shots_folder(std::env::var_os("LARP_SCENE_SHOTS"), std::env::var_os("LARP_LOG_FILE"), fallback);
    if let Err(why) = std::fs::create_dir_all(&shots) {
        tracing::warn!("scene: the shots folder {}: {why}", shots.display());
    }
    let end = larp_core::switch::word("LARP_SCENE_END", &["quit", "stay"]);
    QUIT.store(quits(end), Ordering::Relaxed);
    process_ms();
    tracing::info!(
        "scene: {} step(s) from {}, shots to {}, then {}",
        steps.len(),
        file.display(),
        shots.display(),
        if quits(end) { "the title ends" } else { "the run goes on" }
    );
    *SCENE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Scene::new(steps, &shots, Box::new(Screen), process_ms, hustler_input::untouched_for));
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::Arc;

    use super::world::Fake;
    use super::*;

    thread_local! {
        static NOW_MS: Cell<u128> = const { Cell::new(0) };
        /// When the player last touched the controls.
        static TOUCH_MS: Cell<Option<u128>> = const { Cell::new(None) };
    }

    fn now() -> u128 {
        NOW_MS.with(Cell::get)
    }

    fn touched() -> Option<Duration> {
        TOUCH_MS.with(Cell::get).map(|at| Duration::from_millis((now() - at) as u64))
    }

    /// A presenter that writes a picture `take` asks of the scene (its polls) after it is asked for, or
    /// fails it, and keeps what it was asked.
    struct Camera {
        take: u32,
        fails: bool,
        waited: u32,
        pending: Option<PathBuf>,
        asked: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl Pictures for Camera {
        fn ask(&mut self, path: &Path) {
            self.asked.lock().unwrap().push(path.to_path_buf());
            self.pending = Some(path.to_path_buf());
            self.waited = 0;
        }

        fn answer(&mut self, path: &Path) -> Option<Result<(), String>> {
            if self.pending.as_deref() != Some(path) {
                return None;
            }
            self.waited = self.waited.saturating_add(1);
            if self.waited < self.take {
                return None;
            }
            self.pending = None;
            Some(if self.fails { Err("disk full".into()) } else { Ok(()) })
        }
    }

    fn scene(text: &str, take: u32, fails: bool) -> (Scene, Arc<Mutex<Vec<PathBuf>>>) {
        NOW_MS.with(|c| c.set(0));
        TOUCH_MS.with(|c| c.set(None));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let camera = Camera { take, fails, waited: 0, pending: None, asked: asked.clone() };
        (Scene::new(parse(text).unwrap(), Path::new("/shots"), Box::new(camera), now, touched), asked)
    }

    /// Ticks at 100 ms a frame until the scene ends. Gives the end, the steps the world saw and the shots asked, in order.
    fn run(text: &str, take: u32, fails: bool) -> (End, Vec<String>, Vec<PathBuf>) {
        let (mut scene, asked) = scene(text, take, fails);
        let world = Fake::default();
        for frame in 0..10_000 {
            NOW_MS.with(|c| c.set(c.get() + 100));
            if let Some(end) = scene.tick(frame, true, &world) {
                return (end, world.did.take(), asked.lock().unwrap().clone());
            }
        }
        panic!("the scene never ended");
    }

    #[test]
    fn a_scene_runs_its_steps_in_order_and_ends_after_its_last_shot_is_written() {
        let text = "go dock 10 20 3 90\nclock 21:30\nweather am_rain\nwait 2\nshot dock-night\ngo pier 40 50 air\nshot pier";
        let (end, did, shots) = run(text, 3, false);
        assert_eq!(end, End::Done);
        let rain = joaat("am_rain");
        assert_eq!(did, ["go 10 20".to_owned(), "clock 21:30".into(), format!("weather {rain:#x}"), "go 40 50".into()]);
        assert_eq!(shots, [Path::new("/shots").join("dock-night.png"), Path::new("/shots").join("pier.png")]);
    }

    #[test]
    fn the_weather_is_the_joaat_hash_of_its_lower_case_name() {
        // The title's own hash of its clear-weather name.
        assert_eq!(joaat("AM_Sunny"), joaat("am_sunny"));
        assert_ne!(joaat("am_sunny"), joaat("am_rain"));
        assert_eq!(joaat(""), 0);
    }

    #[test]
    fn a_shot_from_elsewhere_than_the_place_gone_to_loses_the_run() {
        let far = |text: &str| {
            let (mut scene, asked) = scene(text, 1, false);
            let world = Fake::default();
            world.camera.set(Some([900.0, 0.0, 0.0]));
            for frame in 0..10_000 {
                NOW_MS.with(|c| c.set(c.get() + 100));
                // The camera follows at first, and stays behind from the wait on.
                world.follows_after.set(if matches!(scene.doing, Doing::Wait { .. }) { u32::MAX } else { world.follows_after.get() });
                if let Some(end) = scene.tick(frame, true, &world) {
                    return (end, asked.lock().unwrap().len());
                }
            }
            panic!("the scene never ended");
        };
        let (end, shots) = far("go dock 10 20 3\nwait 1\nshot a");
        assert!(matches!(&end, End::Lost(m) if m.starts_with("shot a: the camera is ")), "{end:?}");
        assert_eq!(shots, 0, "no picture of the wrong place");
        // With no `go` the view is the save's own, wherever its camera stands.
        assert_eq!(far("wait 1\nshot a"), (End::Done, 1));
    }

    #[test]
    fn a_step_after_a_shot_waits_for_the_file() {
        let (mut scene, asked) = scene("shot a\nclock 6:00", 200, false);
        let world = Fake::default();
        let mut frame = 0;
        while asked.lock().unwrap().is_empty() {
            frame += 1;
            assert!(frame < 2_000, "no shot asked");
            NOW_MS.with(|c| c.set(c.get() + 100));
            assert_eq!(scene.tick(frame, true, &world), None);
        }
        for _ in 0..50 {
            frame += 1;
            NOW_MS.with(|c| c.set(c.get() + 100));
            assert_eq!(scene.tick(frame, true, &world), None);
        }
        assert!(world.did.borrow().is_empty(), "a step ran before the shot was written: {:?}", world.did.borrow());
        let end = loop {
            frame += 1;
            assert!(frame < 5_000);
            NOW_MS.with(|c| c.set(c.get() + 100));
            if let Some(end) = scene.tick(frame, true, &world) {
                break end;
            }
        };
        assert_eq!(end, End::Done);
        assert_eq!(*world.did.borrow(), ["clock 6:0"]);
    }

    #[test]
    fn a_shot_that_fails_or_never_comes_loses_the_run() {
        for (name, take, fails, why) in [("failed", 2, true, "disk full"), ("never written", u32::MAX, false, "not written in 30 s")] {
            let (end, did, _) = run("shot a\nclock 6:00", take, fails);
            assert!(matches!(&end, End::Lost(m) if m.contains(why)), "case {name}: {end:?}");
            assert!(!did.iter().any(|d| d.starts_with("clock")), "case {name}: ran on after the shot: {did:?}");
        }
    }

    #[test]
    fn the_scene_waits_for_the_world_and_holds_while_the_ped_is_gone() {
        let (mut scene, _) = scene("clock 7:00", 1, false);
        let world = Fake::default();
        let up = READY_TICKS + AFTER_TICKS;
        for frame in 0..up - 2 {
            assert_eq!(scene.tick(frame, true, &world), None);
        }
        // The ped going away restarts its readiness, not the scene.
        assert_eq!(scene.tick(0, false, &world), None);
        for frame in 0..READY_TICKS - 1 {
            assert_eq!(scene.tick(frame, true, &world), None);
        }
        assert!(world.did.borrow().is_empty());
        assert_eq!(scene.tick(0, true, &world), Some(End::Done));
        assert_eq!(*world.did.borrow(), ["clock 7:0"]);
    }

    #[test]
    fn freeze_empty_and_hide_hold_the_world_until_the_scene_ends() {
        let text = "freeze on\nempty on\nplayer hide\nwait 1\nshot held";
        let (mut scene, _) = scene(text, 1, false);
        let world = Fake::default();
        let mut seen = Vec::new();
        for frame in 0..5_000 {
            NOW_MS.with(|c| c.set(c.get() + 100));
            let end = scene.tick(frame, true, &world);
            seen.extend(world.did.take());
            if end.is_some() {
                break;
            }
        }
        let order = |what: &str| seen.iter().position(|d| d == what).unwrap_or_else(|| panic!("no {what}: {seen:?}"));
        assert!(order("wind 0") < order("scale 0"));
        assert!(seen.contains(&"visible false".to_owned()));
        assert!(seen.contains(&"no population".to_owned()));
        assert!(seen.contains(&"clear".to_owned()));
        // The end gives time and wind back and shows the player again.
        assert!(seen.contains(&"scale 1".to_owned()) && seen.contains(&"wind -1".to_owned()), "{seen:?}");
        assert!(world.hidings.get() <= 1);
    }

    #[test]
    fn whoever_takes_the_controls_keeps_them_and_the_game_does_not_end_under_their_hands() {
        let text = "go dock 10 20 3 90\ncamera 1 2 3 -4 90\nfreeze on\nwait 30\ngo pier 40 50 6 90\nshot pier";
        let (mut scene, asked) = scene(text, 1, false);
        let world = Fake::default();
        let tick = |scene: &mut Scene, touches: bool| {
            NOW_MS.with(|c| c.set(c.get() + 100));
            if touches {
                TOUCH_MS.with(|c| c.set(Some(now())));
            }
            let end = scene.tick(1, true, &world);
            (end, world.did.take())
        };
        while !matches!(scene.doing, Doing::Wait { .. }) {
            assert_eq!(tick(&mut scene, false).0, None);
        }
        tick(&mut scene, false);
        assert_eq!(tick(&mut scene, false).1, ["from 1 2 3", "scale 0"], "the scene has the camera, and time stands still");
        // One touch, and all of it is theirs. (The camera they turn is far off by the scene's lights.)
        assert_eq!(tick(&mut scene, true).1, ["title cameras", "scale 1", "wind -1"]);
        world.camera.set(Some([900.0, 0.0, 0.0]));
        world.follows_after.set(u32::MAX);
        let (mut end, mut did) = (None, Vec::new());
        for n in 0..1_000 {
            let (now, more) = tick(&mut scene, n % 50 == 0);
            did.extend(more);
            end = end.or(now);
        }
        // It went on with its steps, but nobody walked them, turned their camera or stopped time, and their view lost nothing.
        assert_eq!((end, asked.lock().unwrap().len()), (Some(End::Done), 1));
        assert_eq!(did, ["go 40 50"]);
        // The title stays as long as they play, and for a minute after.
        assert!(!scene.may_end());
        for _ in 0..590 - 50 {
            tick(&mut scene, false);
        }
        assert!(!scene.may_end());
        for _ in 0..60 {
            tick(&mut scene, false);
        }
        assert!(scene.may_end());
    }

    #[test]
    fn a_player_who_lets_go_of_the_controls_is_brought_back_and_the_wait_begins_again() {
        let (mut scene, asked) = scene("clock 12:00\ngo dock 10 20 3\ncamera 1 2 3 -4 90\nwait 30\nshot dock", 1, false);
        let world = Fake::default();
        let tick = |scene: &mut Scene, touches: bool| {
            NOW_MS.with(|c| c.set(c.get() + 100));
            if touches {
                TOUCH_MS.with(|c| c.set(Some(now())));
            }
            let end = scene.tick(1, true, &world);
            (end, world.did.take())
        };
        while !matches!(scene.doing, Doing::Wait { .. }) {
            assert_eq!(tick(&mut scene, false).0, None);
        }
        // They play for a while, and walk off.
        for _ in 0..100 {
            assert_eq!(tick(&mut scene, true).0, None);
        }
        world.at.set([500.0, 600.0, 3.0]);
        // Ten seconds after the last touch the scene goes back to its place and its time, by the title's camera, and only then takes its own again and
        // waits as long as it was to.
        let (mut end, mut did, mut ticks) = (None, Vec::new(), 0);
        while end.is_none() && ticks < 2_000 {
            let (now, more) = tick(&mut scene, false);
            did.extend(more);
            end = now;
            ticks += 1;
        }
        did.dedup();
        assert_eq!((end, asked.lock().unwrap().len()), (Some(End::Done), 1));
        assert_eq!(did, ["clock 12:0", "go 10 20", "from 1 2 3", "title cameras"]);
        assert!((400..500).contains(&ticks), "{ticks}");
    }

    #[test]
    fn a_camera_stays_until_the_next_go_and_a_scene_without_the_one_it_wants_is_lost() {
        let text = "go dock 10 20 3\ncamera 1 2 3 -4 90\nwait 1\nshot a\ngo pier 40 50 6\nwait 1\nshot b";
        let (end, mut did, shots) = run(text, 1, false);
        assert_eq!((end, shots.len()), (End::Done, 2));
        did.dedup();
        assert_eq!(did, ["go 10 20", "from 1 2 3", "go 40 50", "title cameras"].map(str::to_owned));
        let (mut scene, asked) = scene(text, 1, false);
        let world = Fake::default();
        world.no_camera.set(true);
        let end = (0..10_000).find_map(|frame| {
            NOW_MS.with(|c| c.set(c.get() + 100));
            scene.tick(frame, true, &world)
        });
        assert_eq!((end, asked.lock().unwrap().len()), (Some(End::Lost("no camera".into())), 0));
        assert_eq!(
            parse("camera 1 2 3 -4 90 35\ncamera off").unwrap(),
            [Step::Camera(Some(Pose { at: [1.0, 2.0, 3.0], pitch: -4.0, heading: 90.0, fov: 35.0 })), Step::Camera(None)]
        );
        for text in ["camera", "camera on", "camera 1 2 3 4", "camera 1 2 3 4 5 6 7", "camera 1 2 3 4 north"] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_flight_takes_as_long_as_its_legs_say_and_a_touch_does_not_begin_it_again_when_told_so() {
        assert_eq!(parse("fly 2.5 1 2 3 -4 90").unwrap(), [Step::Fly(2500, [1.0, 2.0, 3.0, -4.0, 90.0], None)]);
        assert!(parse("fly 1 2 3").is_err() && parse("touch maybe").is_err() && parse("fly -1 1 2 3 0 0").is_err());
        assert!(matches!(run("go dock 10 20 3\nfly 1 1 2 3 0 0", 1, false).0, End::Lost(_)), "no camera to fly");
        // Two legs of a second and two of a twentieth, which is less than a frame here: 2.1 s, not a frame more for every leg.
        let text = "go dock 10 20 3\ncamera 0 0 5 0 170\ntouch off\nfly 1 10 0 5 0 -170\nfly 1 10 10 5 0 -170\nfly 0.05 10 10.5 5 0 -170\nfly 0.05 10 11 5 0 -170 70";
        let (mut scene, _) = scene(text, 1, false);
        let world = Fake::default();
        let (mut began, mut over) = (None, None);
        for frame in 0..10_000 {
            // (One frame of 0.6 s in the middle of the flight: the camera is further on after it, and the flight is no longer.)
            let long = began.is_some_and(|began: u128| now() == began + 700);
            NOW_MS.with(|c| c.set(c.get() + if long { 600 } else { 100 }));
            let end = scene.tick(frame, true, &world);
            if began.is_none() && matches!(scene.doing, Doing::Fly { .. }) {
                began = Some(now());
            }
            if let Some(began) = began {
                if now() == began + 300 {
                    TOUCH_MS.with(|c| c.set(Some(now())));
                }
                if now() == began + 500 {
                    // (From 170 to -170 through 180, not back through 0.)
                    let pose = scene.hold.camera().unwrap();
                    assert!((pose.heading - 180.0).abs() < 0.01 && (pose.at[0] - 5.0).abs() < 0.01, "{pose:?}");
                }
                assert!(!scene.theirs, "a touch hands nothing over");
            }
            if end.is_some() {
                assert_eq!(end, Some(End::Done));
                over = Some(now());
                break;
            }
        }
        assert_eq!(over.unwrap() - began.unwrap(), 2100);
    }

    #[test]
    fn a_flight_far_from_the_player_has_the_world_loaded_around_it_and_an_hour_does_not_end_it() {
        assert_eq!(parse("focus on\nfocus off\nzone city-loop").unwrap(), [Step::Focus(true), Step::Focus(false), Step::Zone("city-loop".into())]);
        assert!(parse("focus").is_err() && parse("zone a/b").is_err() && parse("weather 99999999999").is_err());
        // The camera ends 2 km from the player, who has not moved, and its picture is taken all the same.
        let text = "touch off\nfocus on\nzone far\ncamera 0 0 5 0 0\nfly 20 1000 0 5 0 0\nclock 22:00\nweather 1632247697\nfly 20 2000 0 5 0 0\nwait 1\nshot end";
        let (mut scene, asked) = scene(text, 1, false);
        let world = Fake::default();
        let (mut end, mut flights, mut under_way) = (None, 0, false);
        for frame in 0..10_000 {
            NOW_MS.with(|c| c.set(c.get() + 100));
            end = scene.tick(frame, true, &world);
            flights += u32::from(scene.flight.is_some() && !under_way);
            under_way = scene.flight.is_some();
            if end.is_some() {
                break;
            }
        }
        assert_eq!((end, asked.lock().unwrap().len(), flights), (Some(End::Done), 1, 1));
        let did = world.did.take();
        for want in ["around 500.0 0.0 at 50.0", "around 1500.0 0.0 at 50.0", "around 2000.0 0.0 at 0.0", "clock 22:0", "weather is 1632247697"] {
            assert!(did.iter().any(|d| d == want), "{want} is not in it");
        }
        assert!(!did.iter().any(|d| d.starts_with("go ")), "nobody is teleported");
        assert_eq!(did[did.len() - 2..], ["around the player", "pin false"]);
    }

    #[test]
    fn a_picture_the_scenes_camera_did_not_take_loses_the_run() {
        let (mut scene, asked) = scene("touch off\nfocus on\ncamera 0 0 5 0 0\nwait 1\nshot a", 1, false);
        let world = Fake::default();
        world.camera.set(Some([900.0, 0.0, 0.0]));
        world.follows_after.set(u32::MAX);
        let end = (0..10_000).find_map(|frame| {
            NOW_MS.with(|c| c.set(c.get() + 100));
            scene.tick(frame, true, &world)
        });
        assert!(matches!(&end, Some(End::Lost(why)) if why.contains("beside the scene's camera")), "{end:?}");
        assert!(asked.lock().unwrap().is_empty());
    }

    #[test]
    fn a_crowd_begins_at_its_seed_twice_and_is_held_until_the_scene_ends() {
        let of = |p| Step::Population(p);
        assert_eq!(
            parse("population natural\npopulation off\npopulation fixed\npopulation fixed 7").unwrap(),
            [of(Population::Natural), of(Population::Off), of(Population::Fixed(1)), of(Population::Fixed(7))]
        );
        assert!(parse("population").is_err() && parse("population fixed many").is_err() && parse("population some").is_err());
        let (end, did, _) = run("population fixed 7\nwait 1", 1, false);
        assert_eq!(end, End::Done);
        let but_density: Vec<_> = did.iter().filter(|d| !d.starts_with("density")).collect();
        assert_eq!(but_density, ["nobody", "seed 7", "seed 7", "fill"]);
        // Held in every tick from the next on: the second until all have gone, the filling, and the wait.
        assert!(did.iter().filter(|d| *d == "density 1").count() >= 20, "{did:?}");
        let (_, did, _) = run("population off\nwait 1\npopulation natural\nwait 1", 1, false);
        assert_eq!((did.iter().filter(|d| *d == "density 0").count(), did[0].as_str()), (10, "nobody"), "{did:?}");
    }

    #[test]
    fn ready_waits_until_the_title_shows_the_world() {
        let ticks = |dark: u32| {
            let (mut scene, _) = scene("ready 60", 1, false);
            let world = Fake::default();
            world.dark.set(dark);
            (0..10_000).position(|frame| {
                NOW_MS.with(|c| c.set(c.get() + 100));
                scene.tick(frame, true, &world).is_some()
            })
        };
        let (at_once, later, never) = (ticks(0).unwrap(), ticks(50).unwrap(), ticks(u32::MAX).unwrap());
        assert!(later == at_once + 50 && never > later && never <= at_once + 600, "{at_once} {later} {never}");
    }

    #[test]
    fn a_score_counts_every_frame_and_its_lows_are_the_slowest_ones() {
        let mut score = Score::default();
        // 990 frames of 10 ms, and the slowest hundredth at 50: 9.9 s and 0.5 s.
        (0..1000).for_each(|i| score.add(if i % 100 == 99 { 50.0 } else { 10.0 }));
        let said = score.ends();
        assert_eq!(said, "1000 frames in 10.4 s, 96.2 fps, 1% low 20.0, 0.1% low 20.0, median 10.0 ms, 99th percentile 10.0 ms, longest 50.0 ms, over 25 ms: 10");
        assert_eq!((score.frames.len(), score.all.len(), score.flights), (0, 1000, 1));
        assert_eq!(numbers(&[]), "no frames");
        assert!(numbers(&[20.0]).starts_with("1 frames in 0.0 s, 50.0 fps, 1% low 50.0"));
        // Between flights nothing counts.
        score.frame(false);
        score.frame(false);
        score.frame(true);
        assert_eq!(score.frames.len(), 1);
    }

    #[test]
    fn a_scene_presses_keys_and_changes_settings() {
        let set = |key: &str, value: &str| Step::Set(key.into(), value.into());
        assert_eq!(
            parse("key F9\nkey down 7\nset taa off\nset panel_scale 150%\nset texture_detail 2 levels  down # words").unwrap(),
            [Step::Key(0x78, 1), Step::Key(0x28, 7), set("taa", "off"), set("panel_scale", "150%"), set("texture_detail", "2 levels down")]
        );
        // A setting that is none loses the run: the picture after it would show something else than it says. (Without a window keys go nowhere.)
        let (end, _, shots) = run("key f9\nset no_such_thing 1\nshot a", 1, false);
        assert!(matches!(&end, End::Lost(why) if why.contains("no_such_thing")), "{end:?}");
        assert!(shots.is_empty());
    }

    #[test]
    fn parse_reads_each_step_and_names_the_line_it_refuses() {
        let steps = parse(
            "# a comment\n\ngo dock 1 2 air:50 -  # trailing\nclock 9\nwait 0.25\nready 2\nweather AM_Fog\nshot dock.1\nfreeze\nfreeze off\nempty\nempty off\nplayer hide\nplayer show",
        )
        .unwrap();
        assert_eq!(
            steps,
            [
                Step::Go(Stop { name: "dock".into(), x: 1.0, y: 2.0, z: Height::Air(Some(50.0)), heading: None }),
                Step::Clock(9, 0),
                Step::Wait(250),
                Step::Ready(2000),
                Step::Weather("am_fog".into()),
                Step::Shot("dock.1".into()),
                Step::Freeze(true),
                Step::Freeze(false),
                Step::Empty(true),
                Step::Empty(false),
                Step::HidePlayer(true),
                Step::HidePlayer(false),
            ]
        );
        let refused = [
            ("go 1 2 3", 1),
            ("go a 1 2 north", 1),
            ("clock 6:00\nclock 24:00", 2),
            ("clock 6:60", 1),
            ("wait -1", 1),
            ("wait soon", 1),
            ("ready", 1),
            ("weather am-rain", 1),
            ("shot ../escape", 1),
            ("shot a/b", 1),
            ("shot", 1),
            ("shot a\nshot a", 2),
            ("jump 3", 1),
            ("freeze now", 1),
            ("empty yes", 1),
            ("freeze pause", 1),
            ("player", 1),
            ("key", 1),
            ("key f1", 1),
            ("key up 0", 1),
            ("key up 2 3", 1),
            ("set taa", 1),
        ];
        for (text, line) in refused {
            let why = parse(text).expect_err(text);
            assert!(why.starts_with(&format!("line {line}:")), "{text:?}: {why}");
        }
        assert!(parse("# only a comment\n").is_err());
    }

    /// A run whose scene cannot be read is a run for nothing: `HUSTLER_TEST_SCENES` is the folder of those to look at.
    #[test]
    #[ignore = "needs a folder of scenes"]
    fn the_scenes_of_a_folder_can_be_read() {
        let folder = std::env::var_os("HUSTLER_TEST_SCENES").expect("HUSTLER_TEST_SCENES");
        let mut wrong = Vec::new();
        for file in std::fs::read_dir(folder).unwrap().map(|f| f.unwrap().path()) {
            let is = file.file_name().is_some_and(|name| name.to_string_lossy().starts_with("scene-")) && file.extension().is_some_and(|e| e == "txt");
            if !is {
                continue;
            }
            match parse(&std::fs::read_to_string(&file).unwrap()) {
                Err(why) => wrong.push(format!("{}: {why}", file.display())),
                Ok(steps) => wrong.extend(steps.iter().filter_map(|step| match step {
                    Step::Set(key, value) => Some(format!("{}: {}", file.display(), crate::settings::named(key, value).err()?)),
                    _ => None,
                })),
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn a_go_reads_its_heading_and_its_height() {
        let steps = parse("go a 1 2 3 90\ngo b 4 5 air\ngo c 6 7 -8.5 -").unwrap();
        let [Step::Go(a), Step::Go(b), Step::Go(c)] = &steps[..] else { panic!("{steps:?}") };
        assert_eq!((a.heading, a.z), (Some(90.0), Height::Feet(3.0)));
        assert_eq!((b.heading, b.z), (None, Height::Air(None)));
        assert_eq!((c.heading, c.z), (None, Height::Feet(-8.5)));
    }

    #[test]
    fn the_test_spot_scene_parses_and_does_what_the_owner_asked() {
        let steps = parse(include_str!("../../../../docs/scenes/test-spot.txt")).unwrap();
        assert!(matches!(steps[0], Step::Go(_)), "go first: {steps:?}");
        for want in [
            Step::Clock(12, 0),
            Step::Weather("am_sunny".into()),
            Step::Empty(true),
            Step::HidePlayer(true),
            Step::Freeze(true),
            Step::Wait(5000),
        ] {
            assert!(steps.contains(&want), "{want:?} is not in {steps:?}");
        }
        assert!(matches!(steps.last(), Some(Step::Shot(_))), "the shot comes last: {steps:?}");
    }

    #[test]
    fn the_shots_go_where_asked_else_beside_the_log_else_beside_the_temp_folder() {
        let os = |s: &str| Some(std::ffi::OsString::from(s));
        let temp = Path::new("data").join("temp");
        assert_eq!(shots_folder(os("shots"), os("logs/run.log"), &temp), Path::new("shots"));
        assert_eq!(shots_folder(os(""), os("logs/run.log"), &temp), Path::new("logs"));
        assert_eq!(shots_folder(None, os("logs/run.log"), &temp), Path::new("logs"));
        assert_eq!(shots_folder(None, os("run.log"), &temp), temp.join("scenes"), "a bare file name has no folder");
        assert_eq!(shots_folder(None, None, &temp), temp.join("scenes"));
    }

    #[test]
    fn the_title_ends_only_when_asked_to() {
        assert!(quits(Some("quit")));
        assert!(!quits(Some("stay")));
        assert!(!quits(None));
    }
}
