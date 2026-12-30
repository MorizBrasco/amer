//! What the game asks about itself, the machine and what comes with it ("The game and its machine" in docs/PC_SYSTEM.md): a PC with all of the game on
//! its disk and no network.
use std::ffi::{c_char, c_void};
use std::path::Path;
use std::sync::OnceLock;

use windows::Win32::Foundation::{E_INVALIDARG, S_OK};
use windows::core::HRESULT;

use super::imports::Ours;
use super::saves::free_on_disk;
use super::tasks::{Block, Outcome, answered, outcome};
use super::{game, put, put_text, registration, text};

// ---- The game ----------------------------------------------------------------------------------------------------------------------------

/// Whether a part of the system is there at all, by the console's numbers.
pub(super) extern "system" fn has(part: u32) -> bool {
    const TASKS: u32 = 2;
    const DISPLAY: u32 = 4;
    const GAME: u32 = 5;
    const SAVES: u32 = 7;
    const NETWORK: u32 = 10;
    const PACKAGE: u32 = 11;
    const STORAGE: u32 = 12;
    const STORE: u32 = 14;
    const MACHINE: u32 = 15;
    const QUEUES: u32 = 16;
    const PLAYER: u32 = 18;
    [TASKS, DISPLAY, GAME, SAVES, NETWORK, PACKAGE, STORAGE, STORE, MACHINE, QUEUES, PLAYER].contains(&part)
}

pub(super) extern "system" fn id(out: *mut u32) -> HRESULT {
    put(out, game().id)
}

/// The game begins anew with other arguments: this program ends.
pub(super) extern "system" fn begin_anew(exe: *const c_char, arguments: *const c_char, _player: usize) -> ! {
    let (exe, arguments) = (text(exe).unwrap_or_default(), text(arguments).unwrap_or_default());
    tracing::info!("the game begins anew: {exe} {arguments}");
    super::ending::anew(&exe, &arguments);
    loop {
        std::thread::park();
    }
}

// ---- The machine -------------------------------------------------------------------------------------------------------------------------

/// (The game looks at these and tells its services, of which there are none here. They are nobody's.)
pub(super) extern "system" fn machine_id(size: usize, buffer: *mut u8, used: *mut usize) -> HRESULT {
    put_text("00000000000000000000000000000000000001", size, buffer, used)
}
pub(super) extern "system" fn device_id(size: usize, buffer: *mut u8, used: *mut usize) -> HRESULT {
    put_text("VkljdG9yeSBvZmZsaW5lIGRldmljZSBpZGVudGl0eSE=", size, buffer, used)
}
/// Not a developer's machine.
pub(super) extern "system" fn sandbox(size: usize, buffer: *mut u8, used: *mut usize) -> HRESULT {
    put_text("RETAIL", size, buffer, used)
}

/// The system and the machine by name; the game picks its settings by the latter.
#[repr(C)]
pub(super) struct Machine {
    system: [u16; 4],
    beneath: [u16; 4],
    family: [u8; 64],
    model: [u8; 64],
}

pub(super) extern "system" fn machine(out: *mut Machine) -> *mut Machine {
    let named = |name: &str| {
        let mut out = [0; 64];
        out[..name.len()].copy_from_slice(name.as_bytes());
        out
    };
    let system = [10, 0, 22000, 0];
    let machine = Machine { system, beneath: system, family: named("Xbox"), model: named(game().model) };
    let _ = put(out, machine);
    out
}

/// Whether the picture goes out in high dynamic range (1), and with it what the screen can do: its darkest, its brightest, and that all over. 2: SDR.
pub(super) extern "system" fn high_range(_wish: u32, out: *mut [f32; 3]) -> u32 {
    let Some(range) = crate::render::bright::range() else { return 2 };
    if !out.is_null() {
        // SAFETY: the game's place for the three numbers.
        unsafe { out.write(range) };
    }
    1
}

/// The screen stays on as long as the game runs, whether it asks for that or not.
pub(super) extern "system" fn stay_on(out: *mut usize) -> HRESULT {
    put(out, HANDLE)
}

/// For what has a handle and nothing behind it.
const HANDLE: usize = 1;
pub(super) extern "system" fn nothing(_: usize) {}

/// Which kind of console the engine takes this for: 6 is a Series S, 7 a Series X. (It lays its memory out by that, and picks its settings.)
pub(super) extern "system" fn kind() -> u32 {
    const SMALL: u32 = 6;
    const LARGE: u32 = 7;
    if game().model.ends_with('S') { SMALL } else { LARGE }
}

/// The language the player's Windows speaks, by which the game picks its own; or the one asked for with `LARP_GAME_LANGUAGE` ("fr-FR").
pub(super) extern "system" fn language(out: *mut u16, room: i32) -> i32 {
    static WISH: OnceLock<Option<String>> = OnceLock::new();
    let wish = WISH.get_or_init(|| std::env::var("LARP_GAME_LANGUAGE").ok().and_then(|wish| language_of(&wish)));
    match wish {
        Some(wish) => put_wide(wish, out, room),
        // SAFETY: the engine's room for it.
        None => unsafe { windows_sys::Win32::Globalization::GetUserDefaultLocaleName(out, room) },
    }
}

/// A language by its name; nothing: the system's.
fn language_of(wish: &str) -> Option<String> {
    let wish = wish.trim();
    let none = ["", "auto", "default", "system"].iter().any(|none| wish.eq_ignore_ascii_case(none));
    let plain = wish.len() <= 32 && wish.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !none && !plain {
        tracing::warn!("LARP_GAME_LANGUAGE: {wish} is no language");
    }
    (!none && plain).then(|| wish.replace('_', "-"))
}

/// A text with its end into a room of so many words: how many it took, or 0 if it does not fit.
fn put_wide(text: &str, out: *mut u16, room: i32) -> i32 {
    let words: Vec<u16> = text.encode_utf16().chain([0]).collect();
    if out.is_null() || (room.max(0) as usize) < words.len() {
        // SAFETY: the thread's own word.
        unsafe { windows_sys::Win32::Foundation::SetLastError(windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER) };
        return 0;
    }
    // SAFETY: the engine's room, which holds this.
    unsafe { out.copy_from_nonoverlapping(words.as_ptr(), words.len()) };
    words.len() as i32
}

pub(super) fn imports() -> Vec<Ours> {
    vec![("api-ms-win-core-localization-l1-2-0.dll", "GetUserDefaultLocaleName", language as *const () as usize)]
}

// ---- The disk ----------------------------------------------------------------------------------------------------------------------------

/// The folder for what the game keeps besides its saves, with a separator at its end.
pub(super) extern "system" fn folder(size: usize, buffer: *mut u8, used: *mut usize) -> HRESULT {
    let folder = game().storage.to_string_lossy().replace('/', "\\");
    put_text(&format!("{}\\", folder.trim_end_matches('\\')), size, buffer, used)
}

#[repr(C)]
#[derive(Debug, PartialEq)]
pub(super) struct Room {
    free_on_disk: u64,
    free: u64,
    used: u64,
    all: u64,
}

fn bytes_in(folder: &Path) -> u64 {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let bytes = |entry: std::fs::DirEntry| match entry.metadata() {
        Ok(meta) if meta.is_dir() => bytes_in(&entry.path()),
        Ok(meta) => meta.len(),
        Err(_) => 0,
    };
    entries.map(bytes).sum()
}

pub(super) extern "system" fn room(out: *mut Room) -> HRESULT {
    let (folder, all) = (&game().storage, game().storage_bytes);
    let used = bytes_in(folder);
    let free = all.saturating_sub(used);
    put(out, Room { free_on_disk: free.min(free_on_disk(folder)), free, used, all })
}

// ---- The network -------------------------------------------------------------------------------------------------------------------------

/// Bytes 12 to 15: it is known, near its limit, over it, abroad.
#[repr(C)]
#[derive(Debug, PartialEq)]
pub(super) struct Network {
    reach: u32,
    cost: u32,
    kind: u32,
    known: bool,
    limits: [bool; 3],
}

/// There is none. (Asked some three hundred times a second.)
pub(super) extern "system" fn network(out: *mut Network) -> HRESULT {
    const NONE: u32 = 1;
    put(out, Network { reach: NONE, cost: 0, kind: 0, known: true, limits: [false; 3] })
}

// ---- What comes with the game ------------------------------------------------------------------------------------------------------------

const NO_SUCH_PACKAGE: HRESULT = HRESULT(0x8924_5208_u32 as i32);

/// The game as a package has the game's number for a name, and is there whole.
fn package_name() -> String {
    format!("{:08X}", game().id)
}

pub(super) extern "system" fn package(size: usize, buffer: *mut u8) -> HRESULT {
    put_text(&package_name(), size, buffer, std::ptr::null_mut())
}
pub(super) extern "system" fn is_package() -> bool {
    true
}
fn of_ours(name: *const c_char) -> HRESULT {
    if text(name).is_some_and(|name| name == package_name()) { S_OK } else { NO_SUCH_PACKAGE }
}

pub(super) extern "system" fn watch_package(
    name: *const c_char,
    _parts: u32,
    _part: *const c_void,
    _every: u32,
    _queue: usize,
    out: *mut usize,
) -> HRESULT {
    if of_ours(name).is_ok() { put(out, HANDLE) } else { NO_SUCH_PACKAGE }
}
/// Nothing is ever on its way: nobody is told of any progress.
pub(super) extern "system" fn when_progress(_watch: usize, _context: usize, _tell: usize, out: *mut u64) -> HRESULT {
    put(out, registration())
}

#[repr(C)]
#[derive(Debug, PartialEq)]
pub(super) struct Progress {
    all: u64,
    here: u64,
    to_begin: u64,
    can_begin: bool,
    complete: bool,
}
pub(super) extern "system" fn progress(_watch: usize, out: *mut Progress) {
    let _ = put(out, Progress { all: 1, here: 1, to_begin: 1, can_begin: true, complete: true });
}
/// Whether parts of a package are there: 0, they are.
pub(super) extern "system" fn parts_there(name: *const c_char, _parts: u32, _part: *const c_void, out: *mut u32) -> HRESULT {
    if of_ours(name).is_ok() { put(out, 0) } else { NO_SUCH_PACKAGE }
}
/// Other packages: none.
pub(super) extern "system" fn each_package(_kind: u32, _scope: u32, _context: usize, _tell: usize) -> HRESULT {
    S_OK
}

// ---- The store ---------------------------------------------------------------------------------------------------------------------------

/// Licences of the add-ons: those the player says they own, and no others.
const OWNED: usize = 2;
const NOT_OWNED: usize = 3;

pub(super) extern "system" fn store(_player: usize, out: *mut usize) -> HRESULT {
    put(out, HANDLE)
}

pub(super) extern "system" fn licence_async(_store: usize, product: *const c_char, block: *mut Block) -> HRESULT {
    let Some(product) = text(product) else { return E_INVALIDARG };
    let owned = game().owned.iter().any(|owned| owned.eq_ignore_ascii_case(&product));
    tracing::info!("the game asks whether {product} is owned: {owned}");
    answered(block, Ok(Outcome::of(if owned { OWNED } else { NOT_OWNED })))
}
pub(super) extern "system" fn licence(block: *mut Block, out: *mut usize) -> HRESULT {
    outcome(block).map_or_else(|e| e, |licence: usize| put(out, licence))
}
pub(super) extern "system" fn is_owned(licence: usize) -> bool {
    licence == OWNED
}
/// What is owned stays so: nobody is told.
pub(super) extern "system" fn when_lost(_licence: usize, _queue: usize, _context: usize, _tell: usize, out: *mut u64) -> HRESULT {
    put(out, registration())
}
pub(super) extern "system" fn no_longer(_licence: usize, _registration: u64, _wait: bool) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::super::tasks::tests::block;
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn the_game_hears_what_it_is_and_where() {
        let mut number = 0;
        assert_eq!((id(&mut number), number), (S_OK, 0x1234_ABCD));
        let mut room = [0xFF_u8; 0x100];
        let said = |room: &[u8]| CStr::from_bytes_until_nul(room).unwrap().to_str().unwrap().to_owned();
        assert_eq!((package(0x21, room.as_mut_ptr()), said(&room)), (S_OK, "1234ABCD".into()));
        assert!(package(8, room.as_mut_ptr()).is_err());
        assert_eq!(folder(room.len(), room.as_mut_ptr(), std::ptr::null_mut()), S_OK);
        assert_eq!(Path::new(&said(&room)), game().storage);
        assert!(said(&room).ends_with('\\') && !said(&room).ends_with("\\\\"));
        assert_eq!(size_of::<Machine>(), 0x90);
        let mut made = Machine { system: [0; 4], beneath: [0; 4], family: [1; 64], model: [1; 64] };
        let at = &raw mut made;
        assert_eq!(machine(at), at);
        assert_eq!((said(&made.family), said(&made.model), made.system), ("Xbox".into(), "A PC".into(), [10, 0, 22000, 0]));
        assert!(has(10) && !has(1));
    }

    #[test]
    fn all_of_it_is_there_and_nothing_else_is() {
        let ours = c"1234ABCD".as_ptr();
        let (mut handle, mut state) = (0, 9);
        assert_eq!(watch_package(ours, 0, std::ptr::null(), 100, 0, &mut handle), S_OK);
        assert_eq!(watch_package(c"other".as_ptr(), 0, std::ptr::null(), 100, 0, &mut handle), NO_SUCH_PACKAGE);
        assert_eq!((parts_there(ours, 0, std::ptr::null(), &mut state), state), (S_OK, 0));
        assert_eq!((size_of::<Progress>(), size_of::<Network>(), size_of::<Room>()), (32, 16, 32));
        let mut now = Progress { all: 0, here: 0, to_begin: 0, can_begin: false, complete: false };
        progress(handle, &mut now);
        assert!(now.complete && now.here == now.all);
        let mut net = Network { reach: 9, cost: 9, kind: 9, known: false, limits: [true; 3] };
        assert_eq!(network(&mut net), S_OK);
        assert_eq!(net, Network { reach: 1, cost: 0, kind: 0, known: true, limits: [false; 3] });
    }

    #[test]
    fn owned_is_what_the_player_says_they_own() {
        let one = block(std::ptr::null(), std::ptr::null_mut(), None);
        for (product, owned) in [(c"9abc", true), (c"9ABC", true), (c"9ABCD", false), (c"", false)] {
            let mut licence_of = 0;
            assert_eq!(licence_async(HANDLE, product.as_ptr(), one), S_OK);
            assert_eq!(licence(one, &mut licence_of), S_OK);
            assert_eq!(is_owned(licence_of), owned, "{product:?}");
        }
        assert!(!is_owned(0));
        // SAFETY: the test's own block, which has its answer.
        drop(unsafe { Box::from_raw(one) });
    }

    #[test]
    fn the_room_is_what_the_folder_leaves() {
        let folder = &game().storage;
        std::fs::create_dir_all(folder.join("in")).unwrap();
        std::fs::write(folder.join("in/one"), [0; 300]).unwrap();
        let mut now = Room { free_on_disk: 0, free: 0, used: 0, all: 0 };
        assert_eq!(super::room(&mut now), S_OK);
        assert_eq!(now, Room { free_on_disk: 700.min(free_on_disk(folder)), free: 700, used: 300, all: 1000 });
    }
}
