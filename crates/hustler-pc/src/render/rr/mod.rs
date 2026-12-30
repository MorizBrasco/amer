//! What DLSS Ray Reconstruction is told of a frame. (`crate::upscaler` runs it in the place of Super Resolution.)
//!
//! NVIDIA's model takes the noise out of traced light and makes the picture large in one go. For that it wants to know more than Super Resolution:
//! the surfaces' colours, normals and roughness, how much they reflect, where the camera is, and how far the rays of reflections went. The engine has
//! all of it in textures of its own. A pass of ours puts them into NVIDIA's form right before the model runs.
//!
//! * [`gbuffer`]: which textures the surfaces were drawn into. [`camera`]: the camera of the frame. [`alignment`]: what this frame shares with the last.
//! * [`layers`]: the water and the glass in front of them. [`hit`] and [`finish`]: how far reflections' rays went and how wet surfaces are finished, of
//!   which there have to be copies ([`copies`]). [`objects`]: what moves and is only in reflections. [`Behind`]: the engine's programs that write or
//!   read all that; `behind.rs` is what the recorder does there.
//! * [`guides`]: the pass. [`skin`]: one guide more, which other passes make while the picture is drawn.
//!
//! What a call needs may be recorded on another thread, before it or after it. Nothing here waits: what is not there is left out, and without the
//! surfaces Super Resolution makes the frame.
//!
//! From Fidelity (`larp-gpu`'s `rr.rs` and `rr/`, GPL-3.0-or-later, and those it credits).
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;

use super::recorder::Renderer;
use super::textures::Tex;

mod alignment;
mod camera;
#[cfg(test)]
pub(super) mod card_tests;
pub(super) mod copies;
pub(super) mod finish;
pub(super) mod gbuffer;
pub(super) mod guides;
pub(super) mod hit;
pub(super) mod layers;
pub(super) mod objects;
pub(super) mod skin;

use alignment::Jitter;
pub(crate) use camera::Camera;
use copies::{Kind, Markers};
use gbuffer::Named;
use guides::{Call, Finish, Glass, Hit, More, Objects, Outputs, Pass, Place, Water};

/// The engine's frames so far, and how often it made its textures anew: what was seen before that is not used after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Now {
    pub(crate) frame: u64,
    pub(crate) generation: u64,
}

/// So many places within a pixel NVIDIA wants at least (DLSS-RR guide, 3.6).
const PLACES: i32 = 32;
/// So many refusals in a row, and Super Resolution has the rest of the run.
const GIVES_UP: u64 = 30;

/// It is asked for, and NGX has it. Set before the game runs.
static ON: AtomicBool = AtomicBool::new(false);
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static PASS: OnceLock<Pass> = OnceLock::new();
static MARKERS: OnceLock<Markers> = OnceLock::new();
static OBJECTS: OnceLock<objects::Store> = OnceLock::new();

/// The engine's programs behind which something is kept, by their hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Behind {
    /// Puts together the reflections of which a ray stands for four points (`CS_TemporalResolve2_Opaque_FrameStatistics`): how far the rays went.
    Distances,
    /// Those with a ray for every point (`CS_TemporalResolveOpaque_FrameStatistics`): the depth of what the mirror shows.
    MirrorDepths,
    /// Chooses the surfaces' normals and roughness for the reflections: how wet and lacquered ones are finished.
    Finish,
    /// Traces the water's rays, alone or along the screen first.
    Water,
    /// Puts the water's reflections together (`CS_TemporalResolveWater`), and the glass's (`CS_TemporalResolveAlpha`).
    WaterRays,
    Glass,
    /// Traces reflections (`CS_RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar`): which instances the rays met.
    Traced,
    /// Draws the light under skin into the picture (two programs with the same code): what that changes.
    Skin,
}

impl Behind {
    /// `None`: nothing is kept behind it, or nobody wants it in this run. (Asked once for each of the engine's pipeline objects. The settings decide
    /// before the engine makes any.)
    pub(crate) fn of(compute: Option<u64>, pixel: Option<u64>) -> Option<Behind> {
        if !ON.load(Relaxed) { None } else { Self::by_hash(compute.or(pixel)?) }
    }

    fn by_hash(program: u64) -> Option<Behind> {
        Some(match program {
            0x7188_3e40_620a_567a => Behind::Distances,
            0x4031_c6c0_5fa7_ec48 => Behind::MirrorDepths,
            0xf0c9_1b4d_2578_f5bf => Behind::Finish,
            0x0494_59e0_c78e_0d50 | 0x1127_6d0c_8bbe_180a => Behind::Water,
            0x441c_0b39_40dd_fa2d => Behind::WaterRays,
            0x1069_ceb5_74bc_92ca => Behind::Glass,
            0x6d7f_e774_5ab9_c6d8 => Behind::Traced,
            0xe070_816c_3b88_9df0 | 0x3fda_1840_1a28_1695 => Behind::Skin,
            _ => return None,
        })
    }

    /// Why nothing could be kept, said once for each.
    pub(crate) fn failed(self, why: &str) {
        static SAID: AtomicU64 = AtomicU64::new(0);
        let bit = 1 << self as u32;
        if SAID.fetch_or(bit, Relaxed) & bit == 0 {
            tracing::info!("Ray Reconstruction: nothing is kept behind the program for {self:?}: {why} (said once)");
        }
    }
}

/// How what a surface reflects is told (`LARP_RR_SPECULAR`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Specular {
    /// NVIDIA's own formula (`EnvBRDFApprox2`).
    #[default]
    Nvidia,
    /// Karis's.
    EnvBrdf,
    /// As the material has it.
    F0,
}

impl Specular {
    /// Its number for the pass. (The formulas want the direction to the eye.)
    fn code(self, camera: bool) -> u32 {
        match self {
            Specular::Nvidia if camera => 2,
            Specular::EnvBrdf if camera => 1,
            _ => 0,
        }
    }
}

/// What can be tried out by environment variables, to find faults or to compare. Nobody needs them to play.
#[derive(Clone, Debug)]
pub(crate) struct Tries {
    /// `LARP_RR_HIT`: how far the reflections' rays went is told.
    pub(crate) hit: bool,
    pub(crate) specular: Specular,
    /// `LARP_RR_TOKSVIG`: how much uneven normals widen the roughness.
    pub(crate) toksvig: f32,
    /// `LARP_RR_RESPONSIVITY`: where reflections changed is told.
    pub(crate) responsivity: bool,
    /// `LARP_RR_RAW_REFLECTIONS`: reflections come as they were traced.
    pub(crate) raw: bool,
    pub(crate) jitter: Jitter,
    /// `LARP_RR_PREV_DEPTH`: surfaces are looked for in the last frame at the depth they had there.
    pub(crate) prev_depth: bool,
    /// `LARP_RR_SKIN`: what the light under skin changed is told.
    pub(crate) skin: bool,
}

impl Default for Tries {
    fn default() -> Tries {
        Tries { hit: true, specular: Specular::Nvidia, toksvig: 1.0, responsivity: false, raw: true, jitter: Jitter::Native, prev_depth: true, skin: true }
    }
}

impl Tries {
    /// `of`: the value of an environment variable.
    fn read(of: impl Fn(&str) -> Option<String>) -> Tries {
        let usual = Tries::default();
        let word = |name: &str| of(name).map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty());
        fn one<T: Copy>(name: &str, word: Option<String>, usual: T, all: &[(&str, T)]) -> T {
            let Some(word) = word else { return usual };
            all.iter().find(|(w, _)| *w == word).map_or_else(
                || {
                    tracing::warn!("{name}={word}: it is one of {:?}; as usual then", all.iter().map(|a| a.0).collect::<Vec<_>>());
                    usual
                },
                |a| a.1,
            )
        }
        const SWITCH: [(&str, bool); 6] = [("on", true), ("1", true), ("true", true), ("off", false), ("0", false), ("false", false)];
        let switch = |name: &str, usual: bool| one(name, word(name), usual, &SWITCH);
        let toksvig = match word("LARP_RR_TOKSVIG").as_deref() {
            None | Some("on" | "true") => usual.toksvig,
            Some("off" | "false") => 0.0,
            Some(v) => v.parse::<f32>().ok().filter(|v| v.is_finite()).map_or(usual.toksvig, |v| v.clamp(0.0, 1.0)),
        };
        Tries {
            hit: switch("LARP_RR_HIT", usual.hit),
            specular: one("LARP_RR_SPECULAR", word("LARP_RR_SPECULAR"), usual.specular, &[("nvidia", Specular::Nvidia), ("envbrdf", Specular::EnvBrdf), ("f0", Specular::F0)]),
            toksvig,
            responsivity: switch("LARP_RR_RESPONSIVITY", usual.responsivity),
            raw: switch("LARP_RR_RAW_REFLECTIONS", usual.raw),
            jitter: one("LARP_RR_GUIDE_JITTER", word("LARP_RR_GUIDE_JITTER"), usual.jitter, &[("native", Jitter::Native), ("auto", Jitter::Native), ("off", Jitter::Off), ("flip", Jitter::Flip)]),
            prev_depth: switch("LARP_RR_PREV_DEPTH", usual.prev_depth),
            skin: switch("LARP_RR_SKIN", usual.skin),
        }
    }
}

/// Read once.
pub(crate) fn tries() -> &'static Tries {
    static TRIES: OnceLock<Tries> = OnceLock::new();
    TRIES.get_or_init(|| Tries::read(|name| std::env::var(name).ok()))
}

/// NGX has the model for this card: the pass is made, and from the first picture on it is used. An error says why not.
pub(crate) fn start(device: &ID3D12Device) -> Result<(), String> {
    let pass = Pass::new(device)?;
    let _ = MARKERS.set(Markers::new(device)?);
    // (Without it such things are taken as at rest.)
    match objects::Store::new(device) {
        Ok(store) => drop(OBJECTS.set(store)),
        Err(why) => tracing::warn!("Ray Reconstruction: what moves in reflections is not followed: {why}"),
    }
    if let Err(why) = skin::start(device) {
        tracing::warn!("Ray Reconstruction: nothing is told of the light under skin: {why}");
    }
    let _ = PASS.set(pass);
    ON.store(true, Relaxed);
    tracing::info!("Ray Reconstruction: it is there and makes the picture where it can, Super Resolution where it cannot; {:?}", tries());
    Ok(())
}

/// Whether it is used in this run. (Asked by every recorder.)
#[inline]
pub(crate) fn on() -> bool {
    ON.load(Relaxed) && !GIVEN_UP.load(Relaxed)
}

/// How many places within a pixel the engine is told to go through, of `count`. (For the whole run: Super Resolution takes as many as it is given.)
pub(crate) fn places(count: i32) -> i32 {
    if ON.load(Relaxed) { count.max(PLACES) } else { count }
}

/// Where the card says which copies are there.
pub(super) fn markers() -> Option<&'static Markers> {
    MARKERS.get()
}

/// Where instances are kept while it is used.
pub(super) fn store() -> Option<&'static objects::Store> {
    if on() { OBJECTS.get() } else { None }
}

pub(crate) fn now(r: &Renderer) -> Now {
    Now { frame: r.ends.all(), generation: GENERATION.load(Relaxed) }
}

/// The engine makes its textures anew, or its upscaler; or gives that up.
pub(crate) fn anew(why: &str) {
    if ON.load(Relaxed) {
        // (Another upscaler may make the next pictures, and nobody tells: until the next one of ours the engine's filters do their work.)
        has_it(false);
        let n = GENERATION.fetch_add(1, Relaxed) + 1;
        gbuffer::forget();
        layers::forget();
        hit::forget();
        finish::forget();
        objects::forget();
        skin::forget();
        if n <= 16 {
            tracing::info!("Ray Reconstruction: {why}: what was seen so far is forgotten ({n})");
        }
    }
}

/// What the engine says in its call.
pub(crate) struct Asked<'a> {
    pub(crate) context: usize,
    pub(crate) hdr: bool,
    /// The engine's objects, and our textures of them.
    pub(crate) objects: [usize; 2],
    pub(crate) depth: &'a Arc<Tex>,
    pub(crate) motion: &'a Arc<Tex>,
    pub(crate) motion_scale: [f32; 2],
    pub(crate) motion_at_output: bool,
    pub(crate) motion_jittered: bool,
    pub(crate) jitter: [f32; 2],
    pub(crate) render: [u32; 2],
    pub(crate) output: [u32; 2],
    pub(crate) planes: [f32; 2],
    pub(crate) angle: f32,
    pub(crate) inverted: bool,
    pub(crate) reset: bool,
}

/// The copy with the reflections' distances, a point's texel (its place shifted right by so much), and whether it is the depth of what the mirror shows.
type Distances = (hit::Copy, u32, bool);

/// Everything one call has, found before its list begins. It is dropped behind the list.
pub(crate) struct Plan {
    pass: &'static Pass,
    place: Place<'static>,
    outputs: Arc<Outputs>,
    surfaces: gbuffer::Surfaces,
    depth: Arc<Tex>,
    motion: Arc<Tex>,
    hit: Option<Distances>,
    /// What the reflections' rays met, and how many texels are in a row of it.
    met: Option<(objects::Words, u32)>,
    finish: Option<finish::Copy>,
    water: Option<layers::Water>,
    glass: Option<layers::Glass>,
    /// Where the light under skin changed the picture, if there is any.
    skin: Option<skin::Guide>,
    call: Call,
}

/// The guides as the model takes them, all of the size that is drawn and at home.
pub(crate) struct Guides {
    pub(crate) colours: ID3D12Resource,
    pub(crate) reflected: ID3D12Resource,
    pub(crate) normals: ID3D12Resource,
    pub(crate) hit: Option<ID3D12Resource>,
    pub(crate) specular_motion: Option<ID3D12Resource>,
    pub(crate) responsivity: Option<ID3D12Resource>,
    pub(crate) skin: Option<ID3D12Resource>,
    pub(crate) camera: Option<Camera>,
}

/// What there may be besides the surfaces. Why there is not is said when it is something else than the last time, some times at most.
fn found<T>(what: &'static str, found: Result<T, String>) -> Option<T> {
    static SAID: Mutex<Vec<(&str, String)>> = Mutex::new(Vec::new());
    let why = match found {
        Ok(found) => return Some(found),
        Err(why) => why,
    };
    let mut said = SAID.lock().unwrap_or_else(PoisonError::into_inner);
    if said.len() < 24 && !said.iter().any(|s| s.0 == what && s.1 == why) {
        tracing::info!("Ray Reconstruction: without {what}: {why} (said once)");
        said.push((what, why));
    }
    None
}

/// Where the reflections' distances are for a call that has a camera.
fn distances(r: &Renderer, now: Now, named: [Named; 2], render: [u32; 2]) -> Result<Distances, String> {
    let shift = crate::engine::reflections::shift().ok_or("the engine says nothing of its reflections' size that is known")?;
    let (copy, mirror) = hit::read(&r.device, now, named, render, shift)?;
    Ok((copy, shift, mirror))
}

/// Finds what a call needs. An error says why Super Resolution makes this frame.
pub(crate) fn plan(r: &Renderer, asked: &Asked) -> Result<Plan, String> {
    let pass = PASS.get().ok_or("the pass before it is not there")?;
    if asked.render.contains(&0) || asked.output.contains(&0) {
        return Err("a picture without a size".into());
    }
    if !asked.hdr {
        return Err("the picture's colours are no light".into());
    }
    let now = now(r);
    let [depth, motion] = [(asked.objects[0], asked.depth), (asked.objects[1], asked.motion)].map(|(object, tex)| Named::new(object, tex));
    let surfaces = gbuffer::of_call(now, asked.render, motion, depth)?;
    let camera = Camera::now(asked.planes, asked.angle, asked.inverted);
    if camera.is_none() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!("Ray Reconstruction: no camera fits the call: such frames get plainer guides (said once)");
        }
    }
    let hit = (tries().hit && camera.is_some()).then(|| found("the reflections' distances", distances(r, now, [depth, motion], asked.render))).flatten();
    let call = Call {
        now,
        render: asked.render,
        output: asked.output,
        motion_scale: asked.motion_scale,
        motion_at_output: asked.motion_at_output,
        inverted: asked.inverted,
        sample: alignment::Sample {
            view: alignment::View {
                context: asked.context,
                targets: [asked.depth.id, asked.motion.id],
                output: asked.output,
                at_output: asked.motion_at_output,
                jittered: asked.motion_jittered,
                inverted: asked.inverted,
                shift: hit.as_ref().map(|h| h.1),
            },
            native: asked.jitter,
        },
        camera,
        reset: asked.reset,
    };
    Ok(Plan {
        pass,
        place: pass.place()?,
        outputs: pass.outputs(asked.render)?,
        finish: found("the finish of wet surfaces", finish::read(&r.device, now, surfaces.named, asked.render)),
        water: found("the water", layers::water_of(now, asked.render)).flatten(),
        glass: found("the glass", layers::glass_of(now, asked.render)).flatten(),
        skin: skin::of_call(now, asked.render),
        met: hit.as_ref().and_then(|h| found("what moves in reflections", objects::words(now, asked.render, h.1))),
        surfaces,
        depth: asked.depth.clone(),
        motion: asked.motion.clone(),
        hit,
        call,
    })
}

impl Plan {
    /// The engine's textures it reads: they have to be at home in the call's list.
    pub(crate) fn textures(&self) -> impl Iterator<Item = Arc<Tex>> + '_ {
        let water = self.water.iter().flat_map(|w| [Some(&w.surface), Some(&w.depth), Some(&w.distance), w.rays.as_ref()]);
        let glass = self.glass.iter().flat_map(|g| [Some(&g.layer), Some(&g.distance), g.rays.as_ref()]);
        [&self.surfaces.colours, &self.surfaces.normals, &self.surfaces.reflected].into_iter().map(Some).chain(water).chain(glass).flatten().cloned()
    }

    /// What the pass reads besides the surfaces.
    fn more(&self) -> More<'_> {
        More {
            markers: markers().map(|m| &m.buffer),
            hit: self.hit.as_ref().map(|(copy, shift, mirror)| Hit {
                texture: &copy.place.of.0,
                format: copy.place.form.format,
                marker: Kind::Distances.marker(copy.place.number),
                ticket: copy.ticket,
                shift: *shift,
                mirror: *mirror,
            }),
            water: self.water.as_ref().map(|w| Water {
                surface: &w.surface,
                depth: &w.depth,
                distance: &w.distance,
                rays: w.rays.as_deref(),
                bias: w.bias,
                marker: w.card.as_ref().map(|c| (Kind::Bias.marker(c.place.number), c.ticket)),
                seeded: w.spread,
            }),
            glass: self.glass.as_ref().map(|g| Glass { layer: &g.layer, distance: &g.distance, rays: g.rays.as_deref() }),
            finish: self.finish.as_ref().map(|copy| Finish {
                normals: &copy.place.of[0].0,
                format: copy.place.form.format,
                flags: &copy.place.of[1].0,
                marker: Kind::Finish.marker(copy.place.number),
                ticket: copy.ticket,
            }),
            objects: store().zip(self.hit.as_ref()).map(|(store, hit)| Objects { store, words: self.met.as_ref().map(|(words, row)| (words, *row)), shift: hit.1 }),
        }
    }

    /// Records the pass into the call's list.
    pub(crate) fn record(&self, list: &ID3D12GraphicsCommandList7) -> Result<Guides, String> {
        let more = self.more();
        let (o, tries) = (&self.outputs, tries());
        let made = self.pass.record(list, &self.place, o, &self.call, tries, &self.surfaces, [&self.depth, &self.motion], &more)?;
        Ok(Guides {
            colours: o.colours.clone(),
            reflected: o.reflected.clone(),
            normals: o.normals.clone(),
            hit: more.hit.is_some().then(|| o.hit.clone()),
            specular_motion: made.specular_motion.then(|| o.specular_motion.clone()),
            responsivity: (tries.responsivity && self.call.camera.is_some()).then(|| o.responsivity.clone()),
            skin: self.skin.as_ref().map(|guide| guide.of.0.clone()),
            camera: self.call.camera,
        })
    }
}

/// How often it made the picture and how often Super Resolution did, and why the last time.
static MADE: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);
static WHY: Mutex<String> = Mutex::new(String::new());

/// Whether it made the engine's last picture: reflections and the sun's shadow come as they were traced while it does ([`super::fidelity::words`]).
pub(crate) fn has_it(made: bool) {
    super::fidelity::words::upscaled(made);
}

/// It made a picture.
pub(crate) fn made(guides: &Guides) {
    REFUSED.store(0, Relaxed);
    let n = MADE.fetch_add(1, Relaxed) + 1;
    let was = std::mem::take(&mut *WHY.lock().unwrap_or_else(PoisonError::into_inner));
    if n == 1 || !was.is_empty() || n.is_multiple_of(6000) {
        tracing::info!(
            "Ray Reconstruction: {n} pictures, {} by Super Resolution meanwhile; camera {}, distances {}, the reflections' motion {}, skin {}",
            LEFT.load(Relaxed),
            guides.camera.is_some(),
            guides.hit.is_some(),
            guides.specular_motion.is_some(),
            guides.skin.is_some(),
        );
    }
}

/// For the log.
pub(crate) fn line() -> Option<String> {
    let [made, left] = [&MADE, &LEFT].map(|n| n.load(Relaxed));
    (made + left > 0).then(|| {
        let why = WHY.lock().unwrap_or_else(PoisonError::into_inner);
        let why = if why.is_empty() { String::new() } else { format!(" (now: {why})") };
        format!("Ray Reconstruction made {made}, and DLSS {left} in its place{why}")
    })
}

/// Super Resolution makes this frame. (Said when the reason is another.)
pub(crate) fn left(why: &str) {
    let n = LEFT.fetch_add(1, Relaxed) + 1;
    let mut last = WHY.lock().unwrap_or_else(PoisonError::into_inner);
    if *last != why {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 64 {
            tracing::info!("Ray Reconstruction: {why}: Super Resolution makes this frame ({n} so far)");
        }
        why.clone_into(&mut last);
    }
}

/// NGX does not want to: after so many times in a row it is not asked again.
pub(crate) fn refused() {
    if REFUSED.fetch_add(1, Relaxed) + 1 >= GIVES_UP && !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!("Ray Reconstruction: NGX refused it {GIVES_UP} times in a row: Super Resolution has the rest of the run");
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// It is used for as long as this lives, by one test at a time.
    pub(crate) struct On(#[expect(dead_code, reason = "held")] std::sync::MutexGuard<'static, ()>);

    impl On {
        pub(crate) fn new(device: &ID3D12Device) -> On {
            static ONE: Mutex<()> = Mutex::new(());
            let one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
            MARKERS.get_or_init(|| Markers::new(device).unwrap());
            skin::start(device).unwrap();
            ON.store(true, Relaxed);
            anew("a test begins");
            On(one)
        }
    }

    impl Drop for On {
        fn drop(&mut self) {
            ON.store(false, Relaxed);
        }
    }

    #[test]
    fn what_is_tried_out_is_as_usual_unless_it_is_said() {
        let read = |all: &'static [(&str, &str)]| Tries::read(|name| all.iter().find(|a| a.0 == name).map(|a| a.1.to_owned()));
        let t = read(&[]);
        assert!(t.hit && t.raw && t.prev_depth && t.skin && !t.responsivity && t.toksvig == 1.0);
        assert_eq!((t.specular, t.jitter), (Specular::Nvidia, Jitter::Native));
        let t = read(&[("LARP_RR_HIT", " Off "), ("LARP_RR_SPECULAR", "F0"), ("LARP_RR_TOKSVIG", "0.25"), ("LARP_RR_GUIDE_JITTER", "flip"), ("LARP_RR_RESPONSIVITY", "1")]);
        assert!(!t.hit && t.responsivity && t.toksvig == 0.25);
        assert_eq!((t.specular, t.jitter), (Specular::F0, Jitter::Flip));
        let t = read(&[("LARP_RR_HIT", "maybe"), ("LARP_RR_TOKSVIG", "7")]);
        assert!(t.hit && t.toksvig == 1.0);
        assert_eq!([Specular::Nvidia.code(true), Specular::EnvBrdf.code(true), Specular::F0.code(true), Specular::Nvidia.code(false)], [2, 1, 0, 0]);
    }
}
