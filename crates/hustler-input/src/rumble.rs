//! The motors of the pads.
//!
//! Telling a pad to turn its motors can take milliseconds, so the game leaves what it wants here and a thread of its own tells the newest.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use crate::feedback::{Feedback, Motors};
use crate::joined::{MotorTarget, motor_updates};
use crate::{playstation, xinput};

/// What the pads were told, or are to be told.
#[derive(Clone, Debug, Default, PartialEq)]
struct Wanted {
    motors: Motors,
    /// The pads whose motors turn; the others' rest.
    targets: Vec<MotorTarget>,
    /// The strength the player set, by its changes.
    feedback: Feedback,
    /// The program ends: whatever a frame still asks for, no motor turns again.
    over: bool,
}

static WANTED: Mutex<Wanted> = Mutex::new(Wanted { motors: Motors::NONE, targets: Vec::new(), feedback: Feedback::FIRST, over: false });
static CHANGED: Condvar = Condvar::new();

fn wanted() -> MutexGuard<'static, Wanted> {
    WANTED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The game's levels, 0 to 1: the low motor (left) and the high one (right).
pub(crate) fn set(low: f32, high: f32) {
    let speed = |level: f32| (level.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16;
    let motors = Feedback::current().motors(speed(low), speed(high));
    let mut wanted = wanted();
    if !wanted.over && wanted.motors != motors {
        wanted.motors = motors;
        CHANGED.notify_one();
    }
}

/// The pads whose motors turn from now on.
pub(crate) fn route(targets: &[MotorTarget]) {
    let mut wanted = wanted();
    if !wanted.over && wanted.targets != targets {
        wanted.targets.clear();
        wanted.targets.extend_from_slice(targets);
        CHANGED.notify_one();
    }
}

/// The player set another strength.
pub(crate) fn strength_changed(feedback: Feedback) {
    wanted().feedback = feedback;
    CHANGED.notify_one();
}

fn tell(target: MotorTarget, motors: Motors) {
    match target {
        MotorTarget::Host(place) => xinput::rumble(place, motors),
        MotorTarget::Hid(id) => playstation::rumble(id, motors),
    }
}

/// Begins telling the pads.
pub(crate) fn start() {
    let telling = std::thread::Builder::new().name("input: rumble".into()).spawn(|| {
        let mut told = Wanted::default();
        loop {
            let next = {
                let mut wanted = wanted();
                while *wanted == told {
                    wanted = CHANGED.wait(wanted).unwrap_or_else(PoisonError::into_inner);
                }
                wanted.clone()
            };
            motor_updates(&told.targets, &next.targets, next.motors, tell);
            told = next;
        }
    });
    if let Err(why) = telling {
        tracing::warn!(%why, "pads: no rumble");
    }
}

/// Every motor off, before this returns, and for good.
pub(crate) fn stop() {
    let targets = {
        let mut wanted = wanted();
        wanted.over = true;
        wanted.motors = Motors::NONE;
        // The thread may be telling them the last levels just now; it says this after that.
        CHANGED.notify_one();
        std::mem::take(&mut wanted.targets)
    };
    for target in targets {
        tell(target, Motors::NONE);
    }
}

/// What the motors are to do now: the low one, and the high one.
#[cfg(test)]
pub(crate) fn wanted_speeds() -> (u16, u16) {
    wanted().motors.speeds()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn after_the_end_no_frame_turns_a_motor_again() {
        if !crate::alone(concat!(module_path!(), "::after_the_end_no_frame_turns_a_motor_again"), &[]) {
            return;
        }
        let pad = [MotorTarget::Host(0)];
        route(&pad);
        set(1.0, 0.5);
        assert_eq!((wanted_speeds(), &wanted().targets[..]), ((0xFFFF, 0x7FFF), &pad[..]));
        for _ in 0..2 {
            stop();
            route(&pad);
            set(1.0, 0.5);
            assert_eq!((wanted_speeds(), wanted().targets.len()), ((0, 0), 0));
        }
    }
}
