//! The game's program: which build of it all this is for, and reading and writing its memory.

/// The build every address here is of: 1.0.2.1 (the BLAKE3 of `game_scarlett_master.exe`).
pub const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Its file as the game comes with it.
pub const PROGRAM: &str = "game_scarlett_master.exe";
/// The game's number, by which the folder for its saves is named, and how much it may keep beside them.
pub const ID: u32 = 0x7952_987A;
pub const STORAGE_BYTES: u64 = 2048 << 20;

/// A `T` at an address of the game's.
///
/// # Safety
/// `at` can be read as a `T`.
pub(crate) unsafe fn get<T: Copy>(at: usize) -> T {
    // SAFETY: by contract.
    unsafe { (at as *const T).read_unaligned() }
}

/// Puts a `T` there.
///
/// # Safety
/// A `T` can be written there, and nobody else reads or writes it meanwhile.
pub(crate) unsafe fn put<T>(at: usize, value: T) {
    // SAFETY: by contract.
    unsafe { (at as *mut T).write_unaligned(value) }
}
