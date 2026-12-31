// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The card for the renderer's tests: a device, a direct queue, and buffers read and written through it.
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_1;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

pub(crate) struct Gpu {
    pub(crate) device: ID3D12Device,
    pub(crate) queue: ID3D12CommandQueue,
}

pub(crate) fn committed(device: &ID3D12Device, heap: D3D12_HEAP_TYPE, bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> ID3D12Resource {
    let mut r: Option<ID3D12Resource> = None;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let state = match heap {
        D3D12_HEAP_TYPE_READBACK => D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_HEAP_TYPE_UPLOAD => D3D12_RESOURCE_STATE_GENERIC_READ,
        _ => D3D12_RESOURCE_STATE_COMMON,
    };
    // SAFETY: a plain creation.
    unsafe { device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }
        .expect("a buffer");
    r.expect("a buffer")
}

impl Gpu {
    /// `None` without a card (the test passes by).
    pub(crate) fn get() -> Option<Gpu> {
        // SAFETY: plain creations.
        unsafe {
            if std::env::var("HUSTLER_D3D_DEBUG").is_ok_and(|v| v == "1") {
                let mut debug: Option<ID3D12Debug1> = None;
                if D3D12GetDebugInterface(&mut debug).is_ok()
                    && let Some(d) = debug
                {
                    d.EnableDebugLayer();
                }
            }
            let adapter: Option<windows::core::IUnknown> = CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0))
                .ok()
                .and_then(|f| f.EnumAdapterByGpuPreference::<IDXGIAdapter1>(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE).ok())
                .and_then(|a| a.cast().ok());
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(adapter.as_ref(), D3D_FEATURE_LEVEL_12_1, &mut device).ok()?;
            let device = device?;
            let queue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).ok()?;
            Some(Gpu { device, queue })
        }
    }

    /// Records with `f`, runs it and waits for it.
    pub(crate) fn run(&self, f: impl FnOnce(&ID3D12GraphicsCommandList7)) {
        // SAFETY: a list of our own, run to its end before its allocator goes.
        unsafe {
            let a: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("allocator");
            let l: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).expect("list");
            let l: ID3D12GraphicsCommandList7 = l.cast().expect("list 7");
            f(&l);
            l.Close().expect("the list closes");
            self.execute(&l);
        }
    }

    /// Runs a closed list and waits for it.
    pub(crate) fn execute(&self, l: &ID3D12GraphicsCommandList7) {
        // SAFETY: the caller's list; nothing goes before it has run.
        super::mapper::tests::before(&self.device, &self.queue);
        unsafe {
            self.queue.ExecuteCommandLists(&[Some(l.cast().expect("a list"))]);
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            self.queue.Signal(&fence, 1).expect("signal");
            fence.SetEventOnCompletion(1, Default::default()).expect("wait");
            self.device.GetDeviceRemovedReason().expect("the device is there");
        }
    }

    /// What the debug layer has said since the last call (warnings and errors), and why the device went if it did. Empty without the layer.
    pub(crate) fn complaints(&self) -> Vec<String> {
        let mut all = Vec::new();
        // SAFETY: plain queries of the info queue; a message is read into memory of the size it asks for, aligned for it.
        unsafe {
            if let Ok(q) = self.device.cast::<ID3D12InfoQueue>() {
                for i in 0..q.GetNumStoredMessages() {
                    let mut len = 0usize;
                    let _ = q.GetMessage(i, None, &mut len);
                    let mut memory = vec![0u64; len.div_ceil(8)];
                    let m = memory.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    if q.GetMessage(i, Some(m), &mut len).is_ok() && (*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                        let said = std::slice::from_raw_parts((*m).pDescription, (*m).DescriptionByteLength.saturating_sub(1));
                        all.push(String::from_utf8_lossy(said).chars().take(900).collect());
                    }
                }
                q.ClearStoredMessages();
            }
            if let Err(e) = self.device.GetDeviceRemovedReason() {
                all.push(format!("the device is gone: {e}"));
            }
        }
        all
    }

    pub(crate) fn read_buffer(&self, from: &ID3D12Resource, at: u64, len: u64) -> Vec<u8> {
        let to = committed(&self.device, D3D12_HEAP_TYPE_READBACK, len, D3D12_RESOURCE_FLAG_NONE);
        // SAFETY: a copy inside both buffers; read when it has run.
        unsafe {
            self.run(|l| l.CopyBufferRegion(&to, 0, from, at, len));
            let mut p = std::ptr::null_mut();
            to.Map(0, None, Some(&mut p)).expect("mapped");
            std::slice::from_raw_parts(p.cast::<u8>(), len as usize).to_vec()
        }
    }

    pub(crate) fn write_buffer(&self, to: &ID3D12Resource, at: u64, bytes: &[u8]) {
        let from = committed(&self.device, D3D12_HEAP_TYPE_UPLOAD, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        // SAFETY: as above.
        unsafe {
            let mut p = std::ptr::null_mut();
            from.Map(0, None, Some(&mut p)).expect("mapped");
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
            self.run(|l| l.CopyBufferRegion(to, at, &from, 0, bytes.len() as u64));
        }
    }

    /// Between the first level of a texture that is at home and a buffer with its rows, `pitch` bytes apart.
    fn copy_texture(&self, texture: &ID3D12Resource, buffer: &ID3D12Resource, format: u32, [width, height]: [u32; 2], pitch: usize, fill: bool) {
        // SAFETY: only lent to the copy, which has run when this returns.
        unsafe {
            let lent = |r: &ID3D12Resource| std::mem::transmute_copy(r);
            let texture = D3D12_TEXTURE_COPY_LOCATION {
                pResource: lent(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let footprint = D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT(format as i32), Width: width, Height: height, Depth: 1, RowPitch: pitch as u32 };
            let buffer = D3D12_TEXTURE_COPY_LOCATION {
                pResource: lent(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: footprint } },
            };
            let (to, from) = if fill { (&texture, &buffer) } else { (&buffer, &texture) };
            self.run(|l| l.CopyTextureRegion(to, 0, 0, 0, from, None));
        }
    }

    /// A texture's first level, row by row without gaps, of `texel` bytes a point.
    pub(crate) fn read_texture(&self, from: &ID3D12Resource, format: u32, size: [u32; 2], texel: usize) -> Vec<u8> {
        let (row, rows) = (size[0] as usize * texel, size[1] as usize);
        let pitch = row.next_multiple_of(256);
        let to = committed(&self.device, D3D12_HEAP_TYPE_READBACK, (pitch * rows) as u64, D3D12_RESOURCE_FLAG_NONE);
        self.copy_texture(from, &to, format, size, pitch, false);
        // SAFETY: as in `read_buffer`.
        unsafe {
            let mut p = std::ptr::null_mut();
            to.Map(0, None, Some(&mut p)).expect("mapped");
            (0..rows).flat_map(|y| std::slice::from_raw_parts(p.cast::<u8>().add(pitch * y), row).to_vec()).collect()
        }
    }

    /// The same the other way.
    pub(crate) fn write_texture(&self, to: &ID3D12Resource, format: u32, size: [u32; 2], bytes: &[u8]) {
        let rows = size[1] as usize;
        let row = bytes.len() / rows;
        let pitch = row.next_multiple_of(256);
        let from = committed(&self.device, D3D12_HEAP_TYPE_UPLOAD, (pitch * rows) as u64, D3D12_RESOURCE_FLAG_NONE);
        // SAFETY: as in `write_buffer`.
        unsafe {
            let mut p = std::ptr::null_mut();
            from.Map(0, None, Some(&mut p)).expect("mapped");
            (0..rows).for_each(|y| std::ptr::copy_nonoverlapping(bytes[y * row..].as_ptr(), p.cast::<u8>().add(pitch * y), row));
        }
        self.copy_texture(to, &from, format, size, pitch, true);
    }
}
