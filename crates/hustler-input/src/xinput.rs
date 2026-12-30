//! Xbox pads, and every other that Windows shows as one (XInput).
//!
//! Windows lets one thread at a time into this library, whichever pad it asks for. An answer about an empty place takes 0.1 ms as a rule
//! and now and then tens of milliseconds. The game's thread therefore never waits for one: it asks in the frame about the pads that are
//! there, and while another thread of ours is inside, the pads read as they did a frame ago. A thread of its own looks for new pads.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError, TryLockError};
use std::time::Duration;

use windows_sys::Win32::UI::Input::XboxController::{
    XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK, XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT,
    XINPUT_GAMEPAD_DPAD_RIGHT, XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
    XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START, XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE,
    XINPUT_VIBRATION, XInputGetState, XInputSetState,
};

use crate::feedback::Motors;
use crate::pad::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PADS, PadState, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP, VIEW, X, Y,
};

/// One empty place is asked about this often, so each once a second.
const EMPTY_PLACE: Duration = Duration::from_millis(250);

/// Whoever calls the library holds this.
static LIBRARY: Mutex<()> = Mutex::new(());
/// A pad was in the place when it was last asked about.
static CONNECTED: [AtomicBool; PADS] = [const { AtomicBool::new(false) }; PADS];

const BUTTONS: [(u16, u32); 14] = [
    (XINPUT_GAMEPAD_START, MENU),
    (XINPUT_GAMEPAD_BACK, VIEW),
    (XINPUT_GAMEPAD_A, A),
    (XINPUT_GAMEPAD_B, B),
    (XINPUT_GAMEPAD_X, X),
    (XINPUT_GAMEPAD_Y, Y),
    (XINPUT_GAMEPAD_DPAD_UP, UP),
    (XINPUT_GAMEPAD_DPAD_DOWN, DOWN),
    (XINPUT_GAMEPAD_DPAD_LEFT, LEFT),
    (XINPUT_GAMEPAD_DPAD_RIGHT, RIGHT),
    (XINPUT_GAMEPAD_LEFT_SHOULDER, LEFT_SHOULDER),
    (XINPUT_GAMEPAD_RIGHT_SHOULDER, RIGHT_SHOULDER),
    (XINPUT_GAMEPAD_LEFT_THUMB, LEFT_STICK),
    (XINPUT_GAMEPAD_RIGHT_THUMB, RIGHT_STICK),
];

/// Raw values, no dead zone: the game applies its own.
fn convert(pad: &XINPUT_GAMEPAD) -> PadState {
    let stick = |v: i16| (f32::from(v) / 32767.0).max(-1.0);
    PadState {
        buttons: BUTTONS
            .iter()
            .filter(|(host, _)| pad.wButtons & host != 0)
            .fold(0, |all, (_, bit)| all | bit),
        left_trigger: f32::from(pad.bLeftTrigger) / 255.0,
        right_trigger: f32::from(pad.bRightTrigger) / 255.0,
        left_x: stick(pad.sThumbLX),
        left_y: stick(pad.sThumbLY),
        right_x: stick(pad.sThumbRX),
        right_y: stick(pad.sThumbRY),
    }
}

/// What the pad in a place reads; `None` without one.
fn ask(place: usize) -> Option<PadState> {
    let mut state = XINPUT_STATE::default();
    // SAFETY: room for the state.
    (unsafe { XInputGetState(place as u32, &mut state) } == 0).then(|| convert(&state.Gamepad))
}

fn look(place: usize) {
    let _library = LIBRARY.lock().unwrap_or_else(PoisonError::into_inner);
    CONNECTED[place].store(ask(place).is_some(), Relaxed);
}

/// Begins to look for pads, first in all places, then into one empty place at a time.
pub(crate) fn start() {
    let looking = std::thread::Builder::new().name("input: new pads".into()).spawn(|| {
        (0..PADS).for_each(look);
        for place in (0..PADS).cycle() {
            std::thread::sleep(EMPTY_PLACE);
            if !CONNECTED[place].load(Relaxed) {
                look(place);
            }
        }
    });
    if let Err(why) = looking {
        tracing::warn!(%why, "Xbox pads: not looked for");
    }
}

/// Whether there is a pad.
pub(crate) fn connected() -> bool {
    CONNECTED.iter().any(|there| there.load(Relaxed))
}

/// What the pads read now; `last` is what this answered before. For the game's thread: it never waits here.
pub(crate) fn read(last: &mut [Option<PadState>; PADS]) {
    let _library = match LIBRARY.try_lock() {
        Ok(library) => library,
        Err(TryLockError::Poisoned(library)) => library.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    for (place, (pad, there)) in last.iter_mut().zip(&CONNECTED).enumerate() {
        *pad = if there.load(Relaxed) { ask(place) } else { None };
        if pad.is_none() {
            there.store(false, Relaxed);
        }
    }
}

/// Turns the motors of the pad in a place, if there is one. This can take a while.
pub(crate) fn rumble(place: usize, motors: Motors) {
    let _library = LIBRARY.lock().unwrap_or_else(PoisonError::into_inner);
    if !CONNECTED[place].load(Relaxed) {
        return;
    }
    let (low, high) = motors.speeds();
    let speeds = XINPUT_VIBRATION { wLeftMotorSpeed: low, wRightMotorSpeed: high };
    // SAFETY: a valid vibration; for a pad that has just left it fails, and that is all.
    unsafe { XInputSetState(place as u32, &speeds) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pad_is_told_in_the_games_terms() {
        let pad = XINPUT_GAMEPAD {
            wButtons: XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_START | XINPUT_GAMEPAD_DPAD_LEFT | XINPUT_GAMEPAD_RIGHT_THUMB,
            bLeftTrigger: 255,
            bRightTrigger: 51,
            sThumbLX: i16::MIN,
            sThumbLY: i16::MAX,
            sThumbRX: 0,
            sThumbRY: -16384,
        };
        let told = convert(&pad);
        assert_eq!(told.buttons, A | MENU | LEFT | RIGHT_STICK);
        assert_eq!((told.left_trigger, told.right_trigger), (1.0, 0.2));
        assert_eq!((told.left_x, told.left_y, told.right_x), (-1.0, 1.0, 0.0));
        assert!((told.right_y + 0.5).abs() < 0.001);
        // Every button is one of the game's, and none is there twice.
        let all = BUTTONS.iter().fold(0, |all, (host, bit)| {
            assert_eq!((host.count_ones(), all & bit), (1, 0));
            all | bit
        });
        assert_eq!(all, 0x3FFF);
    }

    /// What a frame pays: nothing here for an empty place, and this for a pad that is there. An empty place is asked as often as the thread
    /// asks: for so long the game's thread does without the library.
    #[test]
    #[ignore = "measures this computer"]
    fn asking_about_a_place() {
        for place in 0..PADS {
            let mut there = false;
            let mut times: Vec<Duration> = (0..24)
                .map(|_| {
                    std::thread::sleep(if there { Duration::from_millis(16) } else { EMPTY_PLACE });
                    let begun = std::time::Instant::now();
                    there = ask(place).is_some();
                    begun.elapsed()
                })
                .collect();
            times.sort();
            println!("place {place}: a pad: {there}, {:?} as a rule, at worst {:?}", times[times.len() / 2], times[times.len() - 1]);
        }
    }
}
