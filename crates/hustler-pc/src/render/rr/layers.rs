//! Water and glass in front of the surfaces.
//!
//! The engine draws both after its surfaces, so where one of them is in front the guides would be of what is behind: a lake's bed, the room behind a
//! window; and the model would wipe the reflections away with the noise. Four programs of the engine's read them: the two that trace the water's rays,
//! and those that put the water's and the glass's reflections together with those of the frames before. What they read is still there when the upscaler
//! is called, so all that is kept is which textures it was, and in which frame. The pass takes them where they are in front (`layer_at` in
//! `shaders/rr_guides.hlsl`).
//!
//! The frame adds a number of its own to the water's roughness. The processor has it in its memory if the call is of the same frame as the note; the card
//! has it in any case, and copies it beside a marker ([`super::copies`]).
//!
//! From Fidelity (`larp-gpu`'s `rr/layers.rs`, GPL-3.0-or-later), which has it from beer 0.13.0.
use std::sync::{Arc, Mutex, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use super::copies::{self, Book, Copied, lock};
use super::Now;
use crate::render::textures::Tex;

/// The water of a frame, by the numbers of its three textures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Of([u32; 3]);
impl copies::Of for Of {}

/// Where the card has the number that is added to the water's roughness. (There is no texture to it: it is in the marker.)
pub(crate) type Bias = Copied<(), ()>;

static BIASES: Mutex<Book<Of, (), ()>> = Mutex::new(Book::new());

/// Textures a program read or wrote in frame `now`. They are not kept alive by this.
#[derive(Clone)]
struct Noted<const N: usize> {
    now: Now,
    of: [Weak<Tex>; N],
}

impl<const N: usize> Noted<N> {
    fn new(now: Now, of: [&Arc<Tex>; N]) -> Self {
        Noted { now, of: of.map(Arc::downgrade) }
    }

    /// Them, for a call in frame `now`: a program that comes before the call on the card may not be recorded yet, and then those of the frame before are
    /// the same.
    fn of_call(&self, now: Now) -> Option<[Arc<Tex>; N]> {
        if !follows(self.now, now) {
            return None;
        }
        let all: Vec<Arc<Tex>> = self.of.iter().filter_map(Weak::upgrade).collect();
        all.try_into().ok()
    }
}

/// Whether what was seen in `then` holds in `now`: the same frame or the one after it.
fn follows(then: Now, now: Now) -> bool {
    then.generation == now.generation && now.frame.checked_sub(then.frame).is_some_and(|n| n <= 1)
}

struct Notes {
    /// The water's surface, its depth, and how far its rays went.
    water: Option<Noted<3>>,
    /// What the frame adds to its roughness, and whether its rays were spread over the frames by our number.
    bias: Option<f32>,
    spread: bool,
    /// What its rays hit.
    water_rays: Option<Noted<1>>,
    /// The glass and how far its rays went; and what they hit.
    glass: Option<Noted<2>>,
    glass_rays: Option<Noted<1>>,
}

static NOTES: Mutex<Notes> = Mutex::new(Notes { water: None, bias: None, spread: false, water_rays: None, glass: None, glass_rays: None });

/// The water's rays were traced: its surface, its depth, and how far they went; what is added to its roughness, if the processor can tell; and whether
/// they were spread by a number of ours. Where the card is to put the first number, if there is room for it.
pub(crate) fn water(now: Now, of: [&Arc<Tex>; 3], bias: Option<f32>, spread: bool) -> Option<Bias> {
    let mut notes = lock(&NOTES);
    if notes.water.is_none() {
        let [surface, depth, distance] = of.map(|t| (t.title.width, t.title.height, t.format));
        tracing::info!("Ray Reconstruction: the water is found: its surface {surface:?}, depth {depth:?}, its rays' distances {distance:?}, {bias:?} added to its roughness");
    }
    (notes.water, notes.bias, notes.spread) = (Some(Noted::new(now, of)), bias, spread);
    drop(notes);
    lock(&BIASES).write(now, Of(of.map(|t| t.id)), (), |()| Ok(())).ok()
}

/// The water's reflections were put together: what its rays hit.
pub(crate) fn water_rays(now: Now, rays: &Arc<Tex>) {
    lock(&NOTES).water_rays = Some(Noted::new(now, [rays]));
}

/// The glass's reflections were put together: the glass, how far its rays went, and what they hit.
pub(crate) fn glass(now: Now, of: [&Arc<Tex>; 2], rays: Option<&Arc<Tex>>) {
    let mut notes = lock(&NOTES);
    if notes.glass.is_none() {
        let [layer, distance] = of.map(|t| (t.title.width, t.title.height, t.format));
        tracing::info!("Ray Reconstruction: the glass is found: {layer:?}, its rays' distances {distance:?}");
    }
    (notes.glass, notes.glass_rays) = (Some(Noted::new(now, of)), rays.map(|r| Noted::new(now, [r])));
}

/// The water for a call.
pub(crate) struct Water {
    pub(crate) surface: Arc<Tex>,
    pub(crate) depth: Arc<Tex>,
    pub(crate) distance: Arc<Tex>,
    pub(crate) rays: Option<Arc<Tex>>,
    /// What the processor saw is added to its roughness (nought: it did not), and where the card has it.
    pub(crate) bias: f32,
    pub(crate) card: Option<Bias>,
    /// Its rays were spread over the frames by our number: a point's roughness is that of all it stands for.
    pub(crate) spread: bool,
}

/// The glass for a call.
pub(crate) struct Glass {
    pub(crate) layer: Arc<Tex>,
    pub(crate) distance: Arc<Tex>,
    pub(crate) rays: Option<Arc<Tex>>,
}

/// The size of a flat texture in one of these formats.
fn size(tex: &Tex, formats: &[u32]) -> Option<[u32; 2]> {
    let t = &tex.title;
    let flat = t.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32 && t.depth <= 1 && t.samples == 1;
    (flat && formats.contains(&tex.format)).then_some([t.width as u32, t.height])
}

/// The formats of the water's surface, of the glass, of rays' distances and of what they hit.
const SURFACE: [u32; 2] = [27, 28];
const LAYER: [u32; 2] = [15, 17];
const DISTANCE: [u32; 2] = [33, 34];
const RAYS: [u32; 2] = [39, 42];

/// Whether rays' distances of this size belong to a picture of `render`: there is a ray for a point at most.
fn within(size: Option<[u32; 2]>, render: [u32; 2]) -> bool {
    size.is_some_and(|s| s.iter().zip(render).all(|(&n, most)| (1..=most).contains(&n)))
}

/// What rays hit, if it is a word for each of the rays that have these distances.
fn beside(rays: Option<&Noted<1>>, now: Now, distance: &Tex) -> Option<Arc<Tex>> {
    let [rays] = rays?.of_call(now)?;
    (size(&rays, &RAYS)? == size(distance, &DISTANCE)?).then_some(rays)
}

/// The number that is added to the water's roughness, if it can be one.
fn sane(bias: Option<f32>) -> f32 {
    bias.filter(|b| b.is_finite() && b.abs() <= 1.0).unwrap_or(0.0)
}

/// The water for a call for a picture of `render`: none if there is none, an error if it is not as we know it.
pub(crate) fn water_of(now: Now, render: [u32; 2]) -> Result<Option<Water>, String> {
    let notes = lock(&NOTES);
    let Some(noted) = &notes.water else { return Ok(None) };
    let Some([surface, depth, distance]) = noted.of_call(now) else { return Ok(None) };
    // (What the processor saw is of its own frame only.)
    let (bias, spread) = (sane(notes.bias.filter(|_| noted.now == now)), notes.spread);
    let rays = beside(notes.water_rays.as_ref(), now, &distance);
    drop(notes);
    let whole = |t: &Tex| [t.title.width as u32, t.title.height];
    if size(&surface, &SURFACE) != Some(render) || whole(&depth) != render || !within(size(&distance, &DISTANCE), render) {
        let all = [&surface, &depth, &distance].map(|t| (whole(t), t.format));
        return Err(format!("the water's surface, depth and distances are {all:?}, and the picture {render:?}"));
    }
    let card = lock(&BIASES).read(now, Of([surface.id, depth.id, distance.id]), |()| Ok(()), |()| Ok(())).ok();
    Ok(Some(Water { surface, depth, distance, rays, bias, card, spread }))
}

/// The same of the glass.
pub(crate) fn glass_of(now: Now, render: [u32; 2]) -> Result<Option<Glass>, String> {
    let notes = lock(&NOTES);
    let Some([layer, distance]) = notes.glass.as_ref().and_then(|n| n.of_call(now)) else { return Ok(None) };
    let rays = beside(notes.glass_rays.as_ref(), now, &distance);
    drop(notes);
    if size(&layer, &LAYER) != Some(render) || !within(size(&distance, &DISTANCE), render) {
        let all = [&layer, &distance].map(|t| (t.title.width, t.title.height, t.format));
        return Err(format!("the glass and its rays' distances are {all:?}, and the picture {render:?}"));
    }
    Ok(Some(Glass { layer, distance, rays }))
}

pub(super) fn forget() {
    *lock(&NOTES) = Notes { water: None, bias: None, spread: false, water_rays: None, glass: None, glass_rays: None };
    lock(&BIASES).forget();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_holds_for_its_frame_and_the_next() {
        let at = |frame, generation| Now { frame, generation };
        for (then, now, holds) in [
            (at(10, 2), at(10, 2), true),
            (at(10, 2), at(11, 2), true),
            (at(10, 2), at(12, 2), false),
            (at(10, 2), at(9, 2), false),
            (at(10, 2), at(10, 3), false),
        ] {
            assert_eq!(follows(then, now), holds, "{then:?} {now:?}");
        }
    }

    #[test]
    fn rays_belong_to_a_picture_with_a_point_for_each() {
        let render = [2656, 1104];
        assert!(within(Some(render), render) && within(Some([1328, 552]), render));
        assert!(!within(Some([2657, 1104]), render) && !within(Some([0, 552]), render) && !within(None, render));
    }

    #[test]
    fn what_is_added_to_the_roughness_is_a_number_of_that_kind() {
        assert_eq!([Some(0.25), Some(-1.0), Some(1.5), Some(f32::NAN), None].map(sane), [0.25, -1.0, 0.0, 0.0, 0.0]);
    }
}
