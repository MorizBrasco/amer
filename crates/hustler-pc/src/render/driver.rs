// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What the driver and Windows do about pipelines beside us (`docs/PC_RENDER.md`, "Pipelines before play").
//!
//! NVIDIA's driver and Windows each keep something of every pipeline, in files that belong to the path of the program ([`files`]).
//!
//! Windows' has the finished code of the card ([`Place`]). Nothing else has it: neither what the driver gives us to keep nor a library of Direct3D's. A pipeline
//! that is there takes the driver a thousandth of a second or two; one that is not up to 700, although we have kept what it gave us, and threads of its own
//! compile on behind for a quarter of a second ([`behind`]). So that file is as good as a part of the game, and stays.
//!
//! The driver's own is of no use to us: without it everything goes as fast. It opens it at the first pipeline it has to compile, and reads it whole. With
//! the one of all of the game's pipelines the game stood still for two seconds, and had 3.6 GB less memory from then on. So whoever has had them compiled
//! deletes it ([`forget`]), and what there is of it the driver has to open while the game starts, for a program nobody needs ([`wake`]).
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::io::Read;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Memory::{MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows::Win32::System::ProcessStatus::K32GetMappedFileNameW;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessAffinityMask, GetThreadTimes, OpenThread, SetThreadAffinityMask,
    THREAD_QUERY_INFORMATION, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION,
};
use windows::core::Interface;
use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, GlobalMemoryStatusEx, MEMORYSTATUSEX, RelationProcessorCore,
};

use crate::d3d::err;

const WAKE: &[u8] = include_bytes!("../../shaders/wake.dxil");
/// Where such files are, below the user's `AppData\Local`.
const FOLDERS: [&str; 5] = [r"NVIDIA\DXCache\", r"D3DSCache\", r"AMD\DxCache\", r"AMD\DxcCache\", r"Intel\ShaderCache\"];

/// Whether the driver keeps copies of its own is decided at every start; `0` and `1` decide it by hand.
const OWN: &str = "LARP_PC_RENDER_DRIVER_CACHE";

/// Whether this GPU/driver is an NVIDIA `616.x` driver (e.g., `32.0.16.1692` = `616.92`) known not to populate
/// Windows' `D3DSCache` with finished pipeline code.
///
/// Under Windows Developer Mode, disabling `IMPLICIT_DRIVER_MANAGED` on `616.x` forces 70-243 ms recompiles
/// on every launch and severe draw skipping. Drivers `>= 617.00` (e.g., `617.42`, `621.47`) and non-NVIDIA
/// adapters return `false` and rely on the empirical [`Place::too_small_for`] check.
fn nvidia_lacks_d3dscache(vendor: u32, driver: u64) -> bool {
    if vendor != super::driver_profile::NVIDIA || driver == 0 {
        return false;
    }
    let w2 = (driver >> 16) & 0xffff;
    let w3 = driver & 0xffff;
    w2 == 16 && w3 < 1700
}

fn decide_own_cache(
    asked: Option<u8>,
    vendor_driver: Option<(u32, u64)>,
    kept_pipelines: usize,
    prepare_ready: bool,
    mut says: impl FnMut(D3D12_SHADER_CACHE_CONTROL_FLAGS) -> bool,
    wake_ok: impl FnOnce() -> bool,
    place: impl FnOnce() -> Option<Place>,
) -> &'static str {
    if asked.is_some_and(|n| n > 0) {
        return "stays on, as asked";
    }
    if asked.is_none() && !prepare_ready {
        return "stays on: prewarm incomplete";
    }
    if asked.is_none() && vendor_driver.is_some_and(|(v, d)| nvidia_lacks_d3dscache(v, d)) {
        return "stays on: this NVIDIA driver uses its own cache";
    }
    if !says(D3D12_SHADER_CACHE_CONTROL_FLAG_DISABLE) {
        return "stays on";
    }
    // (Whether Windows has a file for it — and actually stored finished code in it — shows when something was compiled.)
    if asked.is_some() || !wake_ok() {
        return "is off";
    }
    match place() {
        Some(p) if !p.too_small_for(kept_pipelines) => "is off",
        Some(_) => {
            if says(D3D12_SHADER_CACHE_CONTROL_FLAG_ENABLE) {
                "stays on: Windows keeps too little for this driver"
            } else {
                "is off, and Windows keeps too little for this driver"
            }
        }
        None => {
            if says(D3D12_SHADER_CACHE_CONTROL_FLAG_ENABLE) {
                "stays on: Windows keeps nothing for this driver"
            } else {
                "is off, and Windows keeps nothing for this driver"
            }
        }
    }
}

/// Windows lets a program switch the driver's own copies off where the PC is set up for developers. They are of no use where Windows' file has the finished
/// code ([`Place`]), and stay where it has not. What came of it, for the log.
///
/// Drivers differ in that: 621.47 gives the finished code to Windows, 616.92 gives Windows nothing (yet Windows still maps a tiny empty `.dxcache` file).
/// With its own copies off as well, that one finished every pipeline of every start once more: 70-243 ms each, 3,000+ of them. With them on, 3 ms.
///
/// `IMPLICIT_D3D_CACHE_FOR_DRIVER` is never touched. It is Windows' file: with that switched off too nothing was ever finished on such a PC, though it was
/// written down as finished, and every pipeline took 60 ms on average from disk instead of two to four.
pub(super) fn its_own(device: &ID3D12Device, kept_pipelines: usize, prepare_ready: bool) -> &'static str {
    let says = |flag| {
        // SAFETY: a plain call.
        device.cast::<ID3D12Device9>().and_then(|d| unsafe { d.ShaderCacheControl(D3D12_SHADER_CACHE_KIND_FLAG_IMPLICIT_DRIVER_MANAGED, flag) }).is_ok()
    };
    let asked = std::env::var(OWN).ok().and_then(|v| v.trim().parse::<u8>().ok());
    decide_own_cache(asked, super::card::vendor_and_driver(), kept_pipelines, prepare_ready, says, || wake(device).is_ok(), || Place::among(&files()))
}

/// Whether Windows' `D3DSCache` holds finished pipeline code for `pipelines` compiled pipelines,
/// making it safe to delete the driver's duplicate cache files via [`forget`].
pub(super) fn windows_holds(names: &[String], pipelines: usize) -> bool {
    if super::card::vendor_and_driver().is_some_and(|(v, d)| nvidia_lacks_d3dscache(v, d)) {
        return false;
    }
    Place::among(names).is_some_and(|p| !p.too_small_for(pipelines))
}

/// Tells the driver that nothing it has found out about the programs while they ran is of use any more. By that it compiles some of them again, on two
/// threads of its own beside the game, and puts them into Windows' file: `LARP_PC_RENDER_LEARN=0` says it every second, to see what the learning is
/// worth and what it costs. (Not to do such a thing at all it can only be told where the PC is set up for developers.)
pub(super) fn learnt_nothing(device: &ID3D12Device) -> Result<(), String> {
    let device = device.cast::<ID3D12Device6>().map_err(err("a device that learns"))?;
    // SAFETY: a plain call; there is nothing to signal.
    unsafe { device.SetBackgroundProcessingMode(D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED, D3D12_MEASUREMENTS_ACTION_DISCARD_PREVIOUS, None, None) }
        .map_err(err("what the driver learnt"))
}

/// A number no start had before, as far as anybody can tell.
fn now() -> u32 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| (d.as_nanos() / 100) as u32)
}

/// Has the driver compile something it never saw, and says how long that took.
pub(super) fn wake(device: &ID3D12Device) -> Result<Duration, String> {
    compile(device, now())
}

/// A small program under a root signature with `number` in it: that makes it another one to the driver.
fn compile(device: &ID3D12Device, number: u32) -> Result<Duration, String> {
    let range = |kind| D3D12_DESCRIPTOR_RANGE1 { RangeType: kind, NumDescriptors: 1, ..Default::default() };
    let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV)];
    let table = |of: &D3D12_DESCRIPTOR_RANGE1| D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: of } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let unused = D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            // (The highest spaces are Windows' own.)
            Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 1, RegisterSpace: number & 0x7fff_ffff, Num32BitValues: 1 },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let parameters = [table(&ranges[0]), table(&ranges[1]), unused];
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        MaxLOD: f32::MAX,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        ..Default::default()
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: 1,
                pStaticSamplers: &sampler,
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    // SAFETY: descriptions that live for the calls; a program of ours.
    unsafe {
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(err("a root signature to wake the driver with"))?;
        let blob = blob.ok_or("no root signature")?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        let signature: ID3D12RootSignature = device.CreateRootSignature(0, bytes).map_err(err("a root signature to wake the driver with"))?;
        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(signature)),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: WAKE.as_ptr().cast(), BytecodeLength: WAKE.len() },
            ..Default::default()
        };
        let began = Instant::now();
        let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
        let took = began.elapsed();
        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
        made.map(|_| took).map_err(err("a pipeline to wake the driver with"))
    }
}

/// The part of a file's name below `AppData\Local`, if it is one of those the driver or Windows keep shaders in.
fn of_shaders(file: &str) -> Option<&str> {
    const LOCAL: &str = r"\AppData\Local\";
    let name = &file[file.find(LOCAL)? + LOCAL.len()..];
    FOLDERS.iter().any(|f| name.starts_with(f)).then_some(name)
}

/// The files the driver and Windows keep this process' shaders in, as far as they are open now, below the user's `AppData\Local`.
pub(super) fn files() -> Vec<String> {
    let mut all = BTreeSet::new();
    let mut at = 0usize;
    loop {
        let mut of = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a plain question about addresses of this process.
        if unsafe { VirtualQuery(Some(at as *const c_void), &mut of, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        if of.State == MEM_COMMIT && of.Type == MEM_MAPPED && of.BaseAddress == of.AllocationBase {
            let mut name = [0u16; 520];
            // SAFETY: as above; the name is cut to the room there is.
            let len = unsafe { K32GetMappedFileNameW(GetCurrentProcess(), of.BaseAddress, &mut name) } as usize;
            let name = String::from_utf16_lossy(&name[..len.min(name.len())]);
            all.extend(of_shaders(&name).map(str::to_owned));
        }
        let end = of.BaseAddress as usize + of.RegionSize;
        if end <= at {
            break;
        }
        at = end;
    }
    all.into_iter().collect()
}

const WINDOWS: &str = r"D3DSCache\";
/// So much memory has to be left for the game and everybody else.
const FOR_THE_GAME: u64 = 12 << 30;

fn free_memory() -> u64 {
    // SAFETY: a plain question; the structure says how large it is.
    unsafe {
        let mut all: MEMORYSTATUSEX = std::mem::zeroed();
        all.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut all) == 0 { 0 } else { all.ullAvailPhys }
    }
}

/// Reads a file of no more than so many bytes for nothing but that Windows has it in memory then.
fn read_through(file: &Path, most: u64) -> std::io::Result<Option<u64>> {
    let mut file = std::fs::File::open(file)?;
    if file.metadata()?.len() > most {
        return Ok(None);
    }
    let (mut some, mut all) = (vec![0u8; 4 << 20], 0);
    loop {
        match file.read(&mut some)? {
            0 => return Ok(Some(all)),
            n => all += n as u64,
        }
    }
}

fn number(n: &str) -> bool {
    (1..=16).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_hexdigit())
}

fn local() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

/// Where Windows keeps the finished code of a program's pipelines: the file of a folder that is named after the card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Place {
    /// The folder's name.
    pub name: String,
    /// When the file was made. (Another one is made when somebody deletes it.)
    pub made: u64,
    /// How long it was when somebody looked. (It only grows.)
    pub bytes: u64,
}

impl Place {
    /// The one among a program's files, `names` as [`files`] said them there. (Only the smallest of the folder's files is seen in the process.)
    pub(super) fn among(names: &[String]) -> Option<Place> {
        Self::among_in(&local()?, names)
    }

    fn among_in(local: &Path, names: &[String]) -> Option<Place> {
        let folder = names.iter().find_map(|name| name.strip_prefix(WINDOWS)?.split_once('\\')?.0.into()).filter(|name: &&str| number(name))?;
        Self::now(local, folder)
    }

    fn now(local: &Path, folder: &str) -> Option<Place> {
        Self::file(local, folder).map(|(_, file)| Place { name: folder.to_owned(), made: file.creation_time(), bytes: file.len() })
    }

    /// The file itself.
    fn file(local: &Path, folder: &str) -> Option<(PathBuf, std::fs::Metadata)> {
        let all = std::fs::read_dir(local.join(WINDOWS).join(folder)).ok()?.flatten().map(|file| file.path());
        // (There is one more for Direct3D's own. Both begin with the same length.)
        let of_card = |path: &PathBuf| path.extension().is_some_and(|e| e == "dxcache") && path.to_string_lossy().contains("_VEN_");
        all.filter(of_card).filter_map(|path| std::fs::metadata(&path).ok().map(|file| (path, file))).max_by_key(|(_, file)| file.len())
    }

    /// Reads the file from one end to the other if the PC has the memory for it, and for all the game takes: Windows keeps what was read as long as nobody
    /// needs the memory. The driver looks a program up in hundreds of small reads, and a draw waits for that when it is one no run has drawn with before.
    /// So many bytes; none: there is too little memory.
    pub(super) fn read_ahead(&self) -> std::io::Result<Option<u64>> {
        let file = local().and_then(|local| Self::file(&local, &self.name)).ok_or(std::io::ErrorKind::NotFound)?.0;
        read_through(&file, free_memory().saturating_sub(FOR_THE_GAME))
    }

    /// It cannot have the finished code of so many pipelines: each takes some nine thousand bytes there.
    pub(super) fn too_small_for(&self, pipelines: usize) -> bool {
        pipelines >= 1000 && self.bytes < pipelines as u64 * 1024
    }

    /// It is there still, with all that was in it.
    pub(super) fn is_there(&self) -> bool {
        local().is_some_and(|local| self.is_in(&local))
    }

    fn is_in(&self, local: &Path) -> bool {
        number(&self.name) && Self::now(local, &self.name).is_some_and(|now| now.made == self.made && now.bytes >= self.bytes)
    }
}

/// The time the threads of this process took that the driver compiles on with behind everybody.
pub(super) fn behind() -> Duration {
    let of = |id| {
        // SAFETY: a handle for the one question, closed behind it.
        unsafe {
            let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, id).ok()?;
            let [mut made, mut gone, mut kernel, mut user] = [FILETIME::default(); 4];
            let asked = GetThreadTimes(thread, &mut made, &mut gone, &mut kernel, &mut user);
            let _ = CloseHandle(thread);
            asked.ok()?;
            let hundreds = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
            Some(Duration::from_nanos((hundreds(kernel) + hundreds(user)) * 100))
        }
    };
    larp_loader::Thread::others().iter().filter(|t| t.name().starts_with("D3D Background")).filter_map(|t| of(t.id())).sum()
}

/// Minimum slower-core count required before pinning driver background compile threads onto Intel E-cores.
const ENOUGH_SLOWER: u32 = 4;

fn cpu_maker() -> [u8; 12] {
    #[cfg(target_arch = "x86_64")]
    {
        let said = std::arch::x86_64::__cpuid(0);
        let mut out = [0u8; 12];
        out[0..4].copy_from_slice(&said.ebx.to_le_bytes());
        out[4..8].copy_from_slice(&said.edx.to_le_bytes());
        out[8..12].copy_from_slice(&said.ecx.to_le_bytes());
        out
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        [0u8; 12]
    }
}

fn core_topology() -> Vec<(u8, u64)> {
    let mut len = 0u32;
    // SAFETY: with null buffer, Windows writes the required byte length into `len`.
    unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len) };
    if len == 0 {
        return Vec::new();
    }
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: buffer is 8-byte aligned and at least `len` bytes long.
    if unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, words.as_mut_ptr().cast(), &mut len) } == 0 {
        return Vec::new();
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let num = |at: usize, n: usize| bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b));
    let (mut cores, mut at) = (Vec::new(), 0usize);
    while at + 8 <= bytes.len() {
        let size = num(at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return Vec::new();
        }
        // Single processor group only: GroupCount == 1 at offset 30, Group == 0 at offset 40, EfficiencyClass at 9, Mask at 32.
        if size < 48 || num(at + 30, 2) != 1 || num(at + 40, 2) != 0 {
            return Vec::new();
        }
        cores.push((bytes[at + 9], num(at + 32, 8)));
        at += size;
    }
    cores
}

/// Returns the affinity mask of all slower cores (E-cores) on an Intel hybrid CPU when at least `ENOUGH_SLOWER`
/// are allowed for this process. Returns `None` on non-Intel CPUs, uniform-core CPUs, or <4 slower cores (cross-PC safe).
fn slower_ones(cores: &[(u8, u64)], allowed: u64, maker: &[u8]) -> Option<usize> {
    let fastest = cores.iter().map(|c| c.0).max()?;
    let slow = cores.iter().filter(|c| c.0 < fastest).fold(0u64, |all, c| all | c.1) & allowed;
    (maker == b"GenuineIntel" && slow.count_ones() >= ENOUGH_SLOWER).then_some(slow as usize)
}

fn slower_of_two_kinds(allowed: usize) -> Option<usize> {
    static TOPO: OnceLock<(Vec<(u8, u64)>, [u8; 12])> = OnceLock::new();
    let (cores, maker) = TOPO.get_or_init(|| (core_topology(), cpu_maker()));
    slower_ones(cores, allowed as u64, maker)
}

fn process_affinity() -> Option<usize> {
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: a plain query about this process.
    unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) }.ok()?;
    Some(process)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Held {
    mask: usize,
    why: &'static str,
}

/// By default (`auto`/unset), Intel hybrids with >=4 E-cores hold `D3D Background` shader compile threads on E-cores
/// so they do not contend with P-core frame recording; non-Intel and uniform CPUs stay under Windows scheduling.
/// `LARP_DRIVER_THREADS=0` leaves them to Windows everywhere; `1` pins to the highest two allowed logical processors.
fn driver_thread_mask(
    asked: Option<&str>,
    affinity: impl FnOnce() -> Option<usize>,
    slower: impl FnOnce(usize) -> Option<usize>,
) -> Option<Held> {
    let asked = asked.unwrap_or_default().trim();
    if asked.is_empty() || asked.eq_ignore_ascii_case("auto") {
        return Some(Held { mask: slower(affinity()?)?, why: "the slower cores; LARP_DRIVER_THREADS=0 leaves them to Windows" });
    }
    if !super::rays::enabled(asked) {
        return None;
    }
    let allowed = affinity()?;
    let highest = |mask: usize| 1usize << (usize::BITS - 1 - mask.leading_zeros());
    (allowed.count_ones() >= 12).then(|| Held { mask: highest(allowed) | highest(allowed & !highest(allowed)), why: "LARP_DRIVER_THREADS=1" })
}

fn held_here() -> Option<Held> {
    static HELD: OnceLock<Option<Held>> = OnceLock::new();
    *HELD.get_or_init(|| driver_thread_mask(std::env::var("LARP_DRIVER_THREADS").ok().as_deref(), process_affinity, slower_of_two_kinds))
}

/// Holds newly spawned `D3D Background` driver compile threads off P-cores on Intel hybrids (`891d8c8`, GPL-3.0-or-later).
pub(super) fn aside(known: &mut BTreeSet<u32>) {
    let Some(Held { mask, why }) = held_here() else { return };
    let new: Vec<u32> = larp_loader::Thread::others()
        .iter()
        .filter(|t| t.name().starts_with("D3D Background") && !known.contains(&t.id()))
        .map(|t| t.id())
        .collect();
    let kept = new.iter().filter(|&&id| keep_on(id, mask)).count();
    if kept > 0 {
        tracing::info!("PC renderer: pinned {kept} D3D Background threads to processor mask {mask:#x} ({why})");
    }
    known.extend(new);
}

fn keep_on(id: u32, mask: usize) -> bool {
    // SAFETY: handle opened only for affinity update and closed immediately.
    unsafe {
        let Ok(thread) = OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_INFORMATION, false, id) else { return false };
        let done = SetThreadAffinityMask(thread, mask) != 0;
        let _ = CloseHandle(thread);
        done
    }
}

/// Waits until those threads have nothing more to do. `look` gets the time they have taken, again and again, and says whether to go on waiting.
pub(super) fn quiet(look: &mut dyn FnMut(Duration) -> bool) {
    /// What they do in this time is nothing, if it comes to no more than that.
    const LOOKS: Duration = Duration::from_millis(100);
    const NOTHING: Duration = Duration::from_millis(2);
    /// They are done when they did nothing for so long.
    const DONE: Duration = Duration::from_secs(3);
    let mut last = (behind(), Instant::now());
    while last.1.elapsed() < DONE && look(last.0) {
        std::thread::sleep(LOOKS);
        let now = behind();
        if now > last.0 + NOTHING {
            last = (now, Instant::now());
        }
    }
}

/// What belongs to one program among the driver's own files. (Of the other makers' nobody has looked at that yet.)
fn of_program(name: &str) -> Option<&str> {
    name.strip_prefix(r"NVIDIA\DXCache\")?.strip_suffix(".nvph").is_some_and(number).then_some(name)
}

/// Deletes what the driver kept by itself for a program that compiled everything and has ended: `names` as [`files`] said them there. How many
/// bytes that were.
pub(super) fn forget(names: &[String]) -> u64 {
    local().map_or(0, |local| forget_in(&local, names))
}

fn forget_in(local: &Path, names: &[String]) -> u64 {
    let all: BTreeSet<PathBuf> = names.iter().filter_map(|name| of_program(name)).map(|name| local.join(name)).collect();
    let mut bytes = 0;
    for path in all {
        let had = std::fs::metadata(&path).map_or(0, |m| m.len());
        match std::fs::remove_file(&path) {
            Ok(()) => bytes += had,
            Err(why) => tracing::info!("{}: {why}; it stays", path.display()),
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn what_the_driver_kept_for_one_program_goes_and_nothing_else() {
        let local = crate::render::compiled::tests::folder("forget");
        let file = |name: &str| {
            let path = local.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, [7; 100]).unwrap();
        };
        let ours = [r"NVIDIA\DXCache\0002a91ab3aa6b95.nvph", r"NVIDIA\DXCache\7c2aa91a6a9d96db.nvph"];
        let others = [
            r"D3DSCache\c20a976f3ebf293a\6F75932F-7DFC.dxcache-shm",
            r"NVIDIA\DXCache\7c2aa91ab3aa6b95.nvph",
            r"NVIDIA\DXCache\settings.txt",
            r"D3DSCache\61e0fc577efe3f6\A.dxcache",
            r"D3DSCache\loose.txt",
            r"AMD\DxCache\1234.bin",
            r"Else\1234\5.bin",
        ];
        ours.iter().chain(&others).for_each(|f| file(f));
        let mut names: Vec<String> = ours.iter().chain(&others[..1]).map(|n| (*n).to_owned()).collect();
        // (Names that nobody says, and that nothing may come of.)
        names.extend([r"NVIDIA\DXCache\settings.txt", r"NVIDIA\DXCache\..\..\Else\1234", r"D3DSCache\loose.txt", r"D3DSCache\..\Else", ""].map(str::to_owned));
        names.extend([others[5].to_owned(), others[6].to_owned(), r"D3DSCache\ffff\gone.bin".to_owned()]);
        assert_eq!(forget_in(&local, &names), 200);
        assert!(ours.iter().all(|name| !local.join(name).exists()));
        for name in others {
            assert!(local.join(name).exists(), "{name}");
        }
        let _ = std::fs::remove_dir_all(&local);
    }

    #[test]
    fn a_file_is_read_through_if_there_is_room_for_it() {
        let local = crate::render::compiled::tests::folder("through");
        std::fs::create_dir_all(&local).unwrap();
        let file = local.join("some.dxcache");
        std::fs::write(&file, vec![3; (4 << 20) + 5]).unwrap();
        assert_eq!(read_through(&file, 5 << 20).unwrap(), Some((4 << 20) + 5));
        assert_eq!(read_through(&file, 4 << 20).unwrap(), None);
        assert!(read_through(&local.join("none"), u64::MAX).is_err() && free_memory() > 0);
        let _ = std::fs::remove_dir_all(&local);
    }

    #[test]
    fn what_the_driver_learnt_may_be_thrown_away() {
        let Some(gpu) = Gpu::get() else { return };
        // (Without Windows' developer mode. To keep it from learning at all would take that.)
        assert_eq!(learnt_nothing(&gpu.device), Ok(()));
    }

    #[test]
    fn windows_file_is_the_same_until_somebody_deletes_it() {
        let local = crate::render::compiled::tests::folder("place");
        let folder = local.join(r"D3DSCache\5b2c7ac7e4c6900b");
        std::fs::create_dir_all(&folder).unwrap();
        let file = |name: &str, bytes: usize| std::fs::write(folder.join(name), vec![1; bytes]).unwrap();
        let names = [r"NVIDIA\DXCache\0002a91a6a9d96db.nvph", r"D3DSCache\5b2c7ac7e4c6900b\6F75_VEN_10DE&DEV_2F04.dxcache-shm"].map(str::to_owned);
        assert_eq!(Place::among_in(&local, &names), None, "nothing is in it");
        file("F4EB.dxcache", 4000);
        assert_eq!(Place::among_in(&local, &names), None, "the other one");
        file("6F75_VEN_10DE&DEV_2F04.dxcache", 1000);
        file("6F75_VEN_10DE&DEV_2F04.dxcache-wal", 5000);
        let place = Place::among_in(&local, &names).unwrap();
        assert_eq!((&*place.name, place.bytes), ("5b2c7ac7e4c6900b", 1000));
        assert!(place.is_in(&local));
        file("6F75_VEN_10DE&DEV_2F04.dxcache", 1200);
        assert!(place.is_in(&local), "it grew");
        file("6F75_VEN_10DE&DEV_2F04.dxcache", 900);
        assert!(!place.is_in(&local));
        // (Made anew, Windows gives it the time of the one before if that is only just gone.)
        let other = Place { made: place.made - 1, bytes: 900, ..place.clone() };
        assert!(!other.is_in(&local) && Place { bytes: 900, ..place.clone() }.is_in(&local));
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(!place.is_in(&local));
        // (Names nobody says, which nothing may come of.)
        for name in [r"D3DSCache\..\Else", r"D3DSCache\loose.txt", ""] {
            assert_eq!(Place::among_in(&local, &[name.to_owned()]), None);
        }
        assert!(!Place { name: "..".into(), made: 0, bytes: 0 }.is_in(&local));
        let _ = std::fs::remove_dir_all(&local);
    }

    #[test]
    fn only_files_of_shaders_are_named() {
        let at = |rest: &str| format!(r"\Device\HarddiskVolume3\Users\Somebody\AppData\Local\{rest}");
        assert_eq!(of_shaders(&at(r"NVIDIA\DXCache\0002a91ab9e2d87c.nvph")), Some(r"NVIDIA\DXCache\0002a91ab9e2d87c.nvph"));
        assert_eq!(of_shaders(&at(r"D3DSCache\61e0fc577efe3f6\A.dxcache-shm")), Some(r"D3DSCache\61e0fc577efe3f6\A.dxcache-shm"));
        for other in [at(r"NVIDIA\Other\a.bin"), at("game.pack"), r"\Device\HarddiskVolume2\NVIDIA\DXCache\a.nvph".to_owned(), String::new()] {
            assert_eq!(of_shaders(&other), None, "{other}");
        }
    }

    /// A new number is new to the driver; a known one is not compiled again.
    #[test]
    fn the_driver_compiles_what_it_is_woken_with() {
        let Some(gpu) = Gpu::get() else { return };
        let first = wake(&gpu.device).expect("a pipeline");
        let number = now();
        let took = [number, number, number, number ^ 1, number ^ 2].map(|n| compile(&gpu.device, n).expect("a pipeline").as_secs_f64() * 1000.0);
        println!("woken in {:.1} ms; then a new number, twice the same, two new: {took:.2?} ms", first.as_secs_f64() * 1000.0);
        println!("kept in {:?}: {:?}", files(), Place::among(&files()));
        let mut looks = 0;
        quiet(&mut |_| {
            looks += 1;
            true
        });
        println!("its own threads took {:?} until now; {looks} looks", behind());
        assert!(looks > 5);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn slower_cores_detects_intel_hybrid_and_skips_uniform_or_amd() {
        const INTEL: &[u8] = b"GenuineIntel";
        let cores = |class: u8, start: u32, count: u32, threads: u32| -> Vec<(u8, u64)> {
            (0..count).map(|i| (class, ((1u64 << threads) - 1) << (start + i * threads))).collect()
        };
        let whole = u64::MAX;
        // i7-13620H: 6P (12 threads: bits 0..11) + 4E (bits 12..15) = 0xF000.
        let i7_13620h = [cores(1, 0, 6, 2), cores(0, 12, 4, 1)].concat();
        assert_eq!(slower_ones(&i7_13620h, whole, INTEL), Some(0xF000));
        // i9-13900H: 6P + 8E = 0xF_F000.
        let i9_13900h = [cores(1, 0, 6, 2), cores(0, 12, 8, 1)].concat();
        assert_eq!(slower_ones(&i9_13900h, whole, INTEL), Some(0xF_F000));
        // Fewer than 4 allowed slower cores: do not pin.
        assert_eq!(slower_ones(&i9_13900h, 0x7_0FFF, INTEL), None);
        // Uniform CPU, AMD, or empty topology: no-op.
        assert_eq!(slower_ones(&cores(0, 0, 8, 2), whole, INTEL), None);
        assert_eq!(slower_ones(&i7_13620h, whole, b"AuthenticAMD"), None);
        assert_eq!(slower_ones(&[], whole, INTEL), None);
    }

    #[test]
    fn driver_thread_mask_respects_auto_zero_and_explicit_one() {
        const SLOWER: usize = 0xF000;
        for asked in [None, Some(""), Some("  "), Some("auto"), Some(" AUTO ")] {
            assert_eq!(driver_thread_mask(asked, || Some(0xFFFF), |_| Some(SLOWER)).map(|h| h.mask), Some(SLOWER));
            assert_eq!(driver_thread_mask(asked, || Some(0xFFFF), |_| None), None);
        }
        for asked in ["0", "off", " FaLsE ", "no", "2", "unknown"] {
            assert_eq!(
                driver_thread_mask(Some(asked), || panic!("unexpected affinity"), |_| panic!("unexpected topology")),
                None
            );
        }
        for value in ["1", " 1 ", "on", " TRUE ", "YeS"] {
            assert_eq!(
                driver_thread_mask(Some(value), || Some(0xFFFF), |_| panic!("unexpected topology")).map(|h| h.mask),
                Some(0xC000)
            );
        }
        assert_eq!(driver_thread_mask(Some("1"), || Some(0x07FF), |_| None), None);
    }

    #[test]
    fn nvidia_616_and_empty_d3dscache_keep_driver_cache_enabled() {
        let ver = |a: u64, b: u64, c: u64, d: u64| (a << 48) | (b << 32) | (c << 16) | d;
        const NV: u32 = super::super::driver_profile::NVIDIA;
        const AMD: u32 = 0x1002;
        let v616_92 = ver(32, 0, 16, 1692);
        let v617_42 = ver(32, 0, 16, 1742);
        let v621_47 = ver(32, 0, 16, 2147);
        let v576_80 = ver(32, 0, 15, 7680);

        assert!(nvidia_lacks_d3dscache(NV, v616_92));
        assert!(!nvidia_lacks_d3dscache(NV, v617_42));
        assert!(!nvidia_lacks_d3dscache(NV, v621_47));
        assert!(!nvidia_lacks_d3dscache(NV, v576_80));
        assert!(!nvidia_lacks_d3dscache(NV, 0));
        assert!(!nvidia_lacks_d3dscache(AMD, v616_92));

        let tiny = || Some(Place { name: "abc".into(), made: 1, bytes: 64 << 10 });
        let full = || Some(Place { name: "abc".into(), made: 1, bytes: 300 << 20 });

        // 1. NVIDIA 616.92 under Dev Mode: stays on without even attempting DISABLE.
        let mut calls = Vec::new();
        let res = decide_own_cache(None, Some((NV, v616_92)), 111_447, true, |f| { calls.push(f); true }, || true, tiny);
        assert_eq!(res, "stays on: this NVIDIA driver uses its own cache");
        assert!(calls.is_empty());

        // 1b. Incomplete prewarm (e.g. low disk skipped `prepare::before_play`): keeps driver cache ON without DISABLE.
        let mut calls = Vec::new();
        let res = decide_own_cache(None, Some((NV, v617_42)), 79_449, false, |f| { calls.push(f); true }, || panic!("must not wake"), full);
        assert_eq!(res, "stays on: prewarm incomplete");
        assert!(calls.is_empty());

        // 1c. Explicit LARP_PC_RENDER_DRIVER_CACHE=0 still overrides even when prewarm is incomplete.
        let mut calls = Vec::new();
        let res = decide_own_cache(Some(0), Some((NV, v617_42)), 79_449, false, |f| { calls.push(f); true }, || true, full);
        assert_eq!(res, "is off");
        assert_eq!(calls, vec![D3D12_SHADER_CACHE_CONTROL_FLAG_DISABLE]);

        // 2. Explicit LARP_PC_RENDER_DRIVER_CACHE=0 still overrides even on 616.92.
        let mut calls = Vec::new();
        let res = decide_own_cache(Some(0), Some((NV, v616_92)), 111_447, true, |f| { calls.push(f); true }, || true, tiny);
        assert_eq!(res, "is off");
        assert_eq!(calls, vec![D3D12_SHADER_CACHE_CONTROL_FLAG_DISABLE]);

        // 3. Explicit LARP_PC_RENDER_DRIVER_CACHE=1 always stays on.
        let res = decide_own_cache(Some(1), Some((NV, v617_42)), 111_447, true, |_| panic!("must not call"), || panic!("must not wake"), full);
        assert_eq!(res, "stays on, as asked");

        // 4. Dev Mode OFF (DISABLE refused): stays on identically on all drivers.
        let res = decide_own_cache(None, Some((NV, v617_42)), 111_447, true, |_| false, || panic!("must not wake"), full);
        assert_eq!(res, "stays on");

        // 5. Dev Mode ON + NVIDIA 617.42 + populated D3DSCache: turns driver cache off to save RAM.
        let mut calls = Vec::new();
        let res = decide_own_cache(None, Some((NV, v617_42)), 111_447, true, |f| { calls.push(f); true }, || true, full);
        assert_eq!(res, "is off");
        assert_eq!(calls, vec![D3D12_SHADER_CACHE_CONTROL_FLAG_DISABLE]);

        // 6. Dev Mode ON + any driver (e.g. 576.80 / 617.42 / AMD) with tiny/empty D3DSCache: re-enables driver cache!
        for vd in [Some((NV, v576_80)), Some((NV, v617_42)), Some((AMD, v616_92))] {
            let mut calls = Vec::new();
            let res = decide_own_cache(None, vd, 111_447, true, |f| { calls.push(f); true }, || true, tiny);
            assert_eq!(res, "stays on: Windows keeps too little for this driver");
            assert_eq!(calls, vec![D3D12_SHADER_CACHE_CONTROL_FLAG_DISABLE, D3D12_SHADER_CACHE_CONTROL_FLAG_ENABLE]);
        }

        // 7. Dev Mode ON + no D3DSCache at all: re-enables driver cache.
        let mut calls = Vec::new();
        let res = decide_own_cache(None, Some((NV, v617_42)), 111_447, true, |f| { calls.push(f); true }, || true, || None);
        assert_eq!(res, "stays on: Windows keeps nothing for this driver");
        assert_eq!(calls, vec![D3D12_SHADER_CACHE_CONTROL_FLAG_DISABLE, D3D12_SHADER_CACHE_CONTROL_FLAG_ENABLE]);
    }
}
