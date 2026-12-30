//! What the game's program asks of the console's Direct3D as a library, and of the one that builds structures for rays: a device, which is
//! [`super::device`]'s, and next to nothing else. The structures are built in the engine's place ([`super::hooks`]); what is left of that
//! library is an object nobody looks into.
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::*};

use windows::Win32::Foundation::{E_NOINTERFACE, S_OK};
use windows::core::HRESULT;

use crate::system::Ours;

/// The device the engine gets.
static DEVICE: AtomicUsize = AtomicUsize::new(0);
pub(super) fn device_is(address: usize) {
    DEVICE.store(address, Release);
}

pub(crate) fn imports() -> Vec<Ours> {
    const DIRECT3D: &str = "d3d12_xs.dll";
    const RAYS: &str = "XboxBvhBuilder.dll";
    const SIZES: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@QEAAXPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS@@\
                         PEBUD3D12XBOX_XDXR_STREAM_DESC@@PEAUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO@@@Z";
    vec![
        (DIRECT3D, "D3D12XboxCreateDevice", device as *const () as usize),
        (DIRECT3D, "D3D12SerializeVersionedRootSignature", signature as *const () as usize),
        (RAYS, "??0XboxBvhBuilder@@QEAA@PEAUID3D12Device11@@_N@Z", builder as *const () as usize),
        (RAYS, "??1XboxBvhBuilder@@QEAA@XZ", nothing as *const () as usize),
        (RAYS, SIZES, super::hooks::rays::sizes as *const () as usize),
        (RAYS, "?Set64BitMortonCodes@XboxBvhBuilder@@QEAAX_N@Z", nothing as *const () as usize),
    ]
}

extern "system" fn device(_card: usize, _wishes: *const c_void, _kind: *const c_void, out: *mut usize) -> HRESULT {
    let device = DEVICE.load(Acquire);
    assert!(device != 0 && !out.is_null(), "the engine asks for a device before there is one");
    // SAFETY: the engine's place for it.
    unsafe { out.write(device) };
    S_OK
}

// ---- A root signature written down -------------------------------------------------------------------------------------------------------

/// What the engine writes a root signature down as and hands back to the device, which never reads it (its pipelines have signatures of ours): the
/// methods of a blob, and one word.
#[repr(C)]
struct Blob {
    methods: &'static Methods,
}

#[repr(C)]
struct Methods([*const (); 5]);
// SAFETY: addresses of functions.
unsafe impl Sync for Methods {}

static METHODS: Methods = Methods([other as *const (), count as *const (), count as *const (), word as *const (), bytes as *const ()]);
static BLOB: Blob = Blob { methods: &METHODS };
static WORD: u32 = u32::from_le_bytes(*b"none");

extern "system" fn other(_: usize, _: usize, _: usize) -> HRESULT {
    E_NOINTERFACE
}
/// (It is there for good, however often somebody takes it or lets go.)
extern "system" fn count(_: usize) -> u32 {
    1
}
extern "system" fn word(_: usize) -> *const u32 {
    &WORD
}
extern "system" fn bytes(_: usize) -> usize {
    size_of_val(&WORD)
}

extern "system" fn signature(_described: *const c_void, out: *mut *const Blob, why: *mut *const Blob) -> HRESULT {
    // SAFETY: the engine's places for the two, or nothing.
    unsafe {
        if let Some(out) = out.as_mut() {
            *out = &BLOB;
        }
        if let Some(why) = why.as_mut() {
            *why = std::ptr::null();
        }
    }
    S_OK
}

// ---- Structures for rays -----------------------------------------------------------------------------------------------------------------

/// (What begins an object gives it back.)
extern "system" fn builder(this: usize, _device: usize, _wish: bool) -> usize {
    this
}
extern "system" fn nothing(_: usize, _: usize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_is_a_blob_with_a_word() {
        let (mut out, mut why) = (std::ptr::null(), std::ptr::dangling());
        assert_eq!(signature(std::ptr::null(), &mut out, &mut why), S_OK);
        assert!(why.is_null());
        // SAFETY: as the engine takes it: the methods for its place and its size.
        unsafe {
            let methods = &(*out).methods.0;
            let word: extern "system" fn(usize) -> *const u32 = std::mem::transmute(methods[3]);
            let bytes: extern "system" fn(usize) -> usize = std::mem::transmute(methods[4]);
            assert_eq!((*word(out as usize), bytes(out as usize)), (WORD, 4));
        }
        assert_eq!(builder(0x1230, 1, true), 0x1230);
    }

    #[test]
    fn the_device_is_the_one_told() {
        device_is(0x4560);
        let mut out = 0;
        assert_eq!(device(0, std::ptr::null(), std::ptr::null(), &mut out), S_OK);
        assert_eq!(out, 0x4560);
    }
}
