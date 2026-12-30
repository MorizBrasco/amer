//! The memory the engine keeps its waves in.
//!
//! On the console it came out of a part of the memory its sound hardware could read, which had to be set aside first. Here it is memory like any
//! other. The engine asks for all of it once, in one large block, when it reads its list of waves.
use std::ffi::c_void;

use windows::Win32::Foundation::{E_OUTOFMEMORY, S_OK};
use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
use windows::core::HRESULT;

/// `bytes` of zeroed memory at a multiple of 64 KiB (the engine's waves must begin at multiples of 2 KiB), or null.
pub fn zeroed(bytes: usize) -> *mut u8 {
    // SAFETY: a new block at a place of the system's choice.
    unsafe { VirtualAlloc(None, bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }.cast()
}

/// Nothing has to be set aside.
pub extern "system" fn heap(_bytes: u32, _kind: u32) -> HRESULT {
    S_OK
}

/// # Safety
/// `out` takes a pointer.
pub unsafe extern "system" fn give(out: *mut *mut u8, bytes: u32, _kind: u32) -> HRESULT {
    let memory = zeroed(bytes as usize);
    // SAFETY: by contract.
    unsafe { out.write(memory) };
    if memory.is_null() {
        tracing::error!("sound: no memory for the engine's waves ({bytes} bytes)");
        return E_OUTOFMEMORY;
    }
    tracing::info!("sound: {} MB of memory for the engine's waves", bytes >> 20);
    S_OK
}

/// # Safety
/// `memory` is null or came from [`give`] and is used no more.
pub unsafe extern "system" fn take_back(memory: *mut c_void) {
    // SAFETY: by contract; a block is freed as a whole.
    if !memory.is_null()
        && let Err(e) = unsafe { VirtualFree(memory, 0, MEM_RELEASE) }
    {
        tracing::warn!("sound: the engine gave back memory that is not ours: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_for_waves_is_zeroed_and_begins_where_a_wave_may() {
        let mut memory = std::ptr::null_mut();
        // SAFETY: room for the pointer, and the block is given back once.
        unsafe {
            assert_eq!(give(&mut memory, 0x12345, 1), S_OK);
            assert_eq!(memory as usize % 0x800, 0);
            assert!(std::slice::from_raw_parts(memory, 0x12345).iter().all(|&b| b == 0));
            take_back(memory.cast());
            take_back(std::ptr::null_mut());
        }
        assert_eq!(heap(8 << 20, 0x226E00), S_OK);
    }
}
