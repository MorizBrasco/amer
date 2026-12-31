// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Structures from the engine's records to what rays hit in them: built, brought up to date, made smaller, traced, and the corners of what was
//! hit looked up.
use super::super::super::rays::{ALLOW_COMPACTION, ALLOW_UPDATE, Inputs, TOP};
use super::super::super::records;
use super::*;

const TRACES: u64 = 0x7ace;
/// A ray for each of eight places along x, two apart. For each: how far away it hit and what (a hundred numbers of instances, geometries and
/// triangles), and the hit triangle's corners as they are kept in the pool.
const RAYS: &str = "
    RaytracingAccelerationStructure scene : register(t248, space1);
    RWByteAddressBuffer places : register(u248, space1);
    RWByteAddressBuffer pool : register(u254, space1);
    RWByteAddressBuffer o : register(u4, space1);
    [numthreads(8, 1, 1)] void main(uint n : SV_DispatchThreadID) {
        RayDesc ray;
        ray.Origin = float3(2 * n + 0.25, 0.25, -10);
        ray.Direction = float3(0, 0, 1);
        ray.TMin = 0;
        ray.TMax = 1000;
        RayQuery<RAY_FLAG_FORCE_OPAQUE> q;
        q.TraceRayInline(scene, 0, 0xff, ray);
        q.Proceed();
        uint2 hit = 0;
        float3 corner[3] = { float3(0, 0, 0), float3(0, 0, 0), float3(0, 0, 0) };
        uint all = 0;
        if (q.CommittedStatus() == COMMITTED_TRIANGLE_HIT) {
            uint g = q.CommittedGeometryIndex(), t = q.CommittedPrimitiveIndex();
            hit = uint2(asuint(q.CommittedRayT()), q.CommittedInstanceID() * 10000 + g * 100 + t);
            uint at = places.Load(4 * q.CommittedInstanceIndex());
            if (at == 0xffffffff) all = 0xffffffff;
            else {
                uint count = pool.Load(at), first = pool.Load(at + 4 + 4 * g);
                all = pool.Load(at + 4 + 4 * count);
                for (uint c = 0; c < 3; ++c) corner[c] = asfloat(pool.Load3(at + 4 * (count + 2) + 36 * (first + t) + 12 * c));
            }
        }
        o.Store2(48 * n, hit);
        o.Store(48 * n + 8, all);
        for (uint c = 0; c < 3; ++c) o.Store3(48 * n + 12 + 12 * c, asuint(corner[c]));
    }";

#[derive(Debug, PartialEq, Clone, Copy)]
struct Hit {
    far: f32,
    what: u32,
    all: u32,
    corners: [[f32; 3]; 3],
}
const MISS: Hit = Hit { far: 0.0, what: 0, all: 0, corners: [[0.0; 3]; 3] };

/// Where the test has its things, behind [`HIGH`].
const INSTANCES: u64 = HIGH + 0x4000;
const SIZES: u64 = RESULTS + 0x4000;

struct Scene {
    d: Desk,
    program: usize,
}

impl Scene {
    fn new() -> Option<Scene> {
        Scene::of(RAYS, [vec![], vec![248], vec![ROOT_UAV, 248, 254]], vec![[248, u32::from(TABLE_A), 1, 1]])
    }

    fn of(program: &str, roots: [Vec<u8>; 3], raw_srvs: Vec<[u32; 4]>) -> Option<Scene> {
        let code = compiled("cs_6_6", program)?;
        let data = Data { stage: COMPUTE, roots, raw_srvs, ..Data::default() };
        let object = Object { programs: vec![(5, TRACES)], parts: vec![] };
        let mut d = Desk::new("rays", &[(TRACES, 3, 0, data.written(), code)], &[object])?;
        let table = d.layout(2, &[(3, 1)], &[], &[]);
        let program = d.m.take(0x130);
        put(program + 0x108, [0xffu8, 0xff, TABLE_A, 0xff]);
        put(program + 0xe8 + 16, table);
        put(program + 0x10e, [CONSTANTS, 1]);
        put(program + 0x112, [ROOT_UAV, 1]);
        put(program + 0x120, 1usize);
        d.set(at::PROGRAM, program);
        let (_, _, _, unordered) = Pipe::Compute.values();
        d.set(unordered, RESULTS);
        Some(Scene { d, program })
    }

    /// A geometry of triangles in the engine's own words.
    fn geometry(&self, formats: [u32; 2], counts: [u32; 2], transform: u64, numbers_at: u64, corners_at: u64, stride: u64) -> [u64; 7] {
        let both = |a: [u32; 2]| u64::from(a[0]) | u64::from(a[1]) << 32;
        [1 << 32, transform, both(formats), both(counts), numbers_at, corners_at, stride]
    }

    /// The engine's record of a structure, and memory for it as the engine takes it.
    fn record(&mut self, flags: u32, geometries: &[[u64; 7]], size_to: usize) -> (usize, u64) {
        let list = self.d.m.take(56 * geometries.len());
        geometries.iter().enumerate().for_each(|(i, g)| put(list + 56 * i, *g));
        self.record_of(Inputs::new(1, flags, geometries.len() as u32, list as u64), size_to)
    }

    fn record_of(&mut self, of: Inputs, size_to: usize) -> (usize, u64) {
        let record = self.d.m.take(0x40);
        put(record + 0x20, size_to);
        put(record + 0x28, of);
        // SAFETY: what was just written.
        let sizes = unsafe { self.d.r.rays.sizes_of(record + 0x28) };
        put(record, sizes);
        (record, self.d.r.rays.take(sizes[0]).expect("memory for a structure"))
    }

    /// A buffer of the engine's that takes a size.
    fn size_object(&mut self, at: u64) -> usize {
        let object = self.d.m.take(0x40);
        put(object + 0x38, at);
        object
    }

    /// Instances (an identity moved along x, its number, its structure) and a structure of them, bound to the program.
    fn top(&mut self, instances: &[(f32, u32, u64)]) {
        for (i, &(x, number, of)) in instances.iter().enumerate() {
            let rows = [1.0, 0.0, 0.0, x, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0].map(f32::to_bits);
            let mut words = rows.to_vec();
            words.extend([number | 0xff << 24, 0, of as u32, (of >> 32) as u32]);
            self.d.write(INSTANCES + 64 * i as u64, &words);
        }
        let (record, to) = self.record_of(Inputs::new(TOP, 8, instances.len() as u32, INSTANCES), 0);
        // SAFETY: records of the test's.
        unsafe { self.d.rec.build(&[record], &[to], &[]) };
        self.show(to);
    }

    /// The record of a view of a structure.
    fn view(at: u64) -> records::Words {
        let mut desc = [0u32; 10];
        (desc[1], desc[4], desc[5]) = (11, at as u32, (at >> 32) as u32);
        let words = records::of_object(false, Name::default(), Some(&desc), records::NOWHERE).expect("a view of a structure");
        assert_eq!(records::structure_of(&words), Some(at));
        words
    }

    /// The view of a structure, bound to the program.
    fn show(&mut self, at: u64) {
        let record = self.d.m.of(Scene::view(at));
        self.d.bind(0, 3, record);
        self.d.raise(engine::DISPATCH_MASK);
    }

    fn hits(&mut self) -> Vec<Hit> {
        // SAFETY: the context is as the engine leaves it before a dispatch, and this is its thread.
        unsafe { self.d.rec.dispatch([1, 1, 1], None) };
        let float = |w: &u32| f32::from_bits(*w);
        let hit = |w: &[u32]| Hit { far: float(&w[0]), what: w[1], all: w[2], corners: std::array::from_fn(|c| std::array::from_fn(|i| float(&w[3 + 3 * c + i]))) };
        self.d.results(96).chunks(12).map(hit).collect()
    }
}

/// A triangle over the first ray's place, `x` to the right, `z` away, with its corners in this order.
fn corners(x: f32, z: f32) -> [[f32; 3]; 3] {
    [[x, 0.0, z], [x + 1.0, 0.0, z], [x, 1.0, z]]
}
fn hit(what: u32, z: f32, all: u32, x: f32) -> Hit {
    Hit { far: z + 10.0, what, all, corners: corners(x, z) }
}

#[test]
fn rays_hit_what_the_engine_described() {
    let Some(mut s) = Scene::new() else { return };
    // Nothing is shown, and then something nobody built: rays hit nothing.
    assert_eq!(s.hits(), [MISS; 8]);
    let floats = |c: &[[f32; 3]]| c.iter().flatten().map(|f| f.to_bits()).collect::<Vec<_>>();

    // Plain: two triangles in one geometry, and one in another, moved by a transform of the record's (3 to the right and 1 away).
    let (plain, numbers) = (HIGH + 0x100, HIGH + 0x400);
    s.d.write(plain, &floats(&[corners(0.0, 5.0), corners(2.0, 6.0)].concat()));
    s.d.write(numbers, &[1 << 16, 2 | 3 << 16, 4 | 5 << 16]);
    let moved = s.d.m.of([1.0f32, 0.0, 0.0, 4.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0]);
    let first = s.geometry([57, 6], [6, 6], 0, numbers, plain, 12);
    let second = s.geometry([0, 6], [0, 3], moved as u64, 0, plain, 12);
    let flags = ALLOW_UPDATE | ALLOW_COMPACTION | 4;
    let size = s.size_object(SIZES);
    s.d.write(SIZES, &[77, 77]);
    let (a, a_at) = s.record(flags, &[first, second], size);
    // The console's: small corners behind their head (z, y, x in steps), triangles packed in two blocks.
    let small = HIGH + 0x800;
    let head = [1.0f32.to_bits(), 0, (-1f32).to_bits(), 0, 0.5f32.to_bits(), 0.25f32.to_bits(), 1f32.to_bits(), 0];
    let one = |[x, y, z]: [f32; 3]| {
        let n = [((z - 1.0) / 0.5) as u32, (y / 0.25) as u32, (x + 1.0) as u32];
        [n[0] << 8 | n[1] & 0xff, n[2] << 16 | n[1] >> 8]
    };
    s.d.write(small, &head);
    let own: Vec<u32> = [corners(0.0, 3.0), corners(1.0, 4.0)].concat().into_iter().flat_map(one).collect();
    s.d.write(small + 32, &own);
    let packed = HIGH + 0xc04;
    // Two blocks: the numbers of the first begin at 1, those of the second at 4. Triangle 0 from the second, 1 from the first.
    let blocks = [2, 2, 9, 0, 1, 0, 0, 0, 4, 0, 0, 1 << 21 | 1 << 7 | 2 << 14, 1 << 7 | 2 << 14];
    s.d.write(packed, &blocks);
    s.d.write(packed + 52, &[7, 1 | 2 << 16, 3 | 4 << 16, 5]);
    let own = s.geometry([53, 16], [6, 6], 0, packed, small + 32, 8);
    let (b, b_at) = s.record(4, &[own], 0);
    // SAFETY: records of the test's.
    unsafe { s.d.rec.build(&[a, b], &[a_at, b_at], &[0, 0]) };
    s.top(&[(0.0, 1, a_at), (8.0, 2, b_at), (12.0, 3, 0)]);
    let want = [
        hit(10000, 5.0, 3, 0.0),
        hit(10001, 6.0, 3, 2.0),
        // (What is kept is where it lies in its structure: moved by the geometry's transform, not by the instance's.)
        hit(10100, 6.0, 3, 4.0),
        MISS,
        Hit { corners: corners(0.0, 3.0), ..hit(20001, 3.0, 2, 0.0) },
        MISS,
        MISS,
        MISS,
    ];
    // Numbers of the packed ones: block 0 from 1 on: 1, 2, 3 (of 0-based corners 1, 2, 3); block 1 from 4 on.
    let got = s.hits();
    assert_eq!(got[..4], want[..4]);
    assert!(got[4].what / 10000 == 2 && got[4].all == 2, "{:?}", got[4]);
    assert_eq!(got[5..], want[5..]);
    // SAFETY: a program of the test's.
    assert_eq!(unsafe { get::<usize>(s.program + 0x120) }, 1);

    // Its smaller size is where the engine reads it, for the one that can be.
    let size = s.d.memory(SIZES, 2);
    // SAFETY: the record of the test's.
    let whole = unsafe { get::<u64>(a) };
    assert!(size[1] == 0 && size[0] > 0x40 && u64::from(size[0]) <= whole, "{size:?} of {whole}");

    // Moved corners: brought up to date.
    s.d.write(plain, &floats(&corners(0.0, 7.5)));
    // SAFETY: as above.
    unsafe { s.d.rec.build(&[a], &[a_at], &[1]) };
    s.top(&[(0.0, 1, a_at)]);
    let got = s.hits();
    assert_eq!((got[0], got[1], got[2]), (hit(10000, 7.5, 3, 0.0), want[1], hit(10100, 8.5, 3, 4.0)));

    // Made smaller; the first one goes. It can still be brought up to date.
    let small = s.d.r.rays.take(size[0].into()).unwrap();
    // SAFETY: as above.
    unsafe { s.d.rec.make_small(&[a_at], &[small]) };
    s.top(&[(0.0, 4, small)]);
    let got = s.hits();
    assert_eq!((got[0], got[1]), (hit(40000, 7.5, 3, 0.0), Hit { what: 40001, ..want[1] }));
    assert!(s.d.r.rays.given_back(a_at, ""));
    (0..8).for_each(|_| s.d.r.frame());
    s.d.write(plain, &floats(&corners(0.0, 2.0)));
    // SAFETY: as above.
    unsafe { s.d.rec.build(&[a], &[small], &[1]) };
    s.top(&[(2.0, 5, small)]);
    let got = s.hits();
    assert_eq!((got[0], got[1]), (MISS, hit(50000, 2.0, 3, 0.0)));
    s.d.rec.tell();
    let line = s.d.r.rays.line();
    assert!(line.contains("2 built (0 of the game's files, 0 in place of an update), 2 brought up to date, 4 of instances (6 instances), 1 made smaller; 2 buffers unpacked"), "{line}");

    // Instances the card's builder must not see (it may never come back from them): of a structure that was given back, of memory nothing was
    // built in, of an address that is not ours or in the middle of ours, and one that lies nowhere. The good one behind them is hit.
    let unbuilt = s.d.r.rays.take(0x1000).unwrap();
    s.top(&[(0.0, 1, a_at), (0.0, 2, unbuilt), (0.0, 3, HIGH), (0.0, 4, small + 8), (f32::NAN, 5, small), (2.0, 6, small)]);
    let got = s.hits();
    assert_eq!((got[0], got[1]), (MISS, hit(60000, 2.0, 3, 0.0)));
    s.d.rec.segment();
    s.d.quiet();
}

/// Lists are recorded some frames before they run. What the processor has recorded and the card has yet to build is no instance: it is left out until then.
/// (After Fidelity's test of that name.)
#[test]
fn what_is_not_built_yet_is_no_instance() {
    let Some(mut s) = Scene::new() else { return };
    let one = |s: &mut Scene, z: f32| {
        let at = HIGH + 0x100 + (z as u64) * 0x40;
        s.d.write(at, &corners(0.0, z).iter().flatten().map(|f| f.to_bits()).collect::<Vec<_>>());
        let own = s.geometry([0, 6], [0, 3], 0, 0, at, 12);
        s.record(4, &[own], 0)
    };
    let (first, at) = one(&mut s, 2.0);
    // SAFETY: records of the test's.
    unsafe { s.d.rec.build(&[first], &[at], &[0]) };
    s.top(&[(0.0, 1, at)]);
    assert_eq!(s.hits()[0].what, 10000);
    // Its memory still has in it what was there before.
    s.d.rec.end();
    assert!(s.d.r.rays.given_back(at, ""));
    (0..=super::super::super::field::FRAMES).for_each(|_| s.d.r.frame());
    let (late, late_at) = one(&mut s, 7.0);
    assert_eq!(late_at, at);
    // All of it is recorded before any of it runs: the one of instances first, then what it names.
    s.top(&[(0.0, 2, late_at)]);
    // SAFETY: the context is as the engine leaves it before a dispatch, and this is its thread; a record of the test's.
    unsafe {
        s.d.rec.dispatch([1, 1, 1], None);
        s.d.rec.build(&[late], &[late_at], &[0]);
    }
    let early = s.d.results(96);
    assert_eq!(f32::from_bits(early[0]), 0.0, "{early:x?}");
    s.top(&[(0.0, 3, late_at)]);
    assert_eq!((s.hits()[0].what, s.hits()[0].far), (30000, 17.0));
    s.d.rec.segment();
    s.d.quiet();
}

/// Batch-local packed-index/vertex decode reuse must follow moving refits and same-address index rebuilds on GPU.
#[test]
fn shared_packed_inputs_follow_refits_and_same_address_rebuilds() {
    let Some(mut s) = Scene::new() else { return };
    let (plain, packed) = (HIGH + 0x100, HIGH + 0x404);
    let g = s.geometry([53, 6], [3, 6], 0, packed, plain, 12);
    let [(a, left), (b, right)] = std::array::from_fn(|_| s.record(ALLOW_UPDATE | 4, &[g], 0));
    for frame in 0..4u32 {
        // Refit moving vertices, then rebuild from different indices at the same VA and refit again.
        let z = 3.0 + frame as f32;
        let vertices = [corners(0.0, z), corners(0.0, z + 8.0)].concat();
        s.d.write(plain, &vertices.iter().flatten().map(|f| f.to_bits()).collect::<Vec<_>>());
        let first = if frame < 2 { 0 } else { 3 };
        s.d.write(packed, &[1, 1, 0, 0, 0, 0, 0, 1 << 7 | 2 << 14, first | (first + 1) << 16, first + 2]);
        // SAFETY: two distinct destinations sharing the test's input ranges in one batch.
        unsafe {
            if frame % 2 == 0 {
                s.d.rec.unpack(&[left, right], &[a, b]);
            } else {
                s.d.rec.build(&[a, b], &[left, right], &[1, 1]);
            }
        }
        s.top(&[(0.0, 1, left), (2.0, 2, right)]);
        let expected = if frame < 2 { z } else { z + 8.0 };
        let got = s.hits();
        assert_eq!((got[0].what, got[0].far, got[1].what, got[1].far, got[2]), (10000, expected + 10.0, 20000, expected + 10.0, MISS));
        s.d.rec.end();
    }
    let c = &s.d.r.rays.counts;
    let sharing = crate::render::rays::rt_opt();
    assert_eq!(c.unpacked.load(Relaxed), if sharing { 4 } else { 8 });
    assert_eq!(c.indices_reused.each_ref().map(|n| n.load(Relaxed)), if sharing { [2, 2] } else { [0, 0] });
    assert_eq!(c.repeated_files.load(Relaxed), 2);
    assert_eq!(c.updated.load(Relaxed), 4);
    s.d.rec.segment();
    s.d.quiet();
}

/// A ray into the structure each of five places of the view heap shows, as a light names its own: 1 where the shift list says that there is none,
/// 2 for a miss, and what it hit (the instance's number behind a hundred).
const NUMBERED: &str = "
    ByteAddressBuffer t_shifts : register(t253, space1);
    RWByteAddressBuffer o : register(u4, space1);
    [numthreads(1, 1, 1)] void main() {
        for (uint i = 0; i < 5; ++i) {
            uint place = 40 + i, found = 1;
            if (t_shifts.Load(4 * place) & 0x80) {
                RaytracingAccelerationStructure scene = ResourceDescriptorHeap[place];
                RayDesc ray;
                ray.Origin = float3(0.25, 0.25, -10);
                ray.Direction = float3(0, 0, 1);
                ray.TMin = 0;
                ray.TMax = 1000;
                RayQuery<RAY_FLAG_FORCE_OPAQUE> q;
                q.TraceRayInline(scene, 0, 0xff, ray);
                q.Proceed();
                found = q.CommittedStatus() == COMMITTED_TRIANGLE_HIT ? 100 + q.CommittedInstanceID() : 2;
            }
            o.Store(4 * i, found);
        }
    }";

#[test]
fn a_program_finds_a_structure_by_the_number_of_its_view() {
    let Some(mut s) = Scene::of(NUMBERED, [vec![], vec![253], vec![ROOT_UAV]], vec![]) else { return };
    let found = |s: &mut Scene| {
        s.d.raise(engine::DISPATCH_MASK);
        // SAFETY: the context is as the engine leaves it before a dispatch, and this is its thread.
        unsafe { s.d.rec.dispatch([1, 1, 1], None) };
        s.d.results(5)
    };
    // The engine writes a persistent record.
    let write = |s: &Scene, place: u32, words: records::Words| {
        put(s.d.record(place), words);
        // SAFETY: the record just written.
        unsafe { s.d.r.views.record(place, s.d.record(place) as u64) };
    };
    let triangle = HIGH + 0x100;
    s.d.write(triangle, &corners(0.0, 5.0).iter().flatten().map(|f| f.to_bits()).collect::<Vec<_>>());
    let geometry = s.geometry([0, 6], [0, 3], 0, 0, triangle, 12);
    let (bottom, bottom_at) = s.record(4, &[geometry], 0);
    // SAFETY: records of the test's.
    unsafe { s.d.rec.build(&[bottom], &[bottom_at], &[0]) };
    // One instance each, with a number of its own.
    let top = |s: &mut Scene, number: u32| {
        let at = INSTANCES + 64 * u64::from(number);
        let rows = [1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0].map(f32::to_bits);
        s.d.write(at, &[&rows[..], &[number | 0xff << 24, 0, bottom_at as u32, (bottom_at >> 32) as u32]].concat());
        s.record_of(Inputs::new(TOP, 8, 1, at), 0)
    };
    let (first, second) = (top(&mut s, 7), top(&mut s, 8));

    // Views that were written before their structure was built lead to nothing until it is. Place 42 shows bytes, 43 a view of no structure at
    // all, 44 nobody wrote.
    write(&s, 40, Scene::view(first.1));
    write(&s, 41, Scene::view(second.1));
    let bytes = [39, 1, 0x1688, 0, 0, 0, 16, 0, 1, 0];
    let (resource, mut desc) = ([1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], [0u32; 16]);
    desc[..10].copy_from_slice(&bytes);
    (desc[10], desc[11]) = (HIGH as u32, (HIGH >> 32) as u32);
    let shapes = records::Shapes::new(1);
    let bytes = records::placed(&shapes, false, &resource, &desc, records::NOWHERE).expect("a view of bytes");
    write(&s, 42, bytes);
    write(&s, 43, Scene::view(0));
    assert_eq!(found(&mut s), [2, 2, 1, 2, 1]);
    // SAFETY: as above.
    unsafe { s.d.rec.build(&[first.0], &[first.1], &[]) };
    assert_eq!(found(&mut s), [107, 2, 1, 2, 1]);
    // SAFETY: as above.
    unsafe { s.d.rec.build(&[second.0], &[second.1], &[]) };
    // One written after it, and one in place of the bytes.
    write(&s, 42, Scene::view(second.1));
    write(&s, 44, Scene::view(first.1));
    assert_eq!(found(&mut s), [107, 108, 108, 2, 107]);
    // Bytes in place of a structure, and a structure that is given back.
    write(&s, 41, bytes);
    assert!(s.d.r.rays.given_back(first.1, ""));
    s.d.rec.segment();
    (0..8).for_each(|_| s.d.r.frame());
    assert_eq!(found(&mut s), [2, 1, 108, 2, 2]);
    let line = s.d.r.views.line();
    assert!(line.contains("4 of structures for rays (3 of them lead to nothing)"), "{line}");
    s.d.rec.segment();
    s.d.quiet();
}
