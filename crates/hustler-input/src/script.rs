//! Scripted gamepad input, `LARP_INPUT_SCRIPT=<path>`: timed steps that
//! press host pad slot 0's buttons, sticks and triggers, for runs nobody
//! plays. Slot 0 is then always connected: the script's state on top of the
//! host pad there (buttons added, a stick or trigger the script sets taking
//! its value), or the script's alone with none there. The steps run as the
//! frame's input is read.
//!
//! One step a line, `#` starts a comment:
//!
//! ```text
//! <when> <what> [menu]
//! <when>: <seconds>s since the process started | f<frame> (frames begun)
//! menu:   a boot-screen or menu step, dropped once the world is drawn
//! <what>: press <button> [<ms>]   down, held <ms> (150), up
//!         down <button> | up <button>
//!         stick <l|r> <x> <y>     -1 to 1, up positive; held until the
//!                                 next; 0 0 hands it back to the host
//!         trigger <l|r> <v>       0 to 1; 0 hands it back to the host
//! ```
//!
//! Buttons: A, B, X, Y, MENU, VIEW, UP, DOWN, LEFT, RIGHT, LEFT_SHOULDER,
//! RIGHT_SHOULDER, LEFT_STICK, RIGHT_STICK (any case). Each step happens
//! once, in the first frame at or after its moment; steps due in the same
//! frame happen in file order. A bad line refuses the whole script.

use std::fmt;
use std::time::{Duration, Instant};

use crate::pad::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

const BUTTONS: [(&str, u32); 14] = [
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("MENU", MENU),
    ("VIEW", VIEW),
    ("UP", UP),
    ("DOWN", DOWN),
    ("LEFT", LEFT),
    ("RIGHT", RIGHT),
    ("LEFT_SHOULDER", LEFT_SHOULDER),
    ("RIGHT_SHOULDER", RIGHT_SHOULDER),
    ("LEFT_STICK", LEFT_STICK),
    ("RIGHT_STICK", RIGHT_STICK),
];

const PRESS: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq)]
enum When {
    Seconds(Duration),
    Frame(u64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    Press(u32, Duration),
    Down(u32),
    Up(u32),
    /// Left (0) or right (1), x, y.
    Stick(usize, f32, f32),
    Trigger(usize, f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Step {
    when: When,
    what: What,
    /// A step to get through the boot screens and menus (the line ends in
    /// `menu`): dropped once the world has been drawn, where the same
    /// buttons make the character jump.
    menu: bool,
}

fn button_name(bit: u32) -> &'static str {
    BUTTONS.iter().find(|b| b.1 == bit).map_or("?", |b| b.0)
}

fn side_name(side: usize) -> &'static str {
    if side == 0 { "l" } else { "r" }
}

impl fmt::Display for What {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            What::Press(b, held) => write!(f, "press {} {} ms", button_name(b), held.as_millis()),
            What::Down(b) => write!(f, "down {}", button_name(b)),
            What::Up(b) => write!(f, "up {}", button_name(b)),
            What::Stick(s, x, y) => write!(f, "stick {} {x} {y}", side_name(s)),
            What::Trigger(s, v) => write!(f, "trigger {} {v}", side_name(s)),
        }
    }
}

fn when(word: &str) -> Result<When, String> {
    if let Some(frame) = word.strip_prefix('f') {
        frame
            .parse()
            .map(When::Frame)
            .map_err(|_| format!("bad frame `{word}`"))
    } else if let Some(seconds) = word.strip_suffix('s') {
        seconds
            .parse::<f64>()
            .ok()
            .filter(|s| *s >= 0.0)
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
            .map(When::Seconds)
            .ok_or_else(|| format!("bad time `{word}`"))
    } else {
        Err(format!("`{word}` is no time (`<seconds>s` or `f<frame>`)"))
    }
}

fn button(word: &str) -> Result<u32, String> {
    BUTTONS
        .iter()
        .find(|b| b.0.eq_ignore_ascii_case(word))
        .map(|b| b.1)
        .ok_or_else(|| format!("unknown button `{word}`"))
}

fn side(word: &str) -> Result<usize, String> {
    match word {
        "l" | "L" => Ok(0),
        "r" | "R" => Ok(1),
        _ => Err(format!("`{word}` is neither l nor r")),
    }
}

fn level(word: &str, low: f32) -> Result<f32, String> {
    word.parse::<f32>()
        .ok()
        .filter(|v| (low..=1.0).contains(v))
        .ok_or_else(|| format!("`{word}` is not a number from {low} to 1"))
}

fn what(words: &[&str]) -> Result<What, String> {
    Ok(match words {
        ["press", b] => What::Press(button(b)?, PRESS),
        ["press", b, ms] => {
            let ms = ms
                .parse::<u64>()
                .ok()
                .filter(|&ms| ms > 0)
                .ok_or_else(|| format!("`{ms}` is no hold in milliseconds"))?;
            What::Press(button(b)?, Duration::from_millis(ms))
        }
        ["down", b] => What::Down(button(b)?),
        ["up", b] => What::Up(button(b)?),
        ["stick", s, x, y] => What::Stick(side(s)?, level(x, -1.0)?, level(y, -1.0)?),
        ["trigger", s, v] => What::Trigger(side(s)?, level(v, 0.0)?),
        _ => return Err("not a step (press, down, up, stick, trigger)".into()),
    })
}

/// The steps of a script, or the first bad line (from 1) and what is wrong.
fn parse(text: &str) -> Result<Vec<Step>, (usize, String)> {
    let mut steps = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default();
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some((first, rest)) = words.split_first() else {
            continue;
        };
        let (rest, menu) = match rest.split_last() {
            Some((&"menu", before)) => (before, true),
            _ => (rest, false),
        };
        let step = when(first).and_then(|when| what(rest).map(|what| Step { when, what, menu }));
        steps.push(step.map_err(|e| (i + 1, e))?);
    }
    Ok(steps)
}

/// The script's pad.
pub(super) struct Scripted {
    started: Instant,
    /// Steps still to happen, in file order.
    pending: Vec<Step>,
    buttons: u32,
    /// A press's release: when, and the button.
    releases: Vec<(Instant, u32)>,
    sticks: [Option<(f32, f32)>; 2],
    triggers: [Option<f32>; 2],
}

impl Scripted {
    fn new(started: Instant, steps: Vec<Step>) -> Self {
        Self { started, pending: steps, buttons: 0, releases: Vec::new(), sticks: [None; 2], triggers: [None; 2] }
    }

    /// Brings the script up to `now`, frame `frame`, the world drawn or not:
    /// releases first, so a press made now is seen down by at least this frame.
    pub(super) fn advance(&mut self, now: Instant, frame: u64, world: bool) {
        let buttons = &mut self.buttons;
        self.releases.retain(|&(at, bit)| {
            let due = at <= now;
            if due {
                *buttons &= !bit;
            }
            !due
        });
        if self.pending.is_empty() {
            return;
        }
        let elapsed = now.saturating_duration_since(self.started);
        let due = |s: &Step| match s.when {
            When::Seconds(at) => elapsed >= at,
            When::Frame(at) => frame >= at,
        };
        let (due, left): (Vec<Step>, Vec<Step>) =
            std::mem::take(&mut self.pending).into_iter().partition(due);
        self.pending = left;
        if world && self.pending.iter().any(|s| s.menu) {
            let before = self.pending.len();
            self.pending.retain(|s| !s.menu);
            tracing::info!(
                "input script: the world is drawn, {} menu steps dropped ({:.1} s)",
                before - self.pending.len(),
                elapsed.as_secs_f64()
            );
        }
        for step in due.into_iter().filter(|s| !(world && s.menu)) {
            tracing::debug!(
                "input script: frame {frame}, {:.1} s: {}",
                elapsed.as_secs_f64(),
                step.what
            );
            match step.what {
                What::Press(bit, held) => {
                    self.buttons |= bit;
                    self.releases.push((now + held, bit));
                }
                What::Down(bit) => self.buttons |= bit,
                What::Up(bit) => self.buttons &= !bit,
                What::Stick(s, x, y) => self.sticks[s] = (x != 0.0 || y != 0.0).then_some((x, y)),
                What::Trigger(s, v) => self.triggers[s] = (v != 0.0).then_some(v),
            }
        }
    }

    /// The host pad, and the script's state where nobody's hand is: a player who takes over is never overruled.
    pub(super) fn over(&self, pad: PadState) -> PadState {
        /// Farther off its rest than a worn stick stands by itself.
        const HELD: f32 = 0.25;
        let stick = |script: Option<(f32, f32)>, own: (f32, f32)| script.filter(|_| own.0.abs().max(own.1.abs()) <= HELD).unwrap_or(own);
        let trigger = |script: Option<f32>, own: f32| script.filter(|_| own <= HELD).unwrap_or(own);
        let (left_x, left_y) = stick(self.sticks[0], (pad.left_x, pad.left_y));
        let (right_x, right_y) = stick(self.sticks[1], (pad.right_x, pad.right_y));
        PadState {
            buttons: pad.buttons | self.buttons,
            left_trigger: trigger(self.triggers[0], pad.left_trigger),
            right_trigger: trigger(self.triggers[1], pad.right_trigger),
            left_x,
            left_y,
            right_x,
            right_y,
        }
    }
}

/// When the process was created; the script's seconds count from it.
fn process_start() -> Instant {
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: our own process and four valid out pointers.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    let now = Instant::now();
    // FILETIME: 100 ns units since 1601, 11,644,473,600 s before 1970.
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let created = Duration::from_nanos(created.saturating_mul(100));
    let since_1601 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        + Duration::from_secs(11_644_473_600);
    let start = since_1601
        .checked_sub(created)
        .filter(|_| ok != 0 && created != Duration::ZERO)
        .and_then(|age| now.checked_sub(age));
    match start {
        Some(start) => start,
        None => {
            tracing::warn!("input script: no process start time; seconds count from now");
            now
        }
    }
}

/// The script `LARP_INPUT_SCRIPT` names, played on slot 0; none when it is
/// unset, unreadable or has a bad line.
pub(super) fn load() -> Option<Scripted> {
    let path = std::env::var_os("LARP_INPUT_SCRIPT").filter(|p| !p.is_empty())?;
    let path = std::path::PathBuf::from(path);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => {
            tracing::warn!(path = %path.display(), %e, "input script: not read, none is played");
            return None;
        }
    };
    match parse(&text) {
        Ok(steps) => {
            let started = process_start();
            tracing::info!(
                path = %path.display(),
                steps = steps.len(),
                process_age_s = format_args!("{:.1}", started.elapsed().as_secs_f64()),
                "input script: played on pad slot 0, which is connected from now on"
            );
            Some(Scripted::new(started, steps))
        }
        Err((line, e)) => {
            tracing::warn!(path = %path.display(), line, "input script: refused, none is played: {e}");
            None
        }
    }
}

#[cfg(test)]
pub(crate) fn from_text(text: &str) -> Scripted {
    Scripted::new(Instant::now(), parse(text).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = "\
# through the menus
1s press A 200 menu
2.5s down RIGHT_SHOULDER   # held
f120 stick l 0.5 -1
f120 trigger r 1
4s up right_shoulder
f130 stick l 0 0
";

    #[test]
    fn a_script_is_read() {
        let steps = parse(SCRIPT).unwrap();
        let ms = Duration::from_millis;
        assert_eq!(steps[0], Step { when: When::Seconds(ms(1000)), what: What::Press(A, ms(200)), menu: true });
        assert_eq!(steps[1], Step { when: When::Seconds(ms(2500)), what: What::Down(RIGHT_SHOULDER), menu: false });
        assert_eq!(steps[2], Step { when: When::Frame(120), what: What::Stick(0, 0.5, -1.0), menu: false });
        assert_eq!(steps[3].what, What::Trigger(1, 1.0));
        assert_eq!(steps.len(), 6);
        for (bad, line) in [("5s press Q", 1), ("\n5 press A", 2), ("5s stick l 2 0", 1), ("f1 press A 0", 1), ("f1", 1)] {
            assert_eq!(parse(bad).unwrap_err().0, line, "{bad:?}");
        }
    }

    #[test]
    fn a_script_plays_on_top_of_the_pad_but_never_over_a_hand() {
        let begun = Instant::now();
        let mut script = Scripted::new(begun, parse(SCRIPT).unwrap());
        // (A worn stick that does not come quite to its rest is no hand.)
        let held = PadState { buttons: B, left_x: -0.2, right_x: 0.25, right_trigger: 0.1, ..PadState::default() };
        let mut at = |ms, frame| {
            script.advance(begun + Duration::from_millis(ms), frame, false);
            script.over(held)
        };
        assert_eq!(at(990, 50), held);
        assert_eq!(at(1000, 51).buttons, A | B);
        assert_eq!(at(1199, 60).buttons, A | B);
        assert_eq!(at(1200, 61).buttons, B);
        assert_eq!(at(3000, 119).buttons, B | RIGHT_SHOULDER);
        let pushed = at(3100, 121);
        assert_eq!((pushed.left_x, pushed.left_y, pushed.right_x, pushed.right_trigger), (0.5, -1.0, 0.25, 1.0));
        let hand = script.over(PadState { left_y: 0.6, right_trigger: 0.4, ..held });
        assert_eq!((hand.left_x, hand.left_y, hand.right_trigger), (-0.2, 0.6, 0.4), "the player's own");
        script.advance(begun + Duration::from_millis(4000), 131, false);
        assert_eq!((script.over(held).buttons, script.over(held).left_x), (B, -0.2));
    }

    #[test]
    fn a_short_press_shows_in_a_long_frame_and_menu_steps_end_with_the_world() {
        let begun = Instant::now();
        let ms = Duration::from_millis;
        let mut script = Scripted::new(begun, parse("1s press A 20\n2s press B 20 menu\n3s press X menu").unwrap());
        script.advance(begun + ms(1500), 1, false);
        assert_eq!(script.buttons, A);
        script.advance(begun + ms(2600), 2, false);
        assert_eq!(script.buttons, B);
        script.advance(begun + ms(3300), 3, true);
        assert_eq!((script.buttons, script.pending.len()), (0, 0));
    }
}
