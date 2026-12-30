//! The device as the engine uses it: by the places in its table, with the sizes, records and objects that the engine's own code goes on with.
use std::alloc::Layout;
use std::ffi::c_void;
use std::sync::Mutex;

use windows::Win32::Graphics::Dxgi::IDXGIDevice1;
use windows::core::{GUID, Interface};

use super::*;
use crate::render::created;
use crate::render::device::{Device, Parts, described};
use crate::render::met::Met;
use crate::render::objects::{NOT_THERE, Objects};
use crate::render::objects::tests::call;
use crate::render::pace::Pace;
use crate::render::screen::{Asked, Screen};
use crate::render::submit::Submission;
use crate::render::targets::{self, Targets};
use crate::render::views::Writer;

const REFUSED: i32 = 0x8007_0057_u32 as i32;

/// Memory the title's allocator gave and does not have back: its address, bytes and kind.
static TAKEN: Mutex<Vec<(u64, usize, u64)>> = Mutex::new(Vec::new());

fn large(bytes: usize) -> Layout {
    Layout::from_size_align(bytes, 64 << 10).unwrap()
}
extern "system" fn take(bytes: usize, kind: u64) -> *mut c_void {
    // SAFETY: some bytes.
    let at = unsafe { std::alloc::alloc(large(bytes)) };
    TAKEN.lock().unwrap().push((at as u64, bytes, kind));
    at.cast()
}
extern "system" fn give(at: *mut c_void, kind: u64) {
    let mut taken = TAKEN.lock().unwrap();
    let which = taken.iter().position(|t| t.0 == at as u64).expect("what was taken");
    let (_, bytes, was) = taken.swap_remove(which);
    assert_eq!(kind, was);
    // SAFETY: as it was taken.
    unsafe { std::alloc::dealloc(at.cast(), large(bytes)) };
}

/// A device for a desk, whose queues are not the desk's.
pub(super) fn made(d: &Desk, lists: Arc<Submission>, screen: Arc<Screen>, base: usize) -> Box<Device> {
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    Device::new(Parts {
        objects: Objects::new(lists, screen, base),
        writer: Writer::new(d.r.views.clone(), d.r.engine.views),
        files: d.r.views.files.clone(),
        hears: d.r.views.clone(),
        met: Arc::new(Met::new(Arc::new(pack("of the device", &[(7, 3, 0, Vec::new(), Vec::new())])))),
        memory: (take, give),
        pace: Pace::new(|| None, |_| FRAMES.fetch_add(1, Relaxed) + 1),
    })
}

fn device(d: &Desk) -> Box<Device> {
    let lists = Arc::new(Submission::new(&d.gpu.device, d.gpu.queue.clone(), d.r.space.mapper().clone()).unwrap());
    let screen = Arc::new(Screen::new(&d.gpu.device, d.gpu.queue.clone(), d.r.textures.clone(), Box::new(Asked), |_| None, |_| Vec::new()).unwrap());
    made(d, lists, screen, 0)
}

/// The method at `place` of an object that gives back a structure: the place for that comes first.
macro_rules! method {
    ($object:expr, $place:literal, $t:ty) => {
        // SAFETY: an object of ours, whose method has these arguments.
        unsafe { std::mem::transmute::<usize, $t>(get::<usize>(get::<usize>($object) + $place)) }
    };
}

/// What one of its methods hands out, and what it says to it.
macro_rules! asked {
    ($object:expr, $place:literal $(, $arg:expr => $t:ty)*) => {{
        let mut out = 0x5555usize;
        let said = call!($object, $place $(, $arg => $t)*, &raw mut out => *mut usize) as i32;
        (said, out)
    }};
}

const BYTES: [u32; 14] = [1, 0, 0, 0, 1000, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];

fn picture(flags: u32) -> [u32; 14] {
    [3, 0, 0, 0, 64, 0, 64, 1 | 1 << 16, 28, 1, 0, 0, flags, 0]
}

#[test]
fn the_engine_hears_what_it_asks_the_device() {
    let Some(d) = Desk::new("asked", &[], &[]) else { return };
    let its = device(&d);
    let device = its.address();
    // Its other sides: itself, and by way of one the screen.
    assert_eq!(asked!(device, 0x0, &ID3D12Device::IID => *const GUID), (0, device));
    assert_eq!((call!(device, 0x10) as u32, call!(device, 0x38) as u32), (1, 1));
    let (said, side) = asked!(device, 0x0, &IDXGIDevice1::IID => *const GUID);
    let (found, card) = asked!(side, 0x38);
    let (shown, screen) = asked!(card, 0x38, 0 => u32);
    assert_eq!((said, found, shown), (0, 0, 0));
    assert_eq!(asked!(card, 0x38, 1 => u32).0 as u32, 0x887A_0002, "there is one");
    let (mut count, mut modes) = (0u32, [0u32; 8]);
    let none = std::ptr::null_mut::<[u32; 8]>();
    assert_eq!((call!(screen, 0xa8, 28 => u32, 0 => u32, &raw mut count => *mut u32, none => *mut [u32; 8]), count), (0, 1));
    assert_eq!(call!(screen, 0xa8, 28 => u32, 0 => u32, &raw mut count => *mut u32, &raw mut modes => *mut [u32; 8]), 0);
    assert_eq!(modes[..3], [3840, 2160, 60]);
    for o in [side, card, screen] {
        call!(o, 0x10);
    }
    assert_eq!(asked!(device, 0x0, &GUID::from_u128(5) => *const GUID), (0x8000_4002_u32 as i32, 0));

    // What it can do.
    let asks = |which: u32, words: &mut [u32]| call!(device, 0x68, which => u32, words.as_mut_ptr() => *mut u32, size_of_val(words) as u32 => u32) as i32;
    let mut options = [0u32; 16];
    assert_eq!((asks(0, &mut options), options[2], options[4], options[9]), (0, 2, 3, 40));
    assert_eq!(asks(0, &mut options[..15]), REFUSED);
    let mut memory = [0u32; 4];
    assert_eq!((asks(1, &mut memory), memory), (0, [0, 0, 1, 1]));
    let known = [0xb000u32, 0xc200, 0xc300];
    let mut levels = [3u32, 0, known.as_ptr() as usize as u32, (known.as_ptr() as usize >> 32) as u32, 0, 0];
    assert_eq!((asks(2, &mut levels), levels[4]), (0, 0xc200));
    let mut samples = [28u32, 4, 0, 0];
    assert_eq!((asks(4, &mut samples), samples[3]), (0, 1));
    assert_eq!(asks(77, &mut samples), NOT_THERE);
    let mut heap = [0u32; 5];
    method!(device, 0xd0, extern "system" fn(*mut [u32; 5], usize, u32, u32) -> usize)(&mut heap, device, 0, 1);
    assert_eq!(heap, [4, 1, 1, 1, 1]);
    assert_eq!([0, 1, 2, 3, 4].map(|kind| call!(device, 0x78, kind => u32) as u32), [32, 16, 128, 128, 0]);

    // How large things are, alone and in a row.
    let mut size = [0u64; 2];
    let row = [BYTES, picture(0)];
    method!(device, 0xc8, extern "system" fn(*mut [u64; 2], usize, u32, u32, *const [u32; 14]) -> usize)(&mut size, device, 0, 2, row.as_ptr());
    assert_eq!(size, [(64 << 10) + (16 << 10), 64 << 10]);
    let longer = row.map(|r| std::array::from_fn::<u32, 18, _>(|i| r.get(i).copied().unwrap_or(9)));
    let mut each = [[0u64; 3]; 2];
    let sizes_of_each = method!(device, 0x360, extern "system" fn(*mut [u64; 2], usize, u32, u32, *const [u32; 18], *mut [u64; 3]) -> usize);
    sizes_of_each(&mut size, device, 0, 2, longer.as_ptr(), each.as_mut_ptr());
    assert_eq!((size[0], each), (80 << 10, [[0, 64 << 10, 64 << 10], [64 << 10, 4 << 10, 16 << 10]]));

    // Frames: the engine only looks whether one begins and goes on; for the screen it waits.
    assert_eq!(call!(device, 0x270, 0 => usize, 2000 => u32, 1 => u32, 0 => u32) as i32, 0);
    let mut frames = [0u64; 2];
    for frame in &mut frames {
        let said = call!(device, 0x280, 0 => u32, 0 => u32, 0 => usize, 2 => u32, frame => *mut u64) as i32;
        assert!(matches!(said, 0 | 1), "{said}");
    }
    assert_eq!((frames[0] > 0, frames[1]), (true, frames[0] + 1));
    let began = std::time::Instant::now();
    for _ in 0..3 {
        assert_eq!(call!(device, 0x280, 2 => u32, u32::MAX => u32, 0 => usize, 0 => u32, std::ptr::null_mut() => *mut u64) as i32, 0);
    }
    assert!(began.elapsed() >= Duration::from_micros(4000), "{:?}", began.elapsed());
    let mut kept = 7u32;
    assert_eq!((call!(device, 0x288, 0 => u64, 0 => u32, &raw mut kept => *mut u32, 0 => usize) as i32, kept), (0, 0));

    // What it does not have is answered, not jumped into.
    assert_eq!(call!(device, 0x188, 0 => usize) as i32, NOT_THERE);
    d.quiet();
}

#[test]
fn the_engines_memory_and_the_records_of_it_are_the_ones_we_draw_with() {
    let Some(mut d) = Desk::new("memory", &[], &[]) else { return };
    let its = device(&d);
    let device = its.address();
    let taken = || TAKEN.lock().unwrap().iter().map(|t| (t.0, t.1)).collect::<Vec<_>>();

    // A buffer with memory of its own, for the processor.
    let upload = [2u32, 0, 0, 1, 1];
    let (said, buffer) = asked!(device, 0xd8, &upload => *const [u32; 5], 0 => u32, &BYTES => *const [u32; 14], 0 => u32, 0 => usize, 0 => usize);
    let at = call!(buffer, 0x58);
    assert_eq!((said, taken()), (0, vec![(at, 64 << 10)]));
    assert_eq!(resources::what(buffer), Some(What::Buffer { address: at, bytes: 1000 }));
    // The same for a texture through the newer method; then one that nobody knows the size of.
    let card = [1u32, 0, 0, 1, 1];
    let (said, own) = asked!(device, 0x3f8, &card => *const [u32; 5], 0 => u32, &picture(0) => *const [u32; 14], 0 => u32, 0 => usize, 0 => usize, 0 => u32, 0 => usize, 0 => usize);
    assert_eq!((said, taken().len(), taken()[1].1), (0, 2, 16 << 10));
    let mut nobodys = picture(0);
    nobodys[8] = 200;
    assert_eq!(asked!(device, 0xd8, &card => *const [u32; 5], 0 => u32, &nobodys => *const [u32; 14], 0 => u32, 0 => usize, 0 => usize).0, REFUSED);
    assert_eq!((call!(own, 0x10) as u32, call!(buffer, 0x10) as u32, taken().len()), (0, 0, 0), "it goes back with them");

    // A texture to draw into where the engine has memory already. A view that names it by the address finds it, and it goes with its object.
    let place = 0x8_0000_0000u64;
    let at_address = |address: u64, desc: &[u32; 14]| asked!(device, 0x428, address => u64, desc => *const [u32; 14], 0 => u32, 0 => usize, 0 => usize);
    let (said, target) = at_address(place, &picture(TARGET));
    assert_eq!((said, d.r.textures.target_at(place)), (0, Some(target)));
    assert_eq!(at_address(0, &picture(0)).0, REFUSED);
    // Its view as a target, by the engine's 128 bytes.
    let (record, view) = (d.m.take(128) as u64, d.m.take(0x28));
    put(view + 0x20, record);
    let words = [28u32, 4, 0, 0, 0, 0];
    call!(device, 0xa0, target => usize, &words => *const [u32; 6], record => u64);
    let mut ours = Targets::new(&d.gpu.device).unwrap();
    // SAFETY: a view as the engine has it.
    let tex = unsafe { ours.get(&d.r.textures, view, false) }.map(|(tex, _)| tex.id).unwrap();
    // SAFETY: as above.
    assert!(unsafe { ours.get(&d.r.textures, view, true) }.is_err(), "it is none for depth");
    // Its views for programs: one of all of it, one of its only level, and one for programs that write.
    let first = d.record(50) as u64;
    let level = [28u32, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0];
    call!(device, 0x90, target => usize, std::ptr::null() => *const [u32; 10], first => u64);
    call!(device, 0x90, target => usize, &level => *const [u32; 10], first + 32 => u64);
    for slot in [50, 51] {
        // SAFETY: a record just written.
        unsafe { d.r.views.record(slot, d.record(slot) as u64) };
        assert!(d.r.views.shown(slot).is_some(), "{slot}");
    }
    assert_eq!(d.r.textures.get(target).map(|t| t.id), Some(tex));

    // Bytes: constants, and a buffer in memory the renderer has.
    call!(device, 0x88, &(HIGH + 0x1100, 256u64) => *const (u64, u64), first + 64 => u64);
    // SAFETY: a record just written.
    assert_eq!(unsafe { Views::constants_at(first + 64) }, Some((HIGH + 0x1100, 256)));
    let mut many = BYTES;
    many[4] = 0x1000;
    let (said, bytes) = at_address(HIGH + 0x2000, &many);
    let raw = [39u32, 1, 0, 0, 16, 0, 64, 0, 1, 0];
    call!(device, 0x98, bytes => usize, 0 => usize, &raw => *const [u32; 10], first + 96 => u64);
    // A copy of records in the engine's own places is told as if it had been written there.
    call!(device, 0xc0, 2 => u32, first + 32 * 10 => u64, first + 64 => u64, 0 => u32);
    // SAFETY: the engine's own memory, of these tests.
    assert_eq!((said, unsafe { get::<[u64; 8]>(first as usize + 64) == get::<[u64; 8]>(first as usize + 320) }), (0, true));
    assert_eq!((d.r.views.va(60), d.r.views.va(61) != 0), (d.r.space.va(HIGH + 0x1100), true), "{}", d.r.views.line());
    // One of memory without an object, as streamed textures have it.
    let mut placed = [0u32; 16];
    placed[..10].copy_from_slice(&level);
    (placed[10], placed[11]) = (place as u32, (place >> 32) as u32);
    call!(device, 0x230, &picture(TARGET) => *const [u32; 14], &placed => *const [u32; 16], first + 128 => u64);
    // SAFETY: a record just written.
    unsafe { d.r.views.record(54, first + 128) };
    assert_eq!(d.r.views.shown(54), d.r.views.shown(51));

    // Samplers: 16 bytes each, in a heap of ours or where the engine wants them.
    let wanted = d.m.take(4 * 16);
    let (said, heaps) = [(0, 0), (wanted as u64, 64u64)].map(|(at, bytes)| asked!(device, 0x70, &([1u32, 4, 1, 0], at, bytes) => *const ([u32; 4], u64, u64), 0 => usize)).into();
    let (said, heaps) = ([said.0, heaps.0], [said.1, heaps.1]);
    let [ours_, theirs] = heaps.map(|h| call!(h, 0x48));
    assert_eq!((said, theirs, call!(heaps[1], 0x50)), ([0, 0], wanted as u64, wanted as u64));
    let mut sampler = [0u32; 27];
    (sampler[1], sampler[2], sampler[3], sampler[6], sampler[7], sampler[8], sampler[10]) = (1, 1, 2, 1, 1, 1, 16f32.to_bits());
    call!(device, 0x1e8, &sampler => *const [u32; 27], ours_ + 16 => u64);
    call!(device, 0xc0, 1 => u32, theirs + 48 => u64, ours_ + 16 => u64, 1 => u32);
    // SAFETY: the records' memory.
    let copied = unsafe { get::<[u32; 4]>(wanted + 48) };
    assert_eq!(copied[0], u32::from_le_bytes(*b"smPC"));
    let mut said = [0u32; 4];
    call!(heaps[0], 0x40, &raw mut said => *mut [u32; 4]);
    assert_eq!(said, [1, 4, 1, 0]);
    heaps.iter().for_each(|&h| assert_eq!(call!(h, 0x10) as u32, 0));

    // The engine lets go of the texture: nothing finds it any more, and its views show nothing that is gone.
    assert_eq!((call!(target, 0x10) as u32, call!(bytes, 0x10) as u32), (0, 0));
    assert!(d.r.textures.get(target).is_none() && d.r.textures.target_at(place).is_none());
    // SAFETY: a view of the engine's of something that is gone.
    assert!(unsafe { ours.get(&d.r.textures, view, false) }.is_err());
    // SAFETY: room for one of nothing.
    unsafe { targets::write(record, false, 0, None) };
    // SAFETY: as above.
    assert!(unsafe { ours.get(&d.r.textures, view, false) }.is_err());
    d.quiet();
}

#[test]
fn what_the_engine_creates_is_what_it_described() {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32_FLOAT;
    use windows::core::s;
    let Some(d) = Desk::new("created", &[], &[]) else { return };
    let its = device(&d);
    let device = its.address();
    // Pipelines: part by part, each behind its type, on eight bytes.
    let code: [&[u8]; 3] = [b"a program for vertices", b"one for pixels", b"and one for neither"];
    let mut stream: Vec<u64> = vec![0, 0x1234];
    for (kind, code) in [1u64, 2].into_iter().zip(code) {
        stream.extend([kind, code.as_ptr() as u64, code.len() as u64]);
    }
    stream.push(14 | 19 << 32);
    stream.extend([15 | 28 << 32, 24, 0, 0, 2 << 32]);
    let element = D3D12_INPUT_ELEMENT_DESC { SemanticName: s!("TEXCOORD"), SemanticIndex: 3, Format: DXGI_FORMAT_R32G32_FLOAT, InputSlot: 2, AlignedByteOffset: 12, ..Default::default() };
    stream.extend([12, &raw const element as u64, 1]);
    let (said, drawing) = asked!(device, 0x2b0, &(8 * stream.len(), stream.as_ptr()) => *const (usize, *const u64), 0 => usize);
    assert_eq!(said, 0);
    let p = created::pipeline(&described(drawing).unwrap()).unwrap();
    let g = p.graphics.as_ref().unwrap();
    assert_eq!((p.vertex, p.pixel, p.compute, p.mesh), (Some(created::hash(code[0])), Some(created::hash(code[1])), None, None));
    assert_eq!((g.topology, g.targets.NumRenderTargets, g.targets.RTFormats[1].0), (19, 2, 24));
    assert_eq!((g.inputs.len(), &g.inputs[0].name[..], g.inputs[0].index, g.inputs[0].slot, g.inputs[0].offset), (1, &b"TEXCOORD\0"[..], 3, 2, 12));
    // (The root signature, then the program.)
    let plain = [0x1234u64, code[2].as_ptr() as u64, code[2].len() as u64, 0, 0, 0, 0];
    let (said, computing) = asked!(device, 0x1f0, plain.as_ptr() => *const u64, 0 => u32, 0 => usize, 0 => usize);
    let p = created::pipeline(&described(computing).unwrap()).unwrap();
    assert_eq!((said, p.compute, p.graphics.is_none()), (0, Some(created::hash(code[2])), true));
    assert!(its.line().contains("2 pipelines created"), "{}", its.line());
    [drawing, computing].iter().for_each(|&p| assert_eq!(call!(p, 0x10) as u32, 0));
    assert_eq!(asked!(device, 0x1c8, 0 => usize, 0 => usize), (NOT_THERE, 0), "there are no ready-made ones");

    // What it submits its work with: as many queues as it has, lists over memory, a fence that begins where it says.
    let queues: Vec<(i32, usize)> = (0..5).map(|n| asked!(device, 0x40, &[if n == 0 { 0u32 } else { 2 }, 0, 0, 0] => *const [u32; 4], 0 => usize)).collect();
    assert!(queues.iter().all(|q| q.0 == 0 && q.1 != 0));
    assert_eq!(asked!(device, 0x180, &[3u32, 0, 0, 0] => *const [u32; 4], 0 => usize).0, NOT_THERE, "none for copies");
    let (said, memory) = asked!(device, 0x48, 0 => u32, 0 => usize);
    assert_eq!((said, asked!(device, 0x248, &[0u32; 4] => *const [u32; 4], 0 => usize, 0 => usize, 0 => usize).0), (0, REFUSED), "a list needs memory");
    let (said, list) = asked!(device, 0x248, &[0u32; 4] => *const [u32; 4], memory => usize, 0 => usize, 0 => usize);
    assert_eq!((said, call!(list, 0x48) as i32), (0, 0), "it is open");
    let (said, fence) = asked!(device, 0x120, 7 => u64, 1 => u32, 0 => usize);
    assert_eq!((said, call!(fence, 0x40)), (0, 7));
    // What it only keeps.
    let blob = [1u32; 4];
    let signature = asked!(device, 0x80, 1 => u32, blob.as_ptr() => *const u32, 16 => usize, 0 => usize);
    let others = [signature, asked!(device, 0x138, 0 => usize, 0 => usize), asked!(device, 0x148, 0 => usize, 0 => usize, 0 => usize)];
    assert!(others.iter().all(|o| o.0 == 0 && call!(o.1, 0x10) as u32 == 0));
    d.quiet();
}
