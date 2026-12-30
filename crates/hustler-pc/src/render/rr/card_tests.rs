//! What the passes make of a picture whose answer is known: a mirror ten metres in front of the eye, and a thing five metres in front of the mirror.
//! (Skipped where there is no card.)
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;

use super::alignment::{Sample, View};
use super::copies::{Kind, Markers};
use super::gbuffer::{Named, Surfaces};
use super::guides::{Call, Finish, Hit, Made, More, Objects, Outputs, Pass, Water};
use super::objects::{self, Store};
use super::{Camera, Now, Tries, skin};
use crate::render::rays::own_buffer;
use crate::render::testgpu::Gpu;
use crate::render::textures::{DEPTH, Shape, TARGET, Tex, Textures};

const SIZE: [u32; 2] = [64, 48];
const PLANES: [f32; 2] = [0.1, 1000.0];
/// How far the mirror is, and the thing from it.
const AWAY: f32 = 10.0;
const BEFORE: f32 = 5.0;

/// A number as a texture of halves has it, and back. (None of these is very small.)
fn half(v: f32) -> u16 {
    if v == 0.0 {
        return 0;
    }
    let b = v.to_bits();
    ((b >> 16 & 0x8000) + ((b & 0x7fff_ffff) + 0x1000 >> 13) - (112 << 10)) as u16
}
pub(in crate::render) fn whole(h: u16) -> f32 {
    let (sign, rest) = (u32::from(h) >> 15 << 31, u32::from(h) & 0x7fff);
    if rest < 0x400 { f32::from_bits(sign | (rest as f32 / 16_777_216.0).to_bits()) } else { f32::from_bits(sign | (rest << 13) + (112 << 23)) }
}

fn halves(all: &[f32]) -> Vec<u8> {
    all.iter().flat_map(|&v| half(v).to_le_bytes()).collect()
}

/// The normal that looks along the third axis, as the engine packs it into three bytes: 2048 of 4095 for the first two.
const TOWARDS_US: [u8; 3] = [0x00, 0x08, 0x80];

struct Card {
    gpu: Gpu,
    textures: Textures,
}

impl Card {
    fn get() -> Option<Card> {
        let gpu = Gpu::get()?;
        let textures = Textures::new(&gpu.device).expect("textures");
        Some(Card { gpu, textures })
    }

    fn fill(&self, texture: &ID3D12Resource, [width, height]: [u32; 2], format: u32, texel: impl Fn([u32; 2]) -> Vec<u8>) {
        let bytes: Vec<u8> = (0..height).flat_map(|y| (0..width).map(move |x| [x, y])).flat_map(texel).collect();
        self.gpu.write_texture(texture, format, [width, height], &bytes);
    }

    /// The bytes of a guide's point.
    fn point<const N: usize>(&self, texture: &ID3D12Resource, format: u32, [x, y]: [usize; 2]) -> [u8; N] {
        let all = self.gpu.read_texture(texture, format, SIZE, N);
        std::array::from_fn(|i| all[(y * SIZE[0] as usize + x) * N + i])
    }

    fn four(&self, texture: &ID3D12Resource, at: [usize; 2]) -> [f32; 4] {
        let b: [u8; 8] = self.point(texture, 10, at);
        std::array::from_fn(|i| whole(u16::from_le_bytes([b[2 * i], b[2 * i + 1]])))
    }
    fn two(&self, texture: &ID3D12Resource, at: [usize; 2]) -> [f32; 2] {
        let b: [u8; 4] = self.point(texture, 34, at);
        std::array::from_fn(|i| whole(u16::from_le_bytes([b[2 * i], b[2 * i + 1]])))
    }
    fn one(&self, texture: &ID3D12Resource, at: [usize; 2]) -> f32 {
        whole(u16::from_le_bytes(self.point(texture, 54, at)))
    }

    /// One of the engine's textures.
    fn tex(&self, size: [u32; 2], format: u32, flags: u32, texel: impl Fn([u32; 2]) -> Vec<u8>) -> Arc<Tex> {
        let shape = Shape { dimension: 3, width: size[0].into(), height: size[1], depth: 1, mips: 1, format, samples: 1, flags };
        let tex = Arc::new(self.textures.make(shape).unwrap());
        self.fill(&tex.resource, size, if format == 39 { 41 } else { format }, texel);
        tex
    }
}

/// The mirror fills the picture, straight in front of an eye that looks along it.
struct Scene {
    card: Card,
    pass: Pass,
    outputs: Arc<Outputs>,
    markers: Markers,
    surfaces: Surfaces,
    depth: Arc<Tex>,
    motion: Arc<Tex>,
    /// Half as wide and as high: each ray stands for four points.
    distances: Arc<Tex>,
}

const HALF: [u32; 2] = [SIZE[0] / 2, SIZE[1] / 2];
const MIDDLE: [usize; 2] = [32, 24];

/// Depth (1 at the near plane) of what is so far away.
fn depth_at(away: f32) -> f32 {
    let [near, far] = PLANES;
    (near * far / away - near) / (far - near)
}

fn camera(eye: [f64; 3]) -> Camera {
    Camera {
        eye,
        world_to_view: [[0.0; 4]; 4],
        view_to_clip: [[0.0; 4]; 4],
        right: [1.0, 0.0, 0.0],
        up: [0.0, 1.0, 0.0],
        back: [0.0, 0.0, 1.0],
        tan_half: [1.0, 0.75],
        planes: PLANES,
    }
}

fn call(frame: u64, eye: [f64; 3]) -> Call {
    let view = View { output: SIZE.map(|n| 2 * n), inverted: true, shift: Some(1), ..Default::default() };
    Call {
        now: Now { frame, generation: 1 },
        render: SIZE,
        output: view.output,
        motion_scale: SIZE.map(|n| n as f32),
        motion_at_output: false,
        inverted: true,
        sample: Sample { view, native: [0.0; 2] },
        camera: Some(camera(eye)),
        reset: false,
    }
}

impl Scene {
    fn new() -> Option<Scene> {
        let card = Card::get()?;
        let device = &card.gpu.device;
        let pass = Pass::new(device).unwrap();
        let surface = |texel: [u8; 4]| card.tex(SIZE, 28, TARGET, move |_| texel.to_vec());
        let [a, b, c] = TOWARDS_US;
        let surfaces = Surfaces { colours: surface([188, 188, 188, 255]), normals: surface([255, a, b, c]), reflected: surface([128, 128, 128, 0]), named: Named { id: 1, at: 0 } };
        Some(Scene {
            outputs: pass.outputs(SIZE).unwrap(),
            markers: Markers::new(device).unwrap(),
            surfaces,
            depth: card.tex(SIZE, 39, DEPTH, |_| depth_at(AWAY).to_le_bytes().to_vec()),
            motion: card.tex(SIZE, 34, TARGET, |_| halves(&[0.0, 0.0])),
            // (Below nought: each its own ray's.)
            distances: card.tex(HALF, 10, 4, |_| halves(&[-BEFORE, 0.0, 0.0, 0.0])),
            pass,
            card,
        })
    }

    /// One frame's pass: the copy of the distances says `there`, and the call wants `ticket`.
    fn frame(&self, call: &Call, [there, ticket]: [u32; 2], objects: Option<Objects<'_>>, first: impl FnOnce(&ID3D12GraphicsCommandList7)) -> Made {
        let more = More {
            markers: Some(&self.markers.buffer),
            hit: Some(Hit { texture: &self.distances.resource, format: 10, marker: Kind::Distances.marker(2), ticket, shift: 1, mirror: false }),
            objects,
            ..More::default()
        };
        self.card.gpu.run(|l| {
            first(l);
            self.markers.sign(l, Kind::Distances.marker(2), there);
        });
        self.record(call, &more)
    }

    fn record(&self, call: &Call, more: &More) -> Made {
        let (place, mut made) = (self.pass.place().unwrap(), None);
        self.card.gpu.run(|l| {
            made = Some(self.pass.record(l, &place, &self.outputs, call, &Tries::default(), &self.surfaces, [&self.depth, &self.motion], more).unwrap());
        });
        made.unwrap()
    }

    fn quiet(&self) {
        let said = self.card.gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}

fn near(a: f32, b: f32, within: f32) {
    assert!((a - b).abs() <= within, "{a} is not {b}");
}

#[test]
fn halves_are_read_as_they_were_written() {
    for v in [0.0, 0.05, -5.0, 1.0, 65504.0, 0.033_325_195] {
        near(whole(half(v)), v, v.abs() / 2048.0);
    }
}

/// The surfaces come out in the model's own form, and what a mirror shows moves less than the mirror.
#[test]
fn a_mirror_shows_things_farther_away_than_it_is() {
    let Some(s) = Scene::new() else { return };
    let o = &s.outputs;
    let made = s.frame(&call(1, [0.0; 3]), [7, 7], None, |_| {});
    assert!(made.readable && !made.specular_motion, "nothing is known of a frame before the first");
    // Light, not the byte: ((188 / 255 + 0.055) / 1.055) ^ 2.4.
    let colours = s.card.four(&o.colours, MIDDLE);
    colours[..3].iter().for_each(|&c| near(c, 0.503, 0.002));
    let normals = s.card.four(&o.normals, MIDDLE);
    near(normals[2], 1.0, 0.001);
    near(normals[3], 0.0, 0.001);
    normals[..2].iter().for_each(|&n| near(n, 0.0, 0.001));
    // F0 is 1 - (1 - s * s) ^ 2 of the byte s, 0.4405; seen straight on, a mirror reflects 1.0416 times that by NVIDIA's formula.
    near(s.card.four(&o.reflected, MIDDLE)[0], 0.4588, 0.003);
    near(s.card.one(&o.hit, MIDDLE), BEFORE, 0.01);

    // The eye goes a metre to the right. The mirror was 1/10 of half a picture farther right before, the picture in it, five metres behind it, 1/15.
    let half = SIZE[0] as f32 / 2.0;
    let motion = half / AWAY / SIZE[0] as f32;
    s.card.fill(&s.motion.resource, SIZE, 34, |_| halves(&[motion, 0.0]));
    let made = s.frame(&call(2, [1.0, 0.0, 0.0]), [8, 8], None, |_| {});
    assert!(made.specular_motion);
    let shown = s.card.two(&o.specular_motion, MIDDLE);
    println!("the surfaces: {colours:?} {normals:?}; the mirror moves {motion}, the picture in it {shown:?}");
    near(shown[0], half / (AWAY + BEFORE) / SIZE[0] as f32, 2e-4);
    near(shown[1], 0.0, 2e-4);

    // A copy that is not there yet: the distances are the last frame's; and where that does not count either, everything is far away.
    s.frame(&call(3, [2.0, 0.0, 0.0]), [8, 9], None, |_| {});
    near(s.card.one(&o.hit, MIDDLE), BEFORE, 0.01);
    s.frame(&Call { reset: true, ..call(4, [3.0, 0.0, 0.0]) }, [8, 10], None, |_| {});
    near(s.card.one(&o.hit, MIDDLE), 65504.0, 1.0);
    s.quiet();
}

/// A thing nobody sees but in the mirror moves half a metre: its picture does, and nothing else.
#[test]
fn what_moves_only_in_a_mirror_is_followed() {
    let Some(s) = Scene::new() else { return };
    let device = &s.card.gpu.device;
    let store = Store::new(device).unwrap();
    // SAFETY: a plain query.
    let address = |b: &ID3D12Resource| unsafe { b.GetGPUVirtualAddress() };
    let [list, met] = [5 * 64, u64::from(3 * HALF[0] * HALF[1] * 4)].map(|bytes| own_buffer(device, bytes).unwrap());
    // Every ray met instance 3.
    let words: Vec<u8> = (0..HALF[0] * HALF[1]).flat_map(|_| [half(BEFORE).into(), 3 << 17 | 1, 0x8000_0000u32]).flat_map(u32::to_le_bytes).collect();
    s.card.gpu.write_buffer(&met, 0, &words);
    // The instances as the card takes them: three rows, two words, and the bottom level.
    let instances = |x: f32| {
        let one = |n: u32| {
            let at = if n == 3 { [x, 0.0, BEFORE - AWAY] } else { [n as f32, -3.0, -20.0] };
            let rows = (0..3).flat_map(|r| (0..4).map(move |c| if c == 3 { at[r] } else { f32::from(c == r) }.to_bits()));
            rows.chain([0, 0, 0x1000 * (n + 1), 7]).flat_map(u32::to_le_bytes).collect::<Vec<u8>>()
        };
        s.card.gpu.write_buffer(&list, 0, &(0..5).flat_map(one).collect::<Vec<u8>>());
    };
    const TOP: u64 = 0x9_0000_1000;
    let mut shown = Vec::new();
    for (n, x) in [0.0, 0.0, 0.5, 0.5].into_iter().enumerate() {
        let call = call(21 + n as u64, [0.0; 3]);
        instances(x);
        objects::traced(call.now, TOP, &met, 0, words.len() as u64);
        let (words, row) = objects::words(call.now, SIZE, 1).unwrap();
        assert_eq!(row, HALF[0]);
        let ticket = 30 + n as u32;
        let made = s.frame(
            &call,
            [ticket; 2],
            Some(Objects { store: &store, words: Some((&words, row)), shift: 1 }),
            |l| {
                assert!(!store.take(l, TOP + 0x100, address(&list), 5), "another structure's instances are nobody's");
                assert!(store.take(l, TOP, address(&list), 5));
            },
        );
        assert_eq!(made.specular_motion, n > 0);
        shown.push(s.card.two(&s.outputs.specular_motion, MIDDLE));
    }
    println!("the picture's motion, frame by frame: {shown:?}");
    // (The first frame has none, in the second there is no frame before to compare with.)
    let picture = -0.5 * SIZE[0] as f32 / 2.0 / (AWAY + BEFORE) / SIZE[0] as f32;
    [(1, 0.0), (2, picture), (3, 0.0)].into_iter().for_each(|(n, x)| near(shown[n][0], x, 2e-4));
    s.quiet();
}

/// A wet surface has the normals and roughness of its film, where the program chose it; the water in front of it hides both.
#[test]
fn a_film_and_water_are_in_front_of_a_surface() {
    let Some(s) = Scene::new() else { return };
    let [a, b, c] = TOWARDS_US;
    // (How smooth a surface is is its first byte; how rough its film, the last.)
    s.card.fill(&s.surfaces.normals.resource, SIZE, 28, |_| vec![55, a, b, c]);
    let film = s.card.tex(SIZE, 28, 4, |_| vec![a, b, c, 100]);
    let which = s.card.tex(SIZE, 62, 4, |[x, _]| vec![if x < 32 { 33 } else { 1 }]);
    s.frame(&call(1, [0.0; 3]), [3, 3], None, |_| {});
    let dry = s.card.four(&s.outputs.normals, [8, 24]);
    near(dry[3], 200.0 / 255.0, 0.01);
    let marker = Kind::Finish.marker(1);
    s.card.gpu.run(|l| s.markers.sign(l, marker, 77));
    let with = |ticket: u32, frame: u64| {
        let more = More {
            markers: Some(&s.markers.buffer),
            finish: Some(Finish { normals: &film.resource, format: 28, flags: &which.resource, marker, ticket }),
            ..More::default()
        };
        s.record(&call(frame, [0.0; 3]), &more);
        [8, 56].map(|x| s.card.four(&s.outputs.normals, [x, 24])[3])
    };
    let wet = with(77, 2);
    near(wet[0], 100.0 / 255.0, 0.01);
    near(wet[1], 200.0 / 255.0, 0.01);
    // With another's ticket in the marker the surfaces are as they were drawn.
    near(with(78, 3)[0], 200.0 / 255.0, 0.01);

    // The water, half a metre nearer on the left; the card's own number is added to its roughness when its marker says so.
    let surface = s.card.tex(SIZE, 28, TARGET, |_| vec![a, b, c, 26]);
    let depth = s.card.tex(SIZE, 39, DEPTH, |[x, _]| depth_at(if x < 32 { AWAY - 0.5 } else { AWAY + 1.0 }).to_le_bytes().to_vec());
    let distance = s.card.tex(HALF, 34, 4, |_| halves(&[3.0, 0.0]));
    let bias = Kind::Bias.marker(4);
    s.card.gpu.write_buffer(&s.markers.buffer, Markers::at(bias) + 4, &0.25f32.to_le_bytes());
    s.card.gpu.run(|l| s.markers.sign(l, bias, 5));
    let mut rough = Vec::new();
    for ticket in [5, 6] {
        let more = More {
            markers: Some(&s.markers.buffer),
            water: Some(Water { surface: &surface, depth: &depth, distance: &distance, rays: None, bias: 0.0, marker: Some((bias, ticket)), seeded: false }),
            ..More::default()
        };
        s.record(&call(10 + u64::from(ticket), [0.0; 3]), &more);
        rough.push([8, 56].map(|x| s.card.four(&s.outputs.normals, [x, 24])[3]));
        // Water reflects little seen straight on, the mirror behind it much.
        let reflected = [8, 56].map(|x| s.card.four(&s.outputs.reflected, [x, 24])[0]);
        assert!(reflected[0] < 0.1 && reflected[1] > 0.2, "{reflected:?}");
    }
    println!("dry {dry:?}, wet {wet:?}, with water {rough:?}");
    assert!(rough[0][0] > rough[1][0] + 0.05, "the card's number counts: {rough:?}");
    near(rough[0][1], rough[1][1], 1e-4);
    s.quiet();
}

/// What the light under skin changed is told as NVIDIA counts brightness: nought where it changed nothing, or no more than a half can tell.
#[test]
fn the_light_under_skin_is_a_change_of_brightness() {
    let Some(card) = Card::get() else { return };
    let device = &card.gpu.device;
    let _on = super::tests::On::new(device);
    let one = f32::from_bits;
    // (In front of it, behind it, and what is told.)
    let points = [
        ([0.25, 0.5, 0.75], [0.5, 1.0, 0.25], 0.1875),
        ([0.5, 1.0, 0.25], [0.25, 0.5, 0.75], -0.1875),
        ([0.3, 0.1, 0.7], [0.3, 0.1, 0.7], 0.0),
        // A step of a half, and two.
        ([1.0; 3], [1.0 + 1.0 / 1024.0; 3], 0.0),
        ([1.0; 3], [1.0 + 2.0 / 1024.0; 3], 2.0 / 1024.0),
        // Next to nothing in the dark.
        ([0.0; 3], [one(0x3380_0000) * 8.0; 3], 0.0),
        ([0.0; 3], [one(0x3380_0000) * 32.0; 3], one(0x3380_0000) * 32.0),
    ];
    let picture = card.tex(SIZE, 10, TARGET, |_| halves(&[0.0; 4]));
    let fill = |behind: bool| {
        let light = |x: u32| points.get(x as usize).map_or([0.0; 3], |p| if behind { p.1 } else { p.0 });
        card.fill(&picture.resource, SIZE, 10, |[x, _]| {
            let [r, g, b] = light(x);
            // (Small ones by their bits: `half` knows none of those.)
            [r, g, b, 1.0].iter().flat_map(|&v| if v < 1e-4 { (v * 16_777_216.0) as u16 } else { half(v) }.to_le_bytes()).collect()
        });
    };
    let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 2, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 };
    // SAFETY: plain creations and queries.
    let (heap, hands, table) = unsafe {
        let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).unwrap();
        let (first, step) = (heap.GetCPUDescriptorHandleForHeapStart().ptr, device.GetDescriptorHandleIncrementSize(desc.Type) as usize);
        let table = heap.GetGPUDescriptorHandleForHeapStart();
        (heap, [first, first + step].map(|ptr| D3D12_CPU_DESCRIPTOR_HANDLE { ptr }), table)
    };
    let now = Now { frame: 7, generation: 1 };
    let run = skin::begin(device, now, &picture).unwrap().expect("a run");
    for after in [false, true] {
        fill(after);
        card.gpu.run(|list| {
            // SAFETY: a heap that lives until the list has run.
            unsafe { list.SetDescriptorHeaps(&[Some(heap.clone())]) };
            assert!(skin::record(device, list, &run, after, hands, table));
        });
    }
    skin::done(run);
    let guide = skin::of_call(now, SIZE).expect("a guide");
    for (x, (.., want)) in points.iter().enumerate() {
        assert_eq!(card.one(&guide.of.0, [x, 47]), *want, "point {x}");
    }
    assert_eq!(card.one(&guide.of.0, [63, 0]), 0.0);
    assert!(skin::begin(device, now, &card.tex(SIZE, 28, TARGET, |_| vec![0; 4])).is_err(), "colours are no light");
    assert!(card.gpu.complaints().is_empty());
}
