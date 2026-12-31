// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What everybody who calls Direct3D needs here.

/// An error of Windows' with what was tried.
pub(crate) fn err(what: &str) -> impl FnOnce(windows::core::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// The device of the tests, and the few things they all make.
#[cfg(test)]
pub(crate) mod tests {
    use std::mem::ManuallyDrop;

    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::Interface;

    use super::err;

    fn debugged() -> bool {
        std::env::var_os("HUSTLER_D3D_DEBUG").is_some()
    }

    /// A device (the process has one for all tests); `None` on a PC without. With `HUSTLER_D3D_DEBUG=1` the debug layer watches it ([`complaints`]):
    /// run the tests on one thread then, or one hears what another did.
    pub(crate) fn device() -> Option<ID3D12Device> {
        static DEBUG: std::sync::Once = std::sync::Once::new();
        DEBUG.call_once(|| {
            if debugged() {
                let mut d: Option<ID3D12Debug> = None;
                // SAFETY: before any device of the process.
                unsafe {
                    D3D12GetDebugInterface(&mut d).expect("the debug layer (the Graphics Tools feature of Windows)");
                    d.expect("the debug layer").EnableDebugLayer();
                }
            }
        });
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a plain creation preferring the discrete GPU (so mesh/RT tests run on RTX 4050, not iGPU).
        unsafe {
            use windows::Win32::Graphics::Dxgi::*;
            let adapter: Option<windows::core::IUnknown> = CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0))
                .ok()
                .and_then(|f| f.EnumAdapterByGpuPreference::<IDXGIAdapter1>(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE).ok())
                .and_then(|a| a.cast().ok());
            D3D12CreateDevice(adapter.as_ref(), D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
        }
        device
    }

    /// What the debug layer has said against the use of `device` since the last call: its warnings, errors and worse.
    pub(crate) fn complaints(device: &ID3D12Device) -> Vec<String> {
        let Ok(q) = device.cast::<ID3D12InfoQueue>() else { return Vec::new() };
        let mut all = Vec::new();
        // SAFETY: plain queries; a message is read into memory of the size it asks for.
        unsafe {
            for i in 0..q.GetNumStoredMessages() {
                let mut len = 0usize;
                let _ = q.GetMessage(i, None, &mut len);
                let mut memory = vec![0u64; len.div_ceil(8)];
                let m = memory.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if q.GetMessage(i, Some(m), &mut len).is_ok() && (*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                    let text = std::slice::from_raw_parts((*m).pDescription, (*m).DescriptionByteLength.saturating_sub(1));
                    all.push(String::from_utf8_lossy(text).into_owned());
                }
            }
            q.ClearStoredMessages();
        }
        all
    }

    pub(crate) fn buffer(
        device: &ID3D12Device,
        heap: D3D12_HEAP_TYPE,
        size: u64,
        flags: D3D12_RESOURCE_FLAGS,
        state: D3D12_RESOURCE_STATES,
    ) -> Result<ID3D12Resource, String> {
        let heap = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        };
        let mut out: Option<ID3D12Resource> = None;
        // SAFETY: a plain creation.
        unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out) }.map_err(err("a buffer"))?;
        out.ok_or_else(|| "a buffer: none made".to_owned())
    }

    pub(crate) fn mapped(resource: &ID3D12Resource) -> Result<usize, String> {
        let mut at = std::ptr::null_mut();
        // SAFETY: a buffer the processor sees, mapped for its life.
        unsafe { resource.Map(0, None, Some(&mut at)) }.map_err(err("a mapping"))?;
        if at.is_null() { Err("a mapping: null".into()) } else { Ok(at as usize) }
    }

    pub(crate) fn transition(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: a borrowed pointer, which the barrier never gives back.
                    pResource: unsafe { std::mem::transmute_copy(resource) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    #[test]
    fn the_debug_layer_says_what_is_wrong_when_it_is_asked_for() {
        let Some(device) = device() else { return };
        if !debugged() {
            return;
        }
        complaints(&device);
        // (A buffer cannot be of a format.)
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut out: Option<ID3D12Resource> = None;
        // SAFETY: a creation that is refused.
        let made = unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut out) };
        assert!(made.is_err() && !complaints(&device).is_empty());
        assert!(complaints(&device).is_empty());
    }
}
