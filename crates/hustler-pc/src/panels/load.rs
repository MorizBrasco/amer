// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What the game costs the PC: how busy its processor and its graphics card are, and the memory of both.
use std::time::{Duration, Instant};

use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};

use super::figures::Figures;
use super::sensors::SensorHub;
use crate::render;

/// Time on all processors together: with this program, with nothing, and all there was.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Spent {
    game: u64,
    idle: u64,
    all: u64,
}

impl Spent {
    fn now() -> Option<Spent> {
        let time = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 7];
        let [born, gone, kernel, user, idle, all_kernel, all_user] = &mut t;
        // SAFETY: plain questions about this process and the system, with room for the answers.
        let known = unsafe { GetProcessTimes(GetCurrentProcess(), born, gone, kernel, user) != 0 && GetSystemTimes(idle, all_kernel, all_user) != 0 };
        // (The kernel's time has the idle time in it.)
        known.then(|| Spent { game: time(t[2]) + time(t[3]), idle: time(t[4]), all: time(t[5]) + time(t[6]) })
    }

    /// How busy the processor was since `before`, in percent: with the game, with everything.
    fn since(self, before: Spent) -> Option<[f32; 2]> {
        let all = self.all.checked_sub(before.all).filter(|&all| all > 0)? as f32;
        let part = |n: u64| (100.0 * n as f32 / all).clamp(0.0, 100.0);
        Some([part(self.game.saturating_sub(before.game)), 100.0 - part(self.idle.saturating_sub(before.idle))])
    }
}

/// What was last asked for, and what came of it.
#[derive(Default)]
pub(super) struct Load {
    spent: Option<(Instant, Spent)>,
    processor: Option<[f32; 2]>,
    sensors: SensorHub,
}

impl Load {
    /// Shorter than this the counts of time say little.
    const OVER: Duration = Duration::from_millis(900);

    /// Puts it all into the figures.
    pub(super) fn fill(&mut self, figures: &mut Figures, now: Instant) {
        match self.spent {
            Some((since, before)) if now.saturating_duration_since(since) >= Self::OVER => {
                if let Some(spent) = Spent::now() {
                    self.processor = spent.since(before);
                    self.spent = Some((now, spent));
                }
            }
            None => self.spent = Spent::now().map(|spent| (now, spent)),
            _ => {}
        }
        figures.processor = self.processor;
        figures.memory = memory();
        let adapter_name = render::card_description_and_memory().map(|(n, _)| n).unwrap_or_default();
        let tele = self.sensors.poll(render::card_vendor(), &adapter_name, now);
        figures.card = render::card_busy().or(tele.gpu_util);
        figures.card_memory = render::card_memory_used();
        figures.waiting = render::pipelines_waiting();
        figures.specs = hardware_specs();
        figures.gpu_watt = tele.gpu_watt;
        figures.gpu_tgp = tele.gpu_tgp;
        figures.gpu_temp = tele.gpu_temp;
        figures.gpu_clock_mhz = tele.gpu_clock_mhz;
        figures.cpu_temp = tele.cpu_temp;
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        s.chars().take(max_chars).collect::<String>().trim_end().to_owned()
    }
}

fn compact_cpu_name(raw: &str) -> String {
    let mut s = raw.split('@').next().unwrap_or(raw).trim().to_owned();
    for pat in ["Intel(R) ", "Core(TM) ", "AMD ", "CPU ", " Processor", " with Radeon Graphics", " w/ Radeon Graphics"] {
        s = s.replace(pat, "");
    }
    let trimmed = s.trim();
    let after_gen = trimmed
        .find(" Gen ")
        .filter(|&idx| idx <= 6 && trimmed[..idx].chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map_or(trimmed, |idx| trimmed[idx + 5..].trim());
    let mut parts: Vec<&str> = after_gen.split_whitespace().collect();
    if parts.last().is_some_and(|w| w.ends_with("-Core") || w.eq_ignore_ascii_case("CPU")) {
        parts.pop();
    }
    truncate_chars(&parts.join(" "), 18)
}

fn compact_gpu_name(raw: &str, vram_bytes: u64) -> String {
    let mut s = raw.trim().to_owned();
    for pat in ["NVIDIA ", "GeForce ", "AMD ", "Radeon(TM) ", "Radeon ", "Intel(R) ", "Arc(TM) ", " Laptop GPU", " Graphics"] {
        s = s.replace(pat, "");
    }
    let short = truncate_chars(&s.split_whitespace().collect::<Vec<_>>().join(" "), 14);
    let vram_gb = (vram_bytes + (512 << 20)) >> 30;
    if vram_gb > 0 { format!("{short} ({vram_gb} GB)") } else { short }
}

fn query_cpu_name() -> String {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let subkey: Vec<u16> = "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0\0".encode_utf16().collect();
    let value: Vec<u16> = "ProcessorNameString\0".encode_utf16().collect();
    let mut buf = [0u16; 256];
    let mut bytes = (buf.len() * size_of::<u16>()) as u32;
    // SAFETY: valid NUL-terminated UTF-16 strings and sized output buffer.
    let status = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut bytes) };
    if status == 0 && bytes >= 2 {
        let n = (bytes as usize / 2).min(buf.len());
        let end = buf[..n].iter().position(|&c| c == 0).unwrap_or(n);
        let clean = compact_cpu_name(&String::from_utf16_lossy(&buf[..end]));
        if !clean.is_empty() {
            return clean;
        }
    }
    "CPU".to_owned()
}

fn query_ram_label() -> String {
    // SAFETY: plain POD struct filled by GlobalMemoryStatusEx.
    let mut mem: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    mem.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `dwLength` initialized to struct size.
    if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 && mem.ullTotalPhys > 0 {
        let gb = (mem.ullTotalPhys + (512 << 20)) >> 30;
        return format!("{gb} GB RAM");
    }
    "RAM".to_owned()
}

fn hardware_specs() -> [String; 3] {
    static SPECS: std::sync::OnceLock<[String; 3]> = std::sync::OnceLock::new();
    SPECS
        .get_or_init(|| {
            let cpu = query_cpu_name();
            let gpu = render::card_description_and_memory()
                .map(|(name, mem)| compact_gpu_name(&name, mem))
                .unwrap_or_else(|| "GPU".to_owned());
            let ram = query_ram_label();
            [cpu, gpu, ram]
        })
        .clone()
}

/// The game's memory (what is its alone, in the PC's memory or put away), and what is free.
fn memory() -> Option<[u64; 2]> {
    let mut game = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: questions about this process and the system; both structures say how large they are.
    unsafe {
        let own = windows::Win32::Foundation::HANDLE(GetCurrentProcess());
        if !K32GetProcessMemoryInfo(own, (&raw mut game).cast::<PROCESS_MEMORY_COUNTERS>(), game.cb).as_bool() {
            return None;
        }
        let mut all: MEMORYSTATUSEX = std::mem::zeroed();
        all.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut all) != 0).then_some([game.PrivateUsage as u64, all.ullAvailPhys])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_processor_is_busy_with_what_is_not_idle() {
        let before = Spent { game: 100, idle: 1000, all: 5000 };
        let now = Spent { game: 1100, idle: 3500, all: 10_000 };
        assert_eq!(now.since(before), Some([20.0, 50.0]));
        assert_eq!(before.since(before), None);
        // (Idle time is counted by itself, and may be a little more than all.)
        assert_eq!(Spent { game: 100, idle: 7000, all: 10_000 }.since(before), Some([0.0, 0.0]));
    }

    #[test]
    fn this_program_has_memory_and_takes_time() {
        let [game, free] = memory().unwrap();
        assert!(game > 1 << 20 && free > 1 << 20, "{game} {free}");
        let (mut load, mut figures, t) = (Load::default(), Figures::default(), Instant::now());
        load.fill(&mut figures, t);
        assert_eq!(figures.processor, None);
        let before = Spent::now().unwrap();
        while Spent::now().unwrap() == before {
            std::hint::spin_loop();
        }
        load.fill(&mut figures, t + Duration::from_secs(1));
        let [game, all] = figures.processor.unwrap();
        assert!((0.0..=100.0).contains(&game) && (0.0..=100.0).contains(&all), "{game} {all}");
    }
}
