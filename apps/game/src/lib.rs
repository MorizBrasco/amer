//! The library the game's PC program begins in (`hustler_pc::system::program`, docs/PC_SYSTEM.md): Windows starts the program, whose first
//! instruction jumps to [`hustler_start`].

/// Memory for our own code: every thread takes it from a store of its own, so the threads that record, read files and make pipelines do not wait for
/// each other. (The engine has its own ways; what it asks the C library for is Windows'.)
#[global_allocator]
static MEMORY: mimalloc::MiMalloc = mimalloc::MiMalloc;

unsafe extern "C" {
    // (Of the library the crate brings along, which has no name for it. The numbers are those of its version 3: look at them with every new one.)
    fn mi_option_set_default(option: i32, value: std::ffi::c_long);
}

/// The program's beginning: ours is set up on this thread, then it goes on at the game's own beginning, with the stack as Windows gave it.
///
/// # Safety
/// Only the program's first instruction may go here.
#[unsafe(no_mangle)]
#[unsafe(naked)]
pub unsafe extern "system" fn hustler_start() {
    core::arch::naked_asm!("sub rsp, 40", "call {begin}", "add rsp, 40", "jmp rax", begin = sym begin)
}

extern "system" fn begin() -> usize {
    /// After how many milliseconds memory given back goes back to Windows, and that a page of it only counts once it is used.
    const GOES_BACK_AFTER: i32 = 15;
    const ONLY_WHEN_USED: i32 = 40;
    // SAFETY: two options that this version has, set before anything else is asked of it.
    unsafe {
        mi_option_set_default(GOES_BACK_AFTER, 200);
        mi_option_set_default(ONLY_WHEN_USED, 1);
    }
    hustler_pc::start::begin()
}
