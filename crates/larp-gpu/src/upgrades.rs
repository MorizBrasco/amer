// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! Per-upgrade ON/OFF switches for the local `amer-modern-upg1` build.
//!
//! The AMER launcher clears `LARP_*` from the environment, so the switches
//! are read from `upgrades.ini` next to the executable (`key=0` / `key=1`).
//! A missing file or key means ON. `LARP_UPG_<KEY>` (e.g.
//! `LARP_UPG_DLSS_PREWARM=0`) overrides the file when it is set. None of
//! the switches changes a shader, a pipeline's identity or the manifest.

use std::sync::OnceLock;

/// The switches, in the order they are logged.
const KEYS: [&str; 4] = ["phase_times", "dlss_prewarm", "barrier_memo", "rt_skip_static"];

/// Resolved switches, one per [`KEYS`] entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Upgrades {
    pub phase_times: bool,
    pub dlss_prewarm: bool,
    pub barrier_memo: bool,
    pub rt_skip_static: bool,
}

/// `0`/`1` (also `off`/`on`, `false`/`true`, `no`/`yes`); anything else is
/// ignored so a typo keeps the default.
fn flag(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Some(false),
        "1" | "on" | "true" | "yes" => Some(true),
        _ => None,
    }
}

/// Resolves the switches from the text of `upgrades.ini` (if any) and an
/// environment lookup. Every switch defaults to ON.
fn resolve(ini: Option<&str>, env: impl Fn(&str) -> Option<String>) -> Upgrades {
    let mut on = [true; 4];
    if let Some(ini) = ini {
        for line in ini.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with('[') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let k = k.trim().to_ascii_lowercase();
            if let (Some(i), Some(v)) = (KEYS.iter().position(|&key| key == k), flag(v)) {
                on[i] = v;
            }
        }
    }
    for (i, key) in KEYS.iter().enumerate() {
        if let Some(v) = env(&format!("LARP_UPG_{}", key.to_ascii_uppercase())).as_deref().and_then(flag) {
            on[i] = v;
        }
    }
    Upgrades { phase_times: on[0], dlss_prewarm: on[1], barrier_memo: on[2], rt_skip_static: on[3] }
}

/// The switches of this run, read once.
pub fn get() -> Upgrades {
    static U: OnceLock<Upgrades> = OnceLock::new();
    *U.get_or_init(|| {
        let ini = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("upgrades.ini")))
            .and_then(|path| std::fs::read_to_string(path).ok());
        let u = resolve(ini.as_deref(), |name| std::env::var(name).ok());
        tracing::info!(
            "upgrades: phase_times={} dlss_prewarm={} barrier_memo={} rt_skip_static={}",
            u.phase_times as u8,
            u.dlss_prewarm as u8,
            u.barrier_memo as u8,
            u.rt_skip_static as u8
        );
        u
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_and_keys_mean_on() {
        let all = Upgrades { phase_times: true, dlss_prewarm: true, barrier_memo: true, rt_skip_static: true };
        assert_eq!(resolve(None, |_| None), all);
        assert_eq!(resolve(Some("# nothing\n[upgrades]\nunknown=0\nbarrier_memo=maybe\n"), |_| None), all);
    }

    #[test]
    fn ini_turns_off_and_env_overrides() {
        let ini = "phase_times=0\r\n dlss_prewarm = 0 \nbarrier_memo=1\nrt_skip_static=off\n";
        let u = resolve(Some(ini), |_| None);
        assert_eq!(
            u,
            Upgrades { phase_times: false, dlss_prewarm: false, barrier_memo: true, rt_skip_static: false }
        );
        let u = resolve(Some(ini), |name| (name == "LARP_UPG_DLSS_PREWARM").then(|| "1".into()));
        assert!(u.dlss_prewarm && !u.phase_times);
        let u = resolve(None, |name| (name == "LARP_UPG_BARRIER_MEMO").then(|| "0".into()));
        assert!(!u.barrier_memo && u.rt_skip_static);
    }
}
