//! What a scene asks of the world, and how each ask is a call of the title's
//! own native (`natives.rs`) at the moment the scene makes it.
//!
//! Ported from PengVIn, GPL-3, crates/pengvin-loader/src/route/tour.rs (the
//! `World` trait and its impl for `Natives`), cut to what a scene uses.
//! 12-20. The engine's own teleport places the player: setting the entity's
//! coordinates from the tick hung or crashed the title in about one call of
//! twenty. `PAUSE_CLOCK` hangs the title and is never called.

use super::camera::{self, Pose};
use super::natives::{Cells, Native, Natives};

/// A ped as the natives name it: two cells.
pub(super) type Ped = [u64; 2];

pub(super) trait World {
    fn player(&self) -> Ped;
    fn coords(&self, ped: Ped) -> [f32; 3];
    fn request_collision(&self, at: [f32; 3]);
    fn max_wanted_level(&self, level: i32);
    fn invincible(&self, ped: Ped, on: bool);
    fn start_teleport(&self, _at: [f32; 3], _radians: f32) {}
    fn teleport_active(&self) -> bool {
        false
    }
    fn teleport_done(&self) -> bool {
        true
    }
    fn stop_teleport(&self) {}
    fn clock(&self) -> (i64, i64) {
        (0, 0)
    }
    fn set_clock(&self, _h: u32, _m: u32) {}
    fn set_weather(&self, _name: u32) {}
    fn collision_loaded(&self) -> bool {
        true
    }
    /// Reads of texture memory not yet shown, counted since the start. Hustler
    /// has no such count: the wait for a place to load then goes by collision
    /// and the least wait alone.
    fn unshown(&self) -> Option<u64> {
        None
    }
    /// The simulation's speed: 1 is normal, 0 stands it still.
    fn time_scale(&self, _scale: f32) {}
    /// The wind's speed; a negative one hands the wind back to the title.
    fn wind_speed(&self, _speed: f32) {}
    /// For a ped, the title keeps one hiding per script that asked, and the
    /// tick runs on whichever script calls first in a frame.
    fn player_visible(&self, _ped: Ped, _on: bool) {}
    fn player_shown(&self, _ped: Ped) -> bool {
        true
    }
    /// No new pedestrians or traffic this frame; the title asks again every
    /// frame.
    fn no_population(&self) {}
    /// Removes what the title may remove (its own pedestrians and traffic)
    /// within `radius` of `at`.
    fn clear_area(&self, _at: [f32; 3], _radius: f32) {}
    /// Where the picture on the screen is taken from; `None` when the world
    /// cannot say.
    fn camera(&self) -> Option<[f32; 3]> {
        None
    }
    /// Holds one of the title's controls (named by the joaat hash of its
    /// name) at `value` for the next frame, as a pad or a key would.
    fn press(&self, _control: u32, _value: f32) {}
    /// Puts the player's camera straight behind the player, level.
    fn camera_behind(&self) {}
    /// The title shows the player from cameras of its own choice, as it does once nobody has touched the controls for half a minute.
    fn idle_camera(&self) -> bool {
        false
    }
    /// Has it go back to the player's camera.
    fn end_idle_camera(&self) {}
    /// The title is saving.
    fn saving(&self) -> bool {
        false
    }
    /// Takes the picture from there, whatever the title's cameras do. Asked
    /// on every tick; `title_cameras` hands it back to them.
    fn show_from(&self, _pose: &Pose) -> Result<(), String> {
        Ok(())
    }
    fn title_cameras(&self) {}
    /// The title loads the world around there, not around the player, for a view that moves with `speed` (metres a second). Asked on every
    /// tick; `load_around_player` ends it.
    fn load_around(&self, _at: [f32; 3], _speed: [f32; 3]) {}
    fn load_around_player(&self) {}
    /// The ped stays where it is, whether there is ground under it or not.
    fn pin(&self, _ped: Ped, _on: bool) {}
    /// The weather now and the next, by the hash of its name, at once.
    fn weather_is(&self, _hash: u32) {}
    /// Every pedestrian and the traffic on the roads go.
    fn clear_population(&self) {}
    /// The title's random generators go on from a seed; false: they are not where they should be.
    fn seed(&self, _seed: u64) -> bool {
        true
    }
    /// Pedestrians and vehicles as many as the place wants, at once; and whether that is done.
    fn fill_population(&self) {}
    fn population_filled(&self) -> bool {
        true
    }
    /// So many times the pedestrians and vehicles the title would have, for this frame.
    fn density(&self, _times: f32) {}
    /// False: the title has the screen dark, or on its way there or back.
    fn shown(&self) -> bool {
        true
    }
}

/// The title's random generator (multiply with carry), by its first bytes, and the three states the crowd and the traffic are drawn from: the main
/// one, the pedestrians' own and one of the vehicles'. (Read in 1.0.2.1 for larp frontier's flown benchmark.)
const RANDOM: (usize, [u8; 20]) = (
    0x4D0_3380,
    [0x48, 0x8B, 0x05, 0x21, 0x09, 0xEC, 0x05, 0x89, 0xC1, 0x48, 0xC1, 0xE8, 0x20, 0x48, 0x69, 0xC9, 0xA7, 0xFA, 0xDC, 0x5C],
);
const RANDOM_STATES: [usize; 3] = [0x6DF_5B88, 0xAB7_EF38, 0xAB4_E7C0];

/// The states written for a seed: none has a half that is 0, for such a generator would stay there.
fn states(seed: u64) -> [u64; 3] {
    std::array::from_fn(|i| {
        let mut v = seed ^ 0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(i as u64 + 1);
        v ^= v >> 31;
        v = v.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        v ^= v >> 29;
        v | u64::from(v as u32 == 0) | u64::from(v >> 32 == 0) << 32
    })
}

/// How far the picture's camera is from the player, in metres.
pub(super) fn camera_away(world: &dyn World) -> Option<f32> {
    let camera = world.camera()?;
    let player = world.coords(world.player());
    Some((0..3).map(|i| (camera[i] - player[i]).powi(2)).sum::<f32>().sqrt())
}

/// A vector as the natives take it: x and y in the first cell, z in the second.
pub(super) fn vector(at: [f32; 3]) -> [u64; 2] {
    [u64::from(at[0].to_bits()) | u64::from(at[1].to_bits()) << 32, u64::from(at[2].to_bits())]
}

/// Cells holding `values`, the rest 0.
pub(super) fn cells(values: &[u64]) -> Cells {
    let mut c = Cells([0; 16]);
    c.0[..values.len()].copy_from_slice(values);
    c
}

impl World for Natives<'_> {
    fn player(&self) -> Ped {
        let r = self.call(Native::PlayerPedId, &mut cells(&[]), 0, 2);
        [r.0[0], r.0[1]]
    }
    fn coords(&self, ped: Ped) -> [f32; 3] {
        let r = self.call(Native::GetEntityCoords, &mut cells(&[ped[0], ped[1], 1]), 3, 2);
        [f32::from_bits(r.0[0] as u32), f32::from_bits((r.0[0] >> 32) as u32), f32::from_bits(r.0[1] as u32)]
    }
    fn request_collision(&self, at: [f32; 3]) {
        let v = vector(at);
        self.call(Native::RequestCollisionAtCoord, &mut cells(&v), 2, 0);
    }
    fn max_wanted_level(&self, level: i32) {
        self.call(Native::SetMaxWantedLevel, &mut cells(&[u64::from(level as u32)]), 1, 0);
    }
    fn invincible(&self, ped: Ped, on: bool) {
        self.call(Native::SetEntityInvincible, &mut cells(&[ped[0], ped[1], u64::from(on)]), 3, 0);
    }
    /// The player (a byte: 0 is the player's ped) at +0, a vector at +8, the
    /// heading in radians at +0x18 (the title wraps it by 2 pi), five flags
    /// (dwords) at +0x20..+0x40.
    fn start_teleport(&self, at: [f32; 3], radians: f32) {
        let v = vector(at);
        let args = [0, v[0], v[1], u64::from(radians.to_bits()), 0, 0, 0, 0, 0];
        self.call(Native::StartPlayerTeleport, &mut cells(&args), 9, 0);
    }
    fn teleport_active(&self) -> bool {
        self.call(Native::IsPlayerTeleportActive, &mut cells(&[]), 0, 1).0[0] & 0xFF != 0
    }
    fn teleport_done(&self) -> bool {
        self.call(Native::UpdatePlayerTeleport, &mut cells(&[0]), 1, 1).0[0] & 0xFF != 0
    }
    fn stop_teleport(&self) {
        self.call(Native::StopPlayerTeleport, &mut cells(&[]), 0, 0);
    }
    fn clock(&self) -> (i64, i64) {
        let h = self.call(Native::GetClockHours, &mut cells(&[]), 0, 1).0[0] as i64;
        let m = self.call(Native::GetClockMinutes, &mut cells(&[]), 0, 1).0[0] as i64;
        (h, m)
    }
    fn set_clock(&self, h: u32, m: u32) {
        self.call(Native::SetClockTime, &mut cells(&[u64::from(h), u64::from(m), 0, 0]), 4, 0);
    }
    fn set_weather(&self, name: u32) {
        self.call(Native::SetWeatherType, &mut cells(&[u64::from(name), 1, 1, 0, 0, 0, 0]), 7, 0);
    }
    fn collision_loaded(&self) -> bool {
        let ped = self.player();
        self.call(Native::HasCollisionLoadedAroundEntity, &mut cells(&ped), 2, 1).0[0] & 0xFF != 0
    }
    fn time_scale(&self, scale: f32) {
        self.call(Native::SetTimeScale, &mut cells(&[u64::from(scale.to_bits())]), 1, 0);
    }
    fn wind_speed(&self, speed: f32) {
        self.call(Native::SetWindSpeed, &mut cells(&[u64::from(speed.to_bits())]), 1, 0);
    }
    fn player_visible(&self, ped: Ped, on: bool) {
        self.call(Native::SetEntityVisible, &mut cells(&[ped[0], ped[1], u64::from(on)]), 3, 0);
    }
    fn player_shown(&self, ped: Ped) -> bool {
        self.call(Native::IsEntityVisible, &mut cells(&ped), 2, 1).0[0] & 0xFF != 0
    }
    fn no_population(&self) {
        for native in [
            Native::SetPedDensityThisFrame,
            Native::SetScenarioPedDensityThisFrame,
            Native::SetVehicleDensityThisFrame,
            Native::SetRandomVehicleDensityThisFrame,
            Native::SetParkedVehicleDensityThisFrame,
        ] {
            self.call(native, &mut cells(&[u64::from(0f32.to_bits())]), 1, 0);
        }
    }
    /// The vector in two cells, then the radius and the flag (`0x0B5C0583`,
    /// the one seen to clear vehicles).
    fn clear_area(&self, at: [f32; 3], radius: f32) {
        let v = vector(at);
        self.call(Native::ClearArea, &mut cells(&[v[0], v[1], u64::from(radius.to_bits()), 0x0B5C_0583]), 4, 0);
    }
    /// The handler writes the whole vector register: x and y, then z.
    fn camera(&self) -> Option<[f32; 3]> {
        let r = self.call(Native::GetFinalRenderedCamCoord, &mut cells(&[]), 0, 2);
        Some([f32::from_bits(r.0[0] as u32), f32::from_bits((r.0[0] >> 32) as u32), f32::from_bits(r.0[1] as u32)])
    }
    /// The control set (0 is the player's), the control's hash, the value. A
    /// control the title does not know or has switched off is left alone.
    fn press(&self, control: u32, value: f32) {
        self.call(Native::SetControlValueNextFrame, &mut cells(&[0, u64::from(control), u64::from(value.to_bits())]), 3, 1);
    }
    fn camera_behind(&self) {
        self.call(Native::ResetGameplayCam, &mut cells(&[]), 0, 0);
    }
    fn idle_camera(&self) -> bool {
        self.call(Native::IsIdleCam, &mut cells(&[]), 0, 1).0[0] & 0xFF != 0
    }
    fn end_idle_camera(&self) {
        self.call(Native::EndIdleCam, &mut cells(&[]), 0, 0);
    }
    fn saving(&self) -> bool {
        self.call(Native::IsSaveInProgress, &mut cells(&[]), 0, 1).0[0] & 0xFF != 0
    }
    fn show_from(&self, pose: &Pose) -> Result<(), String> {
        camera::show(self, pose)
    }
    fn title_cameras(&self) {
        camera::end();
    }
    /// Two vectors, of two cells each.
    fn load_around(&self, at: [f32; 3], speed: [f32; 3]) {
        let (a, v) = (vector(at), vector(speed));
        self.call(Native::SetFocusPosAndVel, &mut cells(&[a[0], a[1], v[0], v[1]]), 4, 0);
    }
    fn load_around_player(&self) {
        self.call(Native::ClearFocus, &mut cells(&[]), 0, 0);
    }
    fn pin(&self, ped: Ped, on: bool) {
        self.call(Native::FreezeEntityPosition, &mut cells(&[ped[0], ped[1], u64::from(on)]), 3, 0);
    }
    /// (Three flags; nothing.)
    fn clear_population(&self) {
        self.call(Native::ClearAllPedPopulation, &mut cells(&[1, 1, 1]), 3, 0);
        self.call(Native::ClearAmbientRoadPopulation, &mut cells(&[]), 0, 0);
    }
    fn seed(&self, seed: u64) -> bool {
        // SAFETY: inside the image of the one build these places are for (`natives.rs` compares its hash).
        let there = unsafe { std::slice::from_raw_parts((self.base() + RANDOM.0) as *const u8, RANDOM.1.len()) };
        if there != RANDOM.1 {
            return false;
        }
        for (state, value) in RANDOM_STATES.iter().zip(states(seed)) {
            // SAFETY: eight bytes of the title's data, on eight bytes, that its own threads write at any time as well.
            unsafe { ((self.base() + state) as *mut u64).write_volatile(value) };
        }
        true
    }
    fn fill_population(&self) {
        self.call(Native::FillPedPopulation, &mut cells(&[]), 0, 0);
        self.call(Native::FillVehiclePopulation, &mut cells(&[]), 0, 0);
    }
    fn population_filled(&self) -> bool {
        self.call(Native::IsPedPopulationFilled, &mut cells(&[]), 0, 1).0[0] & 0xFF != 0
    }
    fn shown(&self) -> bool {
        self.call(Native::IsScreenFadedIn, &mut cells(&[]), 0, 1).0[0] & 0xFF != 0
    }
    fn density(&self, times: f32) {
        for native in [
            Native::SetPedDensityThisFrame,
            Native::SetScenarioPedDensityThisFrame,
            Native::SetWanderingPedDensityThisFrame,
            Native::SetVehicleDensityThisFrame,
            Native::SetRandomVehicleDensityThisFrame,
            Native::SetParkedVehicleDensityThisFrame,
        ] {
            self.call(native, &mut cells(&[u64::from(times.to_bits())]), 1, 0);
        }
    }
    /// One weather, the other, how much of the other, a flag.
    fn weather_is(&self, hash: u32) {
        self.call(Native::SetCurrWeatherState, &mut cells(&[u64::from(hash), u64::from(hash), 0, 1]), 4, 0);
    }
}

/// A world for tests: the player stands where the last teleport put it, the
/// title's count of hidings is kept, and every ask is written down.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Fake {
    pub(super) at: std::cell::Cell<[f32; 3]>,
    pub(super) did: std::cell::RefCell<Vec<String>>,
    /// One per call that hid the player; a show takes one off.
    pub(super) hidings: std::cell::Cell<u32>,
    /// Where the camera is; it follows the player only once `presses` presses
    /// of a control have come (`None`: this world has no camera).
    pub(super) camera: std::cell::Cell<Option<[f32; 3]>>,
    pub(super) presses: std::cell::Cell<u32>,
    pub(super) follows_after: std::cell::Cell<u32>,
    pub(super) idle: std::cell::Cell<bool>,
    pub(super) saves: std::cell::Cell<bool>,
    /// For so many looks the screen is still dark.
    pub(super) dark: std::cell::Cell<u32>,
    /// The title makes no camera for the scene.
    pub(super) no_camera: std::cell::Cell<bool>,
}

#[cfg(test)]
impl World for Fake {
    fn player(&self) -> Ped {
        [1, 0]
    }
    fn coords(&self, _ped: Ped) -> [f32; 3] {
        self.at.get()
    }
    fn request_collision(&self, _at: [f32; 3]) {}
    fn max_wanted_level(&self, _level: i32) {}
    fn invincible(&self, _ped: Ped, _on: bool) {}
    fn start_teleport(&self, at: [f32; 3], _radians: f32) {
        self.at.set(at);
        self.did.borrow_mut().push(format!("go {} {}", at[0], at[1]));
    }
    fn camera(&self) -> Option<[f32; 3]> {
        let stands = self.camera.get()?;
        let [x, y, z] = self.at.get();
        Some(if self.presses.get() >= self.follows_after.get() { [x, y - 3.0, z + 1.0] } else { stands })
    }
    fn camera_behind(&self) {
        self.did.borrow_mut().push("camera behind".into());
    }
    fn idle_camera(&self) -> bool {
        self.idle.get()
    }
    fn end_idle_camera(&self) {
        self.did.borrow_mut().push("idle camera ends".into());
    }
    fn saving(&self) -> bool {
        self.saves.get()
    }
    fn show_from(&self, pose: &Pose) -> Result<(), String> {
        if self.no_camera.get() {
            return Err("no camera".into());
        }
        self.did.borrow_mut().push(format!("from {} {} {}", pose.at[0], pose.at[1], pose.at[2]));
        Ok(())
    }
    fn title_cameras(&self) {
        self.did.borrow_mut().push("title cameras".into());
    }
    fn load_around(&self, at: [f32; 3], speed: [f32; 3]) {
        self.did.borrow_mut().push(format!("around {:.1} {:.1} at {:.1}", at[0], at[1], speed[0]));
    }
    fn load_around_player(&self) {
        self.did.borrow_mut().push("around the player".into());
    }
    fn pin(&self, _ped: Ped, on: bool) {
        self.did.borrow_mut().push(format!("pin {on}"));
    }
    fn weather_is(&self, hash: u32) {
        self.did.borrow_mut().push(format!("weather is {hash}"));
    }
    fn clear_population(&self) {
        self.did.borrow_mut().push("nobody".into());
    }
    fn seed(&self, seed: u64) -> bool {
        self.did.borrow_mut().push(format!("seed {seed}"));
        true
    }
    fn fill_population(&self) {
        self.did.borrow_mut().push("fill".into());
    }
    fn density(&self, times: f32) {
        self.did.borrow_mut().push(format!("density {times}"));
    }
    fn shown(&self) -> bool {
        let dark = self.dark.get();
        self.dark.set(dark.saturating_sub(1));
        dark == 0
    }
    fn press(&self, _control: u32, _value: f32) {
        self.presses.set(self.presses.get() + 1);
        // One step forward a press.
        let [x, y, z] = self.at.get();
        self.at.set([x, y + 0.1, z]);
    }
    fn set_clock(&self, h: u32, m: u32) {
        self.did.borrow_mut().push(format!("clock {h}:{m}"));
    }
    fn set_weather(&self, name: u32) {
        self.did.borrow_mut().push(format!("weather {name:#x}"));
    }
    fn time_scale(&self, scale: f32) {
        self.did.borrow_mut().push(format!("scale {scale}"));
    }
    fn wind_speed(&self, speed: f32) {
        self.did.borrow_mut().push(format!("wind {speed}"));
    }
    fn player_visible(&self, _ped: Ped, on: bool) {
        self.did.borrow_mut().push(format!("visible {on}"));
        self.hidings.set(if on { self.hidings.get().saturating_sub(1) } else { self.hidings.get() + 1 });
    }
    fn player_shown(&self, _ped: Ped) -> bool {
        self.hidings.get() == 0
    }
    fn no_population(&self) {
        self.did.borrow_mut().push("no population".into());
    }
    fn clear_area(&self, _at: [f32; 3], _radius: f32) {
        self.did.borrow_mut().push("clear".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vector_is_x_and_y_in_one_cell_and_z_in_the_next() {
        let [xy, z] = vector([1.5, -2.0, 30.25]);
        assert_eq!(f32::from_bits(xy as u32), 1.5);
        assert_eq!(f32::from_bits((xy >> 32) as u32), -2.0);
        assert_eq!(f32::from_bits(z as u32), 30.25);
        assert_eq!(z >> 32, 0);
    }

    #[test]
    fn a_seed_gives_the_same_states_and_none_that_a_generator_stays_in() {
        assert_eq!(states(7), states(7));
        for seed in 0..10_000 {
            let of = states(seed);
            assert!(of.iter().all(|v| *v as u32 != 0 && v >> 32 != 0), "{seed}");
            assert!(of[0] != of[1] && of[1] != of[2] && of != states(seed + 1), "{seed}");
        }
    }

    #[test]
    fn cells_hold_the_values_and_then_zeros() {
        let c = cells(&[7, 8, 9]);
        assert_eq!(&c.0[..4], &[7, 8, 9, 0]);
        assert!(c.0[3..].iter().all(|&v| v == 0));
    }
}
