// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What the recorder does for Ray Reconstruction behind the engine's programs that write or read what it wants ([`Behind`]).
//!
//! What is still there when the engine calls its upscaler is only noted: the numbers of the textures ([`rr::layers`]). What is written over again before
//! that is copied here, right behind the program: into textures of ours, with a marker the card writes behind the copy ([`rr::copies`]). What the light
//! under skin changes has a pass in front of its draws and one behind them ([`rr::skin`]).
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;

use super::super::decode::pc_format;
use super::super::engine::{Pipe, Roots};
use super::super::fidelity::words::Word;
use super::super::layouts::Range;
use super::super::pipelines::Made;
use super::super::plan::Source;
use super::super::records::Says;
use super::super::rr::copies::{Kind, Markers};
use super::super::rr::gbuffer::Named;
use super::super::rr::{self, Behind, skin};
use super::super::textures::Tex;
use super::super::views::Views;
use super::{Recorder, Said, Set, clock, peek};

/// Where a program has a view: the title's root parameter and the entry of its table. (The console's programs say so many words into the table; a view
/// has eight of them there.)
type Entry = (u8, u32);

/// The distances of the rays that stand for four points each, and the depth of what the mirror shows where every point has its own.
const DISTANCES: Entry = (1, 2);
const MIRROR_DEPTHS: Entry = (1, 5);
/// What both read: the picture's depth and motion.
const DEPTH: Entry = (0, 56);
const MOTION: Entry = (0, 66);
/// The surfaces' normals as they were drawn; those for the reflections, and which finish was chosen.
const SURFACES: Entry = (0, 146);
const FINISH: Entry = (1, 3);
const WHICH: Entry = (1, 6);
/// The water: its surface, its depth, how far its rays went, and the frame's constants with (at a byte) what is added to its roughness.
const WATER: [Entry; 3] = [(1, 9), (1, 3), (1, 15)];
const FRAME: Entry = (0, 129);
const BIAS: u64 = 0x264;
/// What rays hit, of the water and the glass.
const RAYS: Entry = (1, 5);
/// The glass, and how far its rays went.
const GLASS: [Entry; 2] = [(0, 117), (1, 2)];
/// The structure reflections are traced through, and three words for each ray about what it met.
const STRUCTURE: Entry = (1, 4);
const MET: Entry = (1, 16);

/// The texture an entry shows.
struct Shown {
    object: usize,
    tex: Arc<Tex>,
    /// The format and the plane of its view (0: as the texture is).
    view: [u32; 2],
}

impl Shown {
    fn named(&self) -> Named {
        Named::new(self.object, &self.tex)
    }
}

impl Recorder {
    /// One of those programs was dispatched, `made` as it is: that is the last thing in the list so far.
    ///
    /// # Safety
    /// See [`Recorder::begin`].
    pub(super) unsafe fn behind(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe, which: Behind, made: &Made) {
        // SAFETY: the caller's, all the way down.
        let kept = unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return };
            match which {
                Behind::Distances => self.keep_distances(list, &roots, false),
                Behind::MirrorDepths => self.keep_distances(list, &roots, true),
                Behind::Finish => self.keep_finish(list, &roots),
                Behind::Water => self.note_water(list, &roots, made),
                Behind::WaterRays => self.shown(&roots, RAYS).map(|rays| rr::layers::water_rays(rr::now(self.shared()), &rays.tex)),
                Behind::Glass => self.note_glass(&roots),
                Behind::Traced => self.note_rays(pipe, &roots),
                // (Those are draws: [`Recorder::around_skin`].)
                Behind::Skin => Ok(()),
            }
        };
        if let Err(why) = kept {
            which.failed(&why);
        }
    }

    /// The record of an entry (0: there is none).
    unsafe fn record_at(&mut self, roots: &Roots, (slot, entry): Entry) -> u64 {
        // SAFETY: the caller's.
        roots.table_at(slot).map_or(0, |i| unsafe { self.cell(1, i, entry) }.record)
    }

    unsafe fn shown(&mut self, roots: &Roots, at: Entry) -> Result<Shown, String> {
        let nothing = |what: &str| format!("{what} at entry {} of its table {}", at.1, at.0);
        // SAFETY: the caller's.
        let record = unsafe { self.record_at(roots, at) };
        if record == 0 {
            return Err(nothing("no view"));
        }
        let r = self.shared();
        // SAFETY: a record of the engine's that the program just used.
        let (object, format, plane) = match unsafe { r.views.read(record) } {
            Some(Says::Shader { resource, desc }) => (resource.what().map(|_| resource.object), desc.map_or(0, |d| d[0]), 0),
            // (Only a flat one says a plane, in its second word behind the dimension.)
            Some(Says::Unordered { resource, desc }) => (resource.what().map(|_| resource.object), desc.map_or(0, |d| d[0]), desc.map_or(0, |d| if d[1] == 4 { d[3] } else { 0 })),
            Some(Says::Placed { unordered, desc, .. }) => {
                let address = r.space.title_address(u64::from(desc[10]) | u64::from(desc[11]) << 32);
                let plane = if unordered && desc[1] == 4 { desc[3] } else { 0 };
                (r.textures.target_at(address).or_else(|| r.textures.copied_at(address)), desc[0], plane)
            }
            _ => (None, 0, 0),
        };
        let object = object.ok_or_else(|| nothing("no texture"))?;
        let tex = r.textures.get(object).ok_or_else(|| nothing("a texture nobody wrote yet"))?;
        Ok(Shown { object, tex, view: [pc_format(format), plane] })
    }

    /// Copies the first level of planes of the engine's textures, as they are now, into textures of ours of the same size.
    fn keep_texels(&mut self, list: &ID3D12GraphicsCommandList7, all: &[(&Arc<Tex>, u32, &ID3D12Resource)]) {
        let part = |plane: u32| Range { mips: [0, 1], slices: [0, 1], planes: [plane, 1] };
        all.iter().for_each(|&(from, plane, _)| self.tracker.visit(from, part(plane)));
        // The compute pass that just ran wrote these UAV textures in Layout::Home; ensure UAV writes are visible before CopyTextureRegion.
        self.tracker.memory();
        self.tracker.emit(list);
        for &(from, plane, to) in all {
            let place = |resource: &ID3D12Resource, part: u32| D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: only lent to the call below.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
            };
            let first = plane * from.title.mips.max(1) * from.title.slices();
            // SAFETY: an open list; both are at home and of the same size and family; ours stays until the card is through with the list.
            unsafe { list.CopyTextureRegion(&place(to, 0), 0, 0, 0, &place(&from.resource, first), None) };
        }
        all.iter().for_each(|&(from, plane, _)| self.tracker.after_visit(from, part(plane)));
        self.tracker.memory();
    }

    fn markers() -> Result<&'static Markers, String> {
        rr::markers().ok_or_else(|| "there are no markers".into())
    }

    unsafe fn keep_distances(&mut self, list: &ID3D12GraphicsCommandList7, roots: &Roots, mirror: bool) -> Result<(), String> {
        let r = self.shared();
        let markers = Self::markers()?;
        let shift = crate::engine::reflections::shift().ok_or("the engine says nothing of its reflections' size that is known")?;
        // SAFETY: the caller's.
        let [from, depth, motion] = unsafe {
            let from = self.shown(roots, if mirror { MIRROR_DEPTHS } else { DISTANCES })?;
            [from, self.shown(roots, DEPTH)?, self.shown(roots, MOTION)?]
        };
        let of = rr::hit::Of { depth: depth.named(), motion: motion.named(), shift, mirror };
        let copy = rr::hit::write(&r.device, rr::now(r), of, &from.tex)?;
        self.keep_texels(list, &[(&from.tex, 0, &copy.place.of.0)]);
        markers.sign(list, Kind::Distances.marker(copy.place.number), copy.ticket);
        Ok(())
    }

    unsafe fn keep_finish(&mut self, list: &ID3D12GraphicsCommandList7, roots: &Roots) -> Result<(), String> {
        let r = self.shared();
        let markers = Self::markers()?;
        // SAFETY: the caller's.
        let [surfaces, normals, which] = unsafe { [self.shown(roots, SURFACES)?, self.shown(roots, FINISH)?, self.shown(roots, WHICH)?] };
        let plane = rr::finish::plane(&which.tex, which.view).ok_or_else(|| format!("which finish a point has is in a texture of format {} seen as {:?}", which.tex.format, which.view))?;
        let copy = rr::finish::write(&r.device, rr::now(r), (surfaces.named(), &surfaces.tex), &normals.tex, normals.view[0], &which.tex)?;
        let [to_normals, to_which] = &copy.place.of;
        self.keep_texels(list, &[(&normals.tex, 0, &to_normals.0), (&which.tex, plane, &to_which.0)]);
        markers.sign(list, Kind::Finish.marker(copy.place.number), copy.ticket);
        Ok(())
    }

    unsafe fn note_water(&mut self, list: &ID3D12GraphicsCommandList7, roots: &Roots, made: &Made) -> Result<(), String> {
        let r = self.shared();
        let markers = Self::markers()?;
        // SAFETY: the caller's.
        let ([surface, depth, distance], frame) = unsafe {
            let [surface, depth, distance] = WATER;
            ([self.shown(roots, surface)?, self.shown(roots, depth)?, self.shown(roots, distance)?], self.record_at(roots, FRAME))
        };
        // SAFETY: a record of the engine's that the program just used.
        let at = if frame == 0 { None } else { unsafe { Views::constants_at(frame) } };
        let at = at.filter(|&(address, size)| address != 0 && u64::from(size) >= BIAS + 4).map(|(address, _)| r.space.title_address(address) + BIAS);
        let seen = at.and_then(|at| {
            let mut bytes = [0u8; 4];
            // SAFETY: four bytes of our own. (If somebody writes them now it is the card's number that counts.)
            unsafe { r.space.read(at, bytes.as_mut_ptr(), 4) }.then(|| f32::from_le_bytes(bytes))
        });
        // (A program of the pack's knows nothing of our numbers.)
        let numbers = made.plan.stages.iter().filter_map(|s| s.words.as_ref()).flat_map(|w| &w.from);
        let spread = numbers.into_iter().any(|(_, from)| matches!(from, Source::Said(w @ (Word::Water | Word::WaterSteps)) if w.now() != 0));
        let card = rr::layers::water(rr::now(r), [&surface.tex, &depth.tex, &distance.tex], seen, spread);
        if let (Some(card), Some((buffer, from))) = (card, at.and_then(|at| r.space.place(at))) {
            let marker = Kind::Bias.marker(card.place.number);
            // (The card may have written the constants itself.)
            self.tracker.memory();
            self.tracker.emit(list);
            // SAFETY: an open list; four bytes the program just read, and the second word of a marker of ours.
            unsafe { list.CopyBufferRegion(&markers.buffer, Markers::at(marker) + 4, buffer, from, 4) };
            markers.sign(list, marker, card.ticket);
            self.tracker.memory();
        }
        Ok(())
    }

    unsafe fn note_glass(&mut self, roots: &Roots) -> Result<(), String> {
        let now = rr::now(self.shared());
        // SAFETY: the caller's.
        let ([layer, distance], rays) = unsafe {
            let [layer, distance] = GLASS;
            ([self.shown(roots, layer)?, self.shown(roots, distance)?], self.shown(roots, RAYS).ok())
        };
        rr::layers::glass(now, [&layer.tex, &distance.tex], rays.as_ref().map(|r| &r.tex));
        Ok(())
    }

    unsafe fn note_rays(&mut self, pipe: Pipe, roots: &Roots) -> Result<(), String> {
        let (_, constants, ..) = pipe.values();
        // (The first root constant says whose reflections they are: 0 the surfaces'. The water's and the glass's come after them.)
        if roots.constants.1 == 0 || peek::<u32>(self.ctx + constants) != 0 {
            return Ok(());
        }
        let r = self.shared();
        let table = roots.table_at(STRUCTURE.0).ok_or("no table with the structure")?;
        // SAFETY: the caller's.
        let (top, record) = unsafe { (self.structure_named(1, table, STRUCTURE.1).ok_or("no structure")?, self.record_at(roots, MET)) };
        // SAFETY: a record of the engine's that the program just used.
        let (address, bytes) = if record == 0 { None } else { unsafe { r.views.bytes_shown(record) } }.ok_or("no words of what rays met")?;
        let (buffer, at) = r.space.place(address).ok_or("the words of what rays met are nowhere")?;
        rr::objects::traced(rr::now(r), top, buffer, at, bytes.min(r.space.room(address)));
        Ok(())
    }

    /// A draw comes next, into the targets that are bound; `lights`: it draws the light under skin. A run of those begins or ends in front of it.
    pub(super) fn around_skin(&mut self, list: &ID3D12GraphicsCommandList7, lights: bool) {
        let first = self.targets_of.filter(|t| t.1 != 0).and(self.bound.first()).map(|b| b.tex.clone());
        let over = self.skin.as_ref().is_some_and(|run| {
            if lights { first.as_ref().is_none_or(|t| t.id != run.picture.id) } else { self.bound.iter().any(|b| b.tex.id == run.picture.id) }
        });
        if over {
            self.skin_ends(list);
        }
        if lights
            && self.skin.is_none()
            && rr::on()
            && rr::tries().skin
            && let Some(picture) = first
        {
            let r = self.shared();
            match skin::begin(&r.device, rr::now(r), &picture) {
                Ok(Some(run)) if self.skin_pass(list, &run, false) => self.skin = Some(run),
                Ok(_) => {}
                Err(why) => Behind::Skin.failed(&why),
            }
        }
        // (A pass has the picture at home.)
        self.tracker.bind(&self.bound);
    }

    /// The engine says something of textures that are used another way from here on: of the picture such a run draws into, too?
    pub(super) unsafe fn skin_named(&mut self, said: &[Said]) {
        let Some(picture) = self.skin.as_ref().map(|run| run.picture.id) else { return };
        let r = self.shared();
        let named = said.iter().any(|s| match s {
            Said::First { object, .. } | Said::Texture { object, .. } => r.textures.get(*object).is_some_and(|t| t.id == picture),
            Said::Memory => false,
        });
        if named {
            // SAFETY: the caller's.
            unsafe { self.skin_over() };
        }
    }

    /// Such a run is over, whether a list is open or not. (None is afterwards if there was none.)
    ///
    /// # Safety
    /// See [`Recorder::begin`].
    pub(super) unsafe fn skin_over(&mut self) {
        let was_open = self.open.is_some();
        // SAFETY: the caller's.
        if self.skin.is_none() || !was_open && !unsafe { self.begin() } {
            self.skin = None;
            return;
        }
        let list = self.list();
        self.skin_ends(&list);
        if !was_open {
            self.end();
        }
    }

    fn skin_ends(&mut self, list: &ID3D12GraphicsCommandList7) {
        if let Some(run) = self.skin.take()
            && self.skin_pass(list, &run, true)
        {
            skin::done(run);
        }
    }

    /// One of the two passes of such a run, in the middle of the list.
    fn skin_pass(&mut self, list: &ID3D12GraphicsCommandList7, run: &skin::Run, after: bool) -> bool {
        let r = self.shared();
        let whole = Range::whole(&run.picture);
        self.mark(clock::ASIDE, || "lists of our own".into());
        self.tracker.visit(&run.picture, whole);
        self.tracker.emit(list);
        let slot = self.ring_slots(2);
        let done = skin::record(&r.device, list, run, after, [r.views.hand(slot), r.views.hand(slot + 1)], r.views.card(slot));
        self.tracker.after_visit(&run.picture, whole);
        (self.state, self.sets[1]) = (0, Set::default());
        self.worked = true;
        done
    }
}
