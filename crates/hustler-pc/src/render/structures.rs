// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The recorder's part of [`super::super::rays`]: structures are built, brought up to date, made smaller, and bound.
use super::super::rays::{self, ALLOW_COMPACTION, ALLOW_UPDATE, Built, Geometry, Inputs, NOWHERE, PACKED_HEAD, Program as Step, SMALL_HEAD, TOP};
use super::super::{records, rr};
use super::*;

/// Room for builds to work in, at first. A build that needs more gets it.
const BENCH: u64 = 32 << 20;
const BENCH_TIGHT: u64 = 8 << 20;

fn bench_min() -> u64 {
    if super::super::card::is_tight() { BENCH_TIGHT } else { BENCH }
}
/// Threads of a group of our programs, and what one thread of the unpacking of triangles does.
const THREADS: u32 = 64;
const TRIANGLES_A_THREAD: u32 = 2;

/// Memory of the card's for what lies between the engine's data and a structure: unpacked triangles and corners, the builder's own notes, and
/// the sizes structures can be made smaller to. What one build wrote there is of no use to the next.
pub(super) struct Bench {
    buffer: ID3D12Resource,
    va: u64,
    bytes: u64,
    used: u64,
}

/// A structure the engine wants built.
struct Job {
    of: Inputs,
    to: u64,
    /// It is there already and its corners moved.
    again: bool,
    /// The engine's buffer that takes the size it can be made smaller to (0: none).
    size_to: usize,
    of_file: bool,
}

/// Root constants for a helper compute pass: inline on the stack for `Triangles` (5), `Corners` (5), and
/// `Instances` (6) to avoid millions of heap allocations; boxed only for `Positions` (24 words, elided on NVIDIA op98).
enum RunWords {
    Inline { words: [u32; 6], len: u8 },
    Boxed(Box<[u32; 24]>),
}

impl RunWords {
    fn inline5(w: [u32; 5]) -> Self {
        Self::Inline { words: [w[0], w[1], w[2], w[3], w[4], 0], len: 5 }
    }

    fn inline6(words: [u32; 6]) -> Self {
        Self::Inline { words, len: 6 }
    }

    fn boxed24(words: [u32; 24]) -> Self {
        Self::Boxed(Box::new(words))
    }

    fn as_slice(&self) -> &[u32] {
        match self {
            Self::Inline { words, len } => &words[..usize::from(*len)],
            Self::Boxed(words) => words.as_slice(),
        }
    }
}

/// One of our programs, with what it reads and writes.
struct Run {
    step: Step,
    words: RunWords,
    from: [u64; 2],
    to: u64,
    /// The second thing it writes, if it does.
    beside: u64,
    groups: u32,
}

/// Batch-local cache of unpacked triangle/corner buffers (adapted from Tequila `18d65f4` + `fc8c0d8`, GPL-3.0-or-later).
/// Stores only indices into the active batch's `unpacking` vec — never GPU addresses across flushes — so a collision or
/// stale slot from an earlier batch is always harmless and only an exact match against a live producer in this batch reuses output.
pub(super) struct Decodes {
    slots: [[u32; 256]; 2],
}

impl Default for Decodes {
    fn default() -> Self {
        Self { slots: [[0; 256]; 2] }
    }
}

impl Decodes {
    /// Returns `(output_va, shared)`. When `opt` is true and an identical live producer already exists in `runs`,
    /// reuses its output without invoking `reserve` or pushing a duplicate compute dispatch.
    fn output(
        &mut self,
        runs: &mut Vec<Run>,
        step: Step,
        from: u64,
        words: [u32; 5],
        reserve: impl FnOnce() -> u64,
        opt: bool,
    ) -> (u64, bool) {
        debug_assert!(matches!(step, Step::Triangles | Step::Corners));
        if opt {
            let index = (from.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize;
            let slot = &mut self.slots[usize::from(step == Step::Corners)][index];
            if let Some(run) = runs.get(*slot as usize)
                && run.step == step
                && run.from[0] == from
                && run.words.as_slice() == words
            {
                return (run.to, true);
            }
            *slot = runs.len() as u32;
        }
        let to = reserve();
        let per_group = if step == Step::Triangles { THREADS * TRIANGLES_A_THREAD } else { THREADS };
        let groups = words[0].div_ceil(per_group);
        runs.push(Run { step, words: RunWords::inline5(words), from: [from; 2], to, beside: 0, groups });
        (to, false)
    }
}

/// Groups runs of a single phase by compute program so PSO switches happen once per step instead of per geometry.
/// Runs within a phase write disjoint outputs with no intra-phase barriers; FIFO order within each step is preserved.
fn by_program(runs: &[Run], grouped: bool) -> impl Iterator<Item = &Run> {
    let mut present = 0u8;
    if grouped {
        for r in runs {
            present |= 1 << (r.step as u8);
        }
    }
    let groups = if grouped { 4 } else { 1 };
    (0..groups)
        .filter(move |&g| !grouped || (present & (1 << g)) != 0)
        .flat_map(move |g| runs.iter().filter(move |r| !grouped || (r.step as usize) == g))
}

/// Publishes build/refit and triangle totals once per batch instead of two atomic RMWs per BLAS.
#[derive(Default)]
struct Bottoms {
    built: u64,
    updated: u64,
    triangles: u64,
}

impl Bottoms {
    fn publish(self, counts: &rays::Counts) {
        for (counter, n) in [(&counts.built, self.built), (&counts.updated, self.updated), (&counts.triangles, self.triangles)] {
            if n != 0 {
                counter.fetch_add(n, Relaxed);
            }
        }
    }
}

/// Builds that can run beside each other, and what has to run before them.
#[derive(Default)]
struct Batch {
    unpacking: Vec<Run>,
    indices_reused: [u64; 2],
    bottoms: Bottoms,
    /// What reads the same as the builds.
    beside: Vec<Run>,
    builds: Vec<Build>,
}

struct Build {
    to: u64,
    of: Inputs,
    flags: u32,
    again: bool,
    /// Instances, where they are on the card.
    instances: u64,
    geometries: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    notes: u64,
    /// Where on the bench its smaller size goes, and the engine's buffer for that.
    size: Option<(u64, usize)>,
    /// What the card writes behind it into `places`: that a BLAS is built from here on (`rays::Rays::built`).
    mark: Option<rays::Word>,
}

/// Has the card publish `places` words behind BLAS builds/compactions before any TLAS reads them.
fn write_places(list: &ID3D12GraphicsCommandList7, words: impl Iterator<Item = rays::Word>) {
    let all: Vec<_> = words.map(|(at, word)| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at, Value: word }).collect();
    if !all.is_empty() {
        // SAFETY: the caller's open list; `places` buffer lives as long as the renderer.
        unsafe { list.WriteBufferImmediate(all.len() as u32, all.as_ptr(), None) };
        rays::barrier_after_places(list);
    }
}

/// An address on the card as our programs take one: on 16 bytes, and what is left of it.
fn split(va: u64) -> (u64, u32) {
    (va & !15, (va & 15) as u32)
}

impl Recorder {
    /// The engine builds structures: for each its record (its sizes, the buffer for its smaller size, what it is made of), where it goes, and
    /// whether it is there already (empty: none of them).
    ///
    /// # Safety
    /// As [`Recorder::begin`]; records of the engine's.
    pub(crate) unsafe fn build(&mut self, records: &[usize], to: &[u64], again: &[u8]) {
        let job = |(i, (&record, &to)): (usize, (&usize, &u64))| {
            let again = again.get(i).is_some_and(|&a| a != 0);
            // SAFETY: the caller's.
            let (of, size_to) = unsafe { (get::<Inputs>(record + 0x28), get::<usize>(record + 0x20)) };
            let small = !again && of.kind != TOP && of.flags & ALLOW_COMPACTION != 0;
            Job { of, to, again, size_to: if small { size_to } else { 0 }, of_file: false }
        };
        let jobs: Vec<Job> = records.iter().zip(to).enumerate().map(job).collect();
        // SAFETY: the caller's.
        unsafe { self.structures(&jobs) };
    }

    /// The engine unpacks structures of the game's files: they are built out of the geometry that came with them.
    ///
    /// # Safety
    /// As [`Self::build`].
    pub(crate) unsafe fn unpack(&mut self, to: &[u64], records: &[usize]) {
        let known = records.iter().zip(to).filter(|(record, to)| **record != 0 && **to != 0);
        // SAFETY: the caller's.
        let jobs: Vec<Job> =
            known.map(|(&record, &to)| Job { of: unsafe { get(record + 0x28) }, to, again: false, size_to: 0, of_file: true }).collect();
        // SAFETY: the caller's.
        unsafe { self.structures(&jobs) };
    }

    /// The engine makes structures smaller: from where, to where.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(crate) unsafe fn make_small(&mut self, from: &[u64], to: &[u64]) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if from.is_empty() || !self.shared().rays.on() || !self.begin() {
                return;
            }
            self.barriers();
            if !self.begin() {
                return;
            }
            let r = self.shared();
            let list = self.list();
            self.mark(clock::STRUCTURES, || "structures for rays".into());
            self.tracker.memory();
            self.tracker.emit(&list);
            let mut words = Vec::new();
            for (&from, &to) in from.iter().zip(to) {
                let (Some((_, Some(source))), Some((room, _))) = (r.rays.at(from), r.rays.at(to)) else {
                    r.why("a structure to be made smaller that was never built, or has no memory of ours");
                    continue;
                };
                if source.flags & ALLOW_COMPACTION == 0 || source.small {
                    r.why("a structure to be made smaller that was not built for it");
                    self.structures(&[Job { of: Inputs::of_nothing(), to, again: false, size_to: 0, of_file: false }]);
                    continue;
                }
                debug_assert!(room != 0);
                list.CopyRaytracingAccelerationStructure(to, from, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT);
                words.extend(r.rays.made_small(from, to));
                r.rays.counts.made_small.fetch_add(1, Relaxed);
            }
            rays::barrier_after_compact(&list, self.compute_queue);
            write_places(&list, words.into_iter());
            self.tracker.memory();
            self.worked = true;
        }
    }

    /// The structure an entry of a table names. One that was never built is one with nothing in it.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(super) unsafe fn structure_of(&mut self, n: usize, i: usize, entry: u32) -> u64 {
        let r = self.shared();
        // SAFETY: the caller's.
        match unsafe { self.structure_named(n, i, entry) } {
            Some(at) if r.rays.at(at).is_some_and(|(_, built)| built.is_some()) => at,
            // (Nothing is shown there, or nobody built it.)
            other => {
                if let Some(at) = other
                    && r.rays.on()
                {
                    r.why_of("a structure for rays that was not built", || format!("{at:#x}"));
                }
                r.rays.nothing
            }
        }
    }

    /// The address in the record there, whether something is built at it or not.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(super) unsafe fn structure_named(&mut self, n: usize, i: usize, entry: u32) -> Option<u64> {
        // SAFETY: the caller's; a record of ours has eight words.
        let at = unsafe {
            let record = self.cell(n, i, entry).record;
            if record == 0 { None } else { records::structure_of(&get::<records::Words>(record as usize)) }
        };
        at.filter(|&at| at != 0)
    }

    unsafe fn structures(&mut self, jobs: &[Job]) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if jobs.is_empty() || !self.shared().rays.on() || !self.begin() {
                return;
            }
            self.barriers();
            if !self.begin() {
                return;
            }
            let r = self.shared();
            let mut batch = Batch::default();
            for job in jobs {
                if let Err(why) = self.prepare(&mut batch, job) {
                    if r.rays.at(job.to).is_none() {
                        r.why_of(&why, || {
                            format!(
                                "{}: {} of {} (of_file={}{})",
                                r.rays.whereabouts(job.to),
                                if job.of.kind == TOP { "instances" } else { "geometries" },
                                job.of.count,
                                job.of_file,
                                if job.again { ", again" } else { "" }
                            )
                        });
                    } else {
                        r.why(&why);
                    }
                    // Rays may come to it nevertheless: then there is nothing in it.
                    if let Some((room, None)) = r.rays.at(job.to)
                        && room >= r.rays.least
                        && job.of.count != 0
                    {
                        let _ = self.prepare(&mut batch, &Job { of: Inputs::of_nothing(), to: job.to, again: false, size_to: 0, of_file: false });
                    }
                }
            }
            self.finish(&mut batch);
            if jobs.iter().any(|j| j.of.kind == TOP) {
                r.views.show_structures();
            }
            if listing::rays() {
                for job in jobs.iter().filter(|j| j.of.kind == TOP) {
                    let mut instances = vec![0u8; 64 * job.of.count as usize];
                    if r.space.read(r.space.title_address(job.of.at), instances.as_mut_ptr(), instances.len() as u64) {
                        listing::lay(format!("-top-{:x}.bin", job.to), instances);
                    }
                }
            }
            if listing::on() {
                let pipe = if self.compute_queue { Pipe::Async } else { Pipe::Compute };
                let what: Vec<String> = jobs.iter().map(|j| format!("{:#x}{} of {}", j.to, if j.again { " again" } else { "" }, j.of.count)).collect();
                self.write_down(pipe, &format!("structures {}", what.join(", ")), None, None, None);
            }
        }
    }

    /// Keeps all that rays can hit for files beside the frame's list, if it is wanted ([`listing::rays`]).
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(crate) unsafe fn keep_rays(&mut self) {
        // SAFETY: the caller's; buffers that live as long as the renderer.
        unsafe {
            if !listing::rays() || !self.begin() {
                return;
            }
            self.barriers();
            if !self.begin() {
                return;
            }
            let (list, r) = (self.list(), self.shared());
            self.tracker.memory();
            self.tracker.emit(&list);
            for (end, buffer, bytes) in r.rays.all() {
                listing::keep(&list, &r.device, end.into(), buffer, 0, bytes);
            }
            listing::lay("-structures.txt".into(), r.rays.text().into_bytes());
            listing::lay("-past.txt".into(), r.rays.past().into_bytes());
            self.tracker.memory();
            self.worked = true;
        }
    }

    /// The card's address of bytes of the engine's (0: they are nowhere).
    fn on_card(&self, address: u64, len: u64) -> u64 {
        let space = &self.shared().space;
        let address = space.title_address(address);
        if address != 0
            && len != 0
            && (!space.backed(address, len) || space.any_copied(address, len))
            && !space.any_shown(address, len)
            && crate::system::pieces::around(address as usize).is_none()
        {
            // Streamed memory whose buffer is gone: copy it instead of opening the page in place for good.
            match space.copy_for_now(address, len) {
                Ok(true) => {}
                Ok(false) => self.reach("a ray structure's input", address, len),
                Err(why) => {
                    self.shared().why_of("a ray structure's input is gone", || why.clone());
                    return 0;
                }
            }
        } else {
            self.reach("a ray structure's input", address, len);
        }
        space.va(address)
    }

    /// Room on the bench, which was seen to have it.
    fn bench(&mut self, bytes: u64) -> u64 {
        let b = self.bench.as_mut().expect("a bench");
        let at = b.used;
        b.used = (at + bytes).next_multiple_of(256);
        debug_assert!(b.used <= b.bytes);
        b.va + at
    }

    /// Adds a job to those that can run beside each other. What is in the way of it runs first.
    unsafe fn prepare(&mut self, batch: &mut Batch, job: &Job) -> Result<(), String> {
        let r = self.shared();
        let all = &r.rays;
        let (room, before) = all.at(job.to).ok_or("a structure without memory of ours")?;
        let top = job.of.kind == TOP;
        // SAFETY: the caller's: geometry the engine has described.
        let geometries = unsafe { job.of.geometries() };
        let sum = job.of.sum(&geometries);
        let again = job.again && before.is_some_and(|b| b.sum == sum && b.flags & ALLOW_UPDATE != 0);
        // (Asked now: what the engine was told once may have been for fewer instances.)
        let (flags, sizes) = all.chosen(&job.of, &geometries);
        if !again && sizes[0] > room {
            return Err("a structure that takes more than its memory".into());
        }
        let notes = sizes[if again { 2 } else { 1 }].max(256).next_multiple_of(256);

        // Where everything is, before anything is written down of it.
        let instances = if top { self.on_card(job.of.at, 64 * u64::from(job.of.count)) } else { 0 };
        if top && job.of.count != 0 && instances == 0 {
            return Err("a structure whose instances are nowhere".into());
        }
        let mut places = Vec::with_capacity(geometries.len());
        for g in &geometries {
            let [numbers, corners] = g.bytes();
            let numbers_at = if g.counts().0 != 0 { self.on_card(g.numbers_at(), numbers) } else { 0 };
            // (What says how to read small corners lies in front of them.)
            let head = if g.small() { SMALL_HEAD } else { 0 };
            let corners_at = match if corners != 0 { self.on_card(g.corners_at() - head, head + corners) } else { 0 } {
                0 => 0,
                at => at + head,
            };
            if numbers != 0 && g.counts().0 != 0 && numbers_at == 0 || corners != 0 && corners_at == 0 {
                return Err("a structure whose triangles are nowhere".into());
            }
            places.push([numbers_at, corners_at]);
        }

        if top && crash::on() {
            // SAFETY: the caller's.
            unsafe { self.look_at(job) };
        }
        let descriptions = if top { 64 * u64::from(job.of.count) } else { 0 };
        let needs = notes + 512 + descriptions + geometries.iter().map(|g| g.unpacked().iter().sum::<u64>()).sum::<u64>();
        // SAFETY: the caller's.
        unsafe { self.make_room(batch, needs, job) }?;
        let mut build = Build { to: job.to, of: job.of, flags, again, instances, geometries: Vec::with_capacity(geometries.len()), notes: 0, size: None, mark: None };
        let triangles: u32 = geometries.iter().map(Geometry::triangles).sum();
        let kept = if top {
            4 * u64::from(job.of.count)
        } else if all.elide_positions() {
            0
        } else {
            4 * (geometries.len() as u64 + 2) + 36 * u64::from(triangles)
        };
        let is = Built { flags, sum, small: again && before.is_some_and(|b| b.small) };
        let same = before == Some(is);
        let (place, mark) = all.built(job.to, is, kept, top);
        build.mark = mark;
        let opt = rays::rt_opt();

        let mut first = 0;
        for (i, (g, &[mut numbers_at, mut corners_at])) in geometries.iter().zip(&places).enumerate() {
            let [numbers, corners] = g.unpacked();
            if numbers != 0 {
                let (from, at) = split(numbers_at);
                let end = self.end_of(g.numbers_at(), at);
                let words = [g.triangles(), at, end, g.counts().1, u32::from(g.turned())];
                let bench = self.bench.as_mut().expect("a bench");
                let (output, shared) = self.decodes.output(
                    &mut batch.unpacking,
                    Step::Triangles,
                    from,
                    words,
                    || {
                        let at = bench.used;
                        bench.used = (at + numbers).next_multiple_of(256);
                        debug_assert!(bench.used <= bench.bytes);
                        bench.va + at
                    },
                    opt,
                );
                numbers_at = output;
                batch.indices_reused[usize::from(again)] += u64::from(shared);
            } else if g.turned() {
                r.why("a geometry whose triangles are turned and not packed");
            }
            if corners != 0 {
                let (from, at) = split(corners_at - SMALL_HEAD);
                let end = self.end_of(g.corners_at() - SMALL_HEAD, at);
                let words = [g.counts().1, at, end, g.stride() as u32, 0];
                let bench = self.bench.as_mut().expect("a bench");
                corners_at = self
                    .decodes
                    .output(
                        &mut batch.unpacking,
                        Step::Corners,
                        from,
                        words,
                        || {
                            let at = bench.used;
                            bench.used = (at + corners).next_multiple_of(256);
                            debug_assert!(bench.used <= bench.bytes);
                            bench.va + at
                        },
                        opt,
                    )
                    .0;
            }
            // (Rows of four floats, in the record itself.)
            let rows = match g.transform() {
                0 => [1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                // SAFETY: the caller's.
                at => unsafe { get(at as usize) },
            };
            let moved = if g.transform() == 0 {
                0
            } else {
                let (at, to) = self.room(48, 16);
                // SAFETY: room for them.
                unsafe { to.cast::<[f32; 12]>().write_unaligned(rows) };
                r.views.tables.va + at
            };
            build.geometries.push(g.for_card([moved, numbers_at, corners_at]));
            if place != NOWHERE {
                let ((from, at), (others, numbers_from)) = (split(corners_at), split(numbers_at));
                let here = if g.counts().1 == 0 { 0 } else { g.triangles() };
                let rbits = rows.map(f32::to_bits);
                let words = RunWords::boxed24([
                    rbits[0],
                    rbits[1],
                    rbits[2],
                    rbits[3],
                    rbits[4],
                    rbits[5],
                    rbits[6],
                    rbits[7],
                    rbits[8],
                    rbits[9],
                    rbits[10],
                    rbits[11],
                    here,
                    first,
                    i as u32,
                    geometries.len() as u32,
                    g.corners_format(),
                    if g.small() { 12 } else { g.stride() as u32 },
                    at,
                    g.counts().1,
                    g.number_bytes(),
                    numbers_from,
                    place,
                    triangles,
                ]);
                let of_nothing = r.nothing.va;
                let from = [if from == 0 { of_nothing } else { from }, if others == 0 { of_nothing } else { others }];
                batch.beside.push(Run { step: Step::Positions, words, from, to: all.pool(), beside: 0, groups: here.div_ceil(THREADS).max(1) });
            }
            first += g.triangles();
        }
        if top && job.of.count != 0 {
            let (table, [low, high, entries]) = all.places();
            let (from, at) = split(instances);
            let words = RunWords::inline6([job.of.count, at, place, low, high, entries]);
            let beside = self.bench(descriptions);
            build.instances = beside;
            batch.unpacking.push(Run { step: Step::Instances, words, from: [from, table], to: all.pool(), beside, groups: job.of.count.div_ceil(THREADS) });
        }
        build.notes = self.bench(notes);
        if job.size_to != 0 {
            build.size = Some((self.bench(8), job.size_to));
        }
        batch.builds.push(build);

        let c = &all.counts;
        if top {
            c.of_instances.fetch_add(1, Relaxed);
            c.instances.fetch_add(job.of.count.into(), Relaxed);
        } else {
            if opt {
                if again {
                    batch.bottoms.updated += 1;
                } else {
                    batch.bottoms.built += 1;
                }
                batch.bottoms.triangles += u64::from(triangles);
            } else {
                if again { &c.updated } else { &c.built }.fetch_add(1, Relaxed);
                c.triangles.fetch_add(triangles.into(), Relaxed);
            }
            if !opt || (job.again && !again) {
                c.anew.fetch_add(u64::from(job.again && !again), Relaxed);
            }
            if !opt || job.of_file {
                c.of_files.fetch_add(u64::from(job.of_file), Relaxed);
                if job.of_file && same {
                    c.repeated_files.fetch_add(1, Relaxed);
                }
            }
        }
        Ok(())
    }

    /// What the instances of a structure name that the builder must not see ([`crash`]): read from the card's memory, slowly.
    unsafe fn look_at(&self, job: &Job) {
        let r = self.shared();
        for i in 0..job.of.count {
            let mut d = [0u32; 16];
            // SAFETY: our own words; memory that was seen to be there.
            if !unsafe { r.space.read(r.space.title_address(job.of.at + 64 * u64::from(i)), d.as_mut_ptr().cast(), 64) } {
                r.why("instances that cannot be read");
                return;
            }
            let at = u64::from(d[14]) | u64::from(d[15]) << 32;
            let bad = match r.rays.at(at) {
                Some((_, Some(built))) if built.flags & !0x3f == 0 => None,
                Some((_, Some(_))) => Some("an instance of a structure with odd flags"),
                Some((_, None)) => Some("an instance of a structure nobody built"),
                None if at == 0 => Some("an instance of no structure"),
                None if r.rays.holds(at) => Some("an instance of a structure that was given back or never taken"),
                None => Some("an instance of a structure that is not ours"),
            };
            if let Some(why) = bad {
                r.why_of(why, || format!("{i} of {} for {:#x}: {d:x?}", job.of.count, job.to));
            }
            if d[..12].iter().any(|f| f & 0x7f80_0000 == 0x7f80_0000) {
                r.why_of("an instance that lies nowhere", || format!("{i} of {} for {:#x}: {d:x?}", job.of.count, job.to));
            }
        }
    }

    /// How far a program of ours may read from an address of the engine's on, counted from the 16 bytes it lies in (`at` behind them).
    fn end_of(&self, address: u64, at: u32) -> u32 {
        let space = &self.shared().space;
        (space.room(space.title_address(address)) + u64::from(at)).min(0xffff_fff0) as u32 & !3
    }

    /// Sees to it that the bench has room for a build. (What is built there twice is built one after the other, and one of instances is not built beside
    /// what they are.)
    unsafe fn make_room(&mut self, batch: &mut Batch, bytes: u64, job: &Job) -> Result<(), String> {
        let full = self.bench.as_ref().is_none_or(|b| b.used + bytes > b.bytes);
        if full || batch.builds.iter().any(|b| b.to == job.to || b.of.kind != job.of.kind) {
            // SAFETY: the caller's.
            unsafe { self.finish(batch) };
        }
        if self.bench.as_ref().is_none_or(|b| bytes > b.bytes) {
            let r = self.shared();
            if !self.compute_queue && rays::shared_bench_enabled() {
                let sb = r.rays.shared_bench(bytes, bench_min())?;
                self.keep_buffer(sb.buffer.clone());
                self.bench = Some(Bench { buffer: sb.buffer, va: sb.va, bytes: sb.bytes, used: 0 });
            } else {
                let bytes = bytes.next_power_of_two().max(bench_min());
                let buffer = rays::own_buffer(&r.device, bytes)?;
                // SAFETY: a plain query.
                let va = unsafe { buffer.GetGPUVirtualAddress() };
                let prev = self.bench.replace(Bench { buffer, va, bytes, used: 0 });
                r.rays.record_private_bench(bytes, prev.as_ref().map(|b| b.bytes));
                if let Some(old) = prev {
                    r.rays.no_longer(old.buffer);
                }
            }
        } else if !self.compute_queue && rays::shared_bench_enabled() {
            if let Some(buf) = self.bench.as_ref().map(|b| b.buffer.clone()) {
                self.keep_buffer(buf);
            }
        }
        Ok(())
    }

    /// Records everything of a batch.
    unsafe fn finish(&mut self, batch: &mut Batch) {
        let batch = std::mem::take(batch);
        if let Some(b) = &mut self.bench {
            b.used = 0;
        }
        if batch.builds.is_empty() {
            return;
        }
        let r = self.shared();
        let opt = rays::rt_opt();
        if opt {
            batch.bottoms.publish(&r.rays.counts);
        }
        let list = self.list();
        self.mark(clock::STRUCTURES, || "structures for rays".into());
        self.tracker.memory();
        self.tracker.emit(&list);
        // SAFETY: the caller's list; buffers that live as long as it runs; programs of ours, whose root signature has these parameters.
        unsafe {
            let run = |runs: &[Run]| {
                let mut last = None;
                let mut inputs = [None; 2];
                let mut outputs = [None; 2];
                for step in by_program(runs, opt) {
                    if last != Some(step.step) {
                        last = Some(step.step);
                        list.SetPipelineState(r.rays.program(step.step));
                    }
                    let words = step.words.as_slice();
                    list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
                    for (i, from) in step.from.into_iter().enumerate() {
                        if !opt || inputs[i] != Some(from) {
                            inputs[i] = Some(from);
                            list.SetComputeRootShaderResourceView(1 + i as u32, from);
                        }
                    }
                    for (i, to) in [step.to, if step.beside != 0 { step.beside } else { step.to }].into_iter().enumerate() {
                        if !opt || outputs[i] != Some(to) {
                            outputs[i] = Some(to);
                            list.SetComputeRootUnorderedAccessView(3 + i as u32, to);
                        }
                    }
                    list.Dispatch(step.groups, 1, 1);
                }
            };
            if !batch.unpacking.is_empty() || !batch.beside.is_empty() {
                list.SetComputeRootSignature(&r.rays.signature);
                self.state = 0;
                self.sets[1] = Set::default();
            }
            let had_beside = !batch.beside.is_empty();
            if !batch.unpacking.is_empty() {
                run(&batch.unpacking);
                rays::barrier_unpack_to_build(&list, had_beside);
                let unpacked = batch.unpacking.iter().filter(|r| r.step != Step::Instances).count() as u64;
                if unpacked != 0 || !opt {
                    r.rays.counts.unpacked.fetch_add(unpacked, Relaxed);
                }
                for (counter, hits) in r.rays.counts.indices_reused.iter().zip(batch.indices_reused) {
                    if hits != 0 {
                        counter.fetch_add(hits, Relaxed);
                    }
                }
            }
            if !batch.beside.is_empty() {
                run(&batch.beside);
            }
            let has_size_copy = batch.builds.iter().any(|b| b.size.is_some());
            for b in &batch.builds {
                self.crumb(|| format!("build {:#x} kind {} of {} flags {:#x}{}", b.to, b.of.kind, b.of.count, b.flags, if b.again { " again" } else { "" }));
                let flags = if b.again { r.rays.again(b.flags) } else { b.flags };
                let count = if b.of.kind == TOP { b.of.count } else { b.geometries.len() as u32 };
                let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: b.to,
                    Inputs: rays::inputs(b.of.kind, flags, count, b.instances, &b.geometries),
                    SourceAccelerationStructureData: if b.again { b.to } else { 0 },
                    ScratchAccelerationStructureData: b.notes,
                };
                let size = b.size.map(|(at, _)| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                    DestBuffer: at,
                    InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                });
                let built_ex = b.of.kind != TOP
                    && r.rays.elide_positions()
                    && list
                        .cast::<ID3D12GraphicsCommandList4>()
                        .is_ok_and(|l4| crate::render::nvapi_rt::build_blas_ex(&l4, &desc, size.as_ref()));
                if !built_ex {
                    list.BuildRaytracingAccelerationStructure(&desc, size.as_ref().map(std::slice::from_ref));
                }
            }
            let had_compute = !batch.unpacking.is_empty() || had_beside;
            rays::barrier_after_build(&list, self.compute_queue, had_compute, has_size_copy);
            write_places(&list, batch.builds.iter().filter_map(|b| b.mark));
            // (Ray Reconstruction follows what moves in reflections: the instances are on the bench until the next batch.)
            if let Some(store) = rr::store() {
                let took = batch.builds.iter().filter(|b| b.of.kind == TOP).filter(|b| store.take(&list, b.to, b.instances, b.of.count)).count();
                if took != 0 {
                    self.state = 0;
                    self.sets[1] = Set::default();
                }
            }
            // The engine's processor reads the sizes some frames from now. Until then they say nothing.
            let mut copied = false;
            for (at, object) in batch.builds.iter().filter_map(|b| b.size) {
                let address = r.space.title_address(self.arguments_in(object, 0));
                self.reach("a ray structure's size", address, 8);
                r.space.card_writes(address, 8);
                if let Some(p) = r.space.pointer(address) {
                    p.cast::<u64>().write_unaligned(0);
                }
                let (Some((buffer, to)), Some(bench)) = (r.space.place(address), &self.bench) else {
                    r.why("a structure's smaller size has nowhere to go");
                    continue;
                };
                list.CopyBufferRegion(buffer, to, &bench.buffer, at - bench.va, 8);
                copied = true;
            }
            if copied {
                rays::barrier_after_size_copy(&list);
            }
        }
        self.tracker.memory();
        self.worked = true;
    }
}

/// (The least a packed buffer is, for a source that says nothing.)
const _: () = assert!(PACKED_HEAD == 12 && NOWHERE == u32::MAX);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_reuse_needs_a_live_producer_and_every_shader_input() {
        let mut cache = Decodes::default();
        let mut runs = Vec::new();
        let words = [129, 4, 4096, 8, 0];
        for step in [Step::Triangles, Step::Corners] {
            runs.clear();
            assert_eq!(cache.output(&mut runs, step, 16, words, || 256, true), (256, false));
            assert_eq!(cache.output(&mut runs, step, 16, words, || 512, true), (256, true));
            assert_eq!(cache.output(&mut runs, step, 16, words, || 768, false), (768, false));
            assert_eq!(cache.output(&mut runs, step, 32, words, || 1024, true), (1024, false));
            for i in 0..5 {
                let mut changed = words;
                changed[i] ^= 1;
                runs.clear();
                cache.output(&mut runs, step, 16, words, || 256, true);
                assert_eq!(cache.output(&mut runs, step, 16, changed, || 512, true), (512, false));
                assert_eq!(runs.len(), 2);
            }
        }
        runs.clear();
        cache.output(&mut runs, Step::Triangles, 16, words, || 256, true);
        assert_eq!(cache.output(&mut runs, Step::Corners, 16, words, || 512, true), (512, false));
        // Clearing runs between batches invalidates all earlier slots automatically.
        runs.clear();
        assert_eq!(cache.output(&mut runs, Step::Triangles, 16, words, || 1024, true), (1024, false));
        assert_eq!(runs.len(), 1);
    }

    #[test]
    fn interleaved_decodes_share_only_live_outputs_and_their_scratch() {
        let measure = |opt: bool, distinct: u64| {
            let mut cache = Decodes::default();
            let mut runs = Vec::new();
            let mut used = 0u64;
            for i in 0..192u64 {
                let from = 0x1_0000_0000 + (i % distinct) * 16384;
                let reserve = || {
                    used += 6144;
                    used
                };
                let before = runs.len();
                let (to, shared) = cache.output(&mut runs, Step::Triangles, from, [1024, 0, 16384, 2048, 0], reserve, opt);
                let producer = runs.iter().find(|r| r.to == to).unwrap();
                assert_eq!(producer.from[0], from);
                assert_eq!(shared, runs.len() == before);
            }
            (runs.len(), used)
        };
        let [old, new] = [false, true].map(|opt| measure(opt, 64));
        assert_eq!(old, (192, 192 * 6144));
        assert!(new.0 < old.0 && new.1 < old.1, "{old:?} -> {new:?}");
        assert_eq!(new.1, new.0 as u64 * 6144);
        assert_eq!(measure(true, 192), (192, 192 * 6144));
    }

    #[test]
    fn by_program_groups_by_step_preserving_intra_step_order() {
        let mk = |step: Step, id: u64| Run {
            step,
            words: RunWords::inline5([id as u32, 0, 0, 0, 0]),
            from: [id, id],
            to: id,
            beside: 0,
            groups: 1,
        };
        let runs = vec![
            mk(Step::Triangles, 1),
            mk(Step::Corners, 2),
            mk(Step::Triangles, 3),
            mk(Step::Instances, 4),
            mk(Step::Corners, 5),
        ];
        let grouped: Vec<(Step, u64)> = by_program(&runs, true).map(|r| (r.step, r.to)).collect();
        assert_eq!(
            grouped,
            vec![
                (Step::Triangles, 1),
                (Step::Triangles, 3),
                (Step::Corners, 2),
                (Step::Corners, 5),
                (Step::Instances, 4),
            ]
        );
        let ungrouped: Vec<u64> = by_program(&runs, false).map(|r| r.to).collect();
        assert_eq!(ungrouped, vec![1, 2, 3, 4, 5]);
    }
}
