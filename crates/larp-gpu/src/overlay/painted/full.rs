// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Unified AAA GDI anti-aliased F9 Full telemetry card (100% matched with Native PC F9 Full).
//! Zero VGA bitmap dump, zero developer pool clutter, never clips off the right screen edge.

use super::super::panels;
use super::canvas::{Align, Canvas};
use super::paint::{
    O_ACCENT, O_BAD, O_EDGE, O_FG, O_HEAD, O_LABEL, O_LINE, O_MUTED, O_WARN, O_WHITE, Snapshot,
};
use super::small::scale;

fn pace_ms_col(ms: f64) -> [u8; 3] {
    if ms <= 0.0 {
        O_MUTED
    } else if ms <= 17.5 {
        O_FG
    } else if ms <= 34.5 {
        O_WARN
    } else {
        O_BAD
    }
}

fn vram_col(part: f32) -> [u8; 3] {
    if part > 0.94 {
        O_BAD
    } else if part > 0.80 {
        O_WARN
    } else {
        O_FG
    }
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}

pub(super) fn paint(s: &Snapshot, height: u32) -> Canvas {
    let k = scale(height) * panels::scale();
    let w_ref = 316.0f32;
    let pad = 14.0f32;
    let inside = w_ref - 2.0 * pad;
    let fg_on = s.generation.0 > 1;
    let has_gpu = s.gpu_busy.is_some();
    let has_vram = s.vram.is_some();
    let has_ram = s.ram_bytes > 0;
    let has_comp = s.compiling > 0;

    // Pre-calculate exact reference height so card never clips or leaves empty slack.
    let mut h_ref = 4.0 + 62.0 + 1.0 + 8.0 + 54.0 + 8.0; // accent + header + rule + graph
    h_ref += 22.0; // FRAME GEN row
    h_ref += 3.0 * 21.0; // 1% LOW, 0.1% LOW, MAX FRAME
    if has_gpu || has_vram {
        h_ref += 11.0;
        if has_gpu {
            h_ref += 28.0;
        }
        if has_vram {
            h_ref += 28.0;
        }
    }
    if has_ram || has_comp {
        h_ref += 11.0;
        if has_ram {
            h_ref += 21.0;
        }
        if has_comp {
            h_ref += 21.0;
        }
    }
    h_ref += 10.0;

    let w = (w_ref * k).ceil().max(64.0) as u32;
    let h = (h_ref * k).ceil().max(64.0) as u32;
    let mut c = Canvas::new(w, h);
    c.k = k;

    // 1. Top Crimson #D92136 accent bar + Obsidian Header band (#13151A)
    let mut y = 0.0f32;
    c.fill_rect(0.0, 0.0, w_ref * k, 3.5 * k, O_ACCENT, 0.96);
    y += 3.5;
    c.fill_rect(0.0, y * k, w_ref * k, 62.0 * k, O_HEAD, 0.92);

    // Header Left: Primary FPS readout + frame time underneath
    if s.fps > 0.0 {
        if fg_on {
            let fg_txt = format!("{:.0}", s.screen_fps);
            let fx = c.text(pad * k, (y + 6.0) * k, 28.0 * k, 700, O_FG, 1.0, Align::Left, &fg_txt) / k;
            let nat_txt = format!("({:.0}) fps", s.fps);
            c.text((pad + fx + 5.0) * k, (y + 15.0) * k, 14.0 * k, 600, O_WHITE, 0.95, Align::Left, &nat_txt);
            let shown_ms = if s.screen_fps > 0.0 { 1000.0 / s.screen_fps } else { s.frame_ms };
            c.text(
                pad * k,
                (y + 40.0) * k,
                13.0 * k,
                400,
                O_LABEL,
                0.95,
                Align::Left,
                &format!("{shown_ms:.1} ms  ·  base {:.1} ms", s.frame_ms),
            );
        } else {
            let fps_txt = format!("{:.0}", s.fps);
            let fx = c.text(pad * k, (y + 6.0) * k, 28.0 * k, 700, O_WHITE, 1.0, Align::Left, &fps_txt) / k;
            c.text((pad + fx + 5.0) * k, (y + 15.0) * k, 14.0 * k, 600, O_LABEL, 0.95, Align::Left, "fps");
            c.text(
                pad * k,
                (y + 40.0) * k,
                13.0 * k,
                400,
                O_LABEL,
                0.95,
                Align::Left,
                &format!("{:.1} ms", s.frame_ms),
            );
        }
    } else {
        c.text(pad * k, (y + 12.0) * k, 24.0 * k, 700, O_MUTED, 1.0, Align::Left, "-- fps");
    }

    // Header Right: 3-line compact hardware specs (CPU, GPU + VRAM, RAM)
    let rx = (w_ref - pad) * k;
    let spec_cols = [O_WHITE, O_LABEL, O_MUTED];
    for (idx, line) in s.specs.iter().enumerate() {
        if !line.is_empty() {
            c.text(
                rx,
                (y + 7.0 + idx as f32 * 16.5) * k,
                11.8 * k,
                if idx == 0 { 600 } else { 400 },
                spec_cols[idx],
                0.95,
                Align::Right,
                line,
            );
        }
    }
    y += 62.0;
    c.fill_rect(0.0, y * k, w_ref * k, 1.0 * k, O_LINE, 1.0);
    y += 9.0;

    // 2. Crisp Frametime Bar Graph (60 FPS = 16.7 ms & 30 FPS = 33.3 ms reference lines)
    let graph_h = 52.0f32;
    c.fill_rect(pad * k, y * k, inside * k, graph_h * k, O_HEAD, 0.85);
    let top_ms = 50.0f32;
    let slots = 120usize;
    let bar_w = inside / slots as f32;
    let start_slot = slots.saturating_sub(s.recent_ms.len());
    let slice = if s.recent_ms.len() > slots {
        &s.recent_ms[s.recent_ms.len() - slots..]
    } else {
        &s.recent_ms[..]
    };
    for (i, &ms) in slice.iter().enumerate() {
        let bh = (ms / top_ms).clamp(0.02, 1.0) * (graph_h - 2.0);
        let bx = pad + (start_slot + i) as f32 * bar_w;
        let by = y + graph_h - bh;
        c.fill_rect(bx * k, by * k, (bar_w - 0.35).max(0.8) * k, bh * k, pace_ms_col(f64::from(ms)), 0.92);
    }
    for ref_ms in [1000.0f32 / 60.0, 1000.0f32 / 30.0] {
        let ly = y + graph_h - (ref_ms / top_ms).clamp(0.0, 1.0) * (graph_h - 2.0);
        c.fill_rect(pad * k, ly * k, inside * k, 1.0 * k, O_EDGE, 0.75);
    }
    y += graph_h + 9.0;

    // Helper closures for clean metric rows and progress bars
    let draw_row = |c: &mut Canvas, y_pos: f32, label: &str, val: &str, col: [u8; 3]| {
        c.text(pad * k, y_pos * k, 12.5 * k, 600, O_MUTED, 1.0, Align::Left, label);
        c.text(rx, y_pos * k, 13.0 * k, 600, col, 1.0, Align::Right, val);
    };
    let draw_bar = |c: &mut Canvas, y_pos: f32, part: f32, col: [u8; 3]| {
        c.fill_rect(pad * k, y_pos * k, inside * k, 4.0 * k, O_LINE, 0.95);
        c.fill_rect(pad * k, y_pos * k, (inside * part.clamp(0.0, 1.0)) * k, 4.0 * k, col, 0.98);
    };

    // 3. Frame Gen + Frame Pacing Metrics
    if fg_on {
        let tag = if s.fg_name.is_empty() { "FG" } else { s.fg_name };
        let generated = (s.screen_fps - s.fps).max(0.0);
        draw_row(&mut c, y, "FRAME GEN", &format!("{tag} {:.0} fps  (+{generated:.0})", s.screen_fps), O_FG);
    } else {
        draw_row(&mut c, y, "FRAME GEN", "Off", O_MUTED);
    }
    y += 22.0;

    if s.counted && s.low1_ms > 0.0 {
        draw_row(
            &mut c,
            y,
            "1% LOW",
            &format!("{:.0} fps  ·  {:.1} ms", s.low1_fps, s.low1_ms),
            pace_ms_col(s.low1_ms),
        );
        y += 21.0;
        draw_row(
            &mut c,
            y,
            "0.1% LOW",
            &format!("{:.0} fps  ·  {:.1} ms", s.low01_fps, s.low01_ms),
            pace_ms_col(s.low01_ms),
        );
        y += 21.0;
        draw_row(&mut c, y, "MAX FRAME", &format!("{:.1} ms", s.max_ms), pace_ms_col(s.max_ms));
        y += 21.0;
    } else {
        for label in ["1% LOW", "0.1% LOW", "MAX FRAME"] {
            draw_row(&mut c, y, label, "--", O_MUTED);
            y += 21.0;
        }
    }

    // 4. GPU & VRAM
    if has_gpu || has_vram {
        y += 4.0;
        c.fill_rect(pad * k, y * k, inside * k, 1.0 * k, O_LINE, 0.9);
        y += 7.0;
        if let Some(busy) = s.gpu_busy {
            draw_row(&mut c, y, "GPU", &format!("{busy:.0}%"), O_WHITE);
            draw_bar(&mut c, y + 18.0, busy / 100.0, O_ACCENT);
            y += 28.0;
        }
        if let Some([used, budget]) = s.vram {
            let part = used as f32 / budget.max(1) as f32;
            let col = vram_col(part);
            draw_row(&mut c, y, "VRAM", &format!("{:.1} / {:.1} GB", gb(used), gb(budget)), col);
            draw_bar(&mut c, y + 18.0, part, col);
            y += 28.0;
        }
    }

    // 5. RAM & Live Shader Compilation (only when active)
    if has_ram || has_comp {
        y += 4.0;
        c.fill_rect(pad * k, y * k, inside * k, 1.0 * k, O_LINE, 0.9);
        y += 7.0;
        if has_ram {
            draw_row(&mut c, y, "RAM", &format!("{:.1} GB", gb(s.ram_bytes)), O_WHITE);
            y += 21.0;
        }
        if has_comp {
            draw_row(&mut c, y, "SHADERS", &format!("{} building", s.compiling), O_WARN);
        }
    }

    c
}
