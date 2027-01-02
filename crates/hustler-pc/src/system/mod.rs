// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The game's side of the system: what it asked of the console, asked of Windows (docs/PC_SYSTEM.md).
mod absent;
mod alone;
pub mod census;
mod ending;
mod exit_game;
mod files;
mod heap_check;
mod heap_watch;
mod imports;
mod layouts;
pub(crate) mod memory;
mod movies;
mod network;
mod on_top;
pub(crate) mod pieces;
pub mod program;
mod reads;
mod saves;
mod services;
mod store;
pub(crate) mod streamed;
mod streams;
mod tasks;
mod threads;
mod title;
mod user;
pub(crate) mod window;

use std::ffi::{CStr, c_char};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use windows::Win32::Foundation::{E_INVALIDARG, S_OK};
use windows::core::HRESULT;

pub use alone::alone;
pub use ending::{after_the_one_before, end};
pub(crate) use ending::{gone, lost};
pub(crate) use imports::Ours;
pub(crate) use memory::{Allocate, Free, allocator};
pub use movies::libraries;
pub(crate) use larp_core::patience::Patience;
pub(crate) use saves::roomy;
pub use window::Messages;

/// The game as the system knows it.
pub struct Game {
    pub id: u32,
    /// The folder with its files, and the one for what it needs only for a while.
    pub folder: PathBuf,
    pub temporary: PathBuf,
    /// Where textures are kept as they are once unpacked, and how many bytes of them; nothing: they are unpacked each time.
    pub unpacked: Option<(PathBuf, u64)>,
    /// The folders for its saves and for what else it keeps, and how much the latter may hold.
    pub saves: PathBuf,
    pub storage: PathBuf,
    pub storage_bytes: u64,
    /// The machine it takes this one for.
    pub model: &'static str,
    /// The add-ons the player owns, by the store's names.
    pub owned: Vec<String>,
    /// Where copies of the libraries go that come with the game.
    pub copies: PathBuf,
    /// What else the program asks others for and gets from us: of gamepads and of sound.
    pub answers: Vec<(&'static str, &'static str, usize)>,
    /// Who gets the window's messages for keys and the mouse, and what stops gamepads at the end.
    pub messages: Messages,
    pub stop: fn(),
    /// What the sound has to say in the log every ten seconds.
    pub says: fn() -> String,
    /// How many bytes of the world the game should aim to have in memory; nothing: as many as it wants to.
    pub stream_budget: Option<u64>,
}

static GAME: OnceLock<Game> = OnceLock::new();

/// Whether the game is running in Xbox Series S console profile.
pub(crate) fn is_series_s() -> bool {
    GAME.get().is_some_and(|g| g.model.contains("Series S"))
}

/// Where the game's program is mapped.
static BASE: AtomicUsize = AtomicUsize::new(0);
fn base() -> usize {
    BASE.load(Relaxed)
}

#[cfg(not(test))]
fn game() -> &'static Game {
    GAME.get().expect("the services are installed with a game")
}
#[cfg(test)]
fn game() -> &'static Game {
    GAME.get_or_init(|| {
        let folder = std::env::temp_dir().join(format!("hustler-system-{}", std::process::id()));
        Game {
            id: 0x1234_ABCD,
            folder: folder.join("game"),
            temporary: folder.join("temporary"),
            unpacked: None,
            saves: folder.join("saves"),
            storage: folder.join("storage"),
            storage_bytes: 1000,
            model: "A PC",
            owned: vec!["9ABC".into()],
            copies: folder.join("copies"),
            answers: Vec::new(),
            messages: |_, _, _, _| None,
            stop: || {},
            says: String::new,
            stream_budget: None,
        }
    })
}

/// What the program asks others for and gets from us.
fn ours(base: usize) -> Vec<Ours> {
    let lists = [
        memory::imports(base),
        files::imports(),
        title::imports(),
        window::imports(),
        ending::imports(),
        threads::imports(),
        network::imports(),
        layouts::imports(),
        crate::render::libraries::imports(),
        crate::upscaler::imports(),
    ];
    lists.concat()
}

/// What the process asks of Windows for as long as it runs. On its first thread, before there is a window.
pub fn process() {
    threads::process();
}

/// Puts ours in the place of the console's, before any code of the game's runs. On the process's first thread, which the game goes on with.
///
/// # Safety
/// `base` is where the program whose BLAKE3 is `hash` is mapped.
pub unsafe fn install(hash: &str, base: usize, game: Game) -> Result<(), String> {
    if hash != crate::title::BUILD {
        return Err("the system's side is known for one build of the game, and this is another".into());
    }
    let own = program::own().ok_or("this is not the game's own PC program")?;
    BASE.store(base, Relaxed);
    let explicit_budget = game.stream_budget.filter(|&b| b > 0);
    let card_target = small_card(crate::render::card_memory());
    let asked = streamed::Asked {
        target: match (explicit_budget, card_target) {
            (Some(e), Some(c)) => Some(e.min(c)),
            (Some(e), None) => Some(e),
            (None, c) => c,
        },
        explicit_budget,
        awaited: reads::into,
    };
    let store = game.unpacked.as_ref().and_then(|(folder, bytes)| {
        let store = store::Store::open(folder, *bytes, &|name, bytes, time| files::File::is_still(&game.folder, name, bytes, time));
        store.inspect_err(|why| tracing::warn!("files: textures are unpacked each time, for {} cannot be used: {why}", folder.display())).ok()
    });
    reads::install(reading_threads(), store)?;
    let _ = SAYS.set(game.says);
    window::tell(game.messages);
    ending::stops(game.stop);
    ending::install();
    let mut places = imports::places(&own.info, &[ours(base), game.answers.clone()].concat())?;
    places.extend(absent::places(&own.info)?);
    places.extend(movies::places(&own.info, &game.folder, &game.copies, &[memory::imports(base), threads::imports()].concat())?);
    // SAFETY: the build all of these are for, by its hash.
    unsafe {
        window::watched(base);
        files::install(base, &game.folder, &game.temporary, &game.storage)?;
        streams::install(base)?;
        services::install(base, game)?;
        memory::install(base)?;
        heap_check::install(base)?;
        heap_watch::install(base)?;
        // (Only with `LARP_EXIT_GAME`.)
        exit_game::install(base);
        streamed::install(base, asked)?;
        crate::render::read_back::install(base)?;
        imports::fill(base, &places)?;
        let empty = imports::empty(base, &own.info);
        if empty.is_empty() { Ok(()) } else { Err(format!("nobody has what the program asks for: {}", empty.join(", "))) }
    }
}

/// How many threads read the game's files: a quarter of what the processor has, for the game wants most of it.
fn reading_threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get() / 4).clamp(2, 6)
}

/// Soft per-category `SHARES` target for tight (`<= 6,800 MiB`) cards (`2,176 MiB` restored
/// after W2A live A/B showed `1,920 MiB` saved 0 MiB VRAM while dropping `files_card` hit
/// rate `20.4% -> 11.9%`; hard `place::BUDGET` stays native `3,977 MiB` and `#3895` 16 MiB
/// category floor stays intact).
const TIGHT_STREAM_TARGET_MB: u64 = 2_176;
const MIN_SAFE_STREAM_TARGET_MB: u64 = 1_728;
const MAX_STREAM_TARGET_MB: u64 = 3_977;

fn parse_stream_target_mb(raw: Option<&str>) -> Option<u64> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    if s.eq_ignore_ascii_case("auto") || s.eq_ignore_ascii_case("default") {
        return None;
    }
    let mb = s.parse::<u64>().ok()?;
    if mb == 0 {
        return None;
    }
    Some(mb.clamp(MIN_SAFE_STREAM_TARGET_MB, MAX_STREAM_TARGET_MB) << 20)
}

/// How much of the world the game should aim for with a card of so many bytes:
/// - Optional `LARP_STREAM_TARGET_MB` override (clamped `1728..=3977 MiB`, soft `SHARES` only).
/// - `<= 6,800 MiB` (4/6 GB cards): `1,920 MiB` soft `SHARES` target (hard pool budget stays native).
/// - `< 10 GiB` (8 GB cards): a third of VRAM.
fn small_card(bytes: u64) -> Option<u64> {
    if let Some(custom) = parse_stream_target_mb(std::env::var("LARP_STREAM_TARGET_MB").ok().as_deref()) {
        return Some(custom);
    }
    if bytes == 0 || bytes >= 10 << 30 {
        return None;
    }
    if bytes <= 6_800 << 20 {
        Some(TIGHT_STREAM_TARGET_MB << 20)
    } else {
        Some(bytes / 3)
    }
}

#[cfg(test)]
mod small_card_tests {
    use super::*;

    #[test]
    fn small_card_targets_2176_mib_on_6gb_and_clamps_override() {
        assert_eq!(small_card(5_920 << 20), Some(2_176 << 20));
        assert_eq!(small_card(8_192 << 20), Some((8_192 << 20) / 3));
        assert_eq!(small_card(12 << 30), None);
        assert_eq!(parse_stream_target_mb(None), None);
        assert_eq!(parse_stream_target_mb(Some("0")), None);
        assert_eq!(parse_stream_target_mb(Some("1200")), Some(1_728 << 20));
        assert_eq!(parse_stream_target_mb(Some("2048")), Some(2_048 << 20));
    }
}

/// How the game's memory stands, for the log; nothing if it is not ours.
pub(crate) fn line() -> Option<String> {
    let trap = heap_check::line().or_else(heap_watch::line).map_or_else(String::new, |trap| format!("; {trap}"));
    (base() != 0).then(|| format!("system: {}; {}; {}{trap}", streamed::line(), reads::line(), memory::line()))
}

static SAYS: OnceLock<fn() -> String> = OnceLock::new();

/// What the rest of the system has to say there.
pub(crate) fn others() -> Option<String> {
    SAYS.get().map(|says| says())
}

/// The caller's place for an answer, if it gave one.
fn put<T>(out: *mut T, value: T) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the game's place for a value of this type.
    unsafe { out.write(value) };
    S_OK
}

/// A text with its end into `size` bytes; `used` hears how many it took.
fn put_text(text: &str, size: usize, buffer: *mut u8, used: *mut usize) -> HRESULT {
    const TOO_SMALL: HRESULT = HRESULT(0x8007_007A_u32 as i32);
    if buffer.is_null() || size <= text.len() {
        return TOO_SMALL;
    }
    // SAFETY: the game's room, which holds this.
    unsafe {
        buffer.copy_from_nonoverlapping(text.as_ptr(), text.len());
        buffer.add(text.len()).write(0);
    }
    if !used.is_null() {
        let _ = put(used, text.len() + 1);
    }
    S_OK
}

/// A text of the game's, if it gave one.
fn text(at: *const c_char) -> Option<String> {
    // SAFETY: nothing, or a text with an end.
    (!at.is_null()).then(|| unsafe { CStr::from_ptr(at) }.to_string_lossy().into_owned())
}

/// The number of a registration for something that never happens here.
fn registration() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Relaxed)
}
