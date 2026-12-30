//! `bindings.ini` of the program before this one (Scarlett's branch `prior-base`), as one of ours (job RB.MIGRATE; own work).
//!
//! Its lines name the pad's buttons as ours do, for the control scheme the player has chosen in the game, so each key goes on pressing the button it
//! pressed (`AutoPadLayout = 0`). Two things are not the same: `Sensitivity` was a multiplier there and is the stick's speed itself here, and what a
//! key does by an action's own name (`INPUT_...`) has a line here for a few actions only. The other lines stay in the new file as comments.
use super::{AXES, BUTTONS, CONTROLS, DEFAULT_BINDINGS_INI, SprintMode, flag, key, upsert_ini_key};
use crate::vehicle::AutoCenterMode;

/// The speed of the stick, and the turn of the camera for each count of the mouse, that a multiplier of 1 was.
const STICK: f32 = 0.045;
const TURN: f32 = 0.0015;

/// Actions of the game's that had keys of their own, and the line here that does the same.
const ACTIONS: &[(&str, &str)] = &[
    ("INPUT_SPECIAL_ABILITY", "Focus"),
    ("INPUT_SWITCH_SHOULDER", "SwitchShoulder"),
    ("INPUT_QUICK_THROW_AIM", "QuickThrow"),
    ("INPUT_DIVE", "Dive"),
    ("INPUT_VEH_HANDBRAKE", "Handbrake"),
    ("INPUT_VEH_AIM", "VehicleAim"),
    ("INPUT_VEH_HEADLIGHT_NEXT", "Headlights"),
    ("INPUT_NEXT_CAMERA", "View"),
    ("StickMouse", "RightStickMouse"),
    ("Sprint", "Sprint"),
];

/// Lines with one key here.
const ONE_KEY: &[&str] = &["SwitchShoulder", "QuickThrow", "Dive", "Handbrake", "VehicleAim", "Headlights", "RightStickMouse"];

/// Keys these have by default would do two things at once if the player uses them elsewhere. (The others share theirs on purpose: they are for
/// flying, diving, aiming.)
const YIELD: &[&str] = &["Focus", "Horn", "RightStickMouse", "Headlights"];

/// What of the old file is not in `bindings.ini` itself.
#[derive(Default)]
pub struct Beside<'a> {
    /// `Sensitivity` is still the stick's speed, as before 11 Dec: the launcher never got to change it.
    pub speed_itself: bool,
    /// `vehicle_camera` in `settings.ini`.
    pub camera: Option<&'a str>,
    /// `prompts` in `options.ini`.
    pub prompts: Option<&'a str>,
}

/// The new file's text, and what the player should know of it. None: there is nothing to carry over.
pub fn carry_over(old: Option<&str>, beside: &Beside) -> Option<(String, Vec<String>)> {
    let camera = beside.camera.and_then(AutoCenterMode::parse);
    let prompts = beside.prompts.and_then(super::PromptMode::parse).filter(|p| *p != super::PromptMode::Auto);
    if old.is_none() && camera.is_none() && prompts.is_none() {
        return None;
    }
    let mut new = New::default();
    let old = old.unwrap_or_default().trim_start_matches('\u{FEFF}');
    let reload = if classic(old) { "B" } else { "X" };
    let mut turn = None;
    for (n, line) in old.lines().enumerate() {
        let text = line.split('#').next().unwrap_or("").trim();
        if text.is_empty() {
            continue;
        }
        let done = text.split_once('=').is_some_and(|(name, value)| new.line(name.trim(), value.trim(), reload, beside.speed_itself, &mut turn));
        if !done {
            new.left.push(format!("line {}: {text}", n + 1));
        }
    }
    // (Without a number of its own, how far the mouse turns the camera went by the multiplier too.)
    if let Some(times) = turn.filter(|&times| times != 1.0 && !new.set.iter().any(|(name, _)| name == "AimSensitivity")) {
        new.set("AimSensitivity", number((TURN * times).clamp(0.00005, 0.05)));
    }
    if let Some(mode) = camera {
        new.set("VehicleAutoCenter", mode.as_str().into());
    }
    if let Some(mode) = prompts {
        new.set("Prompts", mode.as_str().into());
    }
    Some(new.text())
}

/// The keys were made for the game's scheme "Classic". (The launcher writes which; without that line it takes them for "Default" ones.)
fn classic(old: &str) -> bool {
    let scheme = |line: &str| {
        let (name, value) = line.trim().strip_prefix('#')?.split_once('=')?;
        name.trim().eq_ignore_ascii_case("scheme").then(|| value.trim().eq_ignore_ascii_case("classic"))
    };
    old.lines().find_map(scheme).unwrap_or(false)
}

fn number(v: f32) -> String {
    format!("{v:.8}").trim_end_matches('0').to_owned()
}

#[derive(Default)]
struct New {
    /// Lines that are no keys.
    set: Vec<(String, String)>,
    /// The keys of a line, as they are to be written.
    keys: Vec<(&'static str, Vec<String>)>,
    /// Lines of the old file with no counterpart.
    left: Vec<String>,
}

impl New {
    fn set(&mut self, name: &str, value: String) {
        self.set.retain(|(n, _)| n != name);
        self.set.push((name.into(), value));
    }

    /// One line of the old file; no: there is nothing for it here, or not for all of it.
    fn line(&mut self, name: &str, value: &str, reload: &'static str, speed_itself: bool, turn: &mut Option<f32>) -> bool {
        let is = |other: &str| name.eq_ignore_ascii_case(other);
        let positive = || value.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
        if is("Sensitivity") {
            let Some(v) = positive() else { return false };
            let times = if speed_itself && v < 0.2 { v / STICK } else { v }.clamp(0.0001, 100.0);
            *turn = Some(times);
            self.set("Sensitivity", number(STICK * times));
            return true;
        }
        if is("AimSensitivity") {
            let Some(v) = positive() else { return false };
            self.set("AimSensitivity", number(v));
            return true;
        }
        for (old, new) in [("InvertY", "InvertY"), ("NativeAim", "NativeAim"), ("MenuMouse", "MenuMouse"), ("VehicleKeys", "KeyboardDriving")] {
            if is(old) {
                let Some(on) = flag(value) else { return false };
                self.set(new, u8::from(on).to_string());
                return true;
            }
        }
        if is("SprintMode") {
            let Some(mode) = SprintMode::parse(value) else { return false };
            self.set("SprintMode", mode.as_str().into());
            return true;
        }
        let pad = BUTTONS.iter().map(|b| b.0).chain(AXES[..10].iter().copied()).find(|pad| is(pad));
        let action = || ACTIONS.iter().find(|(old, _)| is(old)).map(|a| a.1);
        let Some(to) = pad.or_else(action).or_else(|| is("INPUT_RELOAD").then_some(reload)) else { return false };
        // ("none" took the button's keys off the action, "@" said where the game knows no key for it.)
        let asked = value.split('@').next().unwrap_or("").split(',').map(str::trim).filter(|k| !k.is_empty() && !k.eq_ignore_ascii_case("none"));
        let (known, unknown): (Vec<_>, Vec<_>) = asked.map(|k| known(k).ok_or(k)).partition(Result::is_ok);
        let at = self.keys.iter().position(|(n, _)| *n == to).unwrap_or_else(|| {
            self.keys.push((to, Vec::new()));
            self.keys.len() - 1
        });
        let keys = &mut self.keys[at].1;
        for k in known.into_iter().flatten() {
            if !keys.iter().any(|had| key(had) == key(&k)) {
                keys.push(k);
            }
        }
        let fits = !ONE_KEY.contains(&to) || keys.len() < 2;
        if !fits {
            keys.truncate(1);
        }
        unknown.is_empty() && fits
    }

    fn text(mut self) -> (String, Vec<String>) {
        let mut said = Vec::new();
        let pads = || BUTTONS.iter().map(|b| b.0).chain(AXES[..10].iter().copied());
        if pads().any(|pad| self.keys.iter().any(|(n, _)| *n == pad)) {
            self.set("AutoPadLayout", "0".into());
            // What the player has no line for keeps the key it has here, unless the player uses that one for something else.
            // (A button may share its key with an action, as LT and VehicleAim do. What yields does so to both.)
            let of = |buttons_only: bool| -> Vec<u8> {
                let lines = self.keys.iter().filter(|(n, _)| !buttons_only || pads().any(|pad| pad == *n));
                lines.flat_map(|(_, k)| k.iter().filter_map(|k| key(k))).collect()
            };
            let (by_buttons, by_any) = (of(true), of(false));
            for name in pads().chain(YIELD.iter().copied()) {
                let Some(usual) = CONTROLS.iter().find(|c| c.key == name).filter(|_| !self.keys.iter().any(|(n, _)| *n == name)) else { continue };
                let used = if YIELD.contains(&name) { &by_any } else { &by_buttons };
                let free = usual.default_text.split(',').map(str::trim).filter(|k| key(k).is_none_or(|vk| !used.contains(&vk)));
                let free = free.map(str::to_owned).collect();
                self.keys.push((usual.key, free));
            }
        }
        let mut text = DEFAULT_BINDINGS_INI.to_owned();
        for (name, value) in &self.set {
            text = upsert_ini_key(&text, name, &[], value);
        }
        for (name, keys) in &self.keys {
            let keys = if keys.is_empty() { "none".into() } else { keys.join(", ") };
            text = upsert_ini_key(&text, name, &[], &keys);
        }
        if !self.left.is_empty() {
            said.push(format!(
                "{} lines have no counterpart here (most are keys for one action by its name: driving, flying, weapons by number). They stand at the end of the new bindings.ini as comments; what they did has the keys of this version.",
                self.left.len()
            ));
            text.push_str("\n# From the bindings.ini of the version before; nothing here does these:\n");
            for line in &self.left {
                text.push_str(&format!("# {line}\n"));
            }
        }
        (text, said)
    }
}

/// A key by a name both sides know.
fn known(name: &str) -> Option<String> {
    let high = || name.get(1..)?.parse::<u8>().ok().filter(|n| name.starts_with(['F', 'f']) && (13..=24).contains(n));
    if key(name).is_some() { Some(name.into()) } else { high().map(|n| format!("0x{:02X}", 0x6F + n)) }
}

#[cfg(test)]
mod tests {
    use super::super::{A, B, DOWN, LEFT_STICK, RIGHT, VIEW, X, Y, parse};
    use super::*;

    /// As the launcher of the version before wrote it, cut short.
    const STOCK: &str = "# Scheme = default\nSensitivity = 1.000\nInvertY = off\nNativeAim = on\nMenuMouse = on\n\nMoveUp = W\nMoveDown = S\nMoveLeft = A\nMoveRight = D\n\
        RT = Mouse1\nLT = Mouse2\nRB = Q\nLB = Tab\nA = Space, Enter\nB = Ctrl, Backspace\nX = F\nY = E\nLS = Shift\nRS = C, Mouse3\nView = M\nMenu = Esc, P\n\
        DpadUp = Up\nDpadDown = Down\nDpadLeft = Left\nDpadRight = Right\nINPUT_RELOAD = R\nINPUT_SPECIAL_ABILITY = CapsLock\nINPUT_NEXT_CAMERA = V\n\
        INPUT_DIVE = none, Ctrl\nINPUT_VEH_ACCELERATE = none, W\nINPUT_SELECT_NEXT_WEAPON = WheelDown @ INPUT_JUMP\nAxis INPUT_VEH_FLY_PITCH_UD = Num5, Num8\n";

    fn carried(old: &str) -> (super::super::Bindings, String, Vec<String>) {
        let (text, said) = carry_over(Some(old), &Beside::default()).unwrap();
        // (All of what is written is understood.)
        (parse(&text).unwrap(), text, said)
    }

    fn on(b: &super::super::Bindings, bit: u32) -> Vec<u8> {
        b.buttons.iter().filter(|(_, mask)| *mask == bit).map(|(vk, _)| *vk).collect()
    }

    #[test]
    fn every_key_presses_the_button_it_pressed() {
        let (b, text, said) = carried(STOCK);
        assert_eq!([A, B, X, Y, LEFT_STICK].map(|bit| on(&b, bit)), [vec![0x20, 13], vec![17, 8], vec![b'F', b'R'], vec![b'E'], vec![16]]);
        assert_eq!((on(&b, RIGHT), on(&b, DOWN), on(&b, VIEW)), (vec![0x27], vec![0x28], vec![b'M', b'V']));
        assert_eq!((&b.focus, b.native_actions.dive, b.aim.invert_y), (&vec![0x14], 17, false));
        assert!(!b.auto_pad_layout, "the keys are the scheme's already");
        assert_eq!(said.len(), 1);
        for left in ["INPUT_VEH_ACCELERATE = none, W", "INPUT_SELECT_NEXT_WEAPON", "Axis INPUT_VEH_FLY_PITCH_UD"] {
            assert!(text.lines().any(|l| l.starts_with("# line ") && l.contains(left)), "{left}");
        }
        // Reloading is another button in the game's other scheme.
        let (b, ..) = carried(&STOCK.replace("= default", "= classic"));
        assert_eq!((on(&b, B), on(&b, X)), (vec![17, 8, b'R'], vec![b'F']));
    }

    #[test]
    fn the_camera_turns_as_fast_as_before() {
        let near = |old: &str, beside: &Beside, stick: f32, turn: f32| {
            let b = parse(&carry_over(Some(old), beside).unwrap().0).unwrap();
            let is = [b.sensitivity, b.aim.sensitivity.unwrap()];
            assert!((is[0] / stick - 1.0).abs() < 1e-3 && (is[1] / turn - 1.0).abs() < 1e-3, "{old}: {is:?}");
        };
        let now = Beside::default();
        near("Sensitivity = 1.000", &now, 0.045, 0.0015);
        near("Sensitivity = 2.5", &now, 0.1125, 0.00375);
        near("Sensitivity = 0.1", &now, 0.0045, 0.00015);
        near("AimSensitivity = 0.002\nSensitivity = 2", &now, 0.09, 0.002);
        // One that the launcher never made a multiplier of is the speed itself.
        near("Sensitivity = 0.09", &Beside { speed_itself: true, ..now }, 0.09, 0.003);
        near("Sensitivity = 2", &Beside { speed_itself: true, ..Beside::default() }, 0.09, 0.003);
    }

    #[test]
    fn a_key_the_player_uses_does_nothing_else() {
        let (b, text, _) = carried("A = N, Alt\nB = H\nX = Space\nLS = CapsLock\nY = I\nDpadUp = F13\n");
        assert!(text.contains("DpadUp = 0x7C\n"), "{text}");
        assert_eq!((b.horn, b.right_stick_mouse, b.native_actions.headlights), (0, 0, 0));
        // Focus keeps the one of its two keys that is free; looking up has none any more, looking down has.
        assert_eq!((&b.focus, b.axes[9].is_empty(), &b.axes[8]), (&vec![5], true, &vec![b'K']));
        // An action of its own uses its key as well as a button does, and shares it with a button as before.
        let (b, ..) = carried("A = Space\nINPUT_SWITCH_SHOULDER = Alt\nINPUT_QUICK_THROW_AIM = N\nINPUT_DIVE = R\n");
        assert_eq!((b.native_actions.switch_shoulder, b.right_stick_mouse, b.horn, on(&b, B)), (0x12, 0, 0, vec![b'R', 8]));
        // A key nobody knows takes no other along.
        let (b, text, _) = carried("A = Space, Banana\nX = F\nQuickThrow = 1\nInvertY = perhaps\n");
        assert_eq!(on(&b, A), [0x20]);
        assert!(["A = Space, Banana", "QuickThrow = 1", "InvertY = perhaps"].iter().all(|left| text.contains(&format!(": {left}\n"))), "{text}");
    }

    #[test]
    fn what_stood_in_other_files_comes_along() {
        let beside = Beside { camera: Some("on"), prompts: Some("playstation"), ..Beside::default() };
        let (text, said) = carry_over(None, &beside).unwrap();
        let b = parse(&text).unwrap();
        assert_eq!((b.vehicle.auto_center, b.prompts), (AutoCenterMode::On, super::super::PromptMode::PlayStation));
        assert!(b.auto_pad_layout && said.is_empty(), "the keys are those of this version");
        assert!(carry_over(None, &Beside { camera: Some("default"), prompts: Some("auto"), ..Beside::default() }).is_none());
    }
}
