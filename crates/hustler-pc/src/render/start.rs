// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Puts the renderer together and in the engine's place (`docs/PC_RENDER.md`, "Switches").
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;

use super::ahead::{Drawn, Wanted};
use super::card;
use super::collect;
use super::compiled::{self, Compiled};
use super::device::{self, Device, Parts};
use super::driver;
use super::fidelity;
use super::engine::Engine;
use super::files::Files;
use super::frames;
use super::handles;
use super::hooks;
use super::met::Met;
use super::objects::Objects;
use super::pace::Pace;
use super::pack::Pack;
use super::pipelines::{Pipelines, kept_here};
use super::prepare;
use super::programs::Programs;
use super::recorder::Renderer;
use super::sampler_places;
use super::screen::{Asked, Screen};
use super::space::Space;
use super::submit::Submission;
use super::textures::Textures;
use super::views::{Views, Writer};
use crate::system::window;

/// The buffer of the tables' words: one for every persistent view, twice, and what draws of [`super::space`]'s frames in flight need besides.
const TABLES: u64 = 64 << 20;
/// Compact tables buffer for `<= 8 GB` GPUs (`LARP_PC_FIXED_ROOM_SMALL`, Xiaohu v4.2.3 / Tequila v2.0.0, GPL-3.0-or-later).
/// Persistent views use `4.69 MiB` (`WORDS`); the remaining `35.3 MiB` holds `565` 64 KiB pieces (`113 pieces/frame` across 5 frames in flight).
const SMALL_TABLES: u64 = 40 << 20;
/// Covers 4 GB, 6 GB, and 8 GB GPUs while leaving 10 GB+ GPUs at the full `64 MiB` `TABLES`.
const SMALL_TABLES_MAX_VRAM: u64 = 8_500 << 20;

fn tables_bytes(dedicated_vram: u64, env: Option<&str>) -> u64 {
    if let Some(v) = env.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
        if matches!(v.as_str(), "0" | "off" | "false" | "no") {
            return TABLES;
        }
        if matches!(v.as_str(), "1" | "on" | "true" | "yes") {
            return SMALL_TABLES;
        }
    }
    if dedicated_vram > 0 && dedicated_vram <= SMALL_TABLES_MAX_VRAM { SMALL_TABLES } else { TABLES }
}
/// Threads that make pipelines.
const PIPELINE_THREADS: usize = 8;
/// Threads that lay out textures which came whole with their resource.
const LOAD_THREADS: usize = 2;
/// It is there while the last start of the game found that somebody else had samplers before it ([`begins_anew`]).
const OTHERS: &str = "places.others";
/// How long a draw waits for its pipeline before it is left out.
const WAIT: Duration = Duration::from_secs(5);
/// How long at the most, whatever is asked for: a pipeline that takes longer hangs.
const WAIT_MOST: Duration = Duration::from_secs(60);
/// A turn of the pipelines ([`Pipelines::turn`]).
const TURN: Duration = Duration::from_secs(1);
/// So long what is made ahead waits for programs of Fidelity's: the engine makes its pipelines while it starts.
const FOR_FIDELITY: Duration = Duration::from_secs(600);

/// Where this renderer finds its things.
pub struct Places {
    /// The pack with the PC programs ([`super::pack`]). Beside it, with the ending `pipelines`, lies the list of the engine's pipelines.
    pub programs: PathBuf,
    /// The folder for what is kept of pipelines from run to run.
    pub pipelines: PathBuf,
}

/// The folder for what is kept of pipelines (`LARP_PC_RENDER_KEEP=0`: nothing is).
pub(super) fn folder(places: &Places) -> Option<PathBuf> {
    let kept = !std::env::var("LARP_PC_RENDER_KEEP").is_ok_and(|v| v.trim() == "0");
    kept.then(|| places.pipelines.join("pc"))
}

/// The lists of the engine's pipelines: what it was seen to create anywhere, a file beside the pack; what else it created on this PC ([`met`]), also
/// with the renderer before this one. (A few are created only where the game needs them, so no single run knows them all.)
pub(super) fn known(places: &Places) -> Vec<PathBuf> {
    vec![places.programs.with_extension("pipelines"), prepare::own_list(places), places.pipelines.join("created-pipelines.bin")]
}

/// Looks at what is kept in `folder` before anything is compiled or drawn. `others`: [`sampler_places::hold`]. It was compiled with the places samplers had
/// in the run that began it. A start that has others does without it, once: whoever is first today, an overlay, may be gone tomorrow. If the next start of
/// the game has others as well, then whoever was first when it was compiled has gone for good, or somebody has come to stay, and it would never be of use
/// again. So all of it goes, and begins anew with the places of this run. How many samplers have others now, and whether it began anew.
pub(super) fn begins_anew(folder: &Path, others: &mut dyn FnMut() -> Result<usize, String>) -> Result<(usize, bool), String> {
    let said = folder.join(OTHERS);
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let go = |path: &Path| match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(failed(path, e)),
        _ => Ok(()),
    };
    let n = others()?;
    if n == 0 {
        return go(&said).map(|()| (0, false));
    }
    if !said.exists() {
        return std::fs::write(&said, []).map(|()| (n, false)).map_err(|e| failed(&said, e));
    }
    // (The pipelines go before the programs that tell their places, and the list before what it lists: whatever is left if this is broken off is refused, or
    // begins anew. While somebody else has the files open they stay, and all is as it was.)
    go(&folder.join(compiled::LIST))?;
    go(&folder.join(compiled::CODE))?;
    // What Windows has finished, and that nothing was missing, was said of those.
    for entry in std::fs::read_dir(folder).map_err(|e| failed(folder, e))?.flatten() {
        if entry.file_name().to_str().is_some_and(|n| n.ends_with(".bin") && (n.starts_with("finished-") || n.starts_with("ready-"))) {
            go(&entry.path())?;
        }
    }
    go(&folder.join(sampler_places::FILE))?;
    go(&said)?;
    others().map(|n| (n, true))
}

/// What the driver made of pipelines in earlier runs, and what those drew with. Without a folder, or if somebody else is at its files, the renderer
/// does without: all is compiled at its first use. (`others`: how many samplers have other places than when those were compiled, if somebody has looked.)
pub(super) fn kept(
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    folder: Option<&Path>,
    others: Option<Result<usize, String>>,
    prepare_ready: bool,
) -> (Option<Compiled>, Option<Drawn>, Vec<Wanted>) {
    let Some(folder) = folder else { return (None, None, Vec::new()) };
    let say = |why: String| tracing::warn!(why, "PC renderer: pipelines are not kept");
    let compiled = compiled::card(device).and_then(|head| Compiled::open(folder, head));
    let compiled = compiled.and_then(|all| match others.unwrap_or_else(|| sampler_places::hold(device, queue, folder))? {
        0 => Ok(all),
        n => Err(format!("another part of this process (an overlay? a mod?) had samplers before the game's, or had when they were compiled: {n} would be others")),
    });
    let compiled = compiled.map_err(say).ok();
    if let Some(compiled) = &compiled {
        let off = driver::its_own(device, compiled.len(), prepare_ready);
        tracing::info!(off, "PC renderer: compiled pipelines are kept in {}; the driver's own cache", folder.display());
    }
    match Drawn::open(folder) {
        Ok((drawn, before)) => (compiled, Some(drawn), before),
        Err(why) => {
            say(why);
            (compiled, None, Vec::new())
        }
    }
}

/// Replaces the engine's graphics functions. On an error the title must not be started: it would draw with half of each.
///
/// # Safety
/// `base` is where the build all of this is for is mapped, for good, and none of its code has run. Behind [`super::card`].
pub unsafe fn install(base: usize, places: &Places) -> Result<(), String> {
    let card::Card { device, graphics, .. } = card::get().ok_or("PC renderer: there is no device")?;
    let device = device.clone();
    let folder = folder(places);
    // (Before anything is compiled for this start, and once: `sampler_places` says why.)
    let others = folder.as_ref().map(|folder| {
        let _ = std::fs::create_dir_all(folder);
        let (others, anew) = begins_anew(folder, &mut || sampler_places::hold(&device, graphics, folder))?;
        if anew {
            tracing::info!("PC renderer: samplers had other places than when the kept pipelines were compiled, twice in a row: all are compiled anew");
        }
        Ok(others)
    });
    // (The upscaler was started before: whether Ray Reconstruction is there is known.)
    if super::rr::on() {
        fidelity::words::expect();
    }
    fidelity::host::tell(&device, graphics);
    let prepare_ready = prepare::before_play(&device, places);
    let (compiled, drawn, before) = kept(&device, graphics, folder.as_deref(), others, prepare_ready);
    let pack = Pack::open(&places.programs)?.with_others(std::env::var_os("LARP_PC_RENDER_SWAP").map(Into::into));
    let (op98_progs, places_progs) = pack.op98_summary();
    let nvapi_ok = if op98_progs > 0 { super::nvapi_rt::op98_qualified(&device) } else { false };
    if op98_progs > 0 && !nvapi_ok {
        return Err(format!(
            "PC renderer: {} uses NVIDIA NVAPI op98 ({op98_progs} programs) which is unavailable on this GPU/driver; rebuild render.pack with shadermaker on this PC",
            places.programs.display()
        ));
    }
    let elide_positions = nvapi_ok && op98_progs > 0 && places_progs == 0 && super::nvapi_rt::elide_copies_requested();
    tracing::info!(op98_progs, places_progs, nvapi_ok, elide_positions, "PC renderer: ray-tracing triangle positions mode");
    let pack = Arc::new(pack.with_fidelity(folder.as_deref()));
    let most = std::env::var("LARP_PC_RENDER_PIPELINES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or_else(kept_here);
    let pipelines = Pipelines::with(&device, pack.clone(), PIPELINE_THREADS, compiled)?.at_most(most);
    let space = Arc::new(Space::new(&device)?);
    let textures = Arc::new(Textures::new(&device)?);
    if let Some(folder) = &folder {
        textures.shared.learns(folder);
    }
    let turns_on = textures.shared.on() && space_turns_allowed(std::env::var("LARP_SPACE_TURNS").ok().as_deref());
    space.takes_turns(turns_on);
    if textures.shared.on() && !turns_on {
        tracing::info!("PC renderer: the engine's pool of buffers has memory of its own (LARP_SPACE_TURNS=0)");
    }
    let tables_size = tables_bytes(card::dedicated_memory(), std::env::var("LARP_PC_FIXED_ROOM_SMALL").ok().as_deref());
    if tables_size == SMALL_TABLES {
        tracing::info!(
            mib = tables_size >> 20,
            saved_mib = (TABLES - SMALL_TABLES) >> 20,
            "PC renderer: compact draw tables buffer active for <=8 GB GPU (LARP_PC_FIXED_ROOM_SMALL=0 for 64 MiB)"
        );
    }
    let tables = Arc::new(space.near(tables_size)?);
    let files = Files::new(&device)?;
    let views = Views::new(&device, space.clone(), textures.clone(), tables, files.clone())?;
    // A draw waits for its pipeline. What is left out may never come again: the engine fills tables its lighting divides by once, while it
    // starts, and draws into atlases when something appears.
    let wait = wait_of(std::env::var("LARP_PC_RENDER_WAIT").ok().as_deref());
    if wait != WAIT {
        tracing::info!("PC renderer: a draw waits up to {} ms for its pipeline (LARP_PC_RENDER_WAIT), then it is left out", wait.as_millis());
    }
    let programs = Programs::new(pipelines, Box::new(device::described), wait).noted_in(drawn);
    super::clock::start(&device);
    {
        let space = space.clone();
        super::crash::ask(Box::new(move |va| space.what_is(va)));
    }
    let lists = Arc::new(Submission::new(&device, graphics.clone(), space.mapper().clone())?);
    let screen = Arc::new(Screen::new(&device, lists.queue(0).clone(), textures.clone(), Box::new(Asked), |_| window::handle(), crate::panels::over)?);
    // SAFETY: the caller's.
    let engine = unsafe { Engine::at(base) };
    let met = Arc::new(Met::new(pack));
    let made: &'static Device = Box::leak(Device::new(Parts {
        objects: Objects::new(lists.clone(), screen.clone(), base),
        writer: Writer::new(views.clone(), engine.views),
        files: files.clone(),
        hears: views.clone(),
        met: met.clone(),
        // SAFETY: as above.
        memory: unsafe { crate::system::allocator(base) },
        pace: Pace::new(frames::most, frames::begins),
    }));
    super::libraries::device_is(made.address());
    let r = Arc::new(Renderer::new(&device, engine, space, textures, views.clone(), programs, lists.clone())?);
    r.rays.set_elide_positions(elide_positions);
    let thread = |name: String, f: Box<dyn FnOnce() + Send>| {
        std::thread::Builder::new().name(name).spawn(f).map(drop).map_err(|e| format!("PC renderer: a thread: {e}"))
    };
    {
        let f = files.clone();
        thread("pc-files".into(), Box::new(move || f.work()))?;
    }
    for i in 0..LOAD_THREADS {
        let f = files.clone();
        thread(format!("pc-loads-{i}"), Box::new(move || f.work_loads()))?;
    }
    // (The functions in place of its streaming name textures by handles, and write views of them without the device.)
    if !handles::answer(files, Writer::new(views, r.engine.views)) {
        return Err("PC renderer: it is there already".into());
    }
    if let Some(folder) = folder {
        let known = known(places);
        if collect::only_collects() {
            let (met, folder) = (met.clone(), folder.clone());
            thread("pc-collects".into(), Box::new(move || collect::until_all_is_named(&met, &folder)))?;
        }
        thread("pc-met".into(), Box::new(move || met.work(&folder, &known)))?;
    }
    {
        let l = lists.clone();
        thread("pc-landed".into(), Box::new(move || l.work()))?;
        let l = lists.clone();
        thread("pc-lists".into(), Box::new(move || l.make_ready()))?;
    }
    {
        let (r, mapper) = (r.clone(), r.space.mapper().clone());
        thread("pc-memory".into(), Box::new(move || r.space.work()))?;
        thread("pc-mapping".into(), Box::new(move || mapper.work()))?;
    }
    {
        let (r, lists) = (r.clone(), lists.clone());
        let mut tell = std::env::var("LARP_PC_RENDER_LEARN").is_ok_and(|v| v.trim() == "0").then(|| device.clone());
        let mut driver_threads = std::collections::BTreeSet::new();
        let turns = move || {
            loop {
                std::thread::sleep(TURN);
                driver::aside(&mut driver_threads);
                if let Some(Err(why)) = tell.as_ref().map(driver::learnt_nothing) {
                    tracing::warn!(why, "PC renderer: the driver goes on learning");
                    tell = None;
                }
                // SAFETY: a draw has a pipeline in its list, or is through with it, within microseconds; or the title stands still for good.
                unsafe { r.programs.turn(&|when| lists.through(when)) };
            }
        };
        thread("pc-pipelines".into(), Box::new(turns))?;
    }
    {
        let (r, own, known_lists) = (r.clone(), prepare::own_list(places), known(places));
        let ahead = move || {
            let fallback;
            let preload_slice = if before.is_empty() {
                fallback = Programs::fallback_compute(&known_lists, 512);
                if !fallback.is_empty() {
                    tracing::info!(
                        "PC renderer: drawn.bin empty; warming {} fallback compute pipelines in background",
                        fallback.len()
                    );
                }
                fallback.as_slice()
            } else {
                before.as_slice()
            };
            let wait = r.programs.ahead(preload_slice);
            match driver::wake(&device) {
                Ok(took) => tracing::info!("PC renderer: the driver's compiler is awake after {:.0} ms", took.as_secs_f64() * 1000.0),
                Err(why) => tracing::warn!(why, "PC renderer: the driver's compiler was not woken"),
            }
            let new = r.programs.keep(&own);
            if new > 0 {
                tracing::info!("PC renderer: {new} pipelines the last runs met are compiled and kept");
            }
            r.programs.later(wait, FOR_FIDELITY);
        };
        thread("pc-ahead".into(), Box::new(ahead))?;
    }
    super::looks::start().map_err(|e| format!("PC renderer: a thread: {e}"))?;
    // SAFETY: as above, and no code of the title runs yet.
    unsafe { hooks::install(base, r, lists, screen, made) }.map_err(|e| format!("PC renderer: {e}"))?;
    tracing::info!("PC renderer: it is in the engine's place");
    Ok(())
}

/// How long a draw waits, by `LARP_PC_RENDER_WAIT`: so many milliseconds. What is no number changes nothing.
fn wait_of(asked: Option<&str>) -> Duration {
    asked.and_then(|v| v.trim().parse().ok()).map_or(WAIT, |ms| Duration::from_millis(ms).min(WAIT_MOST))
}

/// Whether render-graph transient buffer turn-sharing (`space_turns`) is allowed (`LARP_SPACE_TURNS`, default on).
fn space_turns_allowed(asked: Option<&str>) -> bool {
    !asked.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::compiled::HEAD;
    use crate::render::compiled::tests::folder;

    /// What is kept outlives one start with other places, not two in a row; then nothing of it is left, and the next look is at a new one.
    #[test]
    fn what_is_kept_begins_anew_at_the_second_start_with_other_places() {
        let at = folder("places-anew");
        std::fs::create_dir_all(&at).unwrap();
        let there = |name: &str| at.join(name).exists();
        let fill = || {
            let all = Compiled::open(&at, [7; HEAD]).unwrap();
            all.put(1, vec![1; 100]);
            drop(all);
            for name in ["finished-5b2c.bin", "ready-01.bin", "drawn.bin", sampler_places::FILE] {
                std::fs::write(at.join(name), b"kept").unwrap();
            }
        };
        let kept = || Compiled::open(&at, [7; HEAD]).unwrap().len();
        // (The program that is kept is made if it is not there, with the places of this run.)
        let start = |others: usize| {
            begins_anew(&at, &mut || {
                if there(sampler_places::FILE) {
                    return Ok(others);
                }
                std::fs::write(at.join(sampler_places::FILE), b"new").map(|()| 0).map_err(|e| e.to_string())
            })
        };
        fill();
        // An overlay now and then costs nothing but that start.
        for others in [0, 5, 0, 5, 0] {
            assert_eq!((start(others), kept()), (Ok((others, false)), 1));
        }
        assert_eq!(start(5), Ok((5, false)));
        // While somebody has them open, they stay.
        let open = Compiled::open(&at, [7; HEAD]).unwrap();
        assert!(start(5).is_err() && open.len() == 1 && there("ready-01.bin") && there("finished-5b2c.bin"));
        drop(open);
        assert_eq!((start(5), kept()), (Ok((0, true)), 0));
        assert!(!there("ready-01.bin") && !there("finished-5b2c.bin") && !there(OTHERS));
        // What was drawn with is still known: that is compiled first.
        assert!(there("drawn.bin") && std::fs::read(at.join(sampler_places::FILE)).unwrap() == b"new");
        fill();
        assert_eq!((start(0), start(0), kept()), (Ok((0, false)), Ok((0, false)), 1));
        // A card that does not answer is no reason.
        for _ in 0..3 {
            assert!(begins_anew(&at, &mut || Err("no answer".into())).is_err() && kept() == 1);
        }
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn a_draw_waits_as_long_as_it_is_told() {
        assert_eq!([None, Some(""), Some("on"), Some("-1")].map(wait_of), [WAIT; 4]);
        assert_eq!([Some("0"), Some(" 50 "), Some("5000")].map(wait_of), [Duration::ZERO, Duration::from_millis(50), WAIT]);
        assert_eq!(wait_of(Some("99999999")), WAIT_MOST);
    }

    #[test]
    fn space_turns_env_parses_opt_out() {
        assert!([None, Some(""), Some("1"), Some("on"), Some("true")].into_iter().all(space_turns_allowed));
        assert!([Some("0"), Some("off"), Some("FALSE"), Some(" no ")].into_iter().all(|v| !space_turns_allowed(v)));
    }

    #[test]
    fn small_tables_applies_to_8gb_or_less_with_env_override() {
        assert_eq!(tables_bytes(4_096 << 20, None), SMALL_TABLES);
        assert_eq!(tables_bytes(5_920 << 20, None), SMALL_TABLES);
        assert_eq!(tables_bytes(8_192 << 20, None), SMALL_TABLES);
        assert_eq!(tables_bytes(10_240 << 20, None), TABLES);
        assert_eq!(tables_bytes(0, None), TABLES);
        assert_eq!(tables_bytes(5_920 << 20, Some("0")), TABLES);
        assert_eq!(tables_bytes(5_920 << 20, Some("off")), TABLES);
        assert_eq!(tables_bytes(12_288 << 20, Some("1")), SMALL_TABLES);
        assert_eq!(tables_bytes(12_288 << 20, Some("on")), SMALL_TABLES);
        assert_eq!((SMALL_TABLES - super::super::views::WORDS) / (64 << 10), 565);
    }
}
