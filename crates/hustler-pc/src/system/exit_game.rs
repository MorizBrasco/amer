//! The pause menu's "Exit Game" (`LARP_EXIT_GAME=1`): from CNF - Inevitable Build, after larp-dilih 1.3 (RicerBoy/DropItLikeItsHot), first
//! larpcity/larp #613 by muhammed-aksoy; GPL-3.0-or-later. Without the switch nothing is changed and no read is looked at.
//!
//! The title's interface has a whole way to quit: the Game page's Exit item, a "Quit Game" warning, then a `StateDispatchScriptEvent` that sends
//! the scripts `EXIT_GAME`. A console has nowhere to quit to, so there the scripts load the last save again. Here the event ends the game as the
//! window's close button does ([`super::ending`]: what it saves goes to disk first), and the scripts never get it.
//!
//! That state's enter function (slot 8 of its vtable) builds the event from the state and hands the state's hash (`+0x20`) to the script event
//! manager. The slot gets ours, which calls the title's for every other event (Store, Photo Mode, New Game).
//!
//! The item itself shows only while `pause_menu.DataProvider.ExitGameVisible` is true, which a console's build never sets. That binding is text in
//! the pause menu's interface file (`pause_menu/screens/root/pause_menu_main`): when an unpacked read holds the Exit item's binding exactly as the
//! file has it (the path with its length in front, then `PREFAB_List_Item_Exit`), [`unpacked`] makes it bind to `SavingAvailable` (as long a name),
//! so the item shows whenever the game can be saved, as Save does. Those 15 bytes in memory are all that changes, and only once the slot is ours.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};

/// `StateDispatchScriptEvent`'s vtable, slot 8, and the function it holds: that builds the event and sends it.
const SLOT: usize = 0x062f_1010;
const ENTER: usize = 0x027d_d320;
/// `push rsi; push rdi; sub rsp,38h; lea rdi,[rsp+20h]`.
const ENTER_BEGINS: [u8; 11] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x38, 0x48, 0x8D, 0x7C, 0x24, 0x20];
/// Where the state keeps the event's hash.
const HASH_AT: usize = 0x20;
/// joaat("EXIT_GAME").
const EXIT_GAME: u32 = 0xF352_993A;
/// The Exit item's binding as the interface file holds it: a string (`fd ff`, length with its NUL), the item's other fields, then its name.
const EXIT_BINDING: &[u8] = b"\xfd\xff\x28\x00\x00\x00pause_menu.DataProvider.ExitGameVisible\x00\
\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\x0e\x00\x00\x00\x00\x00\x00\x00\
\xfd\xff\x16\x00\x00\x00PREFAB_List_Item_Exit";
/// Where `ExitGameVisible` begins in it, and what it becomes.
const NAME_AT: usize = 6 + "pause_menu.DataProvider.".len();
const BOUND_TO: &[u8; 15] = b"SavingAvailable";
/// The largest read looked at: the title reads its archives' files in pieces of 64 KiB.
const LOOKED_AT: usize = 0x1_0000;

/// The slot is ours: the item may be shown.
static ON: AtomicBool = AtomicBool::new(false);
/// The title's enter function.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type Enter = unsafe extern "system" fn(*mut u8);

unsafe extern "system" fn entered(state: *mut u8) {
    // SAFETY: the title calls slot 8 with its state object, which holds the hash at +0x20.
    if unsafe { state.add(HASH_AT).cast::<u32>().read_unaligned() } == EXIT_GAME {
        super::end("Exit Game in the pause menu");
        return;
    }
    // SAFETY: the function the slot held, called as the title would have.
    unsafe { std::mem::transmute::<usize, Enter>(ORIGINAL.load(Acquire))(state) }
}

/// Puts [`entered`] in the slot, if asked for and the slot holds the function it should.
///
/// # Safety
/// The program of the build all of this is for is mapped at `base`, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) {
    if !std::env::var("LARP_EXIT_GAME").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    let enter = base + ENTER;
    // SAFETY: the caller's promise.
    if unsafe { std::slice::from_raw_parts(enter as *const u8, ENTER_BEGINS.len()) } != ENTER_BEGINS {
        tracing::warn!("Exit Game: the event's function is not as expected; it is left to the game");
        return;
    }
    ORIGINAL.store(enter, Release);
    // SAFETY: the caller's promise; the address there is compared before it is changed, and ours has its signature.
    match unsafe { larp_loader::patch(base + SLOT, &enter.to_le_bytes(), &(entered as Enter as usize).to_le_bytes()) } {
        Ok(()) => {
            ON.store(true, Release);
            tracing::info!("Exit Game: in the pause menu, on its Game page");
        }
        Err(why) => tracing::warn!("Exit Game: left to the game ({why})"),
    }
}

/// Makes the Exit item bind to `SavingAvailable` if `read`, just unpacked, holds its binding exactly as the interface file does.
pub(super) fn unpacked(read: &mut [u8]) {
    if ON.load(Relaxed) && bind_exit(read) {
        tracing::info!("Exit Game: the Game page shows its item");
    }
}

/// Whether the binding was there, and is another now.
fn bind_exit(read: &mut [u8]) -> bool {
    if read.len() > LOOKED_AT {
        return false;
    }
    let Some(at) = find_binding(read) else { return false };
    read[at + NAME_AT..][..BOUND_TO.len()].copy_from_slice(BOUND_TO);
    true
}

/// Where [`EXIT_BINDING`] is in `read`. Every packed read of the game comes by here, so it looks only at one byte in about ninety: the one under the
/// binding's end, which says how far the binding can be moved on (Horspool).
fn find_binding(read: &[u8]) -> Option<usize> {
    const LEN: usize = EXIT_BINDING.len();
    static SKIP: [u8; 256] = {
        assert!(LEN < 256);
        let mut skip = [LEN as u8; 256];
        let mut i = 0;
        while i < LEN - 1 {
            skip[EXIT_BINDING[i] as usize] = (LEN - 1 - i) as u8;
            i += 1;
        }
        skip
    };
    let mut at = 0;
    while let Some(window) = read.get(at..at + LEN) {
        if window == EXIT_BINDING {
            return Some(at);
        }
        at += usize::from(SKIP[usize::from(window[LEN - 1])]);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exit_binding_is_rewritten_in_place_and_nothing_else() {
        let mut read = b"head".to_vec();
        read.extend_from_slice(EXIT_BINDING);
        read.extend_from_slice(b"tail");
        let before = read.clone();
        assert!(bind_exit(&mut read));
        assert_eq!(read.len(), before.len());
        let name = 4 + NAME_AT;
        assert_eq!(&before[name..name + 15], b"ExitGameVisible");
        assert_eq!(&read[name..name + 15], BOUND_TO);
        assert_eq!(read[..name], before[..name]);
        assert_eq!(read[name + 15..], before[name + 15..]);
        // Already another, another file, or too large a read: left alone.
        assert!(!bind_exit(&mut read));
        assert!(!bind_exit(&mut b"nothing to see".to_vec()));
        assert!(!bind_exit(&mut [EXIT_BINDING, &vec![0; LOOKED_AT]].concat()));
    }

    #[test]
    fn the_binding_is_found_wherever_it_is() {
        for before in 0..300 {
            // Its own start again and again, the worst case for the search.
            let mut read: Vec<u8> = EXIT_BINDING.iter().copied().cycle().take(before % EXIT_BINDING.len()).collect();
            read.resize(before, 0xff);
            assert_eq!(find_binding(&read), read.windows(EXIT_BINDING.len()).position(|w| w == EXIT_BINDING));
            read.extend_from_slice(EXIT_BINDING);
            assert_eq!(find_binding(&read), read.windows(EXIT_BINDING.len()).position(|w| w == EXIT_BINDING));
        }
        assert_eq!(find_binding(&[]), None);
    }
}
