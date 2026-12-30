//! Buildings' windows at night (crsN's Nightlight Fix): each room is lit or dark by a rule of its own, the same for its interior seen from
//! near and for the plain window that stands for it far away, and other rooms every night. What the title's programs do besides stays:
//! their light of each colour, glass, fading by the hour and texture.
//!
//! Adapted 2026-12-24 from crsN's crsn-nightlight-fix 3b2cce9 (<https://git.gtahub.st/crsN/crsn-nightlight-fix>,
//! `src/lmb081`, GPL-3.0-or-later).
//!
//! Only where it is asked for ([`with_night_windows`]): everywhere else these programs are translated like any other.
use std::cell::Cell;

use super::super::shader::USER_WINDOW_NIGHT;
use super::{Bin, Cast, Lower, Reg, RootType, V, Why, pred};

/// CS_DistanceWindowEmissivesCulling.
const CULL: u64 = 0xa1f6_cdf8_8749_60a9;

/// What gives a room of windows far away or near its light.
#[derive(Clone, Copy)]
enum Pass {
    /// An interior behind the glass, seen from near.
    Detail(&'static Interior),
    /// The windows far away; where the corner's coordinates are written.
    Distant([(usize, u8); 3]),
    /// The program that picks which of those are drawn.
    Cull,
}

fn pass_of(hash: u64) -> Option<Pass> {
    match hash {
        0x2dee_c721_a63f_e8a5 => Some(Pass::Detail(&SINGLE)),
        0x7bde_fdfd_e461_f6e3 => Some(Pass::Detail(&STANDARD)),
        0xee41_ebc3_eb3f_bbdc => Some(Pass::Detail(&PXM)),
        0x8174_9e9d_e9a4_8b7b => Some(Pass::Distant([(0x13c, 16), (0x144, 15), (0x174, 19)])),
        0x5661_fc67_ffee_fd94 => Some(Pass::Distant([(0x130, 4), (0x138, 2), (0x164, 2)])),
        CULL => Some(Pass::Cull),
        _ => None,
    }
}

thread_local! {
    static ASKED: Cell<bool> = const { Cell::new(false) };
}

/// Translates with `f` on this thread, with the rooms of windows lit by the rule here in the programs that draw them, if `on`. Those
/// programs ask for a word more, [`USER_WINDOW_NIGHT`].
pub fn with_night_windows<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Before(bool);
    impl Drop for Before {
        fn drop(&mut self) {
            ASKED.set(self.0);
        }
    }
    let _before = Before(ASKED.replace(on));
    f()
}

/// What of the program being emitted on this thread is changed.
#[derive(Clone, Copy)]
pub(in super::super) struct Rooms {
    pass: Pass,
    /// The three gains, in the block they were worked out in.
    gains: Option<(usize, [V; 3])>,
}

pub(in super::super) fn current() -> Option<Rooms> {
    let pass = if ASKED.get() { pass_of(super::super::by_hash::current_hash())? } else { return None };
    Some(Rooms { pass, gains: None })
}

/// Where a program that draws interiors works out what is wanted here. These places are those of the title's own code, which never changes: by the place
/// of an instruction and the register it has there, in the order of the world's x, y and z.
struct Interior {
    /// The light's red, green and blue.
    rgb: [usize; 3],
    /// The correction of the place in the window's plane, the camera (negative), and the place on the surface.
    anchors: [[(usize, u8); 3]; 3],
}

// Single-layer interiors (including Chariot) carry position in attr5.
// attr7 in this variant is a basis vector used by the UV correction.
const SINGLE: Interior = Interior {
    rgb: [0x3b64, 0x3b50, 0x3b94],
    anchors: [
        [(0x166c, 77), (0x2d8, 56), (0x290, 54)],
        [(0x1674, 84), (0x2dc, 57), (0x294, 55)],
        [(0x167c, 86), (0x2e0, 58), (0x298, 47)],
    ],
};
const STANDARD: Interior = Interior {
    rgb: [0x48bc, 0x486c, 0x48cc],
    anchors: [
        [(0x1824, 110), (0x1410, 80), (0x300, 17)],
        [(0x182c, 109), (0x140c, 81), (0x304, 18)],
        [(0x1834, 112), (0x1404, 82), (0x308, 76)],
    ],
};
const PXM: Interior = Interior {
    rgb: [0x5874, 0x5848, 0x58ac],
    anchors: [
        [(0x26d8, 110), (0x22c0, 56), (0x1fc, 11)],
        [(0x26ec, 113), (0x22bc, 57), (0x1a8, 12)],
        [(0x26f4, 115), (0x22b4, 58), (0x224, 51)],
    ],
};

impl Lower<'_> {
    fn window_cell(&mut self, p: V, scale: f32) -> V {
        let scale = self.s.m.f32(scale.to_bits());
        let scaled = self.s.m.bin(self.cur, Bin::Mul, p, scale);
        let floor = self.unary(27, scaled);
        self.s.m.cast(self.cur, Cast::FpToSi, floor, self.s.t.i32)
    }

    fn window_mix(&mut self, key: V, value: V, stride: u32) -> V {
        let stride = self.s.m.i32(stride);
        let part = self.s.m.bin(self.cur, Bin::Mul, value, stride);
        self.s.m.bin(self.cur, Bin::Add, key, part)
    }

    fn window_noise(&mut self, key: V, salt: u32) -> V {
        let bias = self.s.m.i32(salt);
        let v = self.window_mix(bias, key, 747796405);
        let n = self.s.m.i32(16);
        let q = self.s.m.bin(self.cur, Bin::LShr, v, n);
        let v = self.s.m.bin(self.cur, Bin::Xor, v, q);
        let m = self.s.m.i32(277803737);
        self.s.m.bin(self.cur, Bin::Mul, v, m)
    }

    fn window_below(&mut self, noise: V, fraction: f64) -> V {
        let limit = self.s.m.i32((fraction * 4294967296.0) as u32);
        self.s.m.cmp(self.cur, pred::IULT, noise, limit)
    }

    fn window_pick(&mut self, condition: V, a: f32, b: f32) -> V {
        let a = self.s.m.f32(a.to_bits());
        let b = self.s.m.f32(b.to_bits());
        self.s.m.select(self.cur, condition, a, b)
    }

    /// What the instruction at `offset` writes, `f`, as it is to be.
    pub(super) fn window_light(&mut self, f: V, offset: usize) -> Result<V, Why> {
        let Some(Rooms { pass, gains: known }) = self.rooms else { return Ok(f) };
        // Both distant programs have a palette path and an inline colour path.
        // Intercept the RGB products before their own distance and fog attenuation.
        let ch = match pass {
            // It sorts the windows' volumes into two lists by four samples of the depth pyramid. Far away that test can drop
            // a whole front that is in sight. The far plane in place of each depth that is a number, in both lists' tests, so
            // that the two still share no window. What is outside the picture, and the depth test of the draw, stay.
            Pass::Cull if matches!(offset, 0xd00 | 0xe74) => {
                let zero = self.s.m.f32(0);
                return Ok(self.s.m.bin(self.cur, Bin::Mul, f, zero));
            }
            Pass::Cull => None,
            Pass::Detail(layout) => layout.rgb.iter().position(|&at| at == offset),
            Pass::Distant(_) => match offset {
                0x6f0 | 0x718 => Some(0),
                0x6f4 | 0x71c => Some(1),
                0x6f8 | 0x720 => Some(2),
                _ => None,
            },
        };
        let Some(ch) = ch else { return Ok(f) };
        let state = self.host_word(RootType::Other(USER_WINDOW_NIGHT), 0, 0);
        // Keep SSA values in their defining block, including on the two
        // alternative distant colour paths.
        let gains = match known {
            Some((block, gains)) if block == self.cur => gains,
            _ => {
                let center = self.window_center(pass)?;
                let mask = self.s.m.i32(0x1ffff);
                let night = self.s.m.bin(self.cur, Bin::And, state, mask);
                let shift = self.s.m.i32(17);
                let upper = self.s.m.bin(self.cur, Bin::LShr, state, shift);
                let mask = self.s.m.i32(0x7f);
                let percent = self.s.m.bin(self.cur, Bin::And, upper, mask);
                let gains = self.emit_window_gains(center, night, percent);
                self.rooms = Some(Rooms { pass, gains: Some((self.cur, gains)) });
                gains
            }
        };
        match pass {
            Pass::Detail(_) | Pass::Cull => Ok(self.s.m.bin(self.cur, Bin::Mul, f, gains[ch])),
            Pass::Distant(_) => {
                let shift = self.s.m.i32(24);
                let fade = self.s.m.bin(self.cur, Bin::LShr, state, shift);
                let fade = self.s.m.cast(self.cur, Cast::UiToFp, fade, self.s.t.f32);
                let unit = self.s.m.f32((1.0f32 / 255.0).to_bits());
                let weight = self.s.m.bin(self.cur, Bin::Mul, fade, unit);
                // A palette entry describes colour, not occupancy. Forcing
                // entry 41 on here creates solid columns only in the far pass.
                let delta = self.s.m.bin(self.cur, Bin::Sub, gains[ch], f);
                let change = self.s.m.bin(self.cur, Bin::Mul, delta, weight);
                Ok(self.s.m.bin(self.cur, Bin::Add, f, change))
            }
        }
    }

    fn window_center(&mut self, pass: Pass) -> Result<[V; 3], Why> {
        let mut center = [self.s.m.f32(0); 3];
        let program = self.x.p;
        let instruction = |at| {
            program
                .blocks
                .iter()
                .flat_map(|b| &b.insts)
                .find(|i| i.machine.offset == at)
                .ok_or("missing window instruction")
        };
        match pass {
            Pass::Cull => return Err("a window's place where none is drawn"),
            Pass::Distant(coords) => {
                // In the vertex programs the volume starts at O and extends
                // along -U and -V. The depth estimate uses -(O + (U+V)/2).
                // Reflect it about O to get O - (U+V)/2, before screen-size
                // expansion, camera transforms or the per-vertex corner choice.
                for (k, (at, reg)) in coords.into_iter().enumerate() {
                    let inst = instruction(at)?;
                    let neg = inst.write(Reg::V(reg)).ok_or("missing projected window")?;
                    let origin = inst
                        .read(Reg::V(20 + k as u8))
                        .ok_or("missing window corner")?;
                    let origin = self.float_of(origin)?;
                    let neg = self.float_of(neg)?;
                    let delta = self.s.m.bin(self.cur, Bin::Add, origin, neg);
                    center[k] = self.s.m.bin(self.cur, Bin::Add, origin, delta);
                }
            }
            Pass::Detail(layout) => {
                // Use the surface position and the in-plane UV correction.
                // Exclude the view vector introduced by refraction and the
                // offset behind the glass used for interior parallax.
                for (k, [(at, reg), (origin, scalar), (attr, attr_reg)]) in
                    layout.anchors.into_iter().enumerate()
                {
                    let cam = instruction(origin)?
                        .read(Reg::S(scalar))
                        .ok_or("missing window origin")?;
                    let relative = instruction(attr)?
                        .write(Reg::V(attr_reg))
                        .ok_or("missing window position")?;
                    let uv = instruction(at)?
                        .write(Reg::V(reg))
                        .ok_or("missing window UV offset")?;
                    let cam = self.float_of(cam)?;
                    let relative = self.float_of(relative)?;
                    let uv = self.float_of(uv)?;
                    let surface = self.s.m.bin(self.cur, Bin::Sub, relative, cam);
                    center[k] = self.s.m.bin(self.cur, Bin::Add, surface, uv);
                }
            }
        }
        Ok(center)
    }

    // Use the same horizontal room anchor in both interior and distant
    // passes. A stairwell spans floors and never changes tenants at midnight.
    // Palette indices alone cannot distinguish it from neighbouring rooms.
    fn stairwell(&mut self, x: V, y: V) -> V {
        // Six-metre bays centred on X multiples of six. The measured pairs
        // (-424.25, -784.25) / (-426.5, -785.75) land in one bay, and
        // the two shafts around (-600, 82) and (-600, 92) stay separate.
        let half = self.s.m.f32(3.0_f32.to_bits());
        let x = self.s.m.bin(self.cur, Bin::Add, x, half);
        let x = self.window_cell(x, 1.0 / 6.0);
        let y = self.window_cell(y, 1.0 / 6.0);
        let key = self.window_mix(x, y, 0x27d4_eb2d);
        // Keep a small fraction of other vertical stacks on for shared
        // areas. Only the measured shafts have explicit assignments.
        let sample = self.window_noise(key, 0x5c12_9a73);
        let mut fixed = self.window_below(sample, 0.012);
        for (i, j) in [(-71_i32, -131_i32), (-100, 13), (-100, 15)] {
            let bay = self
                .s
                .m
                .i32((i as u32).wrapping_add((j as u32).wrapping_mul(0x27d4_eb2d)));
            let hit = self.s.m.cmp(self.cur, pred::EQ, key, bay);
            fixed = self.s.m.bin(self.cur, Bin::Or, fixed, hit);
        }
        fixed
    }

    fn emit_window_gains(&mut self, center: [V; 3], night: V, percent: V) -> [V; 3] {
        let [x, y, z] = center;
        // Use the room-box location for a stable facade palette. Neighbouring
        // boxes share a base colour but can have different lamps and brightness.
        let bx = self.window_cell(x, 1.0 / 120.0);
        let by = self.window_cell(y, 1.0 / 184.0);
        let block = self.window_mix(bx, by, 0x85eb_ca6b);
        let profile = self.window_noise(block, 6157);
        // Thresholds approximate facade families. Keep the two office palettes
        // distinct from the warm, neutral and cool residential sections.
        let cool = self.window_below(profile, 0.29);
        let neutral = self.window_below(profile, 0.47);
        let ice = self.window_below(profile, 0.13);
        let teal = self.window_below(profile, 0.22);
        let gold = self.window_below(profile, 0.635);
        let glass_office = self.s.m.bin(self.cur, Bin::Xor, ice, teal);
        let warm_office = self.s.m.bin(self.cur, Bin::Xor, neutral, gold);
        let office = self.s.m.bin(self.cur, Bin::Or, glass_office, warm_office);

        let cx = self.window_cell(x, 1.0 / 10.0);
        let cy = self.window_cell(y, 1.0 / 10.0);
        // The two meshes can disagree on the sill height by several tenths
        // of a metre. Keep the 3.30 m storeys centered in matching bands
        // instead of letting the old 3.57 m pitch drift through each row.
        let datum = self.s.m.f32(0.30_f32.to_bits());
        let height = self.s.m.bin(self.cur, Bin::Sub, z, datum);
        let cz = self.window_cell(height, 1.0 / 3.30);
        let column = self.window_mix(cx, cy, 0x27d4_eb2d);
        let room = self.window_mix(column, cz, 0x1656_67b1);
        // Stratify each vertical stack into eight equal probability bands.
        // An odd stride visits each band once. This keeps whole stacks from
        // going dark at the default without requiring lists or history buffers.
        let group_mask = self.s.m.i32(!7u32);
        let group = self.s.m.bin(self.cur, Bin::And, cz, group_mask);
        let share = self.window_noise(column, 0xea83_931b);
        let share = self.window_below(share, 0.68);
        let row = self.s.m.bin(self.cur, Bin::And, office, share);
        let key = self.s.m.select(self.cur, row, block, column);
        let stack = self.window_mix(key, group, 0x1656_67b1);
        let nightly = self.window_mix(stack, night, 0x9e37_79b9);
        let seed = self.window_noise(nightly, 0xac56_4b05);
        let rank = self.window_mix(seed, cz, 0x6000_0000);
        let band_mask = self.s.m.i32(0xe000_0000);
        let band = self.s.m.bin(self.cur, Bin::And, rank, band_mask);

        // Independent room jitter inside the band. The slider changes only
        // the cutoff, so raising it never extinguishes or recolours a room.
        let nightly_room = self.window_mix(room, night, 0x9e37_79b9);
        let jitter = self.window_noise(nightly_room, 0x75b3_26a1);
        let tail_mask = self.s.m.i32(0x1fff_ffff);
        let tail = self.s.m.bin(self.cur, Bin::And, jitter, tail_mask);
        let rank = self.s.m.bin(self.cur, Bin::Or, band, tail);
        let shift = self.s.m.i32(8);
        let score = self.s.m.bin(self.cur, Bin::LShr, rank, shift);
        let unit = self.s.m.i32(167_773); // ceil(2^24 / 100), inclusive at 100%
        let limit = self.s.m.bin(self.cur, Bin::Mul, percent, unit);
        let active = self.s.m.cmp(self.cur, pred::IULT, score, limit);

        // Separate fixed lamp colour (high bits) and power (lower bits)
        // from the date. Give offices more uniform lighting along a row.
        let lamp = self.window_noise(room, 0xd1b5_4a35);
        let varied = self.window_below(lamp, 0.245);
        let occasional = self.window_below(lamp, 0.105);
        let exception = self.s.m.select(self.cur, cool, occasional, varied);
        let accent = self.window_below(lamp, 0.046);
        let violet = self.window_below(lamp, 0.012);
        let shift = self.s.m.i32(12);
        let power = self.s.m.bin(self.cur, Bin::Shl, lamp, shift);
        let dim = self.window_below(power, 0.38);
        let subdued = self.window_below(power, 0.79);
        let normal = self.window_pick(dim, 0.20, 0.51);
        let high = self.s.m.f32(1.0_f32.to_bits());
        let home_power = self.s.m.select(self.cur, subdued, normal, high);
        let office_power = self.window_pick(dim, 0.50, 0.96);
        let scale = self.s.m.select(self.cur, office, office_power, home_power);
        let zero = self.s.m.f32(0);
        let scale = self.s.m.select(self.cur, active, scale, zero);
        let fixed = self.stairwell(x, y);
        std::array::from_fn(|ch| {
            let base = self.window_pick(neutral, [0.98, 0.96, 0.93][ch], [1.0, 0.60, 0.255][ch]);
            let blue = self.s.m.f32([0.43_f32, 0.85, 1.0][ch].to_bits());
            let primary = self.s.m.select(self.cur, cool, blue, base);
            let variant = self.window_pick(neutral, [1.0, 0.79, 0.53][ch], [0.90, 0.97, 1.0][ch]);
            let colour = self.s.m.select(self.cur, exception, variant, primary);
            let tint = self.window_pick(violet, [0.91, 0.065, 1.0][ch], [0.105, 0.98, 0.77][ch]);
            let home = self.s.m.select(self.cur, accent, tint, colour);
            let work =
                self.window_pick(glass_office, [0.70, 1.18, 1.06][ch], [1.0, 0.61, 0.24][ch]);
            let colour = self.s.m.select(self.cur, office, work, home);
            let room = self.s.m.bin(self.cur, Bin::Mul, colour, scale);
            let shaft = self.s.m.f32([0.76_f32, 0.93, 0.93][ch].to_bits());
            self.s.m.select(self.cur, fixed, shaft, room)
        })
    }
}
