// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! How the game runs, in a corner of the picture: how long its frames take, and what they cost the PC.
use super::page::*;

/// The numbers. Whatever is not known has no line.
#[derive(Clone, Default, Debug)]
pub(super) struct Figures {
    /// How long a frame took on average in the last second (milliseconds, as all of them here).
    pub(super) frame: Option<f32>,
    /// So many frames the screen gets for one of the engine's, where the card generates some between them.
    pub(super) shown: Option<f32>,
    /// Short active frame generator label (`"XeSS"`, `"DLSS"`, `"FSR"`, `"MVFG"`, or `""`).
    pub(super) fg_name: &'static str,
    /// Compact 3-line hardware summary `[CPU, GPU (VRAM), RAM]` (matched 1:1 with Classic F9 Full).
    pub(super) specs: [String; 3],
    /// ... on average the slowest hundredth of the frames of the last minute, the slowest thousandth, and the longest.
    pub(super) slow: Option<[f32; 3]>,
    /// The last frames, one after the other.
    pub(super) last: Vec<f32>,
    /// How busy the graphics card is (percent), and its memory: what the game has of it, and what it may have.
    pub(super) card: Option<f32>,
    pub(super) card_memory: Option<[u64; 2]>,
    /// How busy the processor is: with the game, with everything.
    pub(super) processor: Option<[f32; 2]>,
    /// Ordinary memory: what the game has, and what is free.
    pub(super) memory: Option<[u64; 2]>,
    /// Pipelines that are being made.
    pub(super) waiting: u64,
    /// Universal hardware sensors (NVML / ADL / Afterburner / HWiNFO); `None` when unavailable.
    pub(super) gpu_watt: Option<f32>,
    pub(super) gpu_tgp: Option<f32>,
    pub(super) gpu_temp: Option<f32>,
    pub(super) gpu_clock_mhz: Option<u32>,
    pub(super) cpu_temp: Option<f32>,
}

/// Columns of the graph.
const COLUMNS: usize = 200;

impl Figures {
    /// What the times of the last minute's frames say, the oldest first.
    pub(super) fn of_frames(times: &[f32]) -> Figures {
        let mut second = 0.0;
        let recent = times.iter().rev().take_while(|&&t| {
            let within = second < 1000.0;
            second += t;
            within
        });
        let recent: Vec<_> = recent.copied().collect();
        let mean = |of: &[f32]| of.iter().sum::<f32>() / of.len() as f32;
        let mut sorted = times.to_vec();
        sorted.sort_by(|a, b| b.total_cmp(a));
        let slowest = |part: usize| mean(&sorted[..sorted.len().div_ceil(part)]);
        Figures {
            frame: (!recent.is_empty()).then(|| mean(&recent)),
            slow: (!sorted.is_empty()).then(|| [slowest(100), slowest(1000), sorted[0]]),
            last: times[times.len().saturating_sub(COLUMNS)..].to_vec(),
            ..Figures::default()
        }
    }

    /// Frames a second on the screen, and how many of them are generated.
    fn with_generated(&self) -> Option<[f32; 2]> {
        let real = 1000.0 / self.frame.filter(|&ms| ms > 0.0)?;
        let shown = real * self.shown?;
        Some([shown, (shown - real).max(0.0)])
    }

    /// The panel: all of it, or only how fast the game runs.
    pub(super) fn page(&self, all: bool) -> Page {
        if all { self.whole() } else { self.short() }
    }

    /// AMER S6 Edge-Fade Vignette + ms (100% matched with Classic & Legacy F9 Small):
    /// zero hard box, large green output FPS `90` + smaller warm-yellow native `(45)` + muted `fps`
    /// (or warm-yellow `60 fps` when FG is off), plus thin Capcom Wine bar and `11.1 ms` below.
    fn short(&self) -> Page {
        let pad_x = 1.85;
        let pad_top = 0.88;
        let pad_bot = 0.92;
        let row1_h = 2.60;
        let sub_y = pad_top + 2.75;
        let row2_h = 1.25;

        let real_fps = self.frame.filter(|&ms| ms > 0.0).map(|ms| 1000.0 / ms);
        let fg = self.with_generated();
        let (big_txt, big_col, nat_txt) = if let Some([shown, _]) = fg {
            let nat = real_fps.map_or("(-)".into(), |r| format!("({r:.0})"));
            (format!("{shown:.0}"), S6_FG, Some(nat))
        } else {
            let txt = real_fps.map_or("-".into(), |r| format!("{r:.0}"));
            (txt, S6_NATIVE, None)
        };
        let shown_ms = if let Some([shown, _]) = fg {
            (shown > 0.0).then(|| 1000.0 / shown)
        } else {
            self.frame.filter(|&ms| ms > 0.0)
        };
        let ms_txt = shown_ms.map_or("-".into(), |ms| format!("{ms:.1}"));

        // Compute tight dynamic horizontal layout (condensed digits ~0.44 em/char, Segoe labels ~0.55 em/char)
        let big_w = (big_txt.len() as f32 * 0.44 * 2.45).max(1.15);
        let mut x1 = pad_x + big_w + 0.40;
        let nat_at = nat_txt.as_ref().map(|nat| {
            let at = x1;
            let w = (nat.len() as f32 * 0.41 * 1.40).max(1.40);
            x1 += w + 0.36;
            (at, w)
        });
        let fps_at = x1;
        let row1_end = fps_at + 1.75;

        let ms_at = pad_x + 0.72;
        let ms_w = (ms_txt.len() as f32 * 0.43 * 1.18).max(1.10);
        let ms_unit_at = ms_at + ms_w + 0.28;
        let row2_end = ms_unit_at + 1.55;

        let total_w = row1_end.max(row2_end) + pad_x;
        let mut p = Page::wide(total_w);
        p.vignette = true;
        p.more(pad_top + 2.75 + row2_h + pad_bot);

        // Row 1: large output FPS + optional smaller native (in parens) + muted "fps"
        p.words([pad_x, pad_top], [big_w + 1.0, row1_h], big_txt, How::of(big_col).em(2.45).heading());
        if let (Some(nat), Some((at, w))) = (nat_txt, nat_at) {
            p.words([at, pad_top + 0.82], [w + 0.9, 1.55], nat, How::of(S6_NATIVE).em(1.40).heading());
        }
        p.words([fps_at, pad_top + 1.02], [2.2, 1.35], "fps", How::of(S6_LABEL).em(1.12));

        // Row 2: thin Capcom Wine accent bar (#da6084) + frametime ms
        p.fill([pad_x + 0.06, sub_y + 0.16], [0.22, 0.94], S6_WINE);
        p.words([ms_at, sub_y], [ms_w + 0.8, row2_h], ms_txt, How::of(S6_WHITE).em(1.18).heading());
        p.words([ms_unit_at, sub_y + 0.08], [1.9, row2_h - 0.1], "ms", How::of(S6_LABEL).em(1.00));
        p
    }

    fn whole(&self) -> Page {
        const WIDTH: f32 = 20.6;
        const MARGIN: f32 = 0.85;
        const INSIDE: f32 = WIDTH - 2.0 * MARGIN;
        let mut p = Page::wide(WIDTH);
        // Top Crimson accent strip + Header (FPS/ms left, 3-line hardware specs right — 1:1 with Classic F9 Full)
        let y0 = p.more(0.20);
        p.fill([0.0, y0], [WIDTH, 0.20], ACCENT);
        let has_specs = self.specs.iter().any(|s| !s.is_empty());
        let head_h = if has_specs { 3.55 } else { 2.55 };
        let y = p.more(head_h);
        p.fill([0.0, y], [WIDTH, head_h], HEAD);
        if has_specs {
            let left_w = INSIDE * 0.50;
            if let Some([shown, _]) = self.with_generated() {
                p.words([MARGIN, y + 0.15], [left_w, 2.0], format!("{shown:.0} ({:.0}) fps", self.frame.map_or(0.0, |ms| 1000.0 / ms.max(0.001))), How::of(GOOD).em(1.45).heading());
                p.words([MARGIN, y + 2.15], [left_w, 1.25], format!("{:.1} ms", 1000.0 / shown.max(0.001)), How::of(QUIET).em(0.88));
            } else {
                p.words([MARGIN, y + 0.15], [left_w, 2.0], rate(self.frame), How::of(TEXT).em(1.65).heading());
                p.words([MARGIN, y + 2.15], [left_w, 1.25], time(self.frame), How::of(QUIET).em(0.92));
            }
            let spec_cols = [TEXT, QUIET, MUTED];
            for (idx, line) in self.specs.iter().enumerate() {
                if !line.is_empty() {
                    let how = How::of(spec_cols[idx]).em(0.76).at(Side::Right);
                    p.words([MARGIN + left_w, y + 0.28 + idx as f32 * 1.0], [INSIDE - left_w, 1.0], line.clone(), if idx == 0 { how.bold() } else { how });
                }
            }
        } else {
            p.words([MARGIN, y], [INSIDE, head_h], rate(self.frame), How::of(TEXT).em(1.75).heading());
            p.words([MARGIN, y], [INSIDE, head_h], time(self.frame), How::of(QUIET).em(1.12).at(Side::Right));
        }
        p.rule(0.0);
        p.more(0.45);
        // Frametime graph (60 FPS & 30 FPS reference lines)
        let y = p.more(3.25);
        let numbers = [vec![0.0; COLUMNS - self.last.len().min(COLUMNS)], self.last.clone()].concat();
        p.fill([MARGIN, y], [INSIDE, 3.0], HEAD);
        p.marks.push(Mark::Columns { at: [MARGIN, y], size: [INSIDE, 3.0], numbers, top: 50.0, lines: vec![1000.0 / 60.0, 1000.0 / 30.0], colour: pace });
        let line = |p: &mut Page, what: &str, value: String, colour: Colour| {
            let y = p.more(1.38);
            p.words([MARGIN, y], [INSIDE, 1.38], what, How::of(MUTED).em(0.90).heading());
            p.words([MARGIN, y], [INSIDE, 1.38], value, How::of(colour).em(0.95).at(Side::Right));
        };
        let bar = |p: &mut Page, part: f32, colour: Colour| {
            let y = p.more(0.52);
            p.fill([MARGIN, y], [INSIDE, 0.24], LINE);
            p.fill([MARGIN, y], [INSIDE * part.clamp(0.0, 1.0), 0.24], colour);
        };
        if let Some([shown, generated]) = self.with_generated() {
            let tag = if self.fg_name.is_empty() { "FG" } else { self.fg_name };
            line(&mut p, "FRAME GEN", format!("{tag} {shown:.0} fps  (+{generated:.0})"), GOOD);
        } else {
            line(&mut p, "FRAME GEN", "Off".into(), MUTED);
        }
        if let Some([hundredth, thousandth, longest]) = self.slow {
            for (what, t) in [("1% LOW", hundredth), ("0.1% LOW", thousandth), ("MAX FRAME", longest)] {
                line(&mut p, what, format!("{}  ·  {}", rate(Some(t)), time(Some(t))), pace(t));
            }
        }
        if self.card.is_some() || self.card_memory.is_some() {
            p.more(0.32);
            p.rule(MARGIN);
            p.more(0.28);
        }
        if let Some(busy) = self.card {
            line(&mut p, "GPU", format!("{busy:.0}%"), TEXT);
            bar(&mut p, busy / 100.0, ACCENT);
        }
        if let Some([has, may]) = self.card_memory {
            let part = has as f32 / may.max(1) as f32;
            line(&mut p, "VRAM", format!("{} / {}", gigabytes(has), gigabytes(may)), full(part));
            bar(&mut p, part, full(part));
        }
        if self.processor.is_some() || self.memory.is_some() {
            p.more(0.32);
            p.rule(MARGIN);
            p.more(0.28);
        }
        if let Some([game, everything]) = self.processor {
            line(&mut p, "CPU", format!("{game:.0}%  (sys {everything:.0}%)"), TEXT);
        }
        if let Some([has, free]) = self.memory {
            line(&mut p, "RAM", format!("{}  ·  {} free", gigabytes(has), gigabytes(free)), if free < 1 << 30 { WARN } else { TEXT });
        }
        if self.waiting > 0 {
            line(&mut p, "SHADERS", format!("{} building", self.waiting), WARN);
        }
        p.more(0.55);
        p
    }
}

fn rate(ms: Option<f32>) -> String {
    ms.filter(|&ms| ms > 0.0).map_or("- fps".into(), |ms| format!("{:.0} fps", 1000.0 / ms))
}

fn time(ms: Option<f32>) -> String {
    ms.map_or("- ms".into(), |ms| format!("{ms:.1} ms"))
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / f64::from(1 << 30))
}

/// (A little more than a sixtieth and a thirtieth of a second: a limit of so many frames is not held to the microsecond.)
fn pace(ms: f32) -> Colour {
    match ms {
        ..=17.5 => GOOD,
        ..=34.5 => WARN,
        _ => BAD,
    }
}

fn full(part: f32) -> Colour {
    match part {
        ..=0.9 => TEXT,
        ..=1.0 => WARN,
        _ => BAD,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_second_and_the_slowest_frames_of_a_minute() {
        // A minute of sixty a second, of which three frames are late, then a second of a hundred.
        let mut times = vec![1000.0 / 60.0; 3600];
        (times[7], times[900], times[1800]) = (300.0, 60.0, 90.0);
        times.extend([10.0; 100]);
        let f = Figures::of_frames(&times);
        assert_eq!(f.frame, Some(10.0));
        let [hundredth, thousandth, longest] = f.slow.unwrap();
        // Thirty-seven of 3700, and four.
        let usual = 1000.0 / 60.0;
        assert!((hundredth - (450.0 + 34.0 * usual) / 37.0).abs() < 1e-2, "{hundredth}");
        assert!((thousandth - (450.0 + usual) / 4.0).abs() < 1e-2, "{thousandth}");
        assert_eq!((longest, f.last.len()), (300.0, COLUMNS));
        // One frame longer than a second is the last second's; and before the first there is nothing.
        assert_eq!(Figures::of_frames(&[5.0, 2000.0]).frame, Some(2000.0));
        let none = Figures::of_frames(&[]);
        assert!(none.frame.is_none() && none.slow.is_none() && none.last.is_empty());
    }

    #[test]
    fn generated_frames_are_counted_beside_the_engines() {
        let mut f = Figures::of_frames(&[25.0; 100]);
        assert_eq!(f.with_generated(), None);
        f.shown = Some(3.0);
        f.fg_name = "XeSS";
        let short = f.page(false);
        assert!(short.vignette);
        assert_eq!(short.text(), ["120", "(40)", "fps", "8.3", "ms"]);
        let all = f.page(true).text().join("|");
        assert!(all.starts_with("40 fps|") && all.contains("FRAME GEN|XeSS 120 fps  (+80)"), "{all}");
        // The driver may show fewer than there are.
        f.shown = Some(0.5);
        assert_eq!(f.with_generated(), Some([20.0, 0.0]));
    }

    #[test]
    fn only_what_is_known_has_a_line() {
        let mut f = Figures::of_frames(&[20.0; 100]);
        let short = f.page(false);
        assert!(short.vignette);
        assert_eq!(short.text(), ["50", "fps", "20.0", "ms"]);
        let few = f.page(true);
        assert!(!few.text().iter().any(|&t| t == "GPU" || t == "VRAM" || t == "RAM"), "{:?}", few.text());
        f.card = Some(97.4);
        f.card_memory = Some([11 << 30, 10 << 30]);
        f.processor = Some([41.6, 55.0]);
        f.memory = Some([13 << 30, 512 << 20]);
        f.waiting = 12;
        let all = f.page(true);
        for said in ["97%", "11.0 GB / 10.0 GB", "42%  (sys 55%)", "13.0 GB  ·  0.5 GB free", "12 building"] {
            assert!(all.text().contains(&said), "{said}: {:?}", all.text());
        }
        assert!(all.size[1] > few.size[1]);
        let colour = |of: &str| all.marks.iter().find_map(|m| if let Mark::Words { text, how, .. } = m { (text == of).then_some(how.colour) } else { None });
        assert_eq!((colour("11.0 GB / 10.0 GB"), colour("13.0 GB  ·  0.5 GB free")), (Some(BAD), Some(WARN)));
        // Without a frame there are no numbers, and nothing is divided by nought.
        assert_eq!(Figures::default().page(false).text(), ["-", "fps", "-", "ms"]);
        Figures::default().page(true);
    }
}
