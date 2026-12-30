//! Holding the world still for comparisons: the simulation stopped
//! (pedestrians, traffic, physics, the clock and the wind in the trees) while
//! the frame keeps being drawn, the streets kept empty so a scene matches
//! across relaunches, and the player hidden, whose idle pose differs run to
//! run. The scene's `freeze`, `empty` and `player` steps all go through here,
//! once per script tick. So do the scene's own `camera` and what every scene
//! wants: the title's idle camera, which comes when nobody touches the
//! controls, is sent away.
//!
//! A player who takes the controls gets them: as long as they have them time
//! runs, they are seen, and the camera is theirs, whatever the scene asked for.
//!
//! Ported from PengVIn, GPL-3, crates/pengvin-loader/src/route/hold.rs.
//!
//! The stop is the time scale at 0, asked again every tick since the title's
//! own scripts set it too. The engine's pause (`SET_GAME_PAUSED`) is not used:
//! it stops the script tick this runs on, so nothing could end it. The
//! foliage sways by its own clock, not the time scale, so the wind is set to
//! 0 for the freeze and handed back to the title (a negative speed) after.

use super::camera::Pose;
use super::world::World;

/// How far from the player the title's own pedestrians and traffic go when
/// the streets are emptied.
pub(super) const CLEAR_RADIUS: f32 = 300.0;
/// A hidden player is looked at this often and hidden again if the title
/// showed it.
const HIDE_TICKS: u32 = 60;
/// How long the player is asked to show again, once a tick, before the hold
/// gives up. The title keeps one hiding per script that asked and the tick
/// runs on whichever script calls first in a frame, so a show clears only the
/// hiding of the script it runs on: it is asked until the player is seen.
const SHOW_TICKS: u32 = 600;

/// A player held in place who is further off than this has left it.
const STRAYED_M: f32 = 2.0;

#[derive(Debug, Default)]
pub(super) struct Hold {
    frozen: bool,
    frozen_applied: bool,
    empty: bool,
    cleared: bool,
    hidden: bool,
    hidden_applied: bool,
    /// Ticks left to ask the player to show again.
    showing: u32,
    ticks: u32,
    /// The idle camera is up; how often it came.
    idle: bool,
    idles: u32,
    /// Where the scene has its pictures taken from; whether it is so.
    camera: Option<Pose>,
    camera_up: bool,
    /// How fast it moves, in metres a second.
    speed: [f32; 3],
    /// The world is to be loaded around that camera, not around the player; whether it is so, and where the player was left then.
    follows: bool,
    left: Option<[f32; 3]>,
    /// So many times the title's own crowd and traffic, in every frame.
    density: Option<f32>,
    /// How far the player has come from there, once that was said.
    strayed: bool,
    /// The player has the controls.
    theirs: bool,
}

impl Hold {
    #[cfg(test)]
    pub(super) fn held(&self) -> bool {
        self.frozen || self.empty || self.hidden
    }

    pub(super) fn set_frozen(&mut self, on: bool) {
        self.frozen = on;
    }

    /// Turning it on clears the area around the player again on the next tick.
    pub(super) fn set_empty(&mut self, on: bool) {
        self.empty = on;
        self.cleared = false;
    }

    pub(super) fn set_hidden(&mut self, on: bool) {
        self.hidden = on;
    }

    /// None: from the title's own cameras.
    pub(super) fn set_camera(&mut self, from: Option<Pose>) {
        self.camera = from;
        self.speed = [0.0; 3];
    }

    /// The camera is there on its way, so fast.
    pub(super) fn fly_camera(&mut self, from: Pose, speed: [f32; 3]) {
        self.camera = Some(from);
        self.speed = speed;
    }

    /// The world is loaded around the scene's camera while it has one, and the player stays where they are; or around the player, as the title
    /// does it.
    pub(super) fn set_follows(&mut self, on: bool) {
        self.follows = on;
    }

    /// None: as many as the title wants.
    pub(super) fn set_density(&mut self, times: Option<f32>) {
        self.density = times;
    }

    pub(super) fn follows(&self) -> bool {
        self.follows
    }

    /// Where the scene has its pictures taken from, if from a camera of its own.
    pub(super) fn camera(&self) -> Option<Pose> {
        self.camera
    }

    /// While the player has the controls nothing holds the camera, the player or time.
    pub(super) fn set_theirs(&mut self, theirs: bool) {
        self.theirs = theirs;
    }

    /// Lets the world run again, as it was before the hold.
    pub(super) fn release(&mut self, world: &dyn World) {
        self.frozen = false;
        self.empty = false;
        self.hidden = false;
        self.camera = None;
        self.density = None;
        // (Without a camera nothing of it fails.)
        let _ = self.tick(world);
    }

    /// The world is loaded around the camera of the scene's own. The ground under the player goes then: without being held they would fall through
    /// the world. (Nothing puts them back: setting a ped's place from here has crashed the title, see `world.rs`. The log says if they left.)
    fn load_world(&mut self, world: &dyn World) {
        match self.camera.filter(|_| self.follows && !self.theirs) {
            Some(from) => {
                if self.left.is_none() {
                    let player = world.player();
                    world.pin(player, true);
                    self.left = Some(world.coords(player));
                    self.strayed = false;
                    tracing::info!("scene hold: the world is loaded around the scene's camera; the player stays at {:?}", world.coords(player));
                }
                world.load_around(from.at, self.speed);
                if let Some(left) = self.left.filter(|_| !self.strayed && self.ticks.is_multiple_of(HIDE_TICKS)) {
                    let at = world.coords(world.player());
                    let far = (0..3).map(|i| (at[i] - left[i]).powi(2)).sum::<f32>().sqrt();
                    if far > STRAYED_M {
                        tracing::warn!("scene hold: the player is {far:.1} m from where they were left");
                        self.strayed = true;
                    }
                }
            }
            None if self.left.take().is_some() => {
                world.load_around_player();
                world.pin(world.player(), false);
                tracing::info!("scene hold: the world is loaded around the player again");
            }
            None => {}
        }
    }

    /// One script tick with the player's ped up. An error: the scene has no
    /// camera of its own where it wants one.
    pub(super) fn tick(&mut self, world: &dyn World) -> Result<(), String> {
        self.ticks = self.ticks.wrapping_add(1);
        let (frozen, hidden) = (self.frozen && !self.theirs, self.hidden && !self.theirs);
        match self.camera.as_ref().filter(|_| !self.theirs) {
            Some(from) => {
                world.show_from(from)?;
                self.camera_up = true;
            }
            None if self.camera_up => {
                world.title_cameras();
                self.camera_up = false;
            }
            None => {}
        }
        self.load_world(world);
        let idle = world.idle_camera();
        if idle {
            world.end_idle_camera();
        }
        if idle != self.idle {
            self.idles += u32::from(idle);
            tracing::info!(times = self.idles, "scene hold: the title's idle camera {}", if idle { "came and is sent away" } else { "is gone" });
            self.idle = idle;
        }
        if frozen != self.frozen_applied {
            if frozen {
                world.wind_speed(0.0);
            } else {
                world.time_scale(1.0);
                world.wind_speed(-1.0);
            }
            tracing::info!(frozen, "scene hold: freeze changed");
            self.frozen_applied = frozen;
        }
        if frozen {
            world.time_scale(0.0);
        }
        if hidden != self.hidden_applied {
            tracing::info!(hidden, "scene hold: player hidden changed");
            self.hidden_applied = hidden;
            self.showing = if hidden { 0 } else { SHOW_TICKS };
            if hidden {
                world.player_visible(world.player(), false);
            }
        } else if hidden && self.ticks.is_multiple_of(HIDE_TICKS) {
            let player = world.player();
            if world.player_shown(player) {
                world.player_visible(player, false);
            }
        }
        if self.showing > 0 {
            let player = world.player();
            if world.player_shown(player) {
                tracing::info!(asks = SHOW_TICKS - self.showing, "scene hold: player shown again");
                self.showing = 0;
            } else {
                world.player_visible(player, true);
                self.showing -= 1;
                if self.showing == 0 {
                    tracing::warn!("scene hold: the player still hidden after {SHOW_TICKS} asks to show");
                }
            }
        }
        if let Some(density) = self.density.filter(|_| !self.empty && !self.theirs) {
            world.density(density);
        }
        if self.empty {
            world.no_population();
            if !self.cleared {
                let at = world.coords(world.player());
                world.clear_area(at, CLEAR_RADIUS);
                tracing::info!("scene hold: streets emptied within {CLEAR_RADIUS} m of {at:?}");
                self.cleared = true;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::world::Fake;

    fn tick(hold: &mut Hold) -> Vec<String> {
        let world = Fake::default();
        hold.tick(&world).unwrap();
        world.did.take()
    }

    #[test]
    fn a_freeze_stops_time_every_tick_and_hands_time_and_wind_back_once() {
        let mut hold = Hold::default();
        assert!(tick(&mut hold).is_empty());
        hold.set_frozen(true);
        assert_eq!(tick(&mut hold), ["wind 0", "scale 0"]);
        assert_eq!(tick(&mut hold), ["scale 0"]);
        hold.set_frozen(false);
        assert_eq!(tick(&mut hold), ["scale 1", "wind -1"]);
        assert!(tick(&mut hold).is_empty());
    }

    #[test]
    fn whoever_has_the_controls_has_the_camera_and_time_runs() {
        let mut hold = Hold::default();
        hold.set_frozen(true);
        hold.set_hidden(true);
        hold.set_camera(Some(Pose { at: [1.0, 2.0, 3.0], pitch: 0.0, heading: 90.0, fov: 50.0 }));
        let (world, held) = (Fake::default(), ["from 1 2 3", "wind 0", "scale 0", "visible false"]);
        let tick = |hold: &mut Hold| {
            hold.tick(&world).unwrap();
            world.did.take()
        };
        assert_eq!(tick(&mut hold), held);
        hold.set_theirs(true);
        assert_eq!(tick(&mut hold), ["title cameras", "scale 1", "wind -1", "visible true"], "all of it at once");
        tick(&mut hold);
        assert!(tick(&mut hold).is_empty() && world.player_shown(world.player()), "and nothing comes back while they play");
        // What the scene asks for meanwhile waits too.
        hold.set_camera(Some(Pose { at: [5.0, 2.0, 3.0], pitch: 0.0, heading: 90.0, fov: 50.0 }));
        assert!(tick(&mut hold).is_empty());
        hold.set_theirs(false);
        assert_eq!(tick(&mut hold), ["from 5 2 3", "wind 0", "scale 0", "visible false"]);
    }

    #[test]
    fn the_idle_camera_is_sent_away_until_it_is_gone() {
        let (world, mut hold) = (Fake::default(), Hold::default());
        world.idle.set(true);
        hold.tick(&world).unwrap();
        hold.tick(&world).unwrap();
        world.idle.set(false);
        hold.tick(&world).unwrap();
        assert_eq!(world.did.take(), ["idle camera ends", "idle camera ends"]);
        assert_eq!((hold.idle, hold.idles), (false, 1));
    }

    #[test]
    fn the_scenes_camera_is_asked_for_every_tick_and_handed_back_once() {
        let from = |x: f32| Some(Pose { at: [x, 2.0, 3.0], pitch: 0.0, heading: 90.0, fov: 50.0 });
        let mut hold = Hold::default();
        hold.set_camera(from(1.0));
        assert_eq!((tick(&mut hold), tick(&mut hold)), (vec!["from 1 2 3".to_owned()], vec!["from 1 2 3".to_owned()]));
        hold.set_camera(from(5.0));
        assert_eq!(tick(&mut hold), ["from 5 2 3"]);
        hold.set_camera(None);
        assert_eq!(tick(&mut hold), ["title cameras"]);
        assert!(tick(&mut hold).is_empty());
        let world = Fake::default();
        world.no_camera.set(true);
        hold.set_camera(from(1.0));
        assert_eq!(hold.tick(&world), Err("no camera".to_owned()));
        // Nothing to hand back.
        hold.release(&world);
        assert!(world.did.take().is_empty());
    }

    #[test]
    fn the_world_is_loaded_around_the_scenes_camera_when_told_so_and_around_the_player_after() {
        let pose = |x: f32| Pose { at: [x, 2.0, 3.0], pitch: 0.0, heading: 90.0, fov: 50.0 };
        let mut hold = Hold::default();
        hold.set_follows(true);
        assert!(tick(&mut hold).is_empty(), "no camera of the scene's own, nothing to load around");
        hold.set_camera(Some(pose(1.0)));
        assert_eq!(tick(&mut hold), ["from 1 2 3", "pin true", "around 1.0 2.0 at 0.0"]);
        hold.fly_camera(pose(5.0), [20.0, 0.0, 0.0]);
        assert_eq!(tick(&mut hold), ["from 5 2 3", "around 5.0 2.0 at 20.0"], "every tick, and the player is held once");
        hold.set_camera(Some(pose(6.0)));
        assert_eq!(tick(&mut hold), ["from 6 2 3", "around 6.0 2.0 at 0.0"], "it stands again");
        hold.set_camera(None);
        assert_eq!(tick(&mut hold), ["title cameras", "around the player", "pin false"]);
        assert!(tick(&mut hold).is_empty());
        // The player takes over: the world is theirs at once. And a scene that did not ask leaves it theirs.
        hold.set_camera(Some(pose(1.0)));
        tick(&mut hold);
        hold.set_theirs(true);
        assert_eq!(tick(&mut hold), ["title cameras", "around the player", "pin false"]);
        let mut hold = Hold::default();
        hold.set_camera(Some(pose(1.0)));
        assert_eq!(tick(&mut hold), ["from 1 2 3"]);
    }

    #[test]
    fn empty_streets_clear_the_area_once_per_switch_on_and_hold_the_population_every_tick() {
        let mut hold = Hold::default();
        hold.set_empty(true);
        assert_eq!(tick(&mut hold), ["no population", "clear"]);
        assert_eq!(tick(&mut hold), ["no population"]);
        hold.set_empty(true);
        assert_eq!(tick(&mut hold), ["no population", "clear"]);
    }

    #[test]
    fn a_player_hidden_more_than_once_is_asked_to_show_until_seen() {
        let world = Fake::default();
        let mut hold = Hold::default();
        hold.set_hidden(true);
        hold.tick(&world).unwrap();
        assert_eq!(world.hidings.get(), 1);
        for _ in 0..HIDE_TICKS {
            hold.tick(&world).unwrap();
        }
        assert_eq!(world.hidings.get(), 1, "a player still hidden is not hidden again");
        // Something else (another script's hiding left over) keeps it hidden twice over.
        world.hidings.set(2);
        world.did.take();
        hold.set_frozen(true);
        hold.release(&world);
        hold.tick(&world).unwrap();
        hold.tick(&world).unwrap();
        assert_eq!(world.did.take(), ["visible true", "visible true"], "a freeze asked and released in one tick never applied");
        assert!(world.player_shown([1, 0]));
        assert!(!hold.held());
    }
}
