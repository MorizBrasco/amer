// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Live diagnostic capture triggered by `F6` when `LARP_CAPTURE=<folder>` is set.
//!
//! Zero overhead when `LARP_CAPTURE` is unset (or while no XeSS FG trace is armed:
//! hot paths only perform a single `Relaxed` atomic load).
//!
//! One keypress of `F6` writes a synchronized diagnostic bundle to `<folder>`:
//! - `<prefix>-targets1..N.bmp` + `<prefix>-targets.txt` (every RT/DS/UAV + exact GPU min/max/mean/NaN-Inf count)
//! - `<prefix>-list.txt` (every Draw/Dispatch/Copy, bound shader hashes, indirect args, and `LEFT tex<id>` stats)
//! - `<prefix>-f<N>.png` (consecutive real-frame backbuffer PNGs for pixel-diff flicker detection)
//! - `<prefix>-xefg.txt` (6-present XeSS FG input & status trace with exact `Tex::id`, camera, jitter, MV scale, reset)
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use super::{frames, pictures, sheet};

const DEFAULT_PNG_FRAMES: u64 = 3;
const MAX_PNG_FRAMES: u64 = 8;
const XEFG_TRACE_PRESENTS: u32 = 6;

static SHOT: AtomicU32 = AtomicU32::new(0);
static XEFG_TRACE_LEFT: AtomicU32 = AtomicU32::new(0);
static TRACE_STATE: Mutex<TraceState> = Mutex::new(TraceState::new());

struct TraceState {
    path: Option<PathBuf>,
    last_upscale: Option<String>,
}

impl TraceState {
    const fn new() -> Self {
        Self { path: None, last_upscale: None }
    }
}

fn folder() -> Option<&'static PathBuf> {
    static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOLDER
        .get_or_init(|| {
            std::env::var_os("LARP_CAPTURE")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
        })
        .as_ref()
}

fn png_count() -> u64 {
    static COUNT: OnceLock<u64> = OnceLock::new();
    *COUNT.get_or_init(|| {
        std::env::var("LARP_CAPTURE_FRAMES")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(DEFAULT_PNG_FRAMES, |n| n.clamp(1, MAX_PNG_FRAMES))
    })
}

/// Fast lock-free check used on the upscaler & XeSS FG hot paths.
#[inline]
pub(crate) fn xefg_tracing() -> bool {
    XEFG_TRACE_LEFT.load(Relaxed) > 0
}

/// Triggered on `F6` keydown: no-op unless `LARP_CAPTURE` is configured.
pub(crate) fn trigger() {
    let Some(dir) = folder() else {
        return;
    };
    trigger_in(dir, frames::so_far(), png_count());
}

fn trigger_in(dir: &Path, now: u64, count: u64) {
    if let Err(e) = fs::create_dir_all(dir) {
        tracing::warn!(path = %dir.display(), error = %e, "DIAG CAPTURE [F6]: cannot create capture folder");
        return;
    }
    let shot = SHOT.fetch_add(1, Relaxed) + 1;
    let prefix = format!("diag-{shot:02}-f{now}");
    let base = dir.join(&prefix);
    sheet::ask(&base);
    for offset in 1..=count {
        let target = now + offset;
        let png_path = dir.join(format!("{prefix}-f{target}.png"));
        pictures::want_frame(&png_path, target);
    }
    let xefg_path = dir.join(format!("{prefix}-xefg.txt"));
    arm_xefg_trace(xefg_path, XEFG_TRACE_PRESENTS, now);
    tracing::info!(
        base = %base.display(),
        png_frames = count,
        xefg_presents = XEFG_TRACE_PRESENTS,
        "DIAG CAPTURE [F6]: armed contact sheet + consecutive PNGs + XeSS FG trace"
    );
}

fn arm_xefg_trace(path: PathBuf, presents: u32, start_frame: u64) {
    let header = format!(
        "# AMER-Hustler F6 Diagnostic Trace | armed_at_frame={start_frame} | presents={presents}\n"
    );
    let _ = fs::write(&path, header);
    let mut state = TRACE_STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.path = Some(path);
    state.last_upscale = None;
    XEFG_TRACE_LEFT.store(presents, Relaxed);
}

/// Records the upscaler's texture IDs, formats, and SharedPool flags during an active F6 trace.
pub(crate) fn note_upscale(summary: String) {
    if !xefg_tracing() {
        return;
    }
    let mut state = TRACE_STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.last_upscale = Some(summary);
}

/// Appends one XeSS FG present record during an active F6 trace and decrements the counter.
pub(crate) fn record_xefg(tag_summary: &str, present_summary: &str) {
    let left = XEFG_TRACE_LEFT.load(Relaxed);
    if left == 0 {
        return;
    }
    let next = left.saturating_sub(1);
    XEFG_TRACE_LEFT.store(next, Relaxed);
    let mut state = TRACE_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(path) = state.path.clone() else {
        return;
    };
    let upscale = state.last_upscale.as_deref().unwrap_or("upscale=none");
    let line = format!("{tag_summary} | {present_summary} | {upscale}\n");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = file.write_all(line.as_bytes());
    }
    if next == 0 {
        state.path = None;
        state.last_upscale = None;
        tracing::info!(path = %path.display(), "DIAG CAPTURE [F6]: XeSS FG trace complete");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xefg_trace_arms_records_upscale_and_disarms_cleanly() {
        let dir = std::env::temp_dir().join(format!("hustler-capture-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let trace = dir.join("diag-01-xefg.txt");

        arm_xefg_trace(trace.clone(), 2, 100);
        assert!(xefg_tracing());
        note_upscale("colour=tex10(f10,shared=false) depth=tex11(f19,shared=false)".into());
        record_xefg("id=1 enabled=true", "shown=2 res=0");
        assert!(xefg_tracing());
        record_xefg("id=2 enabled=true", "shown=2 res=0");
        assert!(!xefg_tracing());
        // Extra record after disarm must be a no-op.
        record_xefg("id=3 enabled=true", "shown=2 res=0");

        let body = fs::read_to_string(&trace).unwrap();
        assert!(body.contains("armed_at_frame=100"));
        assert!(body.contains("id=1 enabled=true | shown=2 res=0 | colour=tex10"));
        assert!(body.contains("id=2 enabled=true | shown=2 res=0 | colour=tex10"));
        assert!(!body.contains("id=3"));
        let _ = fs::remove_dir_all(&dir);
    }
}
