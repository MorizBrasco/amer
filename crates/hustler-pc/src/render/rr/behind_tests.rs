// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What is kept behind the engine's programs for Ray Reconstruction, in a context a test makes up; and the card says whether it is what they wrote.
use super::super::super::records::{self, NOWHERE};
use super::super::super::resources::Name;
use super::super::super::rr::card_tests::whole;
use super::super::super::rr::copies::{Kind, Markers};
use super::super::super::rr::gbuffer::Named;
use super::super::super::rr::{self, finish, hit, layers, objects, skin};
use super::*;
use crate::engine::reflections::tests::At;

/// The programs of the engine's.
const DISTANCES: u64 = 0x7188_3e40_620a_567a;
const MIRROR_DEPTHS: u64 = 0x4031_c6c0_5fa7_ec48;
const FINISH: u64 = 0xf0c9_1b4d_2578_f5bf;
const WATER: u64 = 0x0494_59e0_c78e_0d50;
const WATER_RAYS: u64 = 0x441c_0b39_40dd_fa2d;
const GLASS: u64 = 0x1069_ceb5_74bc_92ca;
const TRACED: u64 = 0x6d7f_e774_5ab9_c6d8;
/// One that writes over what they wrote.
const LATER: u64 = 0x56;

const SIDE: [u32; 2] = [8, 8];

/// Writes a number into the texture at entry 2 of its second table, larger by one from point to point.
const COUNTS: &str = "
    cbuffer W : register(b0) { uint4 w[1]; };
    RWTexture2D<float4> to : register(u0, space2);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) { to[p] = asfloat(w[0].x) + p.x + 8 * p.y; }";
const DOES_LITTLE: &str = "
    RWByteAddressBuffer o : register(u4, space1);
    [numthreads(1, 1, 1)] void main() { o.Store(0, 1); }";

/// A picture of the engine's: its object and our texture.
struct Picture {
    api: usize,
    tex: Arc<Tex>,
}

impl Picture {
    fn named(&self) -> Named {
        Named::new(self.api, &self.tex)
    }
}

struct Stage {
    d: Desk,
    /// The engine's program object for each of ours, by its hash.
    programs: Vec<(u64, usize)>,
    /// The persistent record that was written last.
    last: u32,
}

impl Stage {
    fn new() -> Option<Stage> {
        let (counts, little) = (compiled("cs_6_0", COUNTS)?, compiled("cs_6_0", DOES_LITTLE)?);
        let b = u32::from(TABLE_B);
        let writes = Data { words: vec![[0, u32::from(CONSTANTS), FROM_CONSTANTS, 0]], uavs: vec![[0, b, 2, 2]], ..Data::of(COMPUTE) }.written();
        let nothing = Data { roots: [vec![], vec![], vec![ROOT_UAV]], ..Data::of(COMPUTE) }.written();
        let all = [DISTANCES, LATER, MIRROR_DEPTHS, FINISH, WATER, WATER_RAYS, GLASS, TRACED];
        let programs: Vec<_> = all.iter().map(|&h| if matches!(h, DISTANCES | LATER) { (h, 3, 0, writes.clone(), counts.clone()) } else { (h, 3, 0, nothing.clone(), little.clone()) }).collect();
        let objects: Vec<_> = all.iter().map(|&h| Object { programs: vec![(5, h)], parts: vec![] }).collect();
        let mut d = Desk::new("behind", &programs, &objects)?;
        d.set(Pipe::Compute.values().3, RESULTS);
        let programs = (1usize..).zip(all).map(|(object, hash)| {
            let p = d.m.take(0x130);
            put(p + 0x108, [TABLE_A, TABLE_B, 0xff, 0xff]);
            put(p + 0x10e, [CONSTANTS, 4]);
            put(p + 0x112, [ROOT_UAV, 1]);
            put(p + 0x120, object);
            (hash, p)
        });
        let programs = programs.collect();
        Some(Stage { d, programs, last: 100 })
    }

    fn picture(&mut self, format: u32, flags: u32) -> Picture {
        let shape = [3, 0, 0, 0, SIDE[0], 0, SIDE[1], 1 | 1 << 16, format, 1, 0, 0, flags, 0u32];
        let api = api::plain(shape, 0);
        // (Programs are about to write it: it is there.)
        self.d.rec.first_use(api, [0xffff; 3], true);
        let tex = self.d.r.textures.get(api).expect("a texture of ours");
        Picture { api, tex }
    }

    /// A view in the engine's heap, as its device writes one there.
    fn view(&mut self, unordered: bool, api: usize, desc: Option<[u32; 10]>) -> usize {
        self.last += 1;
        let record = self.d.record(self.last);
        put(record, records::of_object(unordered, Name::of(api), desc.as_ref(), NOWHERE).expect("a record"));
        // SAFETY: the record just written.
        unsafe { self.d.r.views.record(self.last, record as u64) };
        record
    }

    /// The program is the next one, with these (entry, record) in its tables.
    fn bind(&mut self, hash: u64, first: &[(u32, usize)], second: &[(u32, usize)], unordered: &[(u32, usize)], constants: Option<(u32, u64, u32)>) {
        let mut slot = 2;
        let mut lines = |d: &mut Desk, kind: usize, all: &[(u32, usize)]| -> Vec<(u32, u32)> {
            let bound = all.iter().map(|&(entry, record)| {
                // (Even ones: the others are bytes that still go to the card.)
                slot += 2;
                d.bind(kind, slot, record);
                (slot as u32, entry)
            });
            bound.collect()
        };
        let d = &mut self.d;
        let (first, second, unordered) = (lines(d, 0, first), lines(d, 0, second), lines(d, 1, unordered));
        let frame = constants.map(|(entry, address, size)| {
            d.constants(2, address, size);
            (2, entry)
        });
        let tables = [d.layout(150, &first, &[], frame.as_slice()), d.layout(20, &second, &unordered, &[])];
        let p = self.programs.iter().find(|p| p.0 == hash).unwrap().1;
        put(p + 0xe8, tables);
        d.set(at::PROGRAM, p);
        d.raise(engine::DISPATCH_MASK);
    }

    fn run(&mut self, words: [u32; 4]) {
        self.d.set(Pipe::Compute.values().1, words);
        // SAFETY: the context is as the engine leaves it before a dispatch, and this is its thread.
        unsafe { self.d.rec.dispatch([1, 1, 1], None) };
    }

    /// A marker's two words.
    fn marker(&self, m: u32) -> [u32; 2] {
        let bytes = self.d.gpu.read_buffer(&rr::markers().unwrap().buffer, Markers::at(m), 8);
        [0, 4].map(|i| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()))
    }

    /// The first and the last of a texture of halves, by the first number of each point.
    fn ends(&self, of: &ID3D12Resource) -> [u16; 2] {
        let bytes = self.d.gpu.read_texture(of, 10, SIDE, 8);
        [0, 63 * 8].map(|i| u16::from_le_bytes([bytes[i], bytes[i + 1]]))
    }
}

/// 1000, 1063, 2000, 1500, 1563 as halves.
const HALVES: [u16; 5] = [0x63d0, 0x6427, 0x67d0, 0x65dc, 0x661b];

/// The distances are what the program wrote, though another writes over them in the same list; and whoever comes first, the program or the call, they meet.
#[test]
fn distances_are_kept_before_they_are_written_over() {
    let Some(mut s) = Stage::new() else { return };
    let _on = rr::tests::On::new(&s.d.gpu.device);
    let device = s.d.gpu.device.clone();
    let [depth, motion, distances] = [(39, DEPTH), (34, TARGET), (10, UNORDERED)].map(|(format, flags)| s.picture(format, flags));
    let [of_depth, of_motion] = [(&depth, 41), (&motion, 34)].map(|(p, format)| (p.api, [format, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0u32]));
    let (of_depth, of_motion) = (s.view(false, of_depth.0, Some(of_depth.1)), s.view(false, of_motion.0, Some(of_motion.1)));
    let to = s.view(true, distances.api, Some([10, 4, 0, 0, 0, 0, 0, 0, 0, 0]));
    let named = [depth.named(), motion.named()];
    let run = |s: &mut Stage, hash: u64, number: f32| {
        s.bind(hash, &[(56, of_depth), (66, of_motion)], &[], &[(2, to)], None);
        s.run([number.to_bits(), 0, 0, 0]);
    };

    // At `high` a ray stands for four points: the picture is twice as wide and as high.
    let _engine = At::quality(2);
    run(&mut s, DISTANCES, 1000.0);
    run(&mut s, LATER, 2000.0);
    let now = rr::now(&s.d.r);
    let picture = SIDE.map(|n| 2 * n);
    let (first, mirror) = hit::read(&device, now, named, picture, 1).unwrap_or_else(|why| panic!("{why}; {}", s.d.r.line()));
    assert!(!mirror && hit::read(&device, now, named, SIDE.map(|n| 4 * n), 1).is_err());
    s.d.rec.end();
    assert_eq!(s.ends(&first.place.of.0), HALVES[..2], "what the first program wrote");
    assert_eq!(s.ends(&distances.tex.resource)[0], HALVES[2], "what the second one did");
    assert_eq!(s.marker(Kind::Distances.marker(first.place.number))[0], first.ticket);
    drop(first);

    // The next frame's call is recorded before its program.
    s.d.rec.segment();
    s.d.r.frame();
    let now = rr::now(&s.d.r);
    let (second, _) = hit::read(&device, now, named, picture, 1).unwrap();
    assert_ne!(s.marker(Kind::Distances.marker(second.place.number))[0], second.ticket, "nothing is there yet");
    run(&mut s, DISTANCES, 1500.0);
    s.d.rec.end();
    assert_eq!(s.ends(&second.place.of.0), HALVES[3..]);
    assert_eq!(s.marker(Kind::Distances.marker(second.place.number))[0], second.ticket);
    assert_eq!(s.d.count(|c| &c.dispatches), 3);
    s.d.rec.segment();
    s.d.r.frame();
    s.d.quiet();
}

/// The film on wet surfaces is copied with which one was chosen; the water, the glass and what rays met are only noted, and the card copies the number of the water's.
#[test]
fn surfaces_water_glass_and_rays_are_found_by_their_entries() {
    let Some(mut s) = Stage::new() else { return };
    let _on = rr::tests::On::new(&s.d.gpu.device);
    let device = s.d.gpu.device.clone();
    let whole = |format: u32| Some([format, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0u32]);

    let [surfaces, film, which] = [(28, TARGET), (28, UNORDERED), (62, UNORDERED)].map(|(format, flags)| s.picture(format, flags));
    s.d.gpu.write_texture(&film.tex.resource, 28, SIDE, &(0..=255).collect::<Vec<u8>>());
    s.d.gpu.write_texture(&which.tex.resource, 62, SIDE, &(100..164).collect::<Vec<u8>>());
    let of_surfaces = s.view(false, surfaces.api, whole(28));
    let [to_film, to_which] = [&film, &which].map(|p| s.view(true, p.api, None));
    s.bind(FINISH, &[(146, of_surfaces)], &[], &[(3, to_film), (6, to_which)], None);
    s.run([0; 4]);
    let now = rr::now(&s.d.r);
    let copy = finish::read(&device, now, surfaces.named(), SIDE).unwrap_or_else(|why| panic!("{why}; {}", s.d.r.line()));
    s.d.rec.end();
    let [normals, flags] = &copy.place.of;
    assert_eq!(s.d.gpu.read_texture(&normals.0, 28, SIDE, 4), (0..=255).collect::<Vec<u8>>());
    assert_eq!(s.d.gpu.read_texture(&flags.0, 62, SIDE, 1), (100..164).collect::<Vec<u8>>());
    assert_eq!(s.marker(Kind::Finish.marker(copy.place.number))[0], copy.ticket);

    // The water: its frame adds an eighth to its roughness.
    let [surface, depth, distance, rays] = [(28, TARGET), (39, DEPTH), (34, UNORDERED), (42, UNORDERED)].map(|(format, flags)| s.picture(format, flags));
    let views = [(9, &surface, 28), (3, &depth, 41)].map(|(entry, p, format)| (entry, s.view(false, p.api, whole(format))));
    let to = s.view(true, distance.api, None);
    const FRAME: u64 = HIGH + 0x3000;
    s.d.write(FRAME + 0x264, &[0.125f32.to_bits()]);
    s.bind(WATER, &[], &views, &[(15, to)], Some((129, FRAME, 0x300)));
    s.run([0; 4]);
    let of_rays = s.view(false, rays.api, whole(42));
    s.bind(WATER_RAYS, &[], &[(5, of_rays)], &[], None);
    s.run([0; 4]);
    let water = layers::water_of(now, SIDE).unwrap().expect("the water");
    assert_eq!([&water.surface, &water.depth, &water.distance].map(|t| t.id), [&surface, &depth, &distance].map(|p| p.tex.id));
    assert_eq!(water.rays.as_ref().map(|t| t.id), Some(rays.tex.id));
    let card = water.card.as_ref().expect("the card's own number");
    s.d.rec.end();
    assert_eq!(s.marker(Kind::Bias.marker(card.place.number)), [card.ticket, 0.125f32.to_bits()]);

    // The glass, and what its rays hit.
    let [layer, far] = [(17, TARGET), (34, UNORDERED)].map(|(format, flags)| s.picture(format, flags));
    let [of_layer, of_far] = [(&layer, 17), (&far, 34)].map(|(p, format)| s.view(false, p.api, whole(format)));
    s.bind(GLASS, &[(117, of_layer)], &[(2, of_far), (5, of_rays)], &[], None);
    s.run([0; 4]);
    let glass = layers::glass_of(now, SIDE).unwrap().expect("the glass");
    assert_eq!((glass.layer.id, glass.distance.id, glass.rays.map(|t| t.id)), (layer.tex.id, far.tex.id, Some(rays.tex.id)));

    // What the reflections' rays met: three words for each, of the surfaces' rays only.
    let bytes = api::buffer(HIGH, 1 << 16);
    let met = s.view(true, bytes, Some([0, 1, 0x1000, 0, 3 * 64, 4, 0, 0, 0, 0]));
    let mut structure = [0u32; 10];
    (structure[1], structure[4], structure[5]) = (11, 0x5678_0000, 0x12);
    let structure = s.d.m.of(records::of_object(false, Name::default(), Some(&structure), NOWHERE).unwrap());
    s.bind(TRACED, &[], &[(4, structure)], &[(16, met)], None);
    s.run([1, 0, 0, 0]);
    assert!(objects::words(now, SIDE, 0).is_err(), "the water's rays are not asked for");
    s.run([0; 4]);
    let (words, row) = objects::words(now, SIDE, 0).unwrap();
    let (place, first) = s.d.r.space.place(HIGH + 0x4000).unwrap();
    assert_eq!((words.view().1, words.view().2, row), (first / 4, 3 * 64, SIDE[0]));
    assert_eq!(words.view().0, place);

    // At `ultra` every point has a ray of its own, and the other program writes the depth of what the mirror shows. (The picture's depth is a texture of that kind.)
    let _engine = At::quality(3);
    let motion = s.picture(34, TARGET);
    let [of_depth, of_motion] = [(&depth, 41), (&motion, 34)].map(|(p, format)| s.view(false, p.api, whole(format)));
    s.bind(MIRROR_DEPTHS, &[(56, of_depth), (66, of_motion)], &[], &[(5, to)], None);
    s.run([0; 4]);
    let (copy, mirror) = hit::read(&device, now, [depth.named(), motion.named()], SIDE, 0).unwrap();
    assert!(mirror && copy.place.form.format == 34);
    s.d.rec.segment();
    s.d.r.frame();
    s.d.quiet();
}

/// The light under skin is drawn with these.
const LIGHTS: [u64; 2] = [0xe070_816c_3b88_9df0, 0x3fda_1840_1a28_1695];

/// A triangle over all of the picture, in one grey.
const COVERS: &str = "
    cbuffer W : register(b0) { uint4 w[1]; };
    struct O { float4 at : SV_Position; float4 colour : TEXCOORD0; };
    O main(uint n : SV_VertexID) { O o; o.at = float4(n == 1 ? 3 : -1, n == 2 ? -3 : 1, 0.5, 1); o.colour = asfloat(w[0].x); return o; }";

/// Pictures of light, and draws into some of their rows.
struct Draws {
    d: Desk,
    /// The engine's pipelines: any draw, and the two of the light under skin.
    pipelines: [usize; 3],
    pictures: Vec<(Picture, usize)>,
}

impl Draws {
    fn new() -> Option<Draws> {
        const PLAIN: &str = "float4 main(float4 at : SV_Position, float4 colour : TEXCOORD0) : SV_Target { return colour; }";
        let (covers, plain, little) = (compiled("vs_6_0", COVERS)?, compiled("ps_6_0", PLAIN)?, compiled("cs_6_0", DOES_LITTLE)?);
        let vertex = Data { words: vec![[0, u32::from(CONSTANTS), FROM_CONSTANTS, 0]], ..Data::of(VERTEX) }.written();
        let mut programs = vec![(0x51, 1, 0, vertex, covers)];
        let pixels = [0x52, LIGHTS[0], LIGHTS[1]];
        programs.extend(pixels.map(|hash| (hash, 2, 0, Data::of(PIXEL).written(), plain.clone())));
        programs.push((LATER, 3, 0, Data { roots: [vec![], vec![], vec![ROOT_UAV]], ..Data::of(COMPUTE) }.written(), little));
        let mut objects: Vec<Object> = pixels.map(|hash| drawing(3, hash, false)).into();
        for (kind, bytes) in objects.iter_mut().flat_map(|o| &mut o.parts) {
            match kind {
                // Into halves, without depth.
                15 => bytes[0] = 10,
                16 | 21 => bytes.fill(0),
                _ => {}
            }
        }
        objects.push(Object { programs: vec![(5, LATER)], parts: vec![] });
        let mut d = Desk::new("skin", &programs, &objects)?;
        let pipelines = [1usize, 2, 3].map(|object| {
            let p = d.m.take(0x40);
            put(p + 0x1d, 0x80u8);
            put(p + 0x38, object);
            p
        });
        let program = d.m.take(0x130);
        put(program + 0x108, [0xffu8; 4]);
        put(program + 0x112, [ROOT_UAV, 1]);
        put(program + 0x120, 4usize);
        d.set(at::PROGRAM, program);
        d.set(Pipe::Compute.values().3, RESULTS);
        let layout = d.m.take(0x90);
        put(layout + 0x50, [0xffu8; 4]);
        put(layout + 0x56, [CONSTANTS, 1]);
        d.set(at::LAYOUT, layout);
        d.set(at::TOPOLOGY, 4u8);
        d.set(at::TARGET_COUNT, 1u32);
        d.set(at::VIEWPORT, [0f32, 0.0, 8.0, 8.0, 0.0, 1.0]);
        let pictures = (0..2)
            .map(|_| {
                let shape = [3, 0, 0, 0, SIDE[0], 0, SIDE[1], 1 | 1 << 16, 10, 1, 0, 0, TARGET, 0u32];
                let api = api::plain(shape, 0);
                let tex = d.r.textures.of(api, &shape).expect("a texture of ours");
                (Picture { api, tex }, d.onto(0, api, false, None))
            })
            .collect();
        Some(Draws { d, pipelines, pictures })
    }

    /// Draws a grey into some rows of a picture.
    fn draw(&mut self, pipeline: usize, picture: usize, grey: f32, rows: std::ops::Range<i32>) {
        self.d.set(at::PIPELINE, self.pipelines[pipeline]);
        self.d.set(at::TARGETS, self.pictures[picture].1);
        self.d.set(at::SCISSOR, [0, rows.start, 8, rows.len() as i32]);
        self.d.set(Pipe::Graphics.values().1, grey.to_bits());
        self.d.raise(engine::PIPELINE | engine::TARGETS);
        // SAFETY: the context is as the engine leaves it before each draw, and this is its thread.
        unsafe { self.d.rec.draw(Work::Vertices { count: 3, instances: 1, first: 0 }) };
    }

    /// The first point of each row.
    fn rows(&self, of: &ID3D12Resource, format: u32, texel: usize) -> [f32; 8] {
        let bytes = self.d.gpu.read_texture(of, format, SIDE, texel);
        std::array::from_fn(|y| whole(u16::from_le_bytes([bytes[8 * y * texel], bytes[8 * y * texel + 1]])))
    }

    /// The guide a call gets now, by rows.
    fn told(&self) -> Option<[f32; 8]> {
        skin::of_call(rr::now(&self.d.r), SIDE).map(|guide| self.rows(&guide.of.0, 54, 2))
    }
}

/// The guide is what the draws of the light under skin changed and no others, wherever such a run ends; and the draws go where they should all the same.
#[test]
fn what_the_light_under_skin_changes_is_told() {
    let Some(mut s) = Draws::new() else { return };
    let _on = rr::tests::On::new(&s.d.gpu.device);

    // All of it is a half. Two rows get brighter, two darker, with a draw into another picture in between; the last two are drawn by something else.
    s.draw(0, 0, 0.5, 0..8);
    assert!(s.d.rec.skin.is_none());
    s.draw(1, 0, 1.0, 0..2);
    s.draw(0, 1, 2.0, 0..8);
    s.draw(2, 0, 0.25, 4..6);
    assert!(s.d.rec.skin.is_some() && s.told().is_none());
    s.draw(0, 0, 2.0, 6..8);
    assert!(s.d.rec.skin.is_none());
    s.d.rec.end();
    let drawn = [0, 1].map(|i| s.rows(&s.pictures[i].0.tex.resource, 10, 8));
    assert_eq!(drawn, [[1.0, 1.0, 0.5, 0.5, 0.25, 0.25, 2.0, 2.0], [2.0; 8]], "{}", s.d.r.line());
    let first = Some([0.5, 0.5, 0.0, 0.0, -0.25, -0.25, 0.0, 0.0]);
    assert_eq!(s.told(), first);
    assert_eq!((s.d.count(|c| &c.lists), s.d.count(|c| &c.draws), s.d.count(|c| &c.left_out)), (1, 5, 0));

    // The segment ends behind the last of them. Until then a call of the next frame gets the guide of the one before.
    s.d.rec.segment();
    s.d.r.frame();
    s.draw(1, 0, 0.5, 0..8);
    assert_eq!(s.told(), first);
    s.d.rec.segment();
    assert!(s.d.rec.open.is_none());
    assert_eq!(s.told(), Some([-0.5, -0.5, 0.0, 0.0, 0.25, 0.25, -1.5, -1.5]));

    // The engine names the picture in a barrier, in front of a dispatch and while no list is open. One that names the other picture is no end.
    for (open, grey, change) in [(true, 1.0, 0.5), (false, 0.25, -0.75)] {
        s.d.r.frame();
        let [picture, other] = [0, 1].map(|i: usize| Said::Texture { layouts: [2, 6], object: s.pictures[i].0.api, sub: [u32::MAX, 0, 0, 0, 0, 0], flags: 0 });
        s.draw(1, 0, grey, 0..8);
        s.d.rec.inbox.put([other]);
        // SAFETY: the context's thread, as below.
        unsafe { s.d.rec.barriers() };
        assert!(s.d.rec.skin.is_some());
        s.d.rec.inbox.put([picture]);
        if open {
            s.d.raise(engine::DISPATCH_MASK);
            // SAFETY: as above.
            unsafe { s.d.rec.dispatch([1, 1, 1], None) };
            assert!(s.d.rec.open.is_some());
        } else {
            s.d.rec.end();
            // SAFETY: as above.
            unsafe { s.d.rec.barriers() };
            assert!(s.d.rec.open.is_none());
        }
        assert!(s.d.rec.skin.is_none());
        s.d.rec.end();
        assert_eq!(s.told(), Some([change; 8]));
    }
    assert_eq!(s.d.count(|c| &c.dispatches), 1);

    // Into the other picture: that is a run of its own, and the last one of a frame counts.
    s.d.r.frame();
    s.draw(1, 0, 1.0, 0..8);
    s.draw(1, 1, 0.5, 0..4);
    assert_eq!(s.d.rec.skin.as_ref().map(|run| run.picture.id), Some(s.pictures[1].0.tex.id));
    s.d.rec.segment();
    assert_eq!(s.told(), Some([-1.5, -1.5, -1.5, -1.5, 0.0, 0.0, 0.0, 0.0]));

    // Nobody asks for one of this size.
    assert!(skin::of_call(rr::now(&s.d.r), [640, 360]).is_none());
    s.draw(1, 0, 0.5, 0..8);
    assert!(s.d.rec.skin.is_none());
    (0..2).for_each(|_| s.d.r.frame());
    assert!(s.told().is_none(), "that was two frames ago");
    s.d.rec.segment();
    s.d.quiet();
}
