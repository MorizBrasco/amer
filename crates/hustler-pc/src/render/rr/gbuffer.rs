//! Which textures the engine drew its surfaces into: six targets and depth, known by the formats of the views they are bound with.
//!
//! What is kept is which textures they were, in which frame. They are read where the upscaler is called. For the card that is after the surfaces
//! were drawn, whichever thread recorded which of the two first. So a call takes the pass that was seen in its own frame; or, if that one is not
//! recorded yet, the last frame's, once the same textures were seen in two frames running.
//!
//! Mirrors and probes have such passes too, also of the same size. Only the one that drew the call's own motion and depth is taken: the camera of
//! another is not the call's.
//!
//! From Fidelity (`larp-gpu`'s `rr/gbuffer.rs`, GPL-3.0-or-later).
use std::sync::{Arc, Mutex, PoisonError, Weak};

use super::super::layouts::Bound;
use super::super::resources::{self, What};
use super::super::textures::Tex;
use super::Now;

/// The formats of the pass's views: the surfaces' colours (sRGB), how smooth they are with their normals, what they reflect, their hollows, motion,
/// and what is under their skin.
const PASS: [u32; 6] = [29, 28, 28, 28, 34, 28];
/// Of them: motion, and those the guides are made of (colours, normals, what is reflected).
const MOTION: usize = 4;
const WANTED: [usize; 3] = [0, 1, 2];
/// So many passes are remembered: the main one and those of mirrors and probes.
const KEPT: usize = 4;

/// A texture by its number and by where the title has its memory (0: nobody knows). The engine may lay an object over another one's memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Named {
    pub(crate) id: u32,
    pub(crate) at: u64,
}

impl Named {
    pub(crate) fn new(object: usize, tex: &Tex) -> Named {
        let at = match resources::what(object) {
            Some(What::Texture { address, .. }) => address,
            _ => 0,
        };
        Named { id: tex.id, at }
    }

    pub(crate) fn is(self, other: Named) -> bool {
        self.id == other.id || self.at != 0 && self.at == other.at
    }
}

/// A pass that was seen.
#[derive(Clone)]
struct Seen<T> {
    now: Now,
    size: [u32; 2],
    /// Frames running in which its textures were the same.
    stable: u32,
    motion: Named,
    depth: Named,
    of: T,
}

/// The textures of [`WANTED`]. (They are not kept alive by this.)
#[derive(Clone)]
struct Textures([(Named, Weak<Tex>); 3]);

static SEEN: Mutex<Vec<Seen<Textures>>> = Mutex::new(Vec::new());

fn seen() -> std::sync::MutexGuard<'static, Vec<Seen<Textures>>> {
    SEEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The frames running its textures were the same, after the pass was seen in frame `now`: `was` before that, in frame `last`.
fn stable(was: u32, last: u64, now: u64, same: bool) -> u32 {
    match now.checked_sub(last) {
        Some(0) if same => was,
        Some(1) if same => was.saturating_add(1),
        _ => 1,
    }
}

/// A recorder binds targets: `targets`, colours first, are views in these formats of these objects.
pub(crate) fn bound(now: Now, formats: &[u32], objects: &[usize], targets: &[Bound]) {
    if formats != PASS || objects.len() != PASS.len() + 1 || targets.len() <= PASS.len() {
        return;
    }
    let tex = |i: usize| &targets[i].tex;
    let flat = |t: &Tex| (t.title.samples == 1 && t.title.depth <= 1).then_some([t.title.width as u32, t.title.height]);
    let Some(size) = flat(tex(0)) else { return };
    if (1..=PASS.len()).any(|i| flat(tex(i)) != Some(size)) || !tex(PASS.len()).depth() {
        return;
    }
    let of = Textures(WANTED.map(|i| (Named::new(objects[i], tex(i)), Arc::downgrade(tex(i)))));
    // (The last of the objects is depth's.)
    let new = Seen { now, size, stable: 1, motion: Named::new(objects[MOTION], tex(MOTION)), depth: Named::new(objects[PASS.len()], tex(PASS.len())), of };
    let mut all = seen();
    match all.iter_mut().find(|s| s.size == size && s.motion.id == new.motion.id && s.depth.id == new.depth.id) {
        Some(old) => {
            // (Bound again after every interruption. A thread may still be at the frame before.)
            if old.now.generation == now.generation && old.now.frame > now.frame {
                return;
            }
            let same = old.now.generation == now.generation && old.of.0.iter().zip(&new.of.0).all(|(a, b)| a.0.id == b.0.id);
            *old = Seen { stable: stable(old.stable, old.now.frame, now.frame, same), ..new };
        }
        None => {
            if all.is_empty() {
                tracing::info!("Ray Reconstruction: the pass with the surfaces is found: {}x{}", size[0], size[1]);
            }
            if all.len() >= KEPT
                && let Some(oldest) = (0..all.len()).min_by_key(|&i| (all[i].now.generation, all[i].now.frame))
            {
                all.swap_remove(oldest);
            }
            all.push(new);
        }
    }
}

/// Of the passes that were seen, the one that belongs to a call for pictures of `render` with this motion and depth.
fn pick<T>(all: &[Seen<T>], now: Now, render: [u32; 2], motion: Named, depth: Named) -> Result<usize, String> {
    let own = |s: &Seen<T>| s.motion.is(motion) && s.depth.is(depth);
    let fits = |s: &Seen<T>| s.size[0] >= render[0] && s.size[1] >= render[1] && s.now.generation == now.generation;
    let current = |s: &Seen<T>| s.now.frame == now.frame || s.now.frame + 1 == now.frame && s.stable >= 2;
    let best = (0..all.len()).filter(|&i| own(&all[i]) && fits(&all[i]) && current(&all[i]));
    if let Some(i) = best.min_by_key(|&i| (all[i].now.frame != now.frame, u64::from(all[i].size[0]) * u64::from(all[i].size[1]))) {
        return Ok(i);
    }
    Err(match all.iter().find(|s| fits(s) && own(s)) {
        Some(s) if s.now.frame + 1 == now.frame => "this frame's surfaces are not recorded yet, and the last frame's textures are new".into(),
        Some(_) => "the surfaces were not drawn in this frame or the last".into(),
        None if all.iter().any(|s| fits(s)) => "the surfaces that were drawn have other motion and depth than the upscaler is given".into(),
        None => "no surfaces of this size were seen".into(),
    })
}

/// What a call takes.
pub(crate) struct Surfaces {
    pub(crate) colours: Arc<Tex>,
    pub(crate) normals: Arc<Tex>,
    pub(crate) reflected: Arc<Tex>,
    /// The normals' name.
    pub(crate) named: Named,
}

/// The surfaces for a call; an error says why there are none.
pub(crate) fn of_call(now: Now, render: [u32; 2], motion: Named, depth: Named) -> Result<Surfaces, String> {
    let all = seen();
    let of = &all[pick(&all, now, render, motion, depth)?].of.0;
    let [colours, normals, reflected] = of.each_ref().map(|(_, t)| t.upgrade());
    match (colours, normals, reflected) {
        (Some(colours), Some(normals), Some(reflected)) => Ok(Surfaces { colours, normals, reflected, named: of[1].0 }),
        _ => Err("the engine gave up the textures of its surfaces".into()),
    }
}

/// The engine makes its textures anew: none that were seen are taken any more.
pub(crate) fn forget() {
    seen().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [Named; 2] = [Named { id: 4, at: 0x40 }, Named { id: 9, at: 0x90 }];

    fn pass(frame: u64, stable: u32, size: [u32; 2], [motion, depth]: [Named; 2]) -> Seen<()> {
        Seen { now: Now { frame, generation: 1 }, size, stable, motion, depth, of: () }
    }

    #[test]
    fn only_the_pass_with_the_calls_own_motion_and_depth_is_taken() {
        let now = Now { frame: 20, generation: 1 };
        let render = [2656, 1104];
        let find = |all: &[Seen<()>], names: [Named; 2]| pick(all, now, render, names[0], names[1]);
        let mirror = [Named { id: 5, at: 0x50 }, Named { id: 10, at: 0xa0 }];
        let all = [pass(20, 9, render, mirror), pass(20, 1, [3440, 1440], NAMES), pass(20, 1, render, NAMES)];
        assert_eq!(find(&all, NAMES), Ok(2));
        assert!(find(&all[..1], NAMES).unwrap_err().contains("other motion"));
        // The same memory under another object's name is the same picture.
        assert_eq!(find(&all, [Named { id: 70, at: 0x40 }, Named { id: 71, at: 0x90 }]), Ok(2));
        assert!(find(&all, [Named { id: 70, at: 0 }, Named { id: 71, at: 0 }]).is_err());
        // The frame before serves if it was the same twice.
        assert_eq!(find(&[pass(19, 2, render, NAMES)], NAMES), Ok(0));
        assert!(find(&[pass(19, 1, render, NAMES)], NAMES).unwrap_err().contains("not recorded yet"));
        assert!(find(&[pass(18, 9, render, NAMES)], NAMES).is_err());
        assert!(find(&[pass(20, 9, [1280, 720], NAMES)], NAMES).unwrap_err().contains("of this size"));
        assert!(pick(&[pass(20, 9, render, NAMES)], Now { generation: 2, ..now }, render, NAMES[0], NAMES[1]).is_err());
    }

    #[test]
    fn textures_are_stable_only_frame_after_frame() {
        assert_eq!([stable(3, 7, 7, true), stable(3, 7, 8, true), stable(3, 7, 9, true), stable(3, 7, 8, false)], [3, 4, 1, 1]);
    }
}
