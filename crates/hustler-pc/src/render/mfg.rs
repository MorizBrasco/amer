// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Built-in Multi-Frame Generation (MFG) unlocker (`2x`–`6x`).
//!
//! - Detects NVIDIA GPU architecture via DXGI adapter enumeration (`VendorId == 0x10DE`),
//!   cached in a `OnceLock`.
//! - On RTX 50 (`Blackwell`), native hardware supports up to `6x` (`5` generated frames)
//!   without patching any NVIDIA binary.
//! - On RTX 40 (`Ada`) when `LARP_MFG_UNLOCKER` is enabled (`1`/`true`/`on`) and no external
//!   `mfg\winmm.dll` / `MFGUnlocker.dll` is loaded, inspects loaded `nvngx_dlssg*.dll`
//!   and NVIDIA OTA DLSS-G `.bin` modules for:
//!   1. The 13-byte `ngx_mfg_gate` execution check (`test dl, dl; jz +disp32; mov esi, <3|5>`),
//!      patching `[0x0f, 0x84]` → `[0xeb, 0x04]`.
//!   2. The `cap_mfg_gate` capability check (`cmp <reg32>, 0x1b0; jl/jb +disp32; mov <dst32>, <3|5>`
//!      with branch target `mov <dst32>, 1` feeding `DLSSG.MultiFrameCountMax`), patching
//!      `[0x0f, 0x8c|0x82]` → `[0xeb, 0x04]`.
//!   A loader-lock-safe `LdrRegisterDllNotification` hook patches both gates the instant NGX loads
//!   `nvngx_dlssg*.dll` or an OTA `.bin` — BEFORE Streamline's `sl.dlss_g.dll` queries and caches
//!   `DLSSG.MultiFrameCountMax` inside `slSetD3DDevice`.
//! - If a loaded `nvngx_dlssg*.dll` / OTA `.bin` on `Ada` lacks the gate check or validation rejects
//!   the patch, holds the safe maximum at `1` (`2x`) so NGX does not freeze, and exposes a status
//!   note for the UI.

#![allow(dead_code)]
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

/// NVIDIA GPU architecture class used for MFG unlocker policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    Blackwell,
    Ada,
    AmpereTuring,
    Other,
}

impl Arch {
    const fn to_u8(self) -> u8 {
        match self {
            Arch::Blackwell => 0,
            Arch::Ada => 1,
            Arch::AmpereTuring => 2,
            Arch::Other => 3,
        }
    }

    const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Arch::Blackwell),
            1 => Some(Arch::Ada),
            2 => Some(Arch::AmpereTuring),
            3 => Some(Arch::Other),
            _ => None,
        }
    }
}

const ARCH_UNSET: u8 = u8::MAX;
const IMAGE_DOS_SIGNATURE: u16 = 0x5A4D;
const IMAGE_NT_SIGNATURE: u32 = 0x0000_4550;
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_NT_OPTIONAL_HDR64_MAGIC: u16 = 0x020B;
const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;

/// 13-byte `ngx_mfg_gate` signature in `nvngx_dlssg.dll` (310.1+):
/// `test dl, dl; jz +disp32; mov esi, <3|5>`.
const GATE_SIG_HEAD: [u8; 2] = [0x84, 0xd2];
const GATE_ORIG_JCC: [u8; 2] = [0x0f, 0x84];
const GATE_PATCHED_JMP: [u8; 2] = [0xeb, 0x04];
const GATE_TARGET_CMP_R8D_1: [u8; 4] = [0x41, 0x83, 0xf8, 0x01];
const GATE_DISP32_MIN: i32 = 0x10;
const GATE_DISP32_MAX: i32 = 0x400;
/// NVIDIA `NV_GPU_ARCHITECTURE_GB200` (Blackwell = `0x1b0`) immediate in `nvngx_dlssg.dll` capability check.
const CAP_GATE_ARCH_BLACKWELL: [u8; 4] = 0x01B0u32.to_le_bytes();
const CAP_GATE_ORIG_JL: [u8; 2] = [0x0f, 0x8c];
const CAP_GATE_ORIG_JB: [u8; 2] = [0x0f, 0x82];
const MAX_EXEC_SECTIONS_INLINE: usize = 16;

static ARCH: AtomicU8 = AtomicU8::new(ARCH_UNSET);
static ENABLED_CACHED: AtomicBool = AtomicBool::new(false);
static EXTERNAL_LOADED: AtomicBool = AtomicBool::new(false);
static GATE_PATCHED: AtomicBool = AtomicBool::new(false);
static CAP_GATE_PATCHED: AtomicBool = AtomicBool::new(false);
static GATE_MISSING: AtomicBool = AtomicBool::new(false);
static GATE_REJECTED: AtomicBool = AtomicBool::new(false);
static GATE_MAX_GENERATED: AtomicU32 = AtomicU32::new(5);
static HOOK_PATCHED_MODULES: AtomicU32 = AtomicU32::new(0);
static HOOK_GATE_RVA: AtomicU32 = AtomicU32::new(0);
static HOOK_CAP_RVA: AtomicU32 = AtomicU32::new(0);
static HOOK_LOGGED_MODULES: AtomicU32 = AtomicU32::new(0);
static DLL_NOTIFY_COOKIE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

pub(crate) fn parse_enabled(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
}

/// Whether `LARP_MFG_UNLOCKER` is enabled (`1`, `true`, or `on`).
pub fn enabled() -> bool {
    parse_enabled(std::env::var("LARP_MFG_UNLOCKER").ok().as_deref())
}

/// Records whether an external `mfg\winmm.dll` / `MFGUnlocker.dll` was loaded.
pub fn set_external_loaded(loaded: bool) {
    EXTERNAL_LOADED.store(loaded, Ordering::Release);
}

/// Whether an external `mfg\winmm.dll` / `MFGUnlocker.dll` is loaded.
pub fn external_loaded() -> bool {
    EXTERNAL_LOADED.load(Ordering::Acquire)
}

/// Whether the Ada `ngx_mfg_gate` in a loaded `nvngx_dlssg*.dll` has been patched.
pub fn gate_patched() -> bool {
    GATE_PATCHED.load(Ordering::Acquire)
}

/// Whether the Ada `DLSSG.MultiFrameCountMax` capability gate (`cap_mfg_gate`) has been patched.
pub fn cap_gate_patched() -> bool {
    CAP_GATE_PATCHED.load(Ordering::Acquire)
}

pub(crate) fn classify_adapter_description(description: &str) -> Arch {
    let upper = description.to_ascii_uppercase();
    let has_ada = upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w == "ADA");
    if has_ada || upper.contains("L40") || (upper.contains("RTX 40") && !upper.contains("QUADRO")) {
        Arch::Ada
    } else if (upper.contains("RTX 50") && !upper.contains("QUADRO")) || upper.contains("BLACKWELL") {
        Arch::Blackwell
    } else if upper.contains("RTX 30")
        || upper.contains("RTX 20")
        || upper.contains("RTX A")
        || upper.contains("QUADRO RTX")
        || upper.contains("TITAN RTX")
    {
        Arch::AmpereTuring
    } else {
        Arch::Other
    }
}

fn arch_from_desc(
    desc: &windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_DESC1,
    skip_flags: u32,
) -> Option<Arch> {
    if (desc.Flags & skip_flags) != 0 || desc.VendorId != 0x10DE {
        return None;
    }
    let len = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..len]);
    Some(classify_adapter_description(&name))
}

fn detect_arch_dxgi() -> Arch {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, CreateDXGIFactory2, DXGI_ADAPTER_FLAG_REMOTE,
        DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
        DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6,
    };

    let skip_flags = (DXGI_ADAPTER_FLAG_SOFTWARE.0 | DXGI_ADAPTER_FLAG_REMOTE.0) as u32;
    let mut fallback: Option<Arch> = None;

    // SAFETY: standard DXGI factory creation and high-performance GPU enumeration.
    if let Ok(factory6) = unsafe { CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) } {
        for index in 0..32 {
            // SAFETY: enumerating adapter indices sequentially on a live factory.
            let Ok(adapter) = (unsafe {
                factory6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                    index,
                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                )
            }) else {
                break;
            };
            // SAFETY: querying the adapter descriptor on a live adapter.
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            if let Some(detected) = arch_from_desc(&desc, skip_flags) {
                if detected != Arch::Other {
                    return detected;
                }
                fallback.get_or_insert(detected);
            }
        }
        if let Some(arch) = fallback {
            return arch;
        }
    }

    // SAFETY: standard DXGI factory creation and adapter enumeration.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return Arch::Other;
    };
    for index in 0..32 {
        // SAFETY: enumerating adapter indices sequentially on a live factory.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        // SAFETY: querying the adapter descriptor on a live adapter.
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if let Some(detected) = arch_from_desc(&desc, skip_flags) {
            if detected != Arch::Other {
                return detected;
            }
            fallback.get_or_insert(detected);
        }
    }
    fallback.unwrap_or(Arch::Other)
}

/// Records the host D3D12 device adapter's architecture, overriding earlier DXGI enumeration.
pub fn set_device_adapter(luid: windows::Win32::Foundation::LUID) {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1,
        IDXGIFactory1, IDXGIFactory4,
    };

    // SAFETY: looking up the DXGI adapter matching `luid`.
    let adapter = unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter1>(luid))
            .ok()
    }
    .or_else(|| {
        // SAFETY: fallback enumeration over DXGI adapters comparing LUID.
        let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok()?;
        for index in 0..32 {
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
                break;
            };
            if let Ok(desc) = unsafe { adapter.GetDesc1() }
                && desc.AdapterLuid.LowPart == luid.LowPart
                && desc.AdapterLuid.HighPart == luid.HighPart
            {
                return Some(adapter);
            }
        }
        None
    });

    let Some(adapter) = adapter else {
        return;
    };
    // SAFETY: querying the adapter descriptor on a live adapter.
    let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
        return;
    };
    let detected = if desc.VendorId == 0x10DE {
        let len = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..len]);
        classify_adapter_description(&name)
    } else {
        Arch::Other
    };
    ARCH.store(detected.to_u8(), Ordering::Release);
}

/// Detected NVIDIA GPU architecture, cached in an overridable atomic via DXGI enumeration.
pub fn arch() -> Arch {
    if let Some(cached) = Arch::from_u8(ARCH.load(Ordering::Acquire)) {
        return cached;
    }
    let detected = detect_arch_dxgi();
    let _ = ARCH.compare_exchange(ARCH_UNSET, detected.to_u8(), Ordering::AcqRel, Ordering::Acquire);
    Arch::from_u8(ARCH.load(Ordering::Acquire)).unwrap_or(detected)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ExecSection {
    rva: u32,
    size: u32,
}

#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
struct PeLayout {
    size_of_image: u32,
    exception_dir: Option<(u32, u32)>,
    exec_sections: Vec<ExecSection>,
}

/// Stack-allocated PE layout for loader-lock-safe scanning (zero heap allocation).
struct PeLayoutInline {
    size_of_image: u32,
    exception_dir: Option<(u32, u32)>,
    exec_sections: [ExecSection; MAX_EXEC_SECTIONS_INLINE],
    exec_count: usize,
}

impl PeLayoutInline {
    fn slices(&self) -> &[ExecSection] {
        &self.exec_sections[..self.exec_count]
    }
}

fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice = bytes.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(bytes: &[u8], off: usize) -> Option<i32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    Some(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn parse_pe_layout_inline(headers: &[u8]) -> Option<PeLayoutInline> {
    if read_u16_le(headers, 0)? != IMAGE_DOS_SIGNATURE {
        return None;
    }
    let e_lfanew = read_i32_le(headers, 0x3C)?;
    if !(0x40..=0x10_000).contains(&e_lfanew) {
        return None;
    }
    let nt = e_lfanew as usize;
    if read_u32_le(headers, nt)? != IMAGE_NT_SIGNATURE {
        return None;
    }
    let file_header = nt.checked_add(4)?;
    if read_u16_le(headers, file_header)? != IMAGE_FILE_MACHINE_AMD64 {
        return None;
    }
    let num_sections = usize::from(read_u16_le(headers, file_header + 2)?);
    let opt_size = usize::from(read_u16_le(headers, file_header + 16)?);
    if opt_size < 112 {
        return None;
    }
    let opt_header = file_header.checked_add(20)?;
    if read_u16_le(headers, opt_header)? != IMAGE_NT_OPTIONAL_HDR64_MAGIC {
        return None;
    }
    let size_of_image = read_u32_le(headers, opt_header + 56)?;
    let exception_dir = if opt_size >= 144 {
        let num_dirs = read_u32_le(headers, opt_header + 108).unwrap_or(0);
        if num_dirs > 3 {
            let ex_rva = read_u32_le(headers, opt_header + 136).unwrap_or(0);
            let ex_size = read_u32_le(headers, opt_header + 140).unwrap_or(0);
            (ex_rva != 0 && ex_size >= 12).then_some((ex_rva, ex_size))
        } else {
            None
        }
    } else {
        None
    };
    let sec_table = opt_header.checked_add(opt_size)?;
    let table_bytes = num_sections.checked_mul(40)?;
    let _ = headers.get(sec_table..sec_table.checked_add(table_bytes)?)?;

    let mut exec_sections = [ExecSection { rva: 0, size: 0 }; MAX_EXEC_SECTIONS_INLINE];
    let mut exec_count = 0usize;
    for idx in 0..num_sections {
        let sec = sec_table + idx * 40;
        let virtual_size = read_u32_le(headers, sec + 8)?;
        let virtual_address = read_u32_le(headers, sec + 12)?;
        let raw_size = read_u32_le(headers, sec + 16)?;
        let characteristics = read_u32_le(headers, sec + 36)?;
        if (characteristics & IMAGE_SCN_MEM_EXECUTE) == 0 {
            continue;
        }
        let span = if virtual_size != 0 { virtual_size } else { raw_size };
        if virtual_address < size_of_image && span > 0 && exec_count < MAX_EXEC_SECTIONS_INLINE {
            exec_sections[exec_count] = ExecSection {
                rva: virtual_address,
                size: span.min(size_of_image - virtual_address),
            };
            exec_count += 1;
        }
    }
    Some(PeLayoutInline {
        size_of_image,
        exception_dir,
        exec_sections,
        exec_count,
    })
}

#[cfg(test)]
fn parse_pe_layout(headers: &[u8]) -> Option<PeLayout> {
    let inline = parse_pe_layout_inline(headers)?;
    Some(PeLayout {
        size_of_image: inline.size_of_image,
        exception_dir: inline.exception_dir,
        exec_sections: inline.slices().to_vec(),
    })
}

/// Pure-memory PE `.pdata` (`IMAGE_DIRECTORY_ENTRY_EXCEPTION`) lookup — zero OS locks,
/// safe inside `LdrDllNotification` Loader Lock.
fn pdata_has_entry(pdata: &[u8], rva: u32) -> bool {
    let count = pdata.len() / 12;
    if count == 0 {
        return false;
    }
    let entry_at = |idx: usize| -> (u32, u32) {
        let off = idx * 12;
        let begin = u32::from_le_bytes([pdata[off], pdata[off + 1], pdata[off + 2], pdata[off + 3]]);
        let end = u32::from_le_bytes([pdata[off + 4], pdata[off + 5], pdata[off + 6], pdata[off + 7]]);
        (begin, end)
    };
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let (begin, end) = entry_at(mid);
        if rva < begin {
            hi = mid;
        } else if rva >= end {
            lo = mid + 1;
        } else {
            return begin < end;
        }
    }
    false
}

fn pdata_contains_both_bytes(pdata: &[u8], rva_a: u32, rva_b: u32) -> bool {
    pdata_has_entry(pdata, rva_a) && pdata_has_entry(pdata, rva_b)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GateKind {
    Unpatched,
    AlreadyPatched,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GateCandidate {
    rva: u32,
    patch_rva: u32,
    disp32: i32,
    target_rva: u32,
    kind: GateKind,
    max_gen: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GateScanResult {
    Found(GateCandidate),
    NotFound,
    Ambiguous(usize),
    Invalid(&'static str),
}

#[derive(Clone, Copy)]
pub(crate) struct ExecSlice<'a> {
    pub(crate) rva: u32,
    pub(crate) bytes: &'a [u8],
}

fn match_gate_window(win: &[u8]) -> Option<(GateKind, i32, u32)> {
    if win.len() < 13 || win[0..2] != GATE_SIG_HEAD {
        return None;
    }
    let kind = if win[2..4] == GATE_ORIG_JCC {
        GateKind::Unpatched
    } else if win[2..4] == GATE_PATCHED_JMP {
        GateKind::AlreadyPatched
    } else {
        return None;
    };
    let disp32 = i32::from_le_bytes([win[4], win[5], win[6], win[7]]);
    if !(GATE_DISP32_MIN..=GATE_DISP32_MAX).contains(&disp32) {
        return None;
    }
    if win[8] != 0xbe || !matches!(win[9], 3 | 5) || win[10..13] != [0x00, 0x00, 0x00] {
        return None;
    }
    Some((kind, disp32, u32::from(win[9])))
}

fn scan_and_validate_gate(
    sections: &[ExecSlice<'_>],
    size_of_image: u32,
    read_target_4: impl Fn(u32) -> Option<[u8; 4]>,
    verify_seh: impl Fn(u32, u32) -> bool,
) -> GateScanResult {
    let mut found: Option<(u32, GateKind, i32, u32)> = None;
    let mut match_count = 0usize;
    for sec in sections {
        for (offset, win) in sec.bytes.windows(13).enumerate() {
            if let Some((kind, disp32, max_gen)) = match_gate_window(win) {
                let Some(rva) = u32::try_from(offset).ok().and_then(|o| sec.rva.checked_add(o)) else {
                    continue;
                };
                match_count += 1;
                if found.is_none() {
                    found = Some((rva, kind, disp32, max_gen));
                }
            }
        }
    }
    if match_count == 0 {
        return GateScanResult::NotFound;
    }
    if match_count != 1 {
        return GateScanResult::Ambiguous(match_count);
    }

    let (rva, kind, disp32, max_gen) = found.unwrap();
    let Some(patch_rva) = rva.checked_add(2) else {
        return GateScanResult::Invalid("patch RVA overflow");
    };
    let target = i64::from(rva) + 8 + i64::from(disp32);
    if target < 0 || target + 4 > i64::from(size_of_image) {
        return GateScanResult::Invalid("gate branch target is outside module bounds");
    }
    let target_rva = target as u32;
    if read_target_4(target_rva) != Some(GATE_TARGET_CMP_R8D_1) {
        return GateScanResult::Invalid("gate branch target does not start with cmp r8d, 1");
    }
    let Some(seh_end_rva) = target_rva.checked_add(3) else {
        return GateScanResult::Invalid("SEH target RVA overflow");
    };
    if !verify_seh(rva, seh_end_rva) {
        return GateScanResult::Invalid("gate site and branch target do not share valid SEH entries in this image");
    }
    GateScanResult::Found(GateCandidate {
        rva,
        patch_rva,
        disp32,
        target_rva,
        kind,
        max_gen,
    })
}

/// Matches the `nvngx_dlssg.dll` capability gate that computes `DLSSG.MultiFrameCountMax`:
/// `cmp <reg32>, 0x1b0; jl/jb +disp32; mov <dst32>, <3|5>` (or already-patched `eb 04`).
/// Returns `(cmp_len, kind, disp32, mov_prefix_rex_b, mov_opcode, max_gen)`.
fn match_cap_gate_at(bytes: &[u8], off: usize) -> Option<(usize, GateKind, i32, bool, u8, u32)> {
    let rem = bytes.get(off..)?;
    let cmp_len = if rem.len() >= 16 && rem[0] == 0x3d && rem[1..5] == CAP_GATE_ARCH_BLACKWELL {
        5usize
    } else if rem.len() >= 17
        && rem[0] == 0x81
        && (0xf8..=0xff).contains(&rem[1])
        && rem[2..6] == CAP_GATE_ARCH_BLACKWELL
    {
        6usize
    } else if rem.len() >= 18
        && rem[0] == 0x41
        && rem[1] == 0x81
        && (0xf8..=0xff).contains(&rem[2])
        && rem[3..7] == CAP_GATE_ARCH_BLACKWELL
    {
        7usize
    } else {
        return None;
    };

    let jcc = rem.get(cmp_len..cmp_len + 6)?;
    let kind = if jcc[0..2] == CAP_GATE_ORIG_JL || jcc[0..2] == CAP_GATE_ORIG_JB {
        GateKind::Unpatched
    } else if jcc[0..2] == GATE_PATCHED_JMP {
        GateKind::AlreadyPatched
    } else {
        return None;
    };
    let disp32 = i32::from_le_bytes([jcc[2], jcc[3], jcc[4], jcc[5]]);
    if !(GATE_DISP32_MIN..=GATE_DISP32_MAX).contains(&disp32) {
        return None;
    }

    let mov_slice = rem.get(cmp_len + 6..)?;
    let (rex_b, opcode, imm_off) = if mov_slice.len() >= 6
        && mov_slice[0] == 0x41
        && (0xb8..=0xbf).contains(&mov_slice[1])
    {
        (true, mov_slice[1], 2usize)
    } else if mov_slice.len() >= 5 && (0xb8..=0xbf).contains(&mov_slice[0]) {
        (false, mov_slice[0], 1usize)
    } else {
        return None;
    };
    if !matches!(mov_slice[imm_off], 3 | 5) || mov_slice[imm_off + 1..imm_off + 4] != [0x00, 0x00, 0x00] {
        return None;
    }
    Some((cmp_len, kind, disp32, rex_b, opcode, u32::from(mov_slice[imm_off])))
}

fn scan_and_validate_cap_gate(
    sections: &[ExecSlice<'_>],
    size_of_image: u32,
    read_target_6: impl Fn(u32) -> Option<[u8; 6]>,
    verify_seh: impl Fn(u32, u32) -> bool,
) -> GateScanResult {
    let mut found: Option<(u32, usize, GateKind, i32, bool, u8, u32)> = None;
    let mut match_count = 0usize;
    for sec in sections {
        let len = sec.bytes.len();
        if len < 16 {
            continue;
        }
        for offset in 0..=len - 16 {
            // Fast first-byte prefilter: 0x3d (`cmp eax`), 0x81 (`cmp reg32`), 0x41 (`REX.B`).
            let b0 = sec.bytes[offset];
            if b0 != 0x81 && b0 != 0x3d && b0 != 0x41 {
                continue;
            }
            if let Some((cmp_len, kind, disp32, rex_b, opcode, max_gen)) = match_cap_gate_at(sec.bytes, offset) {
                let Some(rva) = u32::try_from(offset).ok().and_then(|o| sec.rva.checked_add(o)) else {
                    continue;
                };
                match_count += 1;
                if found.is_none() {
                    found = Some((rva, cmp_len, kind, disp32, rex_b, opcode, max_gen));
                }
            }
        }
    }
    if match_count == 0 {
        return GateScanResult::NotFound;
    }
    if match_count != 1 {
        return GateScanResult::Ambiguous(match_count);
    }

    let (rva, cmp_len, kind, disp32, rex_b, opcode, max_gen) = found.unwrap();
    let Some(patch_rva) = rva.checked_add(cmp_len as u32) else {
        return GateScanResult::Invalid("cap gate patch RVA overflow");
    };
    let target = i64::from(patch_rva) + 6 + i64::from(disp32);
    let target_len = if rex_b { 6u32 } else { 5u32 };
    if target < 0 || target + i64::from(target_len) > i64::from(size_of_image) {
        return GateScanResult::Invalid("cap gate branch target is outside module bounds");
    }
    let target_rva = target as u32;
    let Some(target_bytes) = read_target_6(target_rva) else {
        return GateScanResult::Invalid("cap gate branch target is not readable");
    };
    let target_matches = if rex_b {
        target_bytes == [0x41, opcode, 0x01, 0x00, 0x00, 0x00]
    } else {
        target_bytes[..5] == [opcode, 0x01, 0x00, 0x00, 0x00]
    };
    if !target_matches {
        return GateScanResult::Invalid("cap gate branch target does not set matching register to 1");
    }
    let Some(seh_end_rva) = target_rva.checked_add(target_len - 1) else {
        return GateScanResult::Invalid("cap gate SEH target RVA overflow");
    };
    if !verify_seh(rva, seh_end_rva) {
        return GateScanResult::Invalid("cap gate site and branch target do not share valid SEH entries in this image");
    }
    GateScanResult::Found(GateCandidate {
        rva,
        patch_rva,
        disp32,
        target_rva,
        kind,
        max_gen,
    })
}

fn is_readable_protect(protect: u32) -> bool {
    use windows_sys::Win32::System::Memory::{
        PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD,
        PAGE_NOCACHE, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOMBINE, PAGE_WRITECOPY,
    };

    if (protect & (PAGE_GUARD | PAGE_NOCACHE | PAGE_WRITECOMBINE)) != 0 {
        return false;
    }
    matches!(
        protect & 0xFF,
        PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE
            | PAGE_EXECUTE_WRITECOPY
    )
}

fn range_is_readable(start: *const u8, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};

    if len == 0 {
        return true;
    }
    let mut cursor = start as usize;
    let Some(end) = cursor.checked_add(len) else {
        return false;
    };
    while cursor < end {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `mbi` is valid stack storage for `VirtualQuery`.
        let queried = unsafe { VirtualQuery(cursor as *const _, &mut mbi, size_of_val(&mbi)) };
        if queried == 0 || mbi.State != MEM_COMMIT || !is_readable_protect(mbi.Protect) {
            return false;
        }
        let region_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if region_end <= cursor {
            return false;
        }
        cursor = region_end;
    }
    true
}

#[derive(Debug, PartialEq, Eq)]
enum PatchOutcome {
    Patched { rva: u32, max_gen: u32 },
    AlreadyPatched { max_gen: u32 },
    GateMissing,
    Rejected(&'static str),
}

/// Calls `f` with the PE image size, optional readable `.pdata` slice, and readable executable
/// sections of `module` using stack-only storage (zero heap allocation, loader-lock safe).
fn with_exec_slices_inline<T>(
    module: windows_sys::Win32::Foundation::HMODULE,
    f: impl FnOnce(u32, Option<&[u8]>, &[ExecSlice<'_>]) -> T,
) -> Result<T, &'static str> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};

    let base = module as *const u8;
    if base.is_null() {
        return Err("null module handle");
    }

    let mut hdr_mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: `hdr_mbi` is valid stack storage for `VirtualQuery`.
    if unsafe { VirtualQuery(base.cast(), &mut hdr_mbi, size_of_val(&hdr_mbi)) } == 0
        || hdr_mbi.State != MEM_COMMIT
        || !is_readable_protect(hdr_mbi.Protect)
    {
        return Err("module header is not readable");
    }
    let hdr_avail = (hdr_mbi.BaseAddress as usize)
        .saturating_add(hdr_mbi.RegionSize)
        .saturating_sub(base as usize)
        .min(0x10_000);
    if hdr_avail < 0x100 {
        return Err("module header region too small");
    }
    // SAFETY: `VirtualQuery` confirmed `hdr_avail` committed readable bytes starting at `base`.
    let header_bytes = unsafe { std::slice::from_raw_parts(base, hdr_avail) };
    let layout = parse_pe_layout_inline(header_bytes).ok_or("invalid PE64 header")?;

    let pdata = layout.exception_dir.and_then(|(ex_rva, ex_size)| {
        let end = ex_rva.checked_add(ex_size)?;
        if end > layout.size_of_image || ex_size > 16 * 1024 * 1024 {
            return None;
        }
        // SAFETY: `ex_rva + ex_size <= size_of_image`, guarded by `range_is_readable`.
        let ptr = unsafe { base.add(ex_rva as usize) };
        if !range_is_readable(ptr, ex_size as usize) {
            return None;
        }
        // SAFETY: `range_is_readable` confirmed every page in `[ptr .. ptr + ex_size]` is committed & readable.
        Some(unsafe { std::slice::from_raw_parts(ptr, ex_size as usize) })
    });

    let mut sections = [ExecSlice { rva: 0, bytes: &[] }; MAX_EXEC_SECTIONS_INLINE];
    let mut count = 0usize;
    for sec in layout.slices() {
        // SAFETY: `sec.rva` is bounded by `size_of_image`, and `range_is_readable` checks pages before slicing.
        let sec_ptr = unsafe { base.add(sec.rva as usize) };
        if !range_is_readable(sec_ptr, sec.size as usize) {
            continue;
        }
        // SAFETY: `range_is_readable` confirmed every page in `[sec_ptr .. sec_ptr + sec.size]` is committed & readable.
        let bytes = unsafe { std::slice::from_raw_parts(sec_ptr, sec.size as usize) };
        sections[count] = ExecSlice { rva: sec.rva, bytes };
        count += 1;
    }
    Ok(f(layout.size_of_image, pdata, &sections[..count]))
}

/// Calls `f` with the PE layout and readable executable sections of `module`.
pub(crate) fn with_exec_slices<T>(
    module: windows_sys::Win32::Foundation::HMODULE,
    f: impl FnOnce(u32, &[ExecSlice<'_>]) -> T,
) -> Result<T, &'static str> {
    with_exec_slices_inline(module, |size_of_image, _pdata, sections| f(size_of_image, sections))
}

/// Validates a committed `PAGE_EXECUTE_READ` range and writes `bytes` under `PAGE_EXECUTE_WRITECOPY`.
pub(crate) fn patch_exec_read_bytes(patch_ptr: *mut u8, bytes: &[u8]) -> Result<(), &'static str> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, VirtualProtect,
        VirtualQuery,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    if bytes.is_empty() {
        return Ok(());
    }
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: `mbi` is valid stack storage for `VirtualQuery`.
    if unsafe { VirtualQuery(patch_ptr.cast(), &mut mbi, size_of_val(&mbi)) } == 0 || mbi.State != MEM_COMMIT {
        return Err("patch page is not committed");
    }
    let remaining = (mbi.BaseAddress as usize)
        .saturating_add(mbi.RegionSize)
        .saturating_sub(patch_ptr as usize);
    if remaining < bytes.len() {
        return Err("patch crosses memory region");
    }
    if (mbi.Protect & 0xFF) != PAGE_EXECUTE_READ || (mbi.Protect & PAGE_GUARD) != 0 {
        return Err("gate page is not PAGE_EXECUTE_READ");
    }
    let mut old_protect = 0u32;
    // SAFETY: `patch_ptr` is within a committed `PAGE_EXECUTE_READ` region of at least `bytes.len()` bytes.
    if unsafe { VirtualProtect(patch_ptr.cast(), bytes.len(), PAGE_EXECUTE_WRITECOPY, &mut old_protect) } == 0 {
        return Err("VirtualProtect(PAGE_EXECUTE_WRITECOPY) failed");
    }
    // SAFETY: `patch_ptr` is committed and writable for `bytes.len()` bytes under `PAGE_EXECUTE_WRITECOPY`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), patch_ptr, bytes.len());
        FlushInstructionCache(GetCurrentProcess(), patch_ptr.cast(), bytes.len());
    }
    let mut restored = 0u32;
    // SAFETY: restores `old_protect` on the patched range.
    unsafe {
        VirtualProtect(patch_ptr.cast(), bytes.len(), old_protect, &mut restored);
    }
    Ok(())
}

fn apply_gate_candidate(base: *const u8, scan: GateScanResult) -> PatchOutcome {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, VirtualQuery,
    };

    let cand = match scan {
        GateScanResult::Found(cand) => cand,
        GateScanResult::NotFound => return PatchOutcome::GateMissing,
        GateScanResult::Ambiguous(_) => return PatchOutcome::Rejected("multiple gate signature matches"),
        GateScanResult::Invalid(why) => return PatchOutcome::Rejected(why),
    };

    // SAFETY: `cand.patch_rva` lies inside a validated executable section of `module`.
    let patch_ptr = unsafe { base.add(cand.patch_rva as usize) }.cast_mut();

    if cand.kind == GateKind::AlreadyPatched {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `mbi` is valid stack storage for `VirtualQuery`.
        if unsafe { VirtualQuery(patch_ptr.cast(), &mut mbi, size_of_val(&mbi)) } == 0 || mbi.State != MEM_COMMIT {
            return PatchOutcome::Rejected("patch page is not committed");
        }
        let base_prot = mbi.Protect & 0xFF;
        if (mbi.Protect & PAGE_GUARD) == 0
            && matches!(base_prot, PAGE_EXECUTE_READ | PAGE_EXECUTE_WRITECOPY | PAGE_EXECUTE_READWRITE)
        {
            return PatchOutcome::AlreadyPatched { max_gen: cand.max_gen };
        }
        return PatchOutcome::Rejected("unexpected page protection on already-patched gate");
    }

    if let Err(why) = patch_exec_read_bytes(patch_ptr, &GATE_PATCHED_JMP) {
        return PatchOutcome::Rejected(why);
    }

    PatchOutcome::Patched {
        rva: cand.rva,
        max_gen: cand.max_gen,
    }
}

/// Inspects and patches both Gate #1 (`ngx_mfg_gate`) and Gate #2 (`cap_mfg_gate` for
/// `DLSSG.MultiFrameCountMax`) in a single pass. When `loader_lock_safe` is true, validates
/// SEH entries strictly via the PE `.pdata` directory without calling `RtlLookupFunctionEntry`
/// and performs zero heap allocations.
fn inspect_and_patch_module_both(
    module: windows_sys::Win32::Foundation::HMODULE,
    loader_lock_safe: bool,
) -> (PatchOutcome, PatchOutcome) {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry;

    let base = module as *const u8;
    let scans = match with_exec_slices_inline(module, |size_of_image, pdata, sections| {
        let verify_seh = |rva: u32, seh_end_rva: u32| -> bool {
            if let Some(pd) = pdata {
                return pdata_contains_both_bytes(pd, rva, seh_end_rva);
            }
            if loader_lock_safe {
                return false;
            }
            let base_u64 = base as u64;
            let mut img_a = 0u64;
            let mut img_b = 0u64;
            // SAFETY: querying SEH unwind metadata for addresses within the loaded module (outside loader lock).
            let fn_a = unsafe { RtlLookupFunctionEntry(base_u64 + u64::from(rva), &mut img_a, std::ptr::null_mut()) };
            // SAFETY: querying SEH unwind metadata for addresses within the loaded module (outside loader lock).
            let fn_b = unsafe { RtlLookupFunctionEntry(base_u64 + u64::from(seh_end_rva), &mut img_b, std::ptr::null_mut()) };
            !fn_a.is_null() && !fn_b.is_null() && img_a == base_u64 && img_b == base_u64
        };

        let gate1 = scan_and_validate_gate(
            sections,
            size_of_image,
            |target_rva| {
                let end = target_rva.checked_add(4)?;
                if end > size_of_image {
                    return None;
                }
                // SAFETY: `target_rva + 4 <= size_of_image`, guarded by `range_is_readable`.
                let ptr = unsafe { base.add(target_rva as usize) };
                if !range_is_readable(ptr, 4) {
                    return None;
                }
                // SAFETY: 4 readable bytes verified by `range_is_readable`.
                Some(unsafe { ptr.cast::<[u8; 4]>().read_unaligned() })
            },
            verify_seh,
        );

        let gate2 = scan_and_validate_cap_gate(
            sections,
            size_of_image,
            |target_rva| {
                let end = target_rva.checked_add(6)?;
                if end > size_of_image {
                    return None;
                }
                // SAFETY: `target_rva + 6 <= size_of_image`, guarded by `range_is_readable`.
                let ptr = unsafe { base.add(target_rva as usize) };
                if !range_is_readable(ptr, 6) {
                    return None;
                }
                // SAFETY: 6 readable bytes verified by `range_is_readable`.
                Some(unsafe { ptr.cast::<[u8; 6]>().read_unaligned() })
            },
            verify_seh,
        );

        (gate1, gate2)
    }) {
        Ok(scans) => scans,
        Err(why) => return (PatchOutcome::Rejected(why), PatchOutcome::Rejected(why)),
    };

    (apply_gate_candidate(base, scans.0), apply_gate_candidate(base, scans.1))
}

fn utf16_contains_ascii_ci(haystack: &[u16], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || haystack.len() < needle_lower.len() {
        return false;
    }
    haystack.windows(needle_lower.len()).any(|win| {
        win.iter()
            .zip(needle_lower)
            .all(|(&c, &n)| c < 128 && (c as u8).to_ascii_lowercase() == n)
    })
}

fn utf16_ends_with_ascii_ci(haystack: &[u16], suffix_lower: &[u8]) -> bool {
    let Some(tail) = haystack.len().checked_sub(suffix_lower.len()).map(|s| &haystack[s..]) else {
        return false;
    };
    tail.iter()
        .zip(suffix_lower)
        .all(|(&c, &n)| c < 128 && (c as u8).to_ascii_lowercase() == n)
}

pub(crate) fn is_dlssg_provider_utf16(full_path: &[u16], file_name: &[u16]) -> bool {
    if utf16_contains_ascii_ci(file_name, b"nvngx_dlssg") {
        return true;
    }
    (utf16_contains_ascii_ci(full_path, b"\\models\\dlssg\\")
        || utf16_contains_ascii_ci(full_path, b"/models/dlssg/"))
        && utf16_ends_with_ascii_ci(file_name, b".bin")
}

pub(crate) fn is_dlssg_provider_path(full_path: &str, file_name: &str) -> bool {
    let file_name_lower = file_name.to_ascii_lowercase();
    if file_name_lower.contains("nvngx_dlssg") {
        return true;
    }
    let full_path_lower = full_path.to_ascii_lowercase();
    (full_path_lower.contains("\\models\\dlssg\\") || full_path_lower.contains("/models/dlssg/"))
        && file_name_lower.ends_with(".bin")
}

#[repr(C)]
struct LdrUnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct LdrDllLoadedNotificationData {
    flags: u32,
    full_dll_name: *const LdrUnicodeString,
    base_dll_name: *const LdrUnicodeString,
    dll_base: *mut std::ffi::c_void,
    size_of_image: u32,
}

const LDR_DLL_NOTIFICATION_REASON_LOADED: u32 = 1;

unsafe extern "system" fn dll_load_notification_callback(
    reason: u32,
    data: *const LdrDllLoadedNotificationData,
    _context: *mut std::ffi::c_void,
) {
    if reason != LDR_DLL_NOTIFICATION_REASON_LOADED || data.is_null() {
        return;
    }
    if !ENABLED_CACHED.load(Ordering::Acquire)
        || EXTERNAL_LOADED.load(Ordering::Acquire)
        || ARCH.load(Ordering::Acquire) != Arch::Ada.to_u8()
    {
        return;
    }
    // SAFETY: `data` is a valid `LDR_DLL_LOADED_NOTIFICATION_DATA` passed by ntdll on load.
    let info = unsafe { &*data };
    if info.dll_base.is_null() || info.full_dll_name.is_null() || info.base_dll_name.is_null() {
        return;
    }
    // SAFETY: `full_dll_name` and `base_dll_name` are valid `UNICODE_STRING` structs from ntdll.
    let (full_us, base_us) = unsafe { (&*info.full_dll_name, &*info.base_dll_name) };
    if full_us.buffer.is_null()
        || base_us.buffer.is_null()
        || (full_us.length & 1) != 0
        || (base_us.length & 1) != 0
        || full_us.length > 4096
        || base_us.length > 1024
    {
        return;
    }
    // SAFETY: bounded UTF-16 slices provided by the Windows loader for the duration of the callback.
    let full = unsafe { std::slice::from_raw_parts(full_us.buffer, usize::from(full_us.length / 2)) };
    let base = unsafe { std::slice::from_raw_parts(base_us.buffer, usize::from(base_us.length / 2)) };
    if !is_dlssg_provider_utf16(full, base) {
        return;
    }

    let (gate1, gate2) = inspect_and_patch_module_both(info.dll_base as _, true);
    let mut patched_any = false;
    match gate1 {
        PatchOutcome::Patched { rva, max_gen } => {
            GATE_MAX_GENERATED.store(max_gen.clamp(1, 5), Ordering::Release);
            GATE_PATCHED.store(true, Ordering::Release);
            GATE_MISSING.store(false, Ordering::Release);
            GATE_REJECTED.store(false, Ordering::Release);
            HOOK_GATE_RVA.store(rva, Ordering::Release);
            patched_any = true;
        }
        PatchOutcome::AlreadyPatched { max_gen } => {
            GATE_MAX_GENERATED.store(max_gen.clamp(1, 5), Ordering::Release);
            GATE_PATCHED.store(true, Ordering::Release);
            GATE_MISSING.store(false, Ordering::Release);
            GATE_REJECTED.store(false, Ordering::Release);
        }
        PatchOutcome::GateMissing | PatchOutcome::Rejected(_) => {}
    }
    match gate2 {
        PatchOutcome::Patched { rva, max_gen } => {
            if !GATE_PATCHED.load(Ordering::Acquire) {
                GATE_MAX_GENERATED.store(max_gen.clamp(1, 5), Ordering::Release);
            }
            CAP_GATE_PATCHED.store(true, Ordering::Release);
            HOOK_CAP_RVA.store(rva, Ordering::Release);
            patched_any = true;
        }
        PatchOutcome::AlreadyPatched { .. } => {
            CAP_GATE_PATCHED.store(true, Ordering::Release);
        }
        PatchOutcome::GateMissing | PatchOutcome::Rejected(_) => {}
    }
    if patched_any {
        HOOK_PATCHED_MODULES.fetch_add(1, Ordering::AcqRel);
    }
}

/// Registers a loader-lock-safe `LdrRegisterDllNotification` callback on Ada (`RTX 40`) so
/// `nvngx_dlssg*.dll` and NVIDIA OTA `.bin` modules have both `ngx_mfg_gate` and `cap_mfg_gate`
/// (`DLSSG.MultiFrameCountMax`) patched the instant they are loaded — BEFORE Streamline's
/// `sl.dlss_g.dll` queries and caches `DLSSG.MultiFrameCountMax` inside `slSetD3DDevice`.
/// No-op on Blackwell, Ampere/Turing, AMD/Intel, when an external unlocker DLL is loaded, or
/// when `LARP_MFG_UNLOCKER` is disabled.
pub fn install_load_hook() {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    let is_enabled = enabled();
    ENABLED_CACHED.store(is_enabled, Ordering::Release);
    if !is_enabled || external_loaded() || arch() != Arch::Ada {
        return;
    }
    if DLL_NOTIFY_COOKIE.get().is_some() {
        return;
    }

    type LdrRegisterDllNotificationFn = unsafe extern "system" fn(
        u32,
        unsafe extern "system" fn(u32, *const LdrDllLoadedNotificationData, *mut std::ffi::c_void),
        *mut std::ffi::c_void,
        *mut *mut std::ffi::c_void,
    ) -> i32;

    let ntdll_wide: [u16; 10] = [
        b'n' as u16, b't' as u16, b'd' as u16, b'l' as u16, b'l' as u16,
        b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
    ];
    // SAFETY: `ntdll.dll` is permanently loaded in every Win32 process.
    let ntdll = unsafe { GetModuleHandleW(ntdll_wide.as_ptr()) };
    if ntdll.is_null() {
        return;
    }
    // SAFETY: querying the documented `LdrRegisterDllNotification` export from `ntdll.dll`.
    let Some(proc) = (unsafe { GetProcAddress(ntdll, c"LdrRegisterDllNotification".as_ptr().cast()) }) else {
        return;
    };
    // SAFETY: signature matches `LdrRegisterDllNotification` from `ntdll.dll`.
    let register: LdrRegisterDllNotificationFn = unsafe { std::mem::transmute(proc) };
    let mut cookie: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: valid callback pointer and out-cookie storage; stays registered for the process lifetime.
    let status = unsafe { register(0, dll_load_notification_callback, std::ptr::null_mut(), &mut cookie) };
    if status == 0 && !cookie.is_null() {
        let _ = DLL_NOTIFY_COOKIE.set(cookie as usize);
        tracing::info!("MFG Unlocker: Ada load-time DLL hook active (patches nvngx_dlssg/OTA before Streamline capability query)");
    } else {
        tracing::warn!(ntstatus = format_args!("{:#010x}", status as u32), "MFG Unlocker: LdrRegisterDllNotification failed");
    }
}

/// Inspects loaded `nvngx_dlssg*.dll` and NVIDIA OTA DLSS-G `.bin` modules and patches the Ada
/// `ngx_mfg_gate` and `cap_mfg_gate` checks when `enabled() && arch() == Arch::Ada` (never patches
/// on `Blackwell` or when an external unlocker DLL is loaded).
pub fn try_unlock_loaded_providers() {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows_sys::Win32::System::ProcessStatus::EnumProcessModules;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let is_enabled = enabled();
    ENABLED_CACHED.store(is_enabled, Ordering::Release);
    if !is_enabled || external_loaded() || arch() != Arch::Ada {
        return;
    }

    // Flush any load-time hook telemetry safely outside the Windows Loader Lock.
    let hook_total = HOOK_PATCHED_MODULES.load(Ordering::Acquire);
    let hook_logged = HOOK_LOGGED_MODULES.swap(hook_total, Ordering::AcqRel);
    if hook_total > hook_logged {
        tracing::info!(
            modules = hook_total,
            gate_rva = format_args!("{:#x}", HOOK_GATE_RVA.load(Ordering::Acquire)),
            cap_gate_rva = format_args!("{:#x}", HOOK_CAP_RVA.load(Ordering::Acquire)),
            cap_patched = CAP_GATE_PATCHED.load(Ordering::Acquire),
            max_x = GATE_MAX_GENERATED.load(Ordering::Acquire).clamp(1, 5) + 1,
            "MFG Unlocker: Ada ngx_mfg_gate + capability gate patched at DLL load"
        );
    }

    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle requiring no close.
    let process = unsafe { GetCurrentProcess() };
    let mut modules: Vec<HMODULE> = vec![std::ptr::null_mut(); 512];
    let mut needed = 0u32;
    loop {
        let cap_bytes = (modules.len() * size_of::<HMODULE>()) as u32;
        // SAFETY: `modules` is writable for `cap_bytes` bytes.
        if unsafe { EnumProcessModules(process, modules.as_mut_ptr(), cap_bytes, &mut needed) } == 0 {
            return;
        }
        let count = (needed as usize) / size_of::<HMODULE>();
        if count <= modules.len() {
            modules.truncate(count);
            break;
        }
        modules.resize(count, std::ptr::null_mut());
    }

    let mut path_buf = [0u16; 1024];
    let mut any_patched = false;
    let mut any_cap_patched = false;
    let mut any_missing = false;
    let mut any_rejected = false;
    let mut discovered_max_gen: Option<u32> = None;

    for module in modules {
        if module.is_null() {
            continue;
        }
        // SAFETY: `module` was returned by `EnumProcessModules`; `path_buf` is valid UTF-16 storage.
        let len = unsafe { GetModuleFileNameW(module, path_buf.as_mut_ptr(), path_buf.len() as u32) };
        if len == 0 {
            continue;
        }
        let full_path = String::from_utf16_lossy(&path_buf[..len as usize]);
        let file_name = full_path
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(full_path.as_str());
        if !is_dlssg_provider_path(&full_path, file_name) {
            continue;
        }

        let (gate1, gate2) = inspect_and_patch_module_both(module, false);
        match gate1 {
            PatchOutcome::Patched { rva, max_gen } => {
                any_patched = true;
                discovered_max_gen = Some(max_gen);
                tracing::info!(
                    module = %file_name,
                    rva = format_args!("{rva:#x}"),
                    max_x = max_gen + 1,
                    "MFG Unlocker: Ada ngx_mfg_gate patched"
                );
            }
            PatchOutcome::AlreadyPatched { max_gen } => {
                any_patched = true;
                discovered_max_gen = Some(max_gen);
                tracing::debug!(
                    module = %file_name,
                    max_x = max_gen + 1,
                    "MFG Unlocker: Ada ngx_mfg_gate already patched"
                );
            }
            PatchOutcome::GateMissing => {
                any_missing = true;
                tracing::warn!(
                    module = %file_name,
                    "MFG Unlocker: nvngx_dlssg lacks multi-frame gate; holding Ada at 2x"
                );
            }
            PatchOutcome::Rejected(why) => {
                any_rejected = true;
                tracing::warn!(
                    module = %file_name,
                    reason = why,
                    "MFG Unlocker: Ada ngx_mfg_gate validation rejected patch; holding safe cap"
                );
            }
        }
        match gate2 {
            PatchOutcome::Patched { rva, max_gen } => {
                any_cap_patched = true;
                tracing::info!(
                    module = %file_name,
                    rva = format_args!("{rva:#x}"),
                    max_x = max_gen + 1,
                    "MFG Unlocker: Ada capability gate (DLSSG.MultiFrameCountMax) patched"
                );
            }
            PatchOutcome::AlreadyPatched { max_gen } => {
                any_cap_patched = true;
                tracing::debug!(
                    module = %file_name,
                    max_x = max_gen + 1,
                    "MFG Unlocker: Ada capability gate already patched"
                );
            }
            PatchOutcome::GateMissing => {
                tracing::debug!(
                    module = %file_name,
                    "MFG Unlocker: Ada capability gate not present in module"
                );
            }
            PatchOutcome::Rejected(why) => {
                tracing::warn!(
                    module = %file_name,
                    reason = why,
                    "MFG Unlocker: Ada capability gate validation rejected patch"
                );
            }
        }
    }

    if any_cap_patched {
        CAP_GATE_PATCHED.store(true, Ordering::Release);
    }
    if any_patched {
        if let Some(max_gen) = discovered_max_gen {
            GATE_MAX_GENERATED.store(max_gen.clamp(1, 5), Ordering::Release);
        }
        GATE_PATCHED.store(true, Ordering::Release);
        GATE_MISSING.store(false, Ordering::Release);
        GATE_REJECTED.store(false, Ordering::Release);
    } else if !GATE_PATCHED.load(Ordering::Acquire) {
        if any_missing {
            GATE_MISSING.store(true, Ordering::Release);
        }
        if any_rejected {
            GATE_REJECTED.store(true, Ordering::Release);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn effective_max_generated_with(
    native_most: u32,
    arch: Arch,
    enabled: bool,
    external: bool,
    gate_patched: bool,
    gate_missing: bool,
    gate_rejected: bool,
    gate_max: u32,
) -> u32 {
    if !enabled && !external {
        return native_most.clamp(1, 5);
    }
    match arch {
        Arch::Ada => {
            if external {
                5
            } else if gate_patched {
                gate_max.clamp(1, 5)
            } else if gate_missing || gate_rejected {
                1
            } else {
                native_most.clamp(1, 5)
            }
        }
        Arch::Blackwell => native_most.clamp(1, 5),
        Arch::AmpereTuring | Arch::Other => {
            if external {
                5
            } else {
                native_most.clamp(1, 5)
            }
        }
    }
}

/// Effective maximum generated frames per title frame (`1` = 2x, `5` = 6x).
pub fn effective_max_generated(native_most: u32) -> u32 {
    effective_max_generated_with(
        native_most,
        arch(),
        enabled(),
        external_loaded(),
        GATE_PATCHED.load(Ordering::Acquire),
        GATE_MISSING.load(Ordering::Acquire),
        GATE_REJECTED.load(Ordering::Acquire),
        GATE_MAX_GENERATED.load(Ordering::Acquire),
    )
}

pub(crate) fn status_note_with(
    arch: Arch,
    enabled: bool,
    external: bool,
    gate_patched: bool,
    gate_missing: bool,
    gate_rejected: bool,
    gate_max: u32,
) -> Option<String> {
    if !enabled && !external {
        return None;
    }
    if external {
        return Some("MFG Unlocker: external DLL active.".to_owned());
    }
    match arch {
        Arch::Ada => {
            if gate_patched {
                let max_x = gate_max.clamp(1, 5) + 1;
                Some(format!("Built-in MFG Unlocker active (Ada gate patched, up to {max_x}x)."))
            } else if gate_rejected {
                Some(
                    "MFG Unlocker: Ada gate validation rejected patch (see log); held at safe cap"
                        .to_owned(),
                )
            } else if gate_missing {
                Some(
                    "MFG Unlocker: nvngx_dlssg.dll lacks multi-frame gate (update DLSS-G to 310.7+); held at 2x"
                        .to_owned(),
                )
            } else {
                Some("Built-in MFG Unlocker active (Ada).".to_owned())
            }
        }
        Arch::Blackwell => Some("Built-in MFG Unlocker active (Blackwell native, up to 6x).".to_owned()),
        Arch::AmpereTuring => {
            Some("Built-in MFG Unlocker active (RTX 30/20 requires external mfg\\winmm.dll for DLSS-G).".to_owned())
        }
        Arch::Other => Some("Built-in MFG Unlocker active.".to_owned()),
    }
}

/// Optional status note for the overlay menu explaining Ada hold, rejection, or active unlocker state.
pub fn status_note() -> Option<String> {
    status_note_with(
        arch(),
        enabled(),
        external_loaded(),
        GATE_PATCHED.load(Ordering::Acquire),
        GATE_MISSING.load(Ordering::Acquire),
        GATE_REJECTED.load(Ordering::Acquire),
        GATE_MAX_GENERATED.load(Ordering::Acquire),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_test_pe(sections: &[(u32, u32, &[u8])], size_of_image: u32) -> Vec<u8> {
        let mut img = vec![0u8; size_of_image as usize];
        // DOS header
        img[0..2].copy_from_slice(&IMAGE_DOS_SIGNATURE.to_le_bytes());
        let nt: usize = 0x80;
        img[0x3C..0x40].copy_from_slice(&(nt as u32).to_le_bytes());
        // NT signature + COFF header
        img[nt..nt + 4].copy_from_slice(&IMAGE_NT_SIGNATURE.to_le_bytes());
        img[nt + 4..nt + 6].copy_from_slice(&IMAGE_FILE_MACHINE_AMD64.to_le_bytes());
        img[nt + 6..nt + 8].copy_from_slice(&(sections.len() as u16).to_le_bytes());
        let opt_size: u16 = 0xF0;
        img[nt + 20..nt + 22].copy_from_slice(&opt_size.to_le_bytes());
        // Optional header (PE32+)
        let opt = nt + 24;
        img[opt..opt + 2].copy_from_slice(&IMAGE_NT_OPTIONAL_HDR64_MAGIC.to_le_bytes());
        img[opt + 56..opt + 60].copy_from_slice(&size_of_image.to_le_bytes());
        img[opt + 60..opt + 64].copy_from_slice(&0x400u32.to_le_bytes());
        // Section headers
        let sec_table = opt + usize::from(opt_size);
        for (i, &(rva, chars, bytes)) in sections.iter().enumerate() {
            let s = sec_table + i * 40;
            let vsize = bytes.len() as u32;
            img[s + 8..s + 12].copy_from_slice(&vsize.to_le_bytes());
            img[s + 12..s + 16].copy_from_slice(&rva.to_le_bytes());
            img[s + 16..s + 20].copy_from_slice(&vsize.to_le_bytes());
            img[s + 36..s + 40].copy_from_slice(&chars.to_le_bytes());
            img[rva as usize..rva as usize + bytes.len()].copy_from_slice(bytes);
        }
        img
    }

    fn scan_pe_bytes(image: &[u8], seh_ok: bool) -> GateScanResult {
        let layout = parse_pe_layout(image).expect("valid test PE");
        let slices: Vec<ExecSlice<'_>> = layout
            .exec_sections
            .iter()
            .map(|sec| ExecSlice {
                rva: sec.rva,
                bytes: &image[sec.rva as usize..sec.rva as usize + sec.size as usize],
            })
            .collect();
        scan_and_validate_gate(
            &slices,
            layout.size_of_image,
            |target_rva| {
                let s = image.get(target_rva as usize..target_rva as usize + 4)?;
                Some([s[0], s[1], s[2], s[3]])
            },
            |_, _| seh_ok,
        )
    }

    fn gate_bytes_with(patched: bool, disp32: i32, max_gen: u8) -> [u8; 13] {
        let jcc = if patched { GATE_PATCHED_JMP } else { GATE_ORIG_JCC };
        let d = disp32.to_le_bytes();
        [
            0x84, 0xd2,
            jcc[0], jcc[1],
            d[0], d[1], d[2], d[3],
            0xbe, max_gen, 0x00, 0x00, 0x00,
        ]
    }

    fn gate_bytes(patched: bool) -> [u8; 13] {
        gate_bytes_with(patched, 0x0103, 5)
    }

    #[test]
    fn pe_gate_finder_unique_match_and_already_patched() {
        let mut text = vec![0x90u8; 0x400];
        let gate_off = 0x40usize;
        text[gate_off..gate_off + 13].copy_from_slice(&gate_bytes(false));
        let target_off = gate_off + 8 + 0x0103;
        text[target_off..target_off + 4].copy_from_slice(&GATE_TARGET_CMP_R8D_1);

        let pe = build_test_pe(&[(0x1000, IMAGE_SCN_MEM_EXECUTE, &text)], 0x2000);
        assert_eq!(
            scan_pe_bytes(&pe, true),
            GateScanResult::Found(GateCandidate {
                rva: 0x1040,
                patch_rva: 0x1042,
                disp32: 0x0103,
                target_rva: 0x1040 + 8 + 0x0103,
                kind: GateKind::Unpatched,
                max_gen: 5,
            })
        );

        // Already patched [0xeb, 0x04] is recognized cleanly.
        let mut text_patched = text.clone();
        text_patched[gate_off..gate_off + 13].copy_from_slice(&gate_bytes(true));
        let pe_patched = build_test_pe(&[(0x1000, IMAGE_SCN_MEM_EXECUTE, &text_patched)], 0x2000);
        assert_eq!(
            scan_pe_bytes(&pe_patched, true),
            GateScanResult::Found(GateCandidate {
                rva: 0x1040,
                patch_rva: 0x1042,
                disp32: 0x0103,
                target_rva: 0x1040 + 8 + 0x0103,
                kind: GateKind::AlreadyPatched,
                max_gen: 5,
            })
        );
    }

    #[test]
    fn pe_gate_finder_supports_4x_310_1_variants_custom_disp32_unaligned_and_seh_end_byte() {
        // 1) DLSS-G 310.1-310.6 (max_gen = 3), custom disp32 = 0x240, odd (unaligned) RVA!
        let mut text = vec![0x90u8; 0x500];
        let gate_off = 0x41usize; // patch_rva = 0x1043 (odd)
        let disp32 = 0x0240i32;
        text[gate_off..gate_off + 13].copy_from_slice(&gate_bytes_with(false, disp32, 3));
        let target_off = gate_off + 8 + disp32 as usize;
        text[target_off..target_off + 4].copy_from_slice(&GATE_TARGET_CMP_R8D_1);
        let pe = build_test_pe(&[(0x1000, IMAGE_SCN_MEM_EXECUTE, &text)], 0x2000);

        let layout = parse_pe_layout(&pe).unwrap();
        let slices: Vec<ExecSlice<'_>> = layout
            .exec_sections
            .iter()
            .map(|sec| ExecSlice {
                rva: sec.rva,
                bytes: &pe[sec.rva as usize..sec.rva as usize + sec.size as usize],
            })
            .collect();
        let observed_seh_end = std::cell::Cell::new(0u32);
        let res = scan_and_validate_gate(
            &slices,
            layout.size_of_image,
            |target_rva| {
                let s = pe.get(target_rva as usize..target_rva as usize + 4)?;
                Some([s[0], s[1], s[2], s[3]])
            },
            |rva, seh_end| {
                assert_eq!(rva, 0x1041);
                observed_seh_end.set(seh_end);
                true
            },
        );
        let expected_target = 0x1041 + 8 + disp32 as u32;
        assert_eq!(observed_seh_end.get(), expected_target + 3);
        assert_eq!(
            res,
            GateScanResult::Found(GateCandidate {
                rva: 0x1041,
                patch_rva: 0x1043,
                disp32,
                target_rva: expected_target,
                kind: GateKind::Unpatched,
                max_gen: 3,
            })
        );

        // 2) Reject disp32 outside 0x10..=0x400 or unsupported max_gen (e.g. 7)
        let mut out_of_range = vec![0x90u8; 0x600];
        out_of_range[0x40..0x40 + 13].copy_from_slice(&gate_bytes_with(false, 0x0401, 5));
        out_of_range[0x100..0x100 + 13].copy_from_slice(&gate_bytes_with(false, 0x0008, 5));
        out_of_range[0x200..0x200 + 13].copy_from_slice(&gate_bytes_with(false, 0x0103, 7));
        let pe_bad = build_test_pe(&[(0x1000, IMAGE_SCN_MEM_EXECUTE, &out_of_range)], 0x2000);
        assert_eq!(scan_pe_bytes(&pe_bad, true), GateScanResult::NotFound);
    }

    #[test]
    fn pe_gate_finder_rejects_duplicates_bad_target_and_seh() {
        // 1) Missing gate -> NotFound (also verify non-executable section is ignored)
        let mut rdata = vec![0u8; 0x300];
        rdata[0x20..0x20 + 13].copy_from_slice(&gate_bytes(false));
        let pe_non_exec = build_test_pe(
            &[
                (0x1000, IMAGE_SCN_MEM_EXECUTE, &[0x90u8; 0x100]),
                (0x2000, 0x4000_0000, &rdata), // IMAGE_SCN_MEM_READ only
            ],
            0x3000,
        );
        assert_eq!(scan_pe_bytes(&pe_non_exec, true), GateScanResult::NotFound);

        // 2) Duplicate matches -> Ambiguous(2)
        let mut dup_text = vec![0x90u8; 0x600];
        dup_text[0x20..0x20 + 13].copy_from_slice(&gate_bytes(false));
        dup_text[0x20 + 8 + 0x103..0x20 + 8 + 0x103 + 4].copy_from_slice(&GATE_TARGET_CMP_R8D_1);
        dup_text[0x200..0x200 + 13].copy_from_slice(&gate_bytes(false));
        dup_text[0x200 + 8 + 0x103..0x200 + 8 + 0x103 + 4].copy_from_slice(&GATE_TARGET_CMP_R8D_1);
        let pe_dup = build_test_pe(&[(0x1000, IMAGE_SCN_MEM_EXECUTE, &dup_text)], 0x2000);
        assert_eq!(scan_pe_bytes(&pe_dup, true), GateScanResult::Ambiguous(2));

        // 3) Wrong instruction at branch target -> Invalid
        let mut bad_target = vec![0x90u8; 0x400];
        bad_target[0x40..0x40 + 13].copy_from_slice(&gate_bytes(false));
        let pe_bad_target = build_test_pe(&[(0x1000, IMAGE_SCN_MEM_EXECUTE, &bad_target)], 0x2000);
        assert!(matches!(scan_pe_bytes(&pe_bad_target, true), GateScanResult::Invalid(_)));

        // 4) SEH unwind mismatch -> Invalid
        let mut valid_text = vec![0x90u8; 0x400];
        valid_text[0x40..0x40 + 13].copy_from_slice(&gate_bytes(false));
        valid_text[0x40 + 8 + 0x103..0x40 + 8 + 0x103 + 4].copy_from_slice(&GATE_TARGET_CMP_R8D_1);
        let pe_seh_fail = build_test_pe(&[(0x1000, IMAGE_SCN_MEM_EXECUTE, &valid_text)], 0x2000);
        assert!(matches!(scan_pe_bytes(&pe_seh_fail, false), GateScanResult::Invalid(_)));
    }

    #[test]
    fn dlssg_provider_path_matches_dll_and_ota_bin() {
        assert!(is_dlssg_provider_path(
            r"C:\Larp\bin\dlss\nvngx_dlssg.dll",
            "nvngx_dlssg.dll"
        ));
        assert!(is_dlssg_provider_path(
            r"C:\ProgramData\NVIDIA\NGX\models\dlssg\versions\190_E658703.bin",
            "190_E658703.bin"
        ));
        assert!(!is_dlssg_provider_path(
            r"C:\ProgramData\NVIDIA\NGX\models\dlss\versions\190_E658703.bin",
            "190_E658703.bin"
        ));
        assert!(!is_dlssg_provider_path(r"C:\Larp\bin\dlss\nvngx_dlss.dll", "nvngx_dlss.dll"));
    }

    #[test]
    fn gpu_architecture_classification() {
        assert_eq!(classify_adapter_description("NVIDIA GeForce RTX 5090"), Arch::Blackwell);
        assert_eq!(classify_adapter_description("nvidia geforce rtx 5070 ti"), Arch::Blackwell);
        assert_eq!(classify_adapter_description("NVIDIA RTX PRO 6000 Blackwell"), Arch::Blackwell);
        assert_eq!(classify_adapter_description("NVIDIA GeForce RTX 4090"), Arch::Ada);
        assert_eq!(classify_adapter_description("NVIDIA GeForce RTX 4060 Laptop GPU"), Arch::Ada);
        assert_eq!(classify_adapter_description("NVIDIA RTX 5000 Ada Generation"), Arch::Ada);
        assert_eq!(classify_adapter_description("NVIDIA RTX 6000 Ada"), Arch::Ada);
        assert_eq!(classify_adapter_description("NVIDIA RTX 2000 Ada Generation"), Arch::Ada);
        assert_eq!(classify_adapter_description("NVIDIA L40S"), Arch::Ada);
        assert_eq!(classify_adapter_description("NVIDIA L40"), Arch::Ada);
        assert_eq!(classify_adapter_description("NVIDIA GeForce RTX 3080"), Arch::AmpereTuring);
        assert_eq!(classify_adapter_description("NVIDIA GeForce RTX 2080 Ti"), Arch::AmpereTuring);
        assert_eq!(classify_adapter_description("NVIDIA RTX A5000"), Arch::AmpereTuring);
        assert_eq!(classify_adapter_description("Quadro RTX 4000"), Arch::AmpereTuring);
        assert_eq!(classify_adapter_description("Quadro RTX 6000"), Arch::AmpereTuring);
        assert_eq!(classify_adapter_description("NVIDIA TITAN RTX"), Arch::AmpereTuring);
        assert_eq!(classify_adapter_description("AMD Radeon RX 7900 XTX"), Arch::Other);
        assert_eq!(classify_adapter_description("Microsoft Basic Display Adapter"), Arch::Other);
    }

    #[test]
    fn effective_max_generated_policy_states() {
        // Off: preserves native limit up to 6x (5 generated), including Blackwell native 6x
        assert_eq!(effective_max_generated_with(0, Arch::Blackwell, false, false, false, false, false, 5), 1);
        assert_eq!(effective_max_generated_with(1, Arch::Ada, false, false, false, false, false, 5), 1);
        assert_eq!(effective_max_generated_with(3, Arch::Blackwell, false, false, false, false, false, 5), 3);
        assert_eq!(effective_max_generated_with(5, Arch::Blackwell, false, false, false, false, false, 5), 5);

        // Blackwell enabled: respects native driver/DLL limit (4x DLL -> 3, 6x DLL -> 5)
        assert_eq!(effective_max_generated_with(1, Arch::Blackwell, true, false, false, false, false, 5), 1);
        assert_eq!(effective_max_generated_with(3, Arch::Blackwell, true, false, false, false, false, 5), 3);
        assert_eq!(effective_max_generated_with(5, Arch::Blackwell, true, false, false, false, false, 5), 5);

        // Ada enabled: gate patched -> discovered gate_max (3 or 5); missing/rejected -> safe hold at 1 (2x)
        assert_eq!(effective_max_generated_with(1, Arch::Ada, true, false, true, false, false, 5), 5);
        assert_eq!(effective_max_generated_with(1, Arch::Ada, true, false, true, false, false, 3), 3);
        assert_eq!(effective_max_generated_with(3, Arch::Ada, true, false, false, true, false, 5), 1);
        assert_eq!(effective_max_generated_with(3, Arch::Ada, true, false, false, false, true, 5), 1);
        assert_eq!(effective_max_generated_with(1, Arch::Ada, true, false, false, false, false, 5), 1);
        assert_eq!(effective_max_generated_with(3, Arch::Ada, true, false, false, false, false, 5), 3);

        // External DLL loaded (Ampere/Turing, Ada even if missing/rejected gate, Other) -> 5 (6x)
        assert_eq!(effective_max_generated_with(1, Arch::AmpereTuring, true, true, false, false, false, 5), 5);
        assert_eq!(effective_max_generated_with(1, Arch::AmpereTuring, false, true, false, false, false, 5), 5);
        assert_eq!(effective_max_generated_with(1, Arch::Ada, true, true, false, true, false, 5), 5);
        assert_eq!(effective_max_generated_with(1, Arch::Ada, true, true, false, false, true, 5), 5);
        assert_eq!(effective_max_generated_with(1, Arch::AmpereTuring, true, false, false, false, false, 5), 1);
        assert_eq!(effective_max_generated_with(5, Arch::AmpereTuring, true, false, false, false, false, 5), 5);
    }

    #[test]
    fn env_parsing_and_status_notes() {
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some(" true ")));
        assert!(parse_enabled(Some("ON")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("false")));
        assert!(!parse_enabled(None));

        assert_eq!(status_note_with(Arch::Blackwell, false, false, false, false, false, 5), None);
        assert_eq!(
            status_note_with(Arch::Ada, true, false, false, true, false, 5).as_deref(),
            Some("MFG Unlocker: nvngx_dlssg.dll lacks multi-frame gate (update DLSS-G to 310.7+); held at 2x")
        );
        assert!(
            status_note_with(Arch::Ada, true, false, false, false, true, 5)
                .as_deref()
                .is_some_and(|s| s.contains("rejected"))
        );
        assert_eq!(
            status_note_with(Arch::Ada, true, false, true, false, false, 5).as_deref(),
            Some("Built-in MFG Unlocker active (Ada gate patched, up to 6x).")
        );
        assert_eq!(
            status_note_with(Arch::Ada, true, false, true, false, false, 3).as_deref(),
            Some("Built-in MFG Unlocker active (Ada gate patched, up to 4x).")
        );
        assert!(status_note_with(Arch::Blackwell, true, false, false, false, false, 5).is_some());
        assert!(status_note_with(Arch::AmpereTuring, false, true, false, false, false, 5).is_some());
    }

    #[test]
    fn cap_gate_finder_matches_all_cmp_encodings_and_rejects_bad_targets() {
        // 1) Exact 310.9.16 pattern: `cmp ebp, 0x1b0; jl +0x9c; mov edi, 5` -> target `mov edi, 1`
        let mut text = vec![0x90u8; 0x300];
        let off = 0x52usize;
        let disp = 0x9ci32;
        let d = disp.to_le_bytes();
        text[off..off + 17].copy_from_slice(&[
            0x81, 0xfd, 0xb0, 0x01, 0x00, 0x00, // cmp ebp, 0x1b0
            0x0f, 0x8c, d[0], d[1], d[2], d[3], // jl +0x9c
            0xbf, 0x05, 0x00, 0x00, 0x00,       // mov edi, 5
        ]);
        let target_off = off + 6 + 6 + disp as usize;
        text[target_off..target_off + 5].copy_from_slice(&[0xbf, 0x01, 0x00, 0x00, 0x00]); // mov edi, 1
        let pe = build_test_pe(&[(0x1000, IMAGE_SCN_MEM_EXECUTE, &text)], 0x2000);
        let layout = parse_pe_layout(&pe).unwrap();
        let slices = [ExecSlice { rva: 0x1000, bytes: &pe[0x1000..0x1000 + text.len()] }];
        let res = scan_and_validate_cap_gate(
            &slices,
            layout.size_of_image,
            |rva| pe.get(rva as usize..rva as usize + 6)?.try_into().ok(),
            |_, _| true,
        );
        assert_eq!(
            res,
            GateScanResult::Found(GateCandidate {
                rva: 0x1052,
                patch_rva: 0x1058,
                disp32: disp,
                target_rva: 0x1058 + 6 + disp as u32,
                kind: GateKind::Unpatched,
                max_gen: 5,
            })
        );

        // 2) Already patched `eb 04` recognized cleanly
        let mut pe_patched = pe.clone();
        pe_patched[0x1058..0x105a].copy_from_slice(&GATE_PATCHED_JMP);
        let slices_p = [ExecSlice { rva: 0x1000, bytes: &pe_patched[0x1000..0x1000 + text.len()] }];
        let res_p = scan_and_validate_cap_gate(
            &slices_p,
            layout.size_of_image,
            |rva| pe_patched.get(rva as usize..rva as usize + 6)?.try_into().ok(),
            |_, _| true,
        );
        assert!(matches!(res_p, GateScanResult::Found(GateCandidate { kind: GateKind::AlreadyPatched, max_gen: 5, .. })));

        // 3) Variant: `cmp eax, 0x1b0; jb +0x40; mov r9d, 3` -> target `mov r9d, 1`
        let mut text2 = vec![0x90u8; 0x200];
        let disp2 = 0x40i32;
        let d2 = disp2.to_le_bytes();
        text2[0x20..0x20 + 17].copy_from_slice(&[
            0x3d, 0xb0, 0x01, 0x00, 0x00,       // cmp eax, 0x1b0
            0x0f, 0x82, d2[0], d2[1], d2[2], d2[3], // jb +0x40
            0x41, 0xb9, 0x03, 0x00, 0x00, 0x00, // mov r9d, 3
        ]);
        let target2 = 0x20 + 5 + 6 + disp2 as usize;
        text2[target2..target2 + 6].copy_from_slice(&[0x41, 0xb9, 0x01, 0x00, 0x00, 0x00]); // mov r9d, 1
        let pe2 = build_test_pe(&[(0x1000, IMAGE_SCN_MEM_EXECUTE, &text2)], 0x2000);
        let slices2 = [ExecSlice { rva: 0x1000, bytes: &pe2[0x1000..0x1000 + text2.len()] }];
        let res2 = scan_and_validate_cap_gate(
            &slices2,
            0x2000,
            |rva| pe2.get(rva as usize..rva as usize + 6)?.try_into().ok(),
            |_, _| true,
        );
        assert!(matches!(res2, GateScanResult::Found(GateCandidate { rva: 0x1020, patch_rva: 0x1025, max_gen: 3, .. })));

        // 4) Mismatched target register (`mov esi, 1` instead of `mov edi, 1`) -> Invalid
        let mut pe_bad = pe.clone();
        pe_bad[0x1000 + target_off] = 0xbe; // esi != edi
        let slices_bad = [ExecSlice { rva: 0x1000, bytes: &pe_bad[0x1000..0x1000 + text.len()] }];
        let res_bad = scan_and_validate_cap_gate(
            &slices_bad,
            layout.size_of_image,
            |rva| pe_bad.get(rva as usize..rva as usize + 6)?.try_into().ok(),
            |_, _| true,
        );
        assert!(matches!(res_bad, GateScanResult::Invalid(_)));
    }

    #[test]
    fn pdata_binary_search_and_utf16_provider_matching() {
        let mut pdata = Vec::new();
        for (begin, end) in [(0x1000u32, 0x1200u32), (0x1500, 0x1800), (0x2000, 0x2100)] {
            pdata.extend_from_slice(&begin.to_le_bytes());
            pdata.extend_from_slice(&end.to_le_bytes());
            pdata.extend_from_slice(&0u32.to_le_bytes());
        }
        assert!(pdata_contains_both_bytes(&pdata, 0x1052, 0x11ff));
        assert!(pdata_contains_both_bytes(&pdata, 0x1500, 0x20ff));
        assert!(!pdata_contains_both_bytes(&pdata, 0x1052, 0x1200)); // end is exclusive
        assert!(!pdata_contains_both_bytes(&pdata, 0x0fff, 0x1052));

        let to_u16 = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        assert!(is_dlssg_provider_utf16(
            &to_u16(r"C:\Games\AMER\bin\dlss\NVNGX_DLSSG.DLL"),
            &to_u16("NVNGX_DLSSG.DLL")
        ));
        assert!(is_dlssg_provider_utf16(
            &to_u16(r"C:\ProgramData\NVIDIA\NGX\models\dlssg\versions\20318480\files\160_E658700.bin"),
            &to_u16("160_E658700.bin")
        ));
        assert!(!is_dlssg_provider_utf16(
            &to_u16(r"C:\ProgramData\NVIDIA\NGX\models\dlss\versions\160.bin"),
            &to_u16("160.bin")
        ));
        assert!(!is_dlssg_provider_utf16(
            &to_u16(r"C:\Games\AMER\bin\dlss\nvngx_dlss.dll"),
            &to_u16("nvngx_dlss.dll")
        ));
    }
}
