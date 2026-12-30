//! `LARP_HOLDS=1` (a diagnostic, off by default): who held the host while a
//! frame was late. NVIDIA's driver guards much of its work with one lock: a
//! call that keeps it for 40 ms holds up every thread that records, and what
//! those threads wait in says nothing of who keeps it. So every call into the
//! host's device, queues, allocators and memory objects is timed, whoever
//! makes it (the layer, DLSS, Streamline), and so are the layer's own changes
//! of the title's memory mappings. The long ones are kept for a while with
//! where they were made from, and a late frame ([`around`]) writes out those
//! that ran beside it.
//!
//! The methods are replaced in the host's own method tables (as
//! `crate::passes` does for the lists'), each by a function that takes the
//! time and calls the original with the arguments it was given.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

/// A call this long is kept.
const LONG: Duration = Duration::from_millis(6);
/// So many are kept, the oldest given up first.
const KEPT: usize = 512;
/// A late frame names the calls that ended this long before it began, and
/// later: what held the last frame's lists up shows in the next present.
const BEFORE: Duration = Duration::from_millis(40);
/// Calls a late frame writes out, the longest first.
const SAID: usize = 14;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_HOLDS").is_some_and(|v| v == "1"))
}

struct Held {
    what: &'static str,
    began: Instant,
    took: Duration,
    thread: u32,
    from: std::backtrace::Backtrace,
}

static HELD: Mutex<VecDeque<Arc<Held>>> = Mutex::new(VecDeque::new());

#[cold]
#[inline(never)]
fn keep(what: &'static str, began: Instant, took: Duration) {
    // SAFETY: a plain query.
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    // (Taken as addresses here; named when a late frame writes it out.)
    let from = std::backtrace::Backtrace::force_capture();
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if held.len() >= KEPT {
        held.pop_front();
    }
    held.push_back(Arc::new(Held { what, began, took, thread, from }));
}

/// `f`, kept as `what` if it took long. `f` alone without the switch.
#[inline]
pub(crate) fn span<T>(f: impl FnOnce() -> T, what: impl FnOnce(&T) -> &'static str) -> T {
    if !on() {
        return f();
    }
    let began = Instant::now();
    let r = f();
    let took = began.elapsed();
    if took >= LONG {
        keep(what(&r), began, took);
    }
    r
}

/// Two spans of time, each from its begin: whether they share a moment.
fn beside(began: Instant, took: Duration, from: Instant, to: Instant) -> bool {
    began <= to && began + took >= from
}

/// A frame was presented at `now`, `late` after the one before it: the long
/// calls that ran beside it are written out, from a thread of their own (the
/// names of where they came from are looked up there).
pub(crate) fn around(now: Instant, late: Duration) {
    if !on() {
        return;
    }
    let from = now.checked_sub(late + BEFORE).unwrap_or(now);
    let mut found: Vec<Arc<Held>> = {
        let held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        held.iter().filter(|h| beside(h.began, h.took, from, now)).cloned().collect()
    };
    let all = found.len();
    found.sort_by_key(|h| std::cmp::Reverse(h.took));
    found.truncate(SAID);
    let _ = std::thread::Builder::new().name("larp-holds".into()).spawn(move || {
        tracing::info!(late_ms = late.as_millis() as u64, all, "holds: long host calls beside this late frame, the longest first");
        for h in found {
            let before = now.saturating_duration_since(h.began);
            tracing::info!(
                "holds: {} {:.1} ms, begun {:.1} ms before the late present, thread {}: {}",
                h.what,
                h.took.as_secs_f64() * 1e3,
                before.as_secs_f64() * 1e3,
                h.thread,
                names(&h.from.to_string())
            );
        }
    });
}

/// The functions of a written-out backtrace, innermost first, without this
/// module's and the runtime's own.
fn names(trace: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in trace.lines() {
        let Some((n, name)) = line.trim_start().split_once(": ") else { continue };
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let name = name.trim();
        if name.contains("backtrace") || name.contains("larp_gpu::holds") || name.contains("core::ops::function") {
            continue;
        }
        out.push(name);
        if out.len() == 10 {
            break;
        }
    }
    if out.is_empty() { "no names".into() } else { out.join(" < ") }
}

/// A host method as these functions call it: none takes more arguments than
/// this, and none a number in a floating-point register. What is passed on
/// beyond a method's own arguments it does not read.
type Call = unsafe extern "system" fn(
    usize, usize, usize, usize, usize, usize, usize, usize, usize, usize, usize, usize,
) -> usize;

const PLACES: usize = 48;
static ORIGINAL: [AtomicUsize; PLACES] = [const { AtomicUsize::new(0) }; PLACES];
static NAME: [OnceLock<&'static str>; PLACES] = [const { OnceLock::new() }; PLACES];

/// The function in place of the method of place `I`.
///
/// # Safety
/// Called by the host's callers as the method it stands for.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn timed<const I: usize>(
    a: usize, b: usize, c: usize, d: usize, e: usize, f: usize, g: usize, h: usize, i: usize, j: usize, k: usize, l: usize,
) -> usize {
    // SAFETY: the place was filled with the method's own address before this
    // function took its place in the table ([`replace`]).
    let original: Call = unsafe { std::mem::transmute(ORIGINAL[I].load(Ordering::Acquire)) };
    let began = Instant::now();
    // SAFETY: the arguments the caller gave the method.
    let r = unsafe { original(a, b, c, d, e, f, g, h, i, j, k, l) };
    let took = began.elapsed();
    if took >= LONG {
        keep(NAME[I].get().copied().unwrap_or("a host call"), began, took);
    }
    r
}

macro_rules! places {
    ($($i:literal)*) => { [$(timed::<$i> as Call),*] };
}
static TIMED: [Call; PLACES] = places!(
    0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40 41 42 43 44
    45 46 47
);

/// The table entry at `at` now leads to the next of [`TIMED`]. An entry that
/// already does (two interfaces share a table) is left.
fn replace(at: usize, what: &'static str) {
    static TAKEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
    if taken.contains(&at) || taken.len() >= PLACES {
        return;
    }
    let i = taken.len();
    // SAFETY: `at` is an entry of a live object's method table; it is made
    // writable and replaced in one aligned store.
    unsafe {
        let entry = AtomicUsize::from_ptr(at as *mut usize);
        ORIGINAL[i].store(entry.load(Ordering::Acquire), Ordering::Release);
        let _ = NAME[i].set(what);
        let mut old = 0;
        if VirtualProtect(at as *const c_void, size_of::<usize>(), PAGE_READWRITE, &mut old) == 0 {
            return;
        }
        entry.store(TIMED[i] as usize, Ordering::Release);
        VirtualProtect(at as *const c_void, size_of::<usize>(), old, &mut old);
    }
    taken.push(at);
}

/// The address of an interface's method table.
fn table<T: Interface>(object: &T) -> usize {
    // SAFETY: an interface pointer points at its method table's address.
    unsafe { *(object.as_raw() as *const usize) }
}

/// `IUnknown`'s third method.
const RELEASE: usize = 2 * size_of::<usize>();

macro_rules! methods {
    ($object:expr, $table:ident: $($method:ident)*) => {
        $(replace(table($object) + offset_of!($table, $method), stringify!($method));)*
    };
}

/// With the switch: times the host's calls from here on.
pub(crate) fn watch(device: &ID3D12Device, queues: &[&ID3D12CommandQueue]) {
    if !on() {
        return;
    }
    methods!(device, ID3D12Device_Vtbl: CreateCommandQueue CreateCommandAllocator CreateGraphicsPipelineState
        CreateComputePipelineState CreateCommandList CreateDescriptorHeap CreateRootSignature CreateCommittedResource CreateHeap
        CreatePlacedResource CreateReservedResource MakeResident Evict CreateFence CreateQueryHeap);
    if let Ok(d) = device.cast::<ID3D12Device2>() {
        methods!(&d, ID3D12Device2_Vtbl: CreatePipelineState);
    }
    if let Ok(d) = device.cast::<ID3D12Device3>() {
        methods!(&d, ID3D12Device3_Vtbl: EnqueueMakeResident);
    }
    if let Ok(d) = device.cast::<ID3D12Device4>() {
        methods!(&d, ID3D12Device4_Vtbl: CreateCommandList1 CreateCommittedResource1 CreateHeap1 CreateReservedResource1);
    }
    if let Ok(d) = device.cast::<ID3D12Device5>() {
        methods!(&d, ID3D12Device5_Vtbl: CreateStateObject);
    }
    if let Ok(d) = device.cast::<ID3D12Device8>() {
        methods!(&d, ID3D12Device8_Vtbl: CreateCommittedResource2 CreatePlacedResource1);
    }
    if let Ok(d) = device.cast::<ID3D12Device10>() {
        methods!(&d, ID3D12Device10_Vtbl: CreateCommittedResource3 CreatePlacedResource2 CreateReservedResource2);
    }
    for queue in queues {
        methods!(*queue, ID3D12CommandQueue_Vtbl: ExecuteCommandLists Signal Wait UpdateTileMappings CopyTileMappings);
    }
    // One object of each kind the layer makes and frees while it runs, for
    // their tables (every object of a kind shares one).
    // SAFETY: plain creations with valid descriptions; each is dropped here.
    unsafe {
        if let Ok(allocator) = device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT) {
            methods!(&allocator, ID3D12CommandAllocator_Vtbl: Reset);
            replace(table(&allocator) + RELEASE, "release of a command allocator");
            if let Ok(list) =
                device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
            {
                let _ = list.Close();
                replace(table(&list) + offset_of!(ID3D12GraphicsCommandList_Vtbl, Close), "Close of a list");
                replace(table(&list) + offset_of!(ID3D12GraphicsCommandList_Vtbl, Reset), "Reset of a list");
                replace(table(&list) + RELEASE, "release of a list");
            }
        }
        let mut heap: Option<ID3D12Heap> = None;
        let description = D3D12_HEAP_DESC {
            SizeInBytes: 65536,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        if device.CreateHeap(&description, &mut heap).is_ok()
            && let Some(heap) = heap
        {
            replace(table(&heap) + RELEASE, "release of a heap");
            let buffer = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 65536,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            if device.CreatePlacedResource(&heap, 0, &buffer, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut made).is_ok()
                && let Some(made) = made
            {
                replace(table(&made) + offset_of!(ID3D12Resource_Vtbl, Map), "Map of a resource");
                replace(table(&made) + offset_of!(ID3D12Resource_Vtbl, Unmap), "Unmap of a resource");
                replace(table(&made) + RELEASE, "release of a resource");
            }
        }
    }
    tracing::info!("holds: the host's calls are timed (LARP_HOLDS=1)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_beside_a_late_frame_is_found_and_others_are_not() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let (from, to) = (t + ms(100), t + ms(170));
        assert!(beside(t + ms(120), ms(30), from, to));
        assert!(beside(t + ms(60), ms(45), from, to), "ended inside");
        assert!(beside(t + ms(165), ms(400), from, to), "began inside");
        assert!(beside(t + ms(50), ms(500), from, to), "around all of it");
        assert!(!beside(t + ms(60), ms(30), from, to));
        assert!(!beside(t + ms(171), ms(30), from, to));
    }

    #[test]
    fn a_written_backtrace_gives_its_functions_alone() {
        let trace = "   0: std::backtrace::Backtrace::force_capture\n             at C:\\x.rs:12\n   1: larp_gpu::holds::keep\n   \
                     2: larp_gpu::heaps::Heaps::take\n             at WORK\\ref\\heaps.rs:591:9\n   3: larp_gpu::host::Host::buffer\n";
        assert_eq!(names(trace), "larp_gpu::heaps::Heaps::take < larp_gpu::host::Host::buffer");
        assert_eq!(names("disabled backtrace"), "no names");
    }

    #[test]
    fn a_replaced_method_passes_every_argument_on_and_gives_the_answer_back() {
        unsafe extern "system" fn sum(
            a: usize, b: usize, c: usize, d: usize, e: usize, f: usize, g: usize, h: usize, i: usize, j: usize, k: usize, l: usize,
        ) -> usize {
            [a, b, c, d, e, f, g, h, i, j, k, l].iter().enumerate().map(|(n, v)| (n + 1) * v).sum()
        }
        let entries: &'static [usize; 2] = Box::leak(Box::new([sum as *const () as usize, 0]));
        let at = entries.as_ptr() as usize;
        replace(at, "a test's method");
        // SAFETY: the entry is a function of type [`Call`], replaced or not.
        let (now, again) = unsafe {
            let now = AtomicUsize::from_ptr(at as *mut usize).load(Ordering::Acquire);
            replace(at, "a test's method");
            (now, AtomicUsize::from_ptr(at as *mut usize).load(Ordering::Acquire))
        };
        assert_ne!(now, sum as *const () as usize);
        assert_eq!(now, again, "an entry is replaced once");
        // SAFETY: as above.
        let call: Call = unsafe { std::mem::transmute(now) };
        // SAFETY: plain numbers.
        assert_eq!(unsafe { call(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12) }, (1..=12usize).map(|n| n * n).sum());
    }
}
