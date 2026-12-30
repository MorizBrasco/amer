//! Ultrawide and any-resolution support, built into Hustler.
//!
//! This is VI-Ultrawide v0.1.9 by outcome (<https://github.com/outcome/VI-Ultrawide>,
//! commit 2368fc4), vendored as a library
//! with local changes for the options directory, image selection, Hustler's
//! Resolution option and memory budgets, and outcome's pause map fix (b97f616).
//! Its `dxgi.dll` proxy, Wine check and test pad are left out.
//!
//! [`edits`] says what to change in the title's program for a size it does not
//! list. (Feature `console`, for `apps/larp`: `start` reads or creates
//! `uw-options.ini` in the given folder and starts the in-memory patcher,
//! which waits for the title image to be mapped.)
#![allow(unsafe_code, clippy::all)]
#![cfg_attr(not(feature = "console"), allow(dead_code))]
mod options;
mod patches;
mod sys;
#[cfg(feature = "console")]
mod tiles;
#[cfg(feature = "console")]
mod window;

#[cfg(feature = "console")]
use std::path::PathBuf;

#[cfg(feature = "console")]
use sys::{SetEnvironmentVariableW, wide};

/// A change to the title's program: where (from its start in memory), the
/// bytes that are there, and those that take their place.
pub type Edit = patches::Patch;

/// Whether [`edits`] can make the title show pictures of this size in the
/// memory it has here. (At two thirds of a wider one the world is drawn more
/// than 4096 pixels wide, which its lighting has no room to count.)
pub fn covers((width, height): (u32, u32)) -> bool {
    (640..=6144).contains(&width) && (360..=4320).contains(&height) && patches::host_covers(&hosted((width, height)))
}

/// Everything that has to change in the title's program, mapped at `base`,
/// for it to show pictures of a size it does not list: the size itself, the
/// camera's shape, the interface's layout, the menus, the map and the loading
/// pictures. The heaps, the page pool and the back buffers' block are the
/// caller's. Nothing is changed here; every byte that is to change was
/// compared, and where one differs there is only a reason. The changes hold
/// for the title before it runs, and all of them belong together.
///
/// # Safety
/// `base` is where a program with its headers is mapped, for good.
pub unsafe fn edits(base: usize, size: (u32, u32)) -> Result<Vec<Edit>, String> {
    if !covers(size) {
        return Err(format!("no pictures of {}x{}", size.0, size.1));
    }
    patches::edits(base, &hosted(size))
}

fn hosted(size: (u32, u32)) -> options::Options {
    options::Options { res: Some(size), hosted: true, ..Default::default() }
}

#[cfg(feature = "console")]
fn set_env(k: &str, v: &str) {
    unsafe { SetEnvironmentVariableW(wide(k).as_ptr(), wide(v).as_ptr()) };
}

/// What [`start`] did.
#[cfg(feature = "console")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    /// The resolution the title is patched for, when one is set (res_x/res_y or auto_res).
    pub res: Option<(u32, u32)>,
    /// UI target including hud_scale and the pause map adjustment.
    pub ui: Option<(u32, u32)>,
    /// Hustler owns the heap, alias pool and back-buffer sizes.
    pub hosted: bool,
    /// True when any memory patch was asked for (and the patcher thread started).
    pub patching: bool,
    /// The options file.
    pub ini: PathBuf,
}

fn resolve_options(custom: Option<(u32, u32)>, ini: impl FnOnce() -> options::Options) -> options::Options {
    if let Some(res) = custom {
        return hosted(res);
    }
    let o = ini();
    options::Options { hosted: patches::host_covers(&o), ..o }
}

#[cfg(feature = "console")]
/// Reads `uw-options.ini` in `dir` (created there on first start) and starts
/// the patcher and the borderless watcher it asks for. `game_dir` is the
/// title's folder, for the version check (its `MicrosoftGame.Config`).
/// Call once, before the title is mapped.
pub fn start(dir: PathBuf, game_dir: Option<PathBuf>) -> Started {
    start_at(dir, game_dir, None)
}

#[cfg(feature = "console")]
/// [`start`] uses Hustler's pools where they cover the ini settings. With
/// an explicit `custom` size, always use Hustler's pools and apply only
/// the resolution, aspect and UI patches at that size, for Hustler's own
/// Resolution option asking for a size the title does not list (3440x1440 or 16:10).
/// `uw-options.ini` is then neither read nor made, and the back-buffer
/// block, the render-target heaps and the page pool are left to Hustler
/// ([`options::Options::hosted`]).
pub fn start_at(dir: PathBuf, game_dir: Option<PathBuf>, custom: Option<(u32, u32)>) -> Started {
    let _ = std::fs::create_dir_all(&dir);
    let _ = sys::DIR.set(dir.clone());
    if let Some(game) = game_dir
        && std::env::var_os("VICTORY_GAME_DIR").is_none()
    {
        set_env("VICTORY_GAME_DIR", &game.to_string_lossy());
    }
    patches::restore_exe();
    let o = resolve_options(custom, options::options);
    let ui = patches::ui_size(&o);
    if o.disable_upscaling != options::DisableUpscaling::Off {
        set_env("VICTORY_RENDER_SCALE", "1");
    }
    let patching = patches::wanted(&o) && {
        let o2 = o.clone();
        std::thread::Builder::new()
            .name("ultrawide-patcher".into())
            .spawn(move || patches::memory_patcher(o2))
            .is_ok()
    };
    if o.borderless != options::Borderless::Off {
        let (mode, res) = (o.borderless, o.res);
        std::thread::Builder::new()
            .name("ultrawide-window".into())
            .spawn(move || window::borderless_watcher(mode, res))
            .ok();
    }
    Started { res: o.res, ui, hosted: o.hosted, patching, ini: dir.join("uw-options.ini") }
}

/// Hustler: whether the patches [`start_at`] asked for are in the game, for
/// sizing memory from them: true once every patch of its list is written
/// (waiting while they are being written); otherwise false, and the
/// patcher then writes none for the rest of the run (no late patch to a
/// size the host has already gone without). Call once the game image is
/// loaded, before what depends on the answer.
pub fn settle() -> bool {
    patches::GATE.settle()
}

/// The size the UI is laid out at for a `res` output with the default
/// `hud_scale`, including the pause map adjustment, which the Series S
/// UI plane's target is sized to:
/// Hustler's back-buffer budget for a [`start_at`] `hosted` run makes room for it.
pub fn ui_size(res: (u32, u32)) -> (u32, u32) {
    let o = options::Options {
        res: Some(res),
        ..Default::default()
    };
    patches::ui_size(&o).unwrap_or(res)
}

#[cfg(test)]
mod tests {
    use super::{options, patches, resolve_options};

    #[test]
    fn toggle_path_is_hosted_while_preserving_ini_options() {
        let ini_opts = options::Options {
            res: Some((3440, 1440)),
            fov: Some(1.15),
            hud_scale: Some(0.8),
            loading_fill: true,
            hosted: false,
            ..Default::default()
        };
        let resolved = resolve_options(None, || ini_opts);
        assert!(resolved.hosted);
        assert_eq!(resolved.res, Some((3440, 1440)));
        assert_eq!(resolved.fov, Some(1.15));
        assert_eq!(resolved.hud_scale, Some(0.8));
        assert!(resolved.loading_fill);
        assert_eq!(patches::ui_size(&resolved), Some((6450, 2700)));
    }

    #[test]
    fn oversized_ui_keeps_the_mods_pools_and_scale() {
        let resolved = resolve_options(None, || options::Options {
            res: Some((5120, 2160)),
            hud_scale: Some(0.8),
            ..Default::default()
        });
        assert!(!resolved.hosted);
        assert_eq!(patches::ui_size(&resolved), Some((6400, 2700)));
    }

    #[test]
    fn explicit_hosted_size_ignores_ini_options() {
        let mut called = false;
        let resolved = resolve_options(Some((2560, 1600)), || {
            called = true;
            options::Options { res: Some((3440, 1440)), ..Default::default() }
        });
        assert!(!called);
        assert!(resolved.hosted);
        assert_eq!(resolved.res, Some((2560, 1600)));
        assert_eq!(resolved.hud_scale, None);
        assert_eq!(patches::ui_size(&resolved), Some((3840, 2400)));
    }
}
