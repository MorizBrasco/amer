//! The player, as the game asks the system for one ("The player" in docs/PC_SYSTEM.md): whoever sits at the PC. They are there from the start,
//! may do all a player may, and no service knows them.
use std::ffi::{c_char, c_void};

use windows::core::HRESULT;

use super::tasks::{self, Block, Outcome, answered, outcome};
use super::{put, put_text, registration};

/// The number their saves are filed under: never another one.
pub(super) const ID: u64 = 0x0009_0000_0000_0001;
const LOCAL_ID: u64 = 1;
const NAME: &str = "Player";
const ADULT: u32 = 3;

const NOBODY: HRESULT = HRESULT(0x8924_5104_u32 as i32);
const NO_TOKEN: HRESULT = HRESULT(0x8924_5111_u32 as i32);

static PLAYER: u8 = 0;

/// Their handle: nothing is behind it.
fn player() -> usize {
    (&raw const PLAYER) as usize
}

pub(super) extern "system" fn add_async(_options: u32, block: *mut Block) -> HRESULT {
    answered(block, Ok(Outcome::of(player())))
}
pub(super) extern "system" fn added(block: *mut Block, out: *mut usize) -> HRESULT {
    outcome(block).map_or_else(|e| e, |player: usize| put(out, player))
}

pub(super) extern "system" fn again(_: usize, out: *mut usize) -> HRESULT {
    put(out, player())
}
pub(super) extern "system" fn close(_: usize) {}
/// 0 for the same one.
pub(super) extern "system" fn differ(one: usize, other: usize) -> i32 {
    i32::from(one != other)
}

pub(super) extern "system" fn id(_: usize, out: *mut u64) -> HRESULT {
    put(out, ID)
}
pub(super) extern "system" fn local_id(_: usize, out: *mut u64) -> HRESULT {
    put(out, LOCAL_ID)
}
pub(super) extern "system" fn by_id(id: u64, out: *mut usize) -> HRESULT {
    if id == ID { put(out, player()) } else { NOBODY }
}
pub(super) extern "system" fn by_local_id(id: u64, out: *mut usize) -> HRESULT {
    if id == LOCAL_ID { put(out, player()) } else { NOBODY }
}

pub(super) extern "system" fn is_guest(_: usize, out: *mut bool) -> HRESULT {
    put(out, false)
}
/// 0: they are signed in.
pub(super) extern "system" fn state(_: usize, out: *mut u32) -> HRESULT {
    put(out, 0)
}
pub(super) extern "system" fn age_group(_: usize, out: *mut u32) -> HRESULT {
    put(out, ADULT)
}
/// The name, whole or its first part; its second part, which tells players of one name apart, is empty.
pub(super) extern "system" fn name(_: usize, part: u32, size: usize, buffer: *mut u8, used: *mut usize) -> HRESULT {
    const SECOND: u32 = 2;
    put_text(if part == SECOND { "" } else { NAME }, size, buffer, used)
}

/// What a player may do in games with others; there is nobody to forbid it.
pub(super) extern "system" fn may(_: usize, _options: u32, _what: u32, out: *mut bool, why_not: *mut u32) -> HRESULT {
    if !why_not.is_null() {
        let _ = put(why_not, 0);
    }
    put(out, true)
}
pub(super) extern "system" fn ask_leave_async(_: usize, _options: u32, _what: u32, block: *mut Block) -> HRESULT {
    answered(block, Ok(Outcome::nothing()))
}

/// What a service would know them by. (There is no service, so there is none.)
#[expect(clippy::too_many_arguments, reason = "the game's own call")]
pub(super) extern "system" fn token_async(
    _: usize,
    _options: u32,
    _method: *const c_char,
    _address: *const c_char,
    _headers: usize,
    _header: *const c_void,
    _size: usize,
    _body: *const c_void,
    block: *mut Block,
) -> HRESULT {
    answered(block, Err(NO_TOKEN))
}
pub(super) extern "system" fn token(block: *mut Block, _size: usize, _out: *mut u8, _token: *mut usize, _used: *mut usize) -> HRESULT {
    tasks::status(block, false)
}

/// They never change: nobody is ever told.
pub(super) extern "system" fn when_changed(_queue: usize, _context: usize, _tell: usize, out: *mut u64) -> HRESULT {
    put(out, registration())
}
pub(super) extern "system" fn no_longer(_registration: u64, _wait: bool) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::super::tasks::tests::block;
    use super::*;
    use windows::Win32::Foundation::{E_INVALIDARG, S_OK};

    #[test]
    fn there_is_one_player() {
        let one = block(std::ptr::null(), std::ptr::null_mut(), None);
        let (mut handle, mut other, mut number, mut yes, mut used) = (0, 0, 0, true, 0);
        assert_eq!(add_async(1, one), S_OK);
        assert_eq!(added(one, &mut handle), S_OK);
        assert_ne!(handle, 0);
        assert_eq!((id(handle, &mut number), number), (S_OK, ID));
        assert_eq!((by_id(number, &mut other), differ(handle, other)), (S_OK, 0));
        assert_eq!((local_id(handle, &mut number), by_local_id(number, &mut other), other), (S_OK, S_OK, handle));
        assert_eq!((by_id(5, &mut other), by_local_id(5, &mut other)), (NOBODY, NOBODY));
        assert_eq!((is_guest(handle, &mut yes), yes), (S_OK, false));
        assert_eq!((may(handle, 0, 254, &mut yes, std::ptr::null_mut()), yes), (S_OK, true));
        let mut room = [0xFF_u8; 21];
        assert_eq!(name(handle, 0, room.len(), room.as_mut_ptr(), &mut used), S_OK);
        assert_eq!((&room[..7], used), (&b"Player\0"[..], 7));
        assert!(name(handle, 0, 6, room.as_mut_ptr(), &mut used).is_err());
        assert_eq!((name(handle, 2, 1, room.as_mut_ptr(), std::ptr::null_mut()), room[0]), (S_OK, 0));
        let nothing = std::ptr::null();
        assert_eq!(token_async(handle, 0, nothing, nothing, 0, std::ptr::null(), 0, std::ptr::null(), one), S_OK);
        assert_eq!(token(one, 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), NO_TOKEN);
        assert_eq!(id(handle, std::ptr::null_mut()), E_INVALIDARG);
        // SAFETY: the test's own block, which has its answer.
        drop(unsafe { Box::from_raw(one) });
    }
}
