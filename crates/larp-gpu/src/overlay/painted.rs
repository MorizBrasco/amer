// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The small performance panel, painted: the frame thread only records frame times ([`frame`]); a
//! thread of its own paints the panel twice a second (GDI, Windows' own fonts) into a picture the
//! overlay blends over the output. The drawing is the author's own, ported from his panels for
//! VIctory and Darner (`painted/*`).

mod canvas;
mod full;
mod paint;
mod small;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use paint::Snapshot;

/// How often the panel is painted anew.
const EVERY: Duration = Duration::from_millis(250);
/// Recent frames retained for the F9 Full frametime bar graph.
const GRAPH_BARS: usize = 120;
/// What the 1 % low is of.
const MINUTE_MS: f64 = 60_000.0;
/// After the panel opens, frames are not counted for this long (the first frames after a load or
/// a switch are not the game's usual ones).
const WARM_MS: f64 = 2000.0;
/// The shortest while a rate is figured over.
const MIN_RATE_MS: f64 = 100.0;

/// The output's size the panel was last asked for, as `width << 32 | height` (0: not yet).
static OUTPUT: AtomicU64 = AtomicU64::new(0);

/// The frames recorded while the panel shows.
struct Recorder {
    start: Instant,
    /// The last minute's counted frames: when each ended (ms since `start`) and its time.
    minute: VecDeque<(f64, f32)>,
    /// Recent frametimes (ms) for the F9 Full bar graph.
    recent: VecDeque<f32>,
    /// The presents' count and the time at the last paint, and the title's frames since.
    counts: (u64, f64, u32),
    last_paint: f64,
    /// When the last frame was noted.
    last_frame: Option<Instant>,
    to_paint: Sender<Snapshot>,
}

static RECORDER: Mutex<Option<Recorder>> = Mutex::new(None);

/// One of the title's frames reached the host's present, while F9 Compact or Full shows.
pub(super) fn frame(presents: u64) {
    let mut held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    let size = super::perf::size();
    if size == super::perf::Size::Off {
        return;
    }
    let r = held.get_or_insert_with(|| Recorder {
        start: Instant::now(),
        minute: VecDeque::new(),
        recent: VecDeque::with_capacity(GRAPH_BARS + 1),
        counts: (presents, 0.0, 0),
        last_paint: -1e9,
        last_frame: None,
        to_paint: painter(),
    });
    let at = Instant::now();
    let now = at.duration_since(r.start).as_secs_f64() * 1000.0;
    let ms = r
        .last_frame
        .replace(at)
        .map_or(0.0, |last| at.duration_since(last).as_secs_f32() * 1000.0);
    r.counts.2 += 1;
    if ms > 0.0 {
        r.recent.push_back(ms);
        while r.recent.len() > GRAPH_BARS {
            r.recent.pop_front();
        }
        if now >= WARM_MS {
            r.minute.push_back((now, ms));
            while r.minute.front().is_some_and(|f| now - f.0 > MINUTE_MS) {
                r.minute.pop_front();
            }
        }
    }
    if now - r.last_paint < EVERY.as_secs_f64() * 1000.0 || now - r.counts.1 < MIN_RATE_MS {
        return;
    }
    r.last_paint = now;
    let snapshot = r.snapshot(now, presents, size == super::perf::Size::Medium);
    let _ = r.to_paint.send(snapshot);
}

/// F9 or the menu changed the panel's size to `size`.
pub(super) fn sized(size: super::perf::Size) {
    let mut held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    if size == super::perf::Size::Off {
        *held = None;
        super::hide_corner();
    } else if let Some(r) = held.as_mut() {
        // Trigger immediate repaint on Small <-> Medium switch while preserving history.
        r.last_paint = -1e9;
    }
}

impl Recorder {
    fn snapshot(&mut self, now: f64, presents: u64, full: bool) -> Snapshot {
        let (presents0, at0, frames) = self.counts;
        let secs = ((now - at0) / 1000.0).max(0.001);
        let title = f64::from(frames) / secs;
        let screen = (presents - presents0) as f64 / secs;
        self.counts = (presents, now, 0);
        let lows = super::perf::frame_lows(self.minute.iter().map(|f| f.1));
        let (times, fg_name, amd, streamline) = super::perf::generation();
        let (_, height) = output();
        let (low1_ms, low01_ms, max_ms) = lows.map_or((0.0, 0.0, 0.0), |[a, b, c]| (f64::from(a), f64::from(b), f64::from(c)));
        let [_, _, _, waiting] = if full { crate::pipeline::host_counts() } else { [0; 4] };
        Snapshot {
            full,
            fps: title,
            frame_ms: if title > 0.0 { 1000.0 / title } else { 0.0 },
            low1_fps: if low1_ms > 0.0 { 1000.0 / low1_ms } else { 0.0 },
            low1_ms,
            low01_fps: if low01_ms > 0.0 { 1000.0 / low01_ms } else { 0.0 },
            low01_ms,
            max_ms,
            generation: (times, amd),
            fg_name,
            screen_fps: if times > 1 && streamline {
                title * f64::from(times)
            } else if times > 1 {
                screen
            } else {
                title
            },
            counted: lows.is_some(),
            recent_ms: if full { self.recent.iter().copied().collect() } else { Vec::new() },
            gpu_busy: if full { super::perf::gpu_busy() } else { None },
            vram: if full { super::perf::live_vram_bytes() } else { None },
            ram_bytes: if full { crate::host::private_bytes() } else { 0 },
            compiling: waiting,
            specs: if full { super::perf::hardware_specs_lines() } else { Default::default() },
            height,
        }
    }
}

fn output() -> (u32, u32) {
    match OUTPUT.load(Ordering::Relaxed) {
        0 => (1920, 1080),
        v => ((v >> 32) as u32, v as u32),
    }
}

/// A painted picture: its size and straight-alpha pixels.
type Strip = Arc<(u32, u32, Vec<[u8; 4]>)>;

/// Starts the painting thread; it ends when the recorder (the sender) goes.
fn painter() -> Sender<Snapshot> {
    let (to, from) = std::sync::mpsc::channel::<Snapshot>();
    let _ = std::thread::Builder::new()
        .name("larp-perf-panel".into())
        .spawn(move || paint_loop(from));
    to
}

fn paint_loop(from: Receiver<Snapshot>) {
    while let Ok(mut s) = from.recv() {
        // Only the newest.
        while let Ok(newer) = from.try_recv() {
            s = newer;
        }
        if RECORDER.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            continue;
        }
        let mut canvas = if s.full {
            full::paint(&s, s.height)
        } else {
            small::paint(&s, s.height)
        };
        let colour = super::panels::background();
        if s.full {
            // AMER 7.0 crisp flat Obsidian card + 1px hairline border (#383C47), matched with Native PC F9 Full.
            let s_op = super::panels::opacity().clamp(0.72, 0.96);
            let (w_u, h_u) = (canvas.w as usize, canvas.h as usize);
            let border = [56.0f32, 60.0, 71.0];
            for (y, row) in canvas.px.chunks_exact_mut(w_u * 4).enumerate() {
                let fy = y as f32 / (h_u.max(2) - 1) as f32;
                let on_y_edge = y == 0 || y + 1 == h_u;
                for (x, p) in row.chunks_exact_mut(4).enumerate() {
                    let on_edge = on_y_edge || x == 0 || x + 1 == w_u;
                    let a = f32::from(p[3]) / 255.0;
                    if on_edge && a < 0.85 {
                        for i in 0..3 {
                            p[i] = (border[i] * s_op).round().min(255.0) as u8;
                        }
                        p[3] = (s_op * 255.0).round().min(255.0) as u8;
                        continue;
                    }
                    let fx = x as f32 / (w_u.max(2) - 1) as f32;
                    let under = s_op * (1.0 - a);
                    for i in 0..3 {
                        let top = colour[0][i] + (colour[1][i] - colour[0][i]) * fx;
                        let bottom = colour[2][i] + (colour[3][i] - colour[2][i]) * fx;
                        let at = top + (bottom - top) * fy;
                        p[i] = (f32::from(p[i]) + under * at).round().min(255.0) as u8;
                    }
                    p[3] = ((a + under) * 255.0).round().min(255.0) as u8;
                }
            }
        } else {
            // S6 Edge-Fade Vignette: soft elliptical shadow fading cleanly to 0 at all edges (zero hard box).
            let base_op = (super::panels::opacity() * 0.92).clamp(0.0, 0.88);
            let (w_f, h_f) = (canvas.w.max(2) as f32, canvas.h.max(2) as f32);
            let (cx, cy) = (w_f * 0.5, h_f * 0.5);
            for (y, row) in canvas.px.chunks_exact_mut((canvas.w * 4) as usize).enumerate() {
                let dy = (y as f32 + 0.5 - cy) / (h_f * 0.5);
                let fy = y as f32 / (h_f - 1.0);
                for (x, p) in row.chunks_exact_mut(4).enumerate() {
                    let dx = (x as f32 + 0.5 - cx) / (w_f * 0.5);
                    let dist = (dx * dx + dy * dy).sqrt();
                    let falloff = (1.0 - dist).clamp(0.0, 1.0).powf(1.65);
                    let s_op = base_op * falloff;
                    if s_op <= 0.0 {
                        continue;
                    }
                    let fx = x as f32 / (w_f - 1.0);
                    let a = f32::from(p[3]) / 255.0;
                    let under = s_op * (1.0 - a);
                    for i in 0..3 {
                        let top = colour[0][i] + (colour[1][i] - colour[0][i]) * fx;
                        let bottom = colour[2][i] + (colour[3][i] - colour[2][i]) * fx;
                        let at = top + (bottom - top) * fy;
                        p[i] = (f32::from(p[i]) + under * at).round().min(255.0) as u8;
                    }
                    p[3] = ((a + under) * 255.0).round().min(255.0) as u8;
                }
            }
        }
        let strip = Arc::new((canvas.w, canvas.h, straight(&canvas.px)));
        // Under the record's lock, which a change of size takes: a picture made as the panel is
        // hidden is not shown after.
        let held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
        let cur = super::perf::size();
        if held.is_some() && ((s.full && cur == super::perf::Size::Medium) || (!s.full && cur == super::perf::Size::Small)) {
            super::show_painted_in_corner(shows(strip));
        }
    }
}

/// The background's colour gradient under a premultiplied picture `w` wide, `strength(row)` (0 to
/// 1) at each row.
#[cfg(test)]
fn shade(px: &mut [u8], w: u32, strength: impl Fn(usize) -> f32) {
    // The colour chosen in the menu, at the picture's corners (top left, top right, bottom left,
    // bottom right).
    let colour = super::panels::background();
    let rows = px.len() / (w as usize * 4).max(1);
    for (y, row) in px.chunks_exact_mut((w * 4) as usize).enumerate() {
        let s = strength(y).clamp(0.0, 1.0);
        if s <= 0.0 {
            continue;
        }
        let fy = y as f32 / rows.max(2).saturating_sub(1) as f32;
        for (x, p) in row.chunks_exact_mut(4).enumerate() {
            let fx = x as f32 / w.max(2).saturating_sub(1) as f32;
            let a = f32::from(p[3]) / 255.0;
            let under = s * (1.0 - a);
            for i in 0..3 {
                let top = colour[0][i] + (colour[1][i] - colour[0][i]) * fx;
                let bottom = colour[2][i] + (colour[3][i] - colour[2][i]) * fx;
                let at = top + (bottom - top) * fy;
                p[i] = (f32::from(p[i]) + under * at).round().min(255.0) as u8;
            }
            p[3] = ((a + under) * 255.0).round() as u8;
        }
    }
}

/// Premultiplied RGBA bytes as straight-alpha pixels.
fn straight(px: &[u8]) -> Vec<[u8; 4]> {
    px.chunks_exact(4)
        .map(|p| {
            let a = p[3];
            if a == 0 {
                [0, 0, 0, 0]
            } else {
                let un =
                    |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
                [un(p[0]), un(p[1]), un(p[2]), a]
            }
        })
        .collect()
}

/// A painter for the overlay giving `strip`, if it was painted for that output.
fn shows(strip: Strip) -> super::Painter {
    let painted_for = output();
    Arc::new(move |w, h| {
        OUTPUT.store((u64::from(w) << 32) | u64::from(h), Ordering::Relaxed);
        // (Whether it fits is the overlay's to say, once squeezed as the picture is.)
        ((w, h) == painted_for && strip.1 > 0).then(|| (strip.0, strip.1, strip.2.clone()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recorder with `frames` counted frames in its last minute, as 10 ms ones.
    fn recorder_with(frames: usize) -> Recorder {
        let (to_paint, _) = std::sync::mpsc::channel();
        Recorder {
            start: Instant::now(),
            minute: (0..frames).map(|i| (i as f64, 10.0)).collect(),
            recent: VecDeque::new(),
            counts: (0, 0.0, 0),
            last_paint: -1e9,
            last_frame: None,
            to_paint,
        }
    }

    /// The 1 % low is shown from 100 frames and includes the whole slow tail.
    #[test]
    fn low_needs_enough_frames() {
        assert!(!recorder_with(0).snapshot(1000.0, 0, false).counted);
        assert!(!recorder_with(1).snapshot(1000.0, 0, false).counted);
        assert!(!recorder_with(99).snapshot(1000.0, 0, false).counted);
        assert!(recorder_with(100).snapshot(1000.0, 0, false).counted);
        let mut r = recorder_with(200);
        r.minute[0].1 = 90.0;
        assert_eq!(r.snapshot(2000.0, 0, false).low1_fps, 20.0);
    }

    /// The panel over a grey picture, at several screens' sizes, written where
    /// `LARP_PANEL_PICTURES` says (nothing is written without it).
    #[test]
    fn pictures() {
        let Some(dir) = std::env::var_os("LARP_PANEL_PICTURES") else {
            return;
        };
        for (w, h) in [
            (1280u32, 720u32),
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
            (2560, 1600),
        ] {
            let s = Snapshot {
                fps: 60.0,
                frame_ms: 16.7,
                low1_fps: 56.0,
                generation: (2, false),
                fg_name: "XeSS",
                screen_fps: 120.0,
                counted: true,
                height: h,
                ..Default::default()
            };
            let mut canvas = small::paint(&s, h);
            shade(&mut canvas.px, canvas.w, |_| {
                0.9 * super::super::panels::opacity()
            });
            let shown = straight(&canvas.px);
            let mut px = vec![[70u8, 80, 90]; (w * h) as usize];
            let (x0, y0) =
                super::super::panels::place((canvas.w, canvas.h), (w, h), (14 * h).div_ceil(941));
            for y in 0..canvas.h.min(h.saturating_sub(y0)) {
                for x in 0..canvas.w.min(w.saturating_sub(x0)) {
                    let [r, g, b, a] = shown[(y * canvas.w + x) as usize];
                    let d = &mut px[((y0 + y) * w + x0 + x) as usize];
                    let mix = |o: u8, c: u8| {
                        ((u32::from(c) * u32::from(a) + u32::from(o) * (255 - u32::from(a))) / 255)
                            as u8
                    };
                    *d = [mix(d[0], r), mix(d[1], g), mix(d[2], b)];
                }
            }
            let mut out = format!("P6 {w} {h} 255\n").into_bytes();
            out.extend(px.iter().flatten());
            std::fs::write(
                std::path::Path::new(&dir).join(format!("small-{w}x{h}.ppm")),
                out,
            )
            .expect("written");
        }
    }
}
