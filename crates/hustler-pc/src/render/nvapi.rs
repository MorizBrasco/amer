//! Memory of the card that the processor writes in place, where Windows has no heaps for it (before Windows 11 24H2): NVIDIA's driver makes them.
//!
//! The heap is asked for as ordinary memory the processor writes, with a hint of the driver's own (`NvAPI_D3D12_CreateHeap2`) that puts it on the
//! card. It is a hint, so a heap is made once and looked at: only if it lies on the card is this way taken. (`NvAPI_D3D12_QueryCpuVisibleVidmem`,
//! which is to say how much of it there is, answers "not supported" on an RTX 5060 Ti with driver 621.47 whose heaps are all right.)
use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{GUID, Interface, s, w};

const INITIALIZE: u32 = 0x0150_e828;
const CREATE_HEAP_2: u32 = 0x924b_e9d6;
/// `NV_HEAP_PARAMS_V1`: its version with its size, and the flag for memory of the card's that the processor sees.
const ON_THE_CARD: [u32; 2] = [0x0001_0008, 1];

type CreateHeap2 = unsafe extern "C" fn(*mut c_void, *const D3D12_HEAP_DESC, *const [u32; 2], *const GUID, *mut *mut c_void) -> i32;

/// The driver's function; `None` without NVIDIA's driver.
fn create() -> Option<CreateHeap2> {
    static CREATE: OnceLock<Option<CreateHeap2>> = OnceLock::new();
    // SAFETY: the driver's own library, and its functions with the types its header gives them.
    *CREATE.get_or_init(|| unsafe {
        let library = LoadLibraryExW(w!("nvapi64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let find: unsafe extern "C" fn(u32) -> *mut c_void = std::mem::transmute(GetProcAddress(library, s!("nvapi_QueryInterface"))?);
        let (start, create) = (find(INITIALIZE), find(CREATE_HEAP_2));
        if start.is_null() || create.is_null() {
            return None;
        }
        let start: unsafe extern "C" fn() -> i32 = std::mem::transmute(start);
        (start() == 0).then(|| std::mem::transmute::<*mut c_void, CreateHeap2>(create))
    })
}

/// A heap for buffers on the card that the processor writes in place.
pub(super) fn heap(device: &ID3D12Device, bytes: u64, flags: D3D12_HEAP_FLAGS) -> Result<ID3D12Heap, String> {
    let create = create().ok_or("NVIDIA's driver is not there")?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: bytes.next_multiple_of(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64),
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        },
        Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | flags,
    };
    let mut made = std::ptr::null_mut();
    // SAFETY: a live device, structures that live for the call; what comes back is a heap of ours.
    unsafe {
        let said = create(device.as_raw(), &desc, &ON_THE_CARD, &ID3D12Heap::IID, &mut made);
        if said != 0 || made.is_null() {
            return Err(format!("a heap on the card from NVIDIA's driver: it says {said}"));
        }
        Ok(ID3D12Heap::from_raw(made))
    }
}

/// Whether such a heap does lie on the card. (Without resizable BAR there is not room for this one.)
pub(super) fn works(device: &ID3D12Device) -> bool {
    const TRIAL: u64 = 512 << 20;
    if create().is_none() {
        return false;
    }
    // SAFETY: plain creations and questions.
    let used = || unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let adapter: IDXGIAdapter3 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).ok()?;
        let mut said = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut said).ok()?;
        Some(said.CurrentUsage)
    };
    let Some(before) = used() else { return false };
    let Ok(_heap) = heap(device, TRIAL, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED) else { return false };
    used().is_some_and(|now| now >= before + TRIAL / 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::{Gpu, committed};

    /// The driver's heap lies on the card: the card reads it as fast as its own memory, not at the speed of the bus, and has what the processor wrote.
    #[test]
    fn the_drivers_heap_is_read_at_the_cards_speed() {
        const SIZE: u64 = 256 << 20;
        let Some(gpu) = Gpu::get() else { return };
        if !works(&gpu.device) {
            println!("no such heaps here");
            return;
        }
        let place = |heap: &ID3D12Heap| {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: SIZE,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: a plain buffer over the heap.
            unsafe { gpu.device.CreatePlacedResource(heap, 0, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) }.expect("a buffer");
            made.expect("a buffer")
        };
        let ordinary = D3D12_HEAP_DESC {
            SizeInBytes: SIZE,
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut there: Option<ID3D12Heap> = None;
        // SAFETY: a plain creation.
        unsafe { gpu.device.CreateHeap(&ordinary, &mut there) }.expect("a heap");
        let heaps = [heap(&gpu.device, SIZE, D3D12_HEAP_FLAG_NONE).expect("a heap of the driver's"), there.expect("a heap")];
        let to = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, SIZE, D3D12_RESOURCE_FLAG_NONE);
        let speeds = heaps.each_ref().map(|heap| {
            let from = place(heap);
            let mut cpu = std::ptr::null_mut();
            // SAFETY: a buffer of ours, mapped, and written inside its end.
            unsafe {
                from.Map(0, None, Some(&mut cpu)).expect("its mapping");
                cpu.cast::<u8>().add(SIZE as usize - 4096).write_bytes(0xa5, 4096);
            }
            gpu.run(|l| unsafe { l.CopyBufferRegion(&to, 0, &from, 0, SIZE) });
            assert!(gpu.read_buffer(&to, SIZE - 4096, 4096).iter().all(|&b| b == 0xa5));
            const TIMES: u64 = 40;
            let began = std::time::Instant::now();
            // SAFETY: buffers that stay until the list has run.
            gpu.run(|l| (0..TIMES).for_each(|_| unsafe { l.CopyBufferRegion(&to, 0, &from, 0, SIZE) }));
            (TIMES * SIZE) as f64 / began.elapsed().as_secs_f64() / 1e9
        });
        println!("the card reads the driver's heap at {:.0} GB/s, ordinary memory at {:.0} GB/s", speeds[0], speeds[1]);
        assert!(speeds[0] > 2.0 * speeds[1], "{speeds:?}");
    }
}
