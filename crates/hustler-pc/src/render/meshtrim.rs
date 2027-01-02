// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Tequila / Hustler contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Leaves out what a mesh program hands on and its pixel program never reads.
//!
//! Adapted from Tequila v0.8.1 (`native/crates/tequila-pc/src/render/meshtrim.rs`, GPL-3.0-or-later).
//!
//! The card keeps room for all a mesh program declares, for every vertex and primitive it may give out, from the start of a group until its
//! triangles are set up. That store is small: with 128 vertices a pair of texture clusters holds one group at a time at 48 components and more,
//! two at 32, three at 24 ([`groups`]), and the rest of its lanes stay empty meanwhile. The title's mesh programs write what any of their pixel
//! programs reads, and the driver keeps room for what this one does not.
//!
//! This edits the finished containers: the stores of such outputs go, the outputs behind them get their new numbers, and the tables that describe
//! the interface follow. Every other instruction stays as it is, and so does a pair with anything in it that is not known here. (The classic
//! version has the same in `larp-gpu/src/pipeline/meshtrim.rs`, where it is off by itself.)

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;
use std::sync::{Arc, LazyLock, OnceLock, PoisonError, RwLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::fast::Map;

/// Pairs that hold fewer groups at a time than this take part. `LARP_MESH_TRIM`: those below [`ENOUGH`] unset or with `1`, none with `0`, every
/// pair that gets more of them with `all`. NVIDIA only: [`groups`] was measured there.
fn below() -> u32 {
    static BELOW: OnceLock<u32> = OnceLock::new();
    *BELOW.get_or_init(|| wanted("LARP_MESH_TRIM"))
}

fn wanted(switch: &str) -> u32 {
    let nvidia = super::card::get().is_none_or(|c| c.vendor == 0x10de);
    if nvidia { asked(&std::env::var(switch).unwrap_or_default()) } else { 0 }
}

fn asked(value: &str) -> u32 {
    match value.trim() {
        "0" | "off" | "false" => 0,
        "all" => u32::MAX,
        _ => ENOUGH,
    }
}

/// `LARP_PC_RENDER_MESH_VERTICES=1`, to measure: every mesh program says that it gives out as many primitives as it has vertices (and draws
/// nonsense), so that the counts of a listing tell how many vertices the groups have.
fn says_vertices() -> bool {
    static SAYS: OnceLock<bool> = OnceLock::new();
    *SAYS.get_or_init(|| std::env::var("LARP_PC_RENDER_MESH_VERTICES").is_ok_and(|v| v.trim() == "1"))
}

/// Whether mesh output trimming (or the vertex-count measurement mode) is active on this card.
pub(super) fn enabled() -> bool {
    below() != 0 || says_vertices()
}

/// Pipelines made with fewer outputs.
static TRIMMED: AtomicU64 = AtomicU64::new(0);

/// How many pipelines took part, for the log.
pub(super) fn line() -> String {
    format!("{} mesh pipelines without outputs that nothing reads", TRIMMED.load(Relaxed))
}

/// Two in five of the title's mesh pipelines hold eight groups (a position, a texture coordinate, a colour): most of what `all` compiles anew.
const ENOUGH: u32 = 8;

/// How many groups a pair of texture clusters holds at a time. From a GPU trace on an RTX 4080:
/// the groups in flight stood at this number under five programs of 9 to 50 components.
fn groups(vertices: u32, primitives: u32, components: u32) -> u32 {
    49152 / (vertices * components * 4 + primitives * 3).max(1)
}

type Marks = ([u8; 16], [u8; 16]);
type RewriteKey = (Marks, u32, bool);
type Pair = [Vec<u8>; 2];
type Rewrite = Option<Arc<Pair>>;

fn marks(mesh: &[u8], pixel: &[u8]) -> Option<Marks> {
    // Just as for pipeline names, an absent/unsigned digest is not an identity.
    fn mark(code: &[u8]) -> Option<[u8; 16]> {
        let digest = *code.strip_prefix(b"DXBC")?.first_chunk::<16>()?;
        (digest != [0; 16]).then_some(digest)
    }
    Some((mark(mesh)?, mark(pixel)?))
}

#[derive(Default)]
struct Analysis {
    #[cfg(test)]
    room: OnceLock<Option<u32>>,
    may: OnceLock<bool>,
}

#[derive(Default)]
struct Rewrites {
    by_key: Map<RewriteKey, Arc<OnceLock<Rewrite>>>,
    finished: VecDeque<(RewriteKey, usize)>,
    bytes: usize,
}

#[derive(Default)]
struct Cache {
    analysis: RwLock<Map<Marks, Arc<Analysis>>>,
    rewrites: RwLock<Rewrites>,
}

static CACHE: LazyLock<Cache> = LazyLock::new(Cache::default);
const PAIRS: usize = 32_768;

fn rewrite_budget() -> usize {
    if super::only_compiles().is_some() { 32 << 20 } else { 8 << 20 }
}

impl Cache {
    fn analysis(&self, key: Marks) -> Arc<Analysis> {
        if let Some(a) = self.analysis.read().unwrap_or_else(PoisonError::into_inner).get(&key) {
            return a.clone();
        }
        let mut all = self.analysis.write().unwrap_or_else(PoisonError::into_inner);
        if all.len() >= PAIRS {
            all.clear();
        }
        all.entry(key).or_default().clone()
    }

    fn rewrite(&self, mesh: &[u8], pixel: &[u8], below: u32, vertices: bool) -> Rewrite {
        let make = || rewrite(mesh, pixel, below, vertices).map(Arc::new);
        let Some(pair) = marks(mesh, pixel) else { return make() };
        let key = (pair, below, vertices);
        let cached = self.rewrites.read().unwrap_or_else(PoisonError::into_inner).by_key.get(&key).cloned();
        let cell = cached.unwrap_or_else(|| self.rewrites.write().unwrap_or_else(PoisonError::into_inner).by_key.entry(key).or_default().clone());
        cell.get_or_init(|| {
            // Only this pair waits for the bitcode reader. Charge capacity,
            // including spare bytes, and evict only completed entries.
            let result = make();
            let bytes = result.as_ref().map_or(0, |pair| pair.iter().map(Vec::capacity).sum());
            let mut all = self.rewrites.write().unwrap_or_else(PoisonError::into_inner);
            all.finished.push_back((key, bytes));
            all.bytes += bytes;
            while all.bytes > rewrite_budget() || all.finished.len() > PAIRS {
                let Some((old, size)) = all.finished.pop_front() else {
                    // Nothing completed is left, so no bytes are either.
                    tracing::warn!(bytes = all.bytes, "PC renderer: the count of rewritten programs' bytes was off");
                    all.bytes = 0;
                    break;
                };
                all.by_key.remove(&old);
                all.bytes -= size;
            }
            result
        }).clone()
    }
}

fn analysis(mesh: &[u8], pixel: &[u8]) -> Option<Arc<Analysis>> {
    Some(CACHE.analysis(marks(mesh, pixel)?))
}

/// How many groups the card holds at a time of a pair whose unread outputs are left out; `None` where the two do not read.
#[cfg(test)]
pub(super) fn room(mesh: &[u8], pixel: &[u8]) -> Option<u32> {
    let get = || room_of(mesh, pixel);
    analysis(mesh, pixel).map_or_else(get, |a| *a.room.get_or_init(get))
}

#[cfg(test)]
fn room_of(mesh: &[u8], pixel: &[u8]) -> Option<u32> {
    let (mesh, pixel) = (Container::parse(mesh)?, Container::parse(pixel)?);
    let (outputs, inputs) = (rows(part(&mesh, OSG1)?)?, rows(part(&pixel, ISG1)?)?);
    let (read, holds) = reads(&mesh, &outputs, &Pixel::new(&pixel, &inputs))?;
    Some(holds(&mut read.iter().map(|r| r.1)))
}

/// Part of the name of what the driver made of such a pair: another number when something here changes what comes out.
pub(super) fn version() -> &'static [u8] {
    if says_vertices() { b"as many primitives as vertices 1" } else { b"without what nothing reads 1" }
}

/// Whether such a pair takes part, from what the two say of themselves.
pub(super) fn may(mesh: &[u8], pixel: &[u8]) -> bool {
    let may = || {
        let (mesh, pixel) = (Container::parse(mesh)?, Container::parse(pixel)?);
        let (outputs, inputs) = (rows(part(&mesh, OSG1)?)?, rows(part(&pixel, ISG1)?)?);
        gain(&mesh, &outputs, &Pixel::new(&pixel, &inputs), below()).map(|_| ())
    };
    let get = || says_vertices() || below() != 0 && may().is_some();
    analysis(mesh, pixel).map_or_else(get, |a| *a.may.get_or_init(get))
}

/// A driver call borrows both containers until it returns, even after eviction.
pub(super) type Trimmed = Arc<Pair>;

pub(super) fn trim(mesh: &[u8], pixel: &[u8]) -> Option<Trimmed> {
    let (below, vertices) = (below(), says_vertices());
    let result = CACHE.rewrite(mesh, pixel, below, vertices)?;
    if !vertices {
        TRIMMED.fetch_add(1, Relaxed);
    }
    Some(result)
}

fn rewrite(mesh: &[u8], pixel: &[u8], below: u32, vertices: bool) -> Option<Pair> {
    if vertices {
        return Some([vertices_said(mesh)?, pixel.to_vec()]);
    }
    if below == 0 {
        return None;
    }
    trimmed(mesh, pixel, below)
}

/// The program with its number of vertices for that of its primitives ([`says_vertices`]).
fn vertices_said(mesh: &[u8]) -> Option<Vec<u8>> {
    let mesh = Container::parse(mesh)?;
    let dxil = part(&mesh, DXIL)?;
    let rows = rows(part(&mesh, OSG1)?)?;
    let program = Program::read(&mesh, 1, &rows)?;
    let module = &program.module;
    let (mut values, mut functions, mut edits) = (0u64, Map::default(), Edits::default());
    for (i, item) in module.items.iter().enumerate() {
        match (item.block, module.record(i)) {
            (SYMBOLS, [1, value, name @ ..]) => _ = functions.entry(*value).or_insert_with(|| name.iter().map(|&c| char::from(c as u8)).collect::<String>()),
            (MODULE, [7..=9 | 14, ..]) => values += 1,
            _ => {}
        }
    }
    let counts = functions.iter().find(|(_, name)| name.starts_with("dx.op.setMeshOutputCounts")).map(|(&value, _)| value).filter(|&v| v < values)?;
    // (The one call of three operands whose function lies as far back as this one from a value that can be: its opcode tells it from others.)
    for &(item, next) in &program.calls {
        let r = module.record(item);
        if next.checked_sub(r[4]) == Some(counts) {
            let mut call = r.to_vec();
            call[7] = call[6];
            edits.insert(item, vec![call]);
        }
    }
    let code = module.with(&edits)?;
    let mut out = dxil[..24].to_vec();
    put(&mut out, 4, ((24 + code.len()) / 4) as u32);
    put(&mut out, 20, code.len() as u32);
    out.extend(code);
    let parts: Vec<_> = mesh.parts.iter().map(|p| (p.fourcc, if p.fourcc == DXIL { Cow::Owned(std::mem::take(&mut out)) } else { Cow::Borrowed(p.data) })).collect();
    Some(whole(&parts))
}

/// Only the columns are shared across pairs. The parsed module borrows this pair's inputs
/// and lives until the rewrite is done, even when the columns needed the bitcode reader first.
struct Pixel<'a> {
    container: &'a Container<'a>,
    inputs: &'a [Row<'a>],
    parsed: OnceCell<Option<Program<'a>>>,
}

impl<'a> Pixel<'a> {
    fn new(container: &'a Container<'a>, inputs: &'a [Row<'a>]) -> Self {
        Self { container, inputs, parsed: OnceCell::new() }
    }

    fn program(&self) -> Option<&Program<'a>> {
        self.parsed.get_or_init(|| Program::read(self.container, 0, self.inputs)).as_ref()
    }
}

/// The columns the pixel program reads of each input. The signature says so of all but those it weighs itself, if Microsoft's compiler made it: that
/// notes only what it has weighed. Then the program tells.
fn taken(pixel: &Pixel) -> Vec<u8> {
    const WEIGHTS: u32 = 23;
    type Columns = Arc<OnceLock<Option<Vec<u8>>>>;
    static BY_PIXEL: LazyLock<RwLock<Map<[u8; 16], Columns>>> = LazyLock::new(RwLock::default);
    let inputs = pixel.inputs;
    let open = |i: &Row| i.system() == 0 && i.used() == 0;
    if !inputs.iter().any(|i| i.system() == WEIGHTS) || !inputs.iter().any(open) {
        return inputs.iter().map(Row::used).collect();
    }
    let told = || {
        let program = pixel.program()?;
        let mut taken: Vec<u8> = inputs.iter().map(Row::used).collect();
        for u in &program.uses {
            let row = program.elements[u.element].1;
            taken[row] |= 1 << (inputs[row].first() + u.column);
        }
        Some(taken)
    };
    let mark = pixel.container.raw.get(4..).and_then(|r| r.first_chunk::<16>()).copied();
    if mark.is_none() {
        tracing::warn!("PC renderer: a pixel program without a digest: what it reads is not kept");
    }
    let told = if let Some(mark) = mark.filter(|m| *m != [0; 16]) {
        let cached = BY_PIXEL.read().unwrap_or_else(PoisonError::into_inner).get(&mark).cloned();
        let cell = cached.unwrap_or_else(|| BY_PIXEL.write().unwrap_or_else(PoisonError::into_inner).entry(mark).or_default().clone());
        cell.get_or_init(told).clone()
    } else {
        told()
    };
    // (One that does not read: all of it, then.)
    told.unwrap_or_else(|| inputs.iter().map(Row::mask).collect())
}

/// The pixel program's input for each of the mesh program's outputs, and the columns it reads of it.
type Read = Vec<(Option<usize>, u8)>;

/// What the pixel program reads, and how many groups with any `kept` columns the card holds.
#[allow(clippy::type_complexity)]
fn reads(mesh: &Container, outputs: &[Row], pixel: &Pixel) -> Option<(Read, impl Fn(&mut dyn Iterator<Item = u8>) -> u32 + use<>)> {
    let primitive = part(mesh, PSG1).map_or(Some(Vec::new()), rows)?;
    let maxima = word(part(mesh, PSV0)?, 4 + 12)?;
    let (vertices, primitives) = (maxima & 0xffff, maxima >> 16);

    let inputs = pixel.inputs;
    let taken = taken(pixel);
    let read: Read = outputs
        .iter()
        .map(|out| {
            let input = inputs.iter().position(|i| i.same(out));
            // (Behind a mesh program a value is found by its name: `super::values`.)
            let fits = |i: &usize| inputs[*i].system() == 0 && inputs[*i].mask().count_ones() == out.mask().count_ones();
            if out.system() != 0 || primitive.iter().any(|p| p.same(out)) || !input.iter().all(fits) {
                (None, out.mask())
            } else {
                (input, input.map_or(0, |i| taken[i] >> inputs[i].first() << out.first()))
            }
        })
        .collect();
    Some((read, move |kept: &mut dyn Iterator<Item = u8>| groups(vertices, primitives, kept.map(u8::count_ones).sum())))
}

/// [`reads`], and how many groups it holds of the pair as it is. `None`: those are enough, or leaving out what is not read brings no more.
#[allow(clippy::type_complexity)]
fn gain(mesh: &Container, outputs: &[Row], pixel: &Pixel, below: u32) -> Option<(Read, u32, impl Fn(&mut dyn Iterator<Item = u8>) -> u32 + use<>)> {
    let (read, holds) = reads(mesh, outputs, pixel)?;
    let before = holds(&mut outputs.iter().map(Row::mask));
    if before >= below || holds(&mut read.iter().map(|r| r.1)) <= before {
        return None;
    }
    Some((read, before, holds))
}

fn trimmed(mesh: &[u8], pixel: &[u8], below: u32) -> Option<[Vec<u8>; 2]> {
    let (mesh, pixel) = (Container::parse(mesh)?, Container::parse(pixel)?);
    let (outputs, inputs) = (rows(part(&mesh, OSG1)?)?, rows(part(&pixel, ISG1)?)?);
    let pixel = Pixel::new(&pixel, &inputs);
    let (read, before, holds) = gain(&mesh, &outputs, &pixel, below)?;
    let (m, p) = (Program::read(&mesh, 1, &outputs)?, pixel.program()?);
    let mut keep = Vec::with_capacity(outputs.len());
    for (out, &(input, mut kept)) in outputs.iter().zip(&read) {
        // The new columns are named by constants the programs have: one more until they do.
        while kept != 0 && !(m.can_keep(out, kept) && input.is_none_or(|i| p.can_keep(&inputs[i], moved(kept, out, &inputs[i])))) {
            let more = out.mask() & !kept;
            kept |= more & more.wrapping_neg();
        }
        keep.push(kept);
    }
    // A function declared and never called is no valid DXIL: one output of its type stays.
    // Stable order preserves the first store on ties as well as the order of the functions.
    let mut stores: Vec<_> = m.uses.iter().map(|u| (u.function, m.elements[u.element].1)).collect();
    stores.sort_by_key(|s| s.0);
    for stored in stores.chunk_by(|a, b| a.0 == b.0) {
        if stored.iter().all(|&(_, row)| keep[row] == 0) {
            let &(_, row) = stored.iter().min_by_key(|&&(_, row)| outputs[row].mask().count_ones())?;
            keep[row] = outputs[row].mask();
        }
    }
    if holds(&mut keep.iter().copied()) <= before {
        return None;
    }
    let mut keep_inputs: Vec<u8> = inputs.iter().map(Row::mask).collect();
    for (row, (&(input, _), &kept)) in read.iter().zip(&keep).enumerate() {
        if let Some(input) = input {
            keep_inputs[input] = moved(kept, &outputs[row], &inputs[input]);
        }
    }
    Some([m.without(&keep)?, p.without(&keep_inputs)?])
}

pub(super) fn word(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

pub(super) fn put(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

pub(super) fn part<'a>(container: &Container<'a>, name: Name) -> Option<&'a [u8]> {
    Some(container.part(name)?.data)
}

/// Columns of one row as those of another that has as many.
fn moved(columns: u8, from: &Row, to: &Row) -> u8 {
    columns >> from.first() << to.first()
}

/// The columns `bits` in the numbering of the columns `kept`.
fn gather(bits: u8, kept: u8) -> u8 {
    let columns = (0..8).filter(|c| kept >> c & 1 != 0);
    columns.enumerate().fold(0, |out, (to, from)| out | (bits >> from & 1) << to)
}

/// The strings of `table` at the places `used`, in their order, and where they start now.
fn strings(table: &[u8], used: impl Iterator<Item = u32>, start: usize) -> Option<(Vec<u8>, BTreeMap<u32, u32>)> {
    let mut places: BTreeMap<u32, u32> = used.map(|at| (at, 0)).collect();
    let mut out = Vec::new();
    for (&from, to) in &mut places {
        *to = (start + out.len()) as u32;
        let text = table.get(from as usize..)?;
        out.extend_from_slice(&text[..=text.iter().position(|&b| b == 0)?]);
    }
    Some((out, places))
}

/// A row of a signature part: an element of one register.
struct Row<'a> {
    bytes: &'a [u8; 32],
    name: &'a [u8],
}

fn rows(part: &[u8]) -> Option<Vec<Row<'_>>> {
    let row = |i: usize| {
        let bytes: &[u8; 32] = part.get(8 + 32 * i..40 + 32 * i)?.try_into().ok()?;
        let name = part.get(word(bytes, 4)? as usize..)?;
        let name = &name[..name.iter().position(|&b| b == 0)?];
        Some(Row { bytes, name }).filter(|r| (1..16).contains(&r.mask()) && r.narrowed(r.mask()) == r.mask())
    };
    (word(part, 4)? == 8).then(|| (0..word(part, 0)? as usize).map(row).collect())?
}

impl Row<'_> {
    fn at(&self, at: usize) -> u32 {
        word(self.bytes, at).unwrap_or_default()
    }

    fn index(&self) -> u32 {
        self.at(8)
    }

    fn same(&self, other: &Self) -> bool {
        self.name.eq_ignore_ascii_case(other.name) && self.index() == other.index()
    }

    /// The system value, 0 for one of the program's own.
    fn system(&self) -> u32 {
        self.at(12)
    }

    /// The register, none for a system value kept elsewhere.
    fn register(&self) -> Option<usize> {
        Some(self.at(20) as usize).filter(|&r| r < 256)
    }

    fn mask(&self) -> u8 {
        self.bytes[24]
    }

    /// Of an input, the columns the program reads.
    fn used(&self) -> u8 {
        self.bytes[25] & self.mask()
    }

    fn first(&self) -> u32 {
        self.mask().trailing_zeros()
    }

    /// The columns that `kept` of them are in the end.
    fn narrowed(&self, kept: u8) -> u8 {
        ((1 << kept.count_ones()) - 1) << self.first()
    }
}

/// Bits of LLVM bitcode, read.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// `width` is 32 at most.
    fn fixed(&mut self, width: u32) -> Option<u64> {
        let data = self.data.get(self.at / 8..)?;
        let mut bytes = [0; 8];
        let n = data.len().min(8);
        bytes[..n].copy_from_slice(&data[..n]);
        let value = u64::from_le_bytes(bytes) >> (self.at % 8) & ((1 << width) - 1);
        self.at += width as usize;
        (self.at <= self.data.len() * 8).then_some(value)
    }

    fn vbr(&mut self, width: u32) -> Option<u64> {
        let more = 1 << width.checked_sub(1)?;
        let (mut value, mut shift) = (0, 0);
        loop {
            let chunk = self.fixed(width)?;
            value |= (chunk & (more - 1)).checked_shl(shift)?;
            if chunk & more == 0 {
                return Some(value);
            }
            shift += width - 1;
        }
    }

    fn align(&mut self) {
        self.at = self.at.next_multiple_of(32);
    }

    fn abbreviation(&mut self) -> Option<Vec<Op>> {
        let mut ops = Vec::new();
        for _ in 0..self.vbr(5)? {
            ops.push(if self.fixed(1)? != 0 {
                Op::Literal(self.vbr(8)?)
            } else {
                match self.fixed(3)? {
                    1 => Op::Fixed(self.vbr(5)? as u32),
                    2 => Op::Vbr(self.vbr(5)? as u32),
                    3 => Op::Array,
                    4 => Op::Character,
                    _ => return None,
                }
            });
        }
        let known = |op: &Op| !matches!(op, Op::Fixed(33..) | Op::Vbr(0 | 33..));
        ops.iter().all(known).then_some(ops)
    }

    fn operand(&mut self, op: &Op) -> Option<u64> {
        match *op {
            Op::Literal(value) => Some(value),
            Op::Fixed(width) => self.fixed(width),
            Op::Vbr(width) => self.vbr(width),
            Op::Character => {
                let set = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._";
                Some(set[self.fixed(6)? as usize].into())
            }
            Op::Array => None,
        }
    }

    /// Appends the record's code and operands to `out`.
    fn record(&mut self, abbreviation: Option<&[Op]>, out: &mut Vec<u64>) -> Option<()> {
        let Some(ops) = abbreviation else {
            out.push(self.vbr(6)?);
            for _ in 0..self.vbr(6)? {
                out.push(self.vbr(6)?);
            }
            return Some(());
        };
        let mut ops = ops.iter();
        while let Some(op) = ops.next() {
            if let Op::Array = op {
                let each = ops.next()?;
                for _ in 0..self.vbr(6)? {
                    out.push(self.operand(each)?);
                }
            } else {
                out.push(self.operand(op)?);
            }
        }
        Some(())
    }
}

/// An operand of an abbreviation.
#[derive(Clone)]
enum Op {
    Literal(u64),
    Fixed(u32),
    Vbr(u32),
    Array,
    Character,
}

/// Bits of LLVM bitcode, written.
#[derive(Default)]
struct Out {
    bytes: Vec<u8>,
    held: u64,
    count: u32,
}

impl Out {
    fn fixed(&mut self, value: u64, width: u32) {
        self.held |= value << self.count;
        self.count += width;
        if self.count >= 32 {
            self.bytes.extend_from_slice(&(self.held as u32).to_le_bytes());
            self.held >>= 32;
            self.count -= 32;
        }
    }

    fn vbr(&mut self, mut value: u64, width: u32) {
        let more = 1 << (width - 1);
        while value >= more {
            self.fixed(value & (more - 1) | more, width);
            value >>= width - 1;
        }
        self.fixed(value, width);
    }

    fn align(&mut self) {
        if self.count != 0 {
            self.fixed(0, 32 - self.count);
        }
    }

    fn copy(&mut self, data: &[u8], bits: &Range<usize>) {
        let mut from = Bits { data, at: bits.start };
        while from.at < bits.end {
            let width = (bits.end - from.at).min(32) as u32;
            self.fixed(from.fixed(width).unwrap_or_default(), width);
        }
    }

    /// `record` is the code and the operands.
    fn record(&mut self, record: &[u64], width: u32) {
        self.fixed(3, width);
        self.vbr(record[0], 6);
        self.vbr(record.len() as u64 - 1, 6);
        for &operand in &record[1..] {
            self.vbr(operand, 6);
        }
    }
}

// The blocks of a module.
const INFO: u32 = 0;
pub(super) const MODULE: u32 = 8;
pub(super) const CONSTANTS: u32 = 11;
pub(super) const FUNCTION: u32 = 12;
pub(super) const SYMBOLS: u32 = 14;
pub(super) const METADATA: u32 = 15;
pub(super) const ATTACHMENTS: u32 = 16;
pub(super) const TYPES: u32 = 17;

pub(super) enum What {
    Enter,
    Leave,
    /// Its place in [`Module::records`].
    Record(Range<usize>),
    /// Nothing that matters here.
    Other,
}

pub(super) struct Item {
    pub(super) what: What,
    /// The block it stands in, or the one entered.
    pub(super) block: u32,
    /// Of the abbreviation numbers around it.
    width: u32,
    bits: Range<usize>,
}

/// The bitcode as a list, in its order.
pub(super) struct Module<'a> {
    data: &'a [u8],
    pub(super) items: Vec<Item>,
    records: Vec<u64>,
}

/// What stands in the place of an item: records, each its code and operands.
pub(super) type Edits = Map<usize, Vec<Vec<u64>>>;

impl<'a> Module<'a> {
    pub(super) fn parse(data: &'a [u8]) -> Option<Self> {
        struct Open {
            block: u32,
            width: u32,
            end: usize,
            abbreviations: Vec<Vec<Op>>,
        }
        let mut bits = Bits { data, at: 0 };
        if bits.fixed(32)? != 0xdec0_4342 {
            return None;
        }
        let (mut items, mut records) = (Vec::with_capacity(data.len() / 8), Vec::with_capacity(data.len() / 2));
        // The abbreviations an info block gives to the blocks of a kind.
        let mut shared: Map<u32, Vec<Vec<Op>>> = Map::default();
        let mut about = 0;
        let mut open: Vec<Open> = Vec::new();
        loop {
            let from = bits.at;
            let (block, width) = open.last().map_or((INFO, 2), |o| (o.block, o.width));
            let what = match bits.fixed(width)? {
                0 => {
                    bits.align();
                    if open.pop()?.end != bits.at {
                        return None;
                    }
                    What::Leave
                }
                1 => {
                    let (block, inner) = (bits.vbr(8)? as u32, bits.vbr(4)? as u32);
                    let header = from..bits.at;
                    bits.align();
                    let end = bits.fixed(32)? as usize * 32 + bits.at;
                    let known = matches!(block, INFO | MODULE..=FUNCTION | SYMBOLS..=TYPES);
                    if !known || !(2..=32).contains(&inner) || open.is_empty() != (block == MODULE) {
                        return None;
                    }
                    let abbreviations = shared.get(&block).cloned().unwrap_or_default();
                    open.push(Open { block, width: inner, end, abbreviations });
                    items.push(Item { what: What::Enter, block, width, bits: header });
                    continue;
                }
                2 => {
                    let abbreviation = bits.abbreviation()?;
                    match block {
                        INFO => shared.entry(about).or_default().push(abbreviation),
                        _ => open.last_mut()?.abbreviations.push(abbreviation),
                    }
                    What::Other
                }
                number => {
                    let first = records.len();
                    let abbreviations = &open.last()?.abbreviations;
                    let abbreviation = match number {
                        3 => None,
                        n => Some(&abbreviations.get(n as usize - 4)?[..]),
                    };
                    bits.record(abbreviation, &mut records)?;
                    if block == INFO {
                        if let [1, block] = records[first..] {
                            about = block as u32;
                        }
                        What::Other
                    } else {
                        What::Record(first..records.len())
                    }
                }
            };
            items.push(Item { what, block, width, bits: from..bits.at });
            if open.is_empty() {
                return (bits.at == data.len() * 8).then_some(Self { data, items, records });
            }
        }
    }

    /// The code and the operands of the record `item`.
    pub(super) fn record(&self, item: usize) -> &[u64] {
        match &self.items[item].what {
            What::Record(place) => &self.records[place.clone()],
            _ => &[],
        }
    }

    pub(super) fn with(&self, edits: &Edits) -> Option<Vec<u8>> {
        let mut out = Out { bytes: Vec::with_capacity(self.data.len()), ..Out::default() };
        let mut lengths = Vec::new();
        out.fixed(0xdec0_4342, 32);
        for (i, item) in self.items.iter().enumerate() {
            match (&item.what, edits.get(&i)) {
                (What::Enter, _) => {
                    out.copy(self.data, &item.bits);
                    out.align();
                    lengths.push(out.bytes.len());
                    out.fixed(0, 32);
                }
                (What::Leave, _) => {
                    out.fixed(0, item.width);
                    out.align();
                    let at = lengths.pop()?;
                    let words = (out.bytes.len() - at) / 4 - 1;
                    put(&mut out.bytes, at, words as u32);
                }
                (_, Some(records)) => records.iter().for_each(|r| out.record(r, item.width)),
                _ => out.copy(self.data, &item.bits),
            }
        }
        Some(out.bytes)
    }
}

/// A call that names an element of the signature.
struct Use {
    item: usize,
    /// Its number among the instructions.
    instruction: u64,
    /// The number of the value made next: operands count back from it.
    next: u64,
    function: u64,
    element: usize,
    column: u32,
}

/// A program, seen from one of its signatures.
struct Program<'a> {
    container: &'a Container<'a>,
    /// 0: its inputs, 1: its outputs.
    side: usize,
    rows: &'a [Row<'a>],
    module: Module<'a>,
    /// The records of the types' number, of the types and of the numbered metadata.
    type_count: usize,
    types: Vec<usize>,
    metadata: Vec<usize>,
    /// The record of each metadata name's content.
    named: Map<Vec<u64>, usize>,
    /// Type and record of each constant.
    constants: Map<u64, (u64, usize)>,
    /// The constants outside of the function, by width and value.
    shared: Map<(u64, i64), u64>,
    /// The metadata and the row of each element, by its number.
    elements: Vec<(u64, usize)>,
    uses: Vec<Use>,
    /// Every call: its record and the number of the value made next.
    calls: Vec<(usize, u64)>,
    /// The entry's metadata and that of its signatures.
    entry: u64,
    signatures: u64,
}

impl<'a> Program<'a> {
    fn read(container: &'a Container<'a>, side: usize, rows: &'a [Row<'a>]) -> Option<Self> {
        let dxil = part(container, DXIL)?;
        if word(dxil, 16)? != 16 || word(dxil, 20)? as usize + 24 != dxil.len() {
            return None;
        }
        let module = Module::parse(&dxil[24..])?;
        let mut p = Self {
            container,
            side,
            rows,
            module,
            type_count: 0,
            types: Vec::new(),
            metadata: Vec::new(),
            named: Map::default(),
            constants: Map::default(),
            shared: Map::default(),
            elements: Vec::with_capacity(rows.len()),
            uses: Vec::with_capacity(rows.len()),
            calls: Vec::new(),
            entry: 0,
            signatures: 0,
        };
        p.scan()?;
        p.find_elements()?;
        Some(p)
    }

    /// Counts the values, types, metadata and instructions as a reader of the module does.
    fn scan(&mut self) -> Option<()> {
        let module = &self.module;
        let mut functions: Map<u64, String> = Map::default();
        let mut calls = Vec::new();
        let (mut values, mut kind, mut name, mut instruction) = (0, 0, &[][..], 0);
        // The values of the function, which start with those of the module.
        let (mut inside, mut own, mut bodies) = (false, 0, 0);
        for (i, item) in module.items.iter().enumerate() {
            if let (What::Enter | What::Leave, FUNCTION) = (&item.what, item.block) {
                inside = matches!(item.what, What::Enter);
                own = values;
                bodies += usize::from(inside);
            }
            let r = module.record(i);
            let next = if inside { &mut own } else { &mut values };
            match (item.block, r) {
                (_, []) => {}
                (TYPES, [1, _]) => self.type_count = i,
                // The name of the structure that follows.
                (TYPES, [19, ..]) => {}
                (TYPES, _) => self.types.push(i),
                // Operands that count back from the next value.
                (MODULE, [1, version @ ..]) if version != [1] => return None,
                (MODULE, [7 | 9 | 14, ..]) => *next += 1,
                (MODULE, [8, kind, _, declared, ..]) => {
                    // A function with a body takes nothing: its values start with its constants.
                    if *declared == 0 && module.record(*self.types.get(*kind as usize)?).len() != 3 {
                        return None;
                    }
                    *next += 1;
                }
                (CONSTANTS, [1, of]) => kind = *of,
                (CONSTANTS, r) => {
                    self.constants.insert(*next, (kind, i));
                    if let (false, [7, width], Some(value)) =
                        (inside, module.record(*self.types.get(kind as usize)?), integer(r))
                    {
                        self.shared.entry((*width, value)).or_insert(*next);
                    }
                    *next += 1;
                }
                (METADATA, _) if inside => return None,
                (METADATA, [1 | 2 | 3 | 5, ..]) => self.metadata.push(i),
                (METADATA, [4, text @ ..]) => name = text,
                (METADATA, [10, ..]) => _ = self.named.insert(name.to_vec(), i),
                (METADATA, [6, ..]) => {}
                (METADATA, _) => return None,
                (SYMBOLS, [1, value, text @ ..]) if !inside => {
                    functions.insert(*value, text.iter().map(|&c| char::from(c as u8)).collect());
                }
                // The number of blocks, and places in a source.
                (FUNCTION, [1 | 33 | 35, ..]) => {}
                (FUNCTION, [code, ..]) => {
                    let makes = match (code, r) {
                        (34, [_, _, flags, of, _, ..]) if flags >> 15 & 1 != 0 && flags >> 17 & 1 == 0 => {
                            calls.push((i, instruction, *next));
                            let &[21, _, returns, ..] = module.record(*self.types.get(*of as usize)?) else { return None };
                            module.record(*self.types.get(returns as usize)?) != [2]
                        }
                        (2 | 3 | 16 | 19 | 20 | 26 | 28 | 29 | 38 | 43 | 46, _) => true,
                        (10 | 11 | 12 | 44, _) => false,
                        _ => return None,
                    };
                    *next += u64::from(makes);
                    instruction += 1;
                }
                _ => {}
            }
        }
        let named: &[&str] = match self.side {
            0 => &["loadInput", "evalSnapped", "evalSampleIndex", "evalCentroid", "attributeAtVertex"],
            _ => &["storeVertexOutput"],
        };
        self.calls = calls.iter().map(|&(item, _, next)| (item, next)).collect();
        for (item, instruction, next) in calls {
            let r = module.record(item);
            let function = next.checked_sub(r[4])?;
            let Some(name) = functions.get(&function) else { continue };
            if name.split('.').nth(2).is_some_and(|op| named.contains(&op)) {
                let operand = |at: usize| self.integer(next.checked_sub(*r.get(at)?)?);
                let (element, column) = (operand(6)?.try_into().ok()?, operand(8)?.try_into().ok()?);
                self.uses.push(Use { item, instruction, next, function, element, column });
            }
        }
        (bodies == 1).then_some(())
    }

    fn find_elements(&mut self) -> Option<()> {
        let &[10, entry] = self.module.record(*self.named.get(&text("dx.entryPoints"))?) else { return None };
        self.entry = entry + 1;
        self.signatures = *self.meta(self.entry)?.get(3)?;
        let list = match *self.meta(self.signatures)?.get(1 + self.side)? {
            0 => Vec::new(),
            list => self.meta(list)?[1..].to_vec(),
        };
        for (number, element) in list.into_iter().enumerate() {
            let &[_, id, name, _, _, indices, _, _, _, _, _, _] = self.meta(element)? else { return None };
            let ([1, name @ ..], &[_, index]) = (self.meta(name)?, self.meta(indices)?) else { return None };
            let index = self.meta_integer(index)?;
            let row = self.rows.iter().position(|r| {
                i64::from(r.index()) == index && r.name.iter().map(|&b| u64::from(b)).eq(name.iter().copied())
            })?;
            if self.meta_integer(id)? != number as i64 {
                return None;
            }
            self.elements.push((element, row));
        }
        let known = |u: &Use| self.elements.get(u.element).is_some_and(|e| u.column < self.rows[e.1].mask().count_ones());
        (self.elements.len() == self.rows.len() && self.uses.iter().all(known)).then_some(())
    }

    fn integer(&self, value: u64) -> Option<i64> {
        integer(self.module.record(self.constants.get(&value)?.1))
    }

    /// The metadata record that `reference`, its number and one, names.
    fn meta(&self, reference: u64) -> Option<&[u64]> {
        Some(self.module.record(*self.metadata.get(reference.checked_sub(1)? as usize)?))
    }

    fn meta_integer(&self, reference: u64) -> Option<i64> {
        match *self.meta(reference)? {
            [2, _, value] => self.integer(value),
            _ => None,
        }
    }

    /// A metadata record for a constant of the module.
    fn meta_constant(&self, width: u64, value: u32) -> Option<Vec<u64>> {
        let value = *self.shared.get(&(width, value.into()))?;
        Some(vec![2, self.constants.get(&value)?.0, value])
    }

    /// Of an output the columns the program writes, of an input those it reads.
    fn used(&self, row: &Row) -> u8 {
        if self.side == 0 { row.used() } else { !row.bytes[25] & row.mask() }
    }

    /// Whether the module has the constants that name the columns `kept` of `row`.
    fn can_keep(&self, row: &Row, kept: u8) -> bool {
        let has = |width, value: u32| self.shared.contains_key(&(width, value.into()));
        let count = kept.count_ones();
        kept == row.mask()
            || has(8, count)
                && has(32, gather(self.used(row), kept).into())
                && (kept == row.narrowed(kept) || (0..count).all(|c| has(8, c)))
    }

    /// The columns of the packed signature with `keep` of each row.
    fn columns(&self, keep: &[u8]) -> usize {
        let rows = self.rows.iter().zip(keep).filter(|&(_, &kept)| kept != 0);
        let end = |(r, &kept): (&Row, &u8)| Some(r.register()? * 4 + 8 - r.narrowed(kept).leading_zeros() as usize);
        rows.filter_map(end).max().unwrap_or(0)
    }

    /// `table`, which has `each` entries for a column of the packed signature, for its `columns`
    /// columns with `keep` of each row.
    fn moved<T: Copy + Default>(&self, keep: &[u8], table: &[T], each: usize, columns: usize) -> Option<Vec<T>> {
        let mut new = vec![T::default(); each * columns];
        for (row, &kept) in self.rows.iter().zip(keep) {
            let Some(register) = row.register() else { continue };
            let from = (0..4).filter(|c| kept >> c & 1 != 0);
            for (to, from) in from.enumerate() {
                let (to, from) = (register * 4 + row.first() as usize + to, register * 4 + from);
                new.get_mut(each * to..each * (to + 1))?.copy_from_slice(table.get(each * from..each * (from + 1))?);
            }
        }
        Some(new)
    }

    /// The container with the columns `keep` of each row of the signature.
    fn without(&self, keep: &[u8]) -> Option<Vec<u8>> {
        if self.rows.iter().map(Row::mask).eq(keep.iter().copied()) {
            return Some(self.container.raw.to_vec());
        }
        let mut dxil = part(self.container, DXIL)?[..24].to_vec();
        let code = self.module.with(&self.edits(keep)?)?;
        put(&mut dxil, 4, ((24 + code.len()) / 4) as u32);
        put(&mut dxil, 20, code.len() as u32);
        dxil.extend(code);
        let signature = [ISG1, OSG1][self.side];
        let mut parts = Vec::with_capacity(self.container.parts.len());
        for p in &self.container.parts {
            parts.push((p.fourcc, match p.fourcc {
                DXIL => Cow::Owned(std::mem::take(&mut dxil)),
                PSV0 => Cow::Owned(self.validation(p.data, keep)?),
                // None, as in every translation.
                HASH => Cow::Owned(vec![0; p.data.len()]),
                name if name == signature => Cow::Owned(self.signature(p.data, keep)?),
                _ => Cow::Borrowed(p.data),
            }));
        }
        Some(whole(&parts))
    }

    /// The changes to the bitcode.
    fn edits(&self, keep: &[u8]) -> Option<Edits> {
        let mut edits = Edits::default();
        // The new number of each element.
        let numbers: Vec<usize> = self
            .elements
            .iter()
            .scan(0, |n, e| Some(std::mem::replace(n, *n + usize::from(keep[e.1] != 0))))
            .collect();
        let mut gone = Vec::new();
        for u in &self.uses {
            let row = self.elements[u.element].1;
            let (kept, place) = (keep[row], 1 << (self.rows[row].first() + u.column));
            if kept & place == 0 {
                // The signature does not list this read.
                if self.side == 0 {
                    return None;
                }
                gone.push(u.instruction);
                edits.insert(u.item, Vec::new());
                continue;
            }
            let mut call = self.module.record(u.item).to_vec();
            let (number, column) = (numbers[u.element], (kept & (place - 1)).count_ones());
            if number != u.element {
                call[6] = u.next - self.shared.get(&(32, number as i64))?;
            }
            if column != u.column {
                call[8] = u.next - self.shared.get(&(8, column.into()))?;
            }
            if (number, column) != (u.element, u.column) {
                edits.insert(u.item, vec![call]);
            }
        }
        // What is attached to an instruction names it by its number.
        for (i, item) in self.module.items.iter().enumerate() {
            let r = self.module.record(i);
            if item.block == ATTACHMENTS && r.len() % 2 == 0 && !r.is_empty() {
                let new = match gone.binary_search(&r[1]) {
                    Ok(_) => Vec::new(),
                    Err(before) => vec![[&[r[0], r[1] - before as u64], &r[2..]].concat()],
                };
                edits.insert(i, new);
            }
        }
        self.edit_view_state(keep, &mut edits)?;

        // The elements that change, their list and what leads to it are written anew behind the
        // old ones, which nothing names any more.
        let mut new: Vec<Vec<u64>> = Vec::new();
        let mut add = |record: Vec<u64>| {
            new.push(record);
            (self.metadata.len() + new.len()) as u64
        };
        let mut list = vec![3];
        for (old, &(reference, row)) in self.elements.iter().enumerate() {
            let (row, kept) = (&self.rows[row], keep[row]);
            if kept == 0 {
                continue;
            }
            let mut element = self.meta(reference)?.to_vec();
            if numbers[old] != old {
                element[1] = add(self.meta_constant(32, numbers[old] as u32)?);
            }
            if kept != row.mask() {
                element[8] = add(self.meta_constant(8, kept.count_ones())?);
                if element[11] != 0 {
                    // Tag 3, the columns used.
                    let &[code, tag, _] = self.meta(element[11])? else { return None };
                    if self.meta_integer(tag)? != 3 {
                        return None;
                    }
                    let used = add(self.meta_constant(32, gather(self.used(row), kept).into())?);
                    element[11] = add(vec![code, tag, used]);
                }
            }
            list.push(if numbers[old] == old && kept == row.mask() { reference } else { add(element) });
        }
        let mut signatures = self.meta(self.signatures)?.to_vec();
        signatures[1 + self.side] = if list.len() == 1 { 0 } else { add(list) };
        let mut entry = self.meta(self.entry)?.to_vec();
        entry[3] = add(signatures);
        let entry = add(entry);
        edits.insert(*self.named.get(&text("dx.entryPoints"))?, vec![vec![10, entry - 1]]);
        self.append(&mut edits, *self.metadata.last()?, new);
        Some(edits)
    }

    /// Puts `new` behind the record `item`.
    fn append(&self, edits: &mut Edits, item: usize, new: Vec<Vec<u64>>) {
        edits.entry(item).or_insert_with(|| vec![self.module.record(item).to_vec()]).extend(new);
    }

    /// The array that says which outputs depend on which inputs: how many columns there are of
    /// both, then a set of outputs for each input. It gets a length of its own, and so a type.
    fn edit_view_state(&self, keep: &[u8], edits: &mut Edits) -> Option<()> {
        let Some(&named) = self.named.get(&text("dx.viewIdState")) else { return Some(()) };
        let &[_, node] = self.module.record(named) else { return None };
        let &[_, reference] = self.meta(node + 1)? else { return None };
        let &[2, kind, value] = self.meta(reference)? else { return None };
        let &[11, length, of] = self.module.record(*self.types.get(kind as usize)?) else { return None };
        let constant = self.constants.get(&value)?.1;
        let old: Vec<u64> = match self.module.record(constant) {
            [2] => vec![0; length as usize],
            [22, words @ ..] => words.to_vec(),
            [7, values @ ..] => values.iter().map(|&v| Some(self.integer(v)? as u32 as u64)).collect::<Option<_>>()?,
            _ => return None,
        };
        let columns = self.columns(keep);
        let new = match (&old[..], self.side) {
            ([0, _, rest @ ..], 1) => [&[0, columns as u64][..], rest].concat(),
            ([inputs, outputs, table @ ..], 0) => {
                let each = outputs.div_ceil(32) as usize;
                if table.len() != *inputs as usize * each {
                    return None;
                }
                [vec![columns as u64, *outputs], self.moved(keep, table, each, columns)?].concat()
            }
            _ => return None,
        };
        let array = [11, new.len() as u64, of];
        let number = self.types.iter().position(|&t| self.module.record(t) == array).unwrap_or(self.types.len()) as u64;
        if number == self.types.len() as u64 {
            edits.insert(self.type_count, vec![vec![1, number + 1]]);
            self.append(edits, *self.types.last()?, vec![array.to_vec()]);
        }
        edits.insert(constant, vec![vec![1, number], [vec![22], new].concat(), vec![1, kind]]);
        edits.insert(self.metadata[reference as usize - 1], vec![vec![2, number, value]]);
        Some(())
    }

    /// The signature part.
    fn signature(&self, old: &[u8], keep: &[u8]) -> Option<Vec<u8>> {
        let kept: Vec<_> = self.rows.iter().zip(keep).filter(|&(_, &kept)| kept != 0).collect();
        let (mut names, places) = strings(old, kept.iter().map(|(r, _)| r.at(4)), 8 + 32 * kept.len())?;
        // The SDK's compiler fills up the last word (its table for validation is longer, too).
        if word(part(self.container, PSV0)?, 0)? >= 52 {
            names.resize(names.len().next_multiple_of(4), 0);
        }
        let mut out = [(kept.len() as u32).to_le_bytes(), 8u32.to_le_bytes()].concat();
        for (row, &kept) in kept {
            let mut bytes = *row.bytes;
            put(&mut bytes, 4, *places.get(&row.at(4))?);
            if kept != row.mask() {
                let used = gather(self.used(row), kept) << row.first();
                bytes[24] = row.narrowed(kept);
                bytes[25] = if self.side == 0 { used } else { !used & 15 };
            }
            out.extend_from_slice(&bytes);
        }
        out.extend(names);
        Some(out)
    }

    /// The part with what the runtime checks a pipeline by.
    fn validation(&self, old: &[u8], keep: &[u8]) -> Option<Vec<u8>> {
        let size = word(old, 0)? as usize;
        let mut info = old.get(4..4 + size)?.to_vec();
        // From version 1 on; no use of the view's number.
        if size < 36 || info[25] != 0 {
            return None;
        }
        let mut at = 4 + size;
        let mut take = |n: usize| {
            at += n;
            old.get(at - n..at)
        };
        let count = word(take(4)?, 0)? as usize;
        let mut resources = (count as u32).to_le_bytes().to_vec();
        if count != 0 {
            let each = take(4)?;
            resources.extend_from_slice(each);
            resources.extend_from_slice(take(count * word(each, 0)? as usize)?);
        }
        let length = word(take(4)?, 0)? as usize;
        let texts = take(length)?;
        let length = word(take(4)?, 0)? as usize;
        let indices = take(4 * length)?;
        let counts = [info[28], info[29], info[30]].map(usize::from);
        let count: usize = counts.iter().sum();
        if count != 0 && word(take(4)?, 0)? != 16 {
            return None;
        }
        let first = counts[0] * self.side;
        let mut elements = Vec::with_capacity(count);
        for (i, element) in take(16 * count)?.chunks_exact(16).enumerate() {
            let mut element = element.to_vec();
            if (first..first + counts[self.side]).contains(&i) {
                let kept = keep[self.elements.get(i - first)?.1];
                if kept == 0 {
                    continue;
                }
                element[10] = element[10] & 0xf0 | kept.count_ones() as u8;
            }
            elements.push(element);
        }
        let registers = |keep: &[u8]| self.columns(keep).div_ceil(4);
        let vectors = usize::from(info[31 + self.side]);
        let each = (usize::from(info[32]) * 4).div_ceil(32) * 4;
        let table = &old[at..];
        // A mesh program has no inputs its outputs could depend on.
        let inputs = if self.side == 0 { vectors } else { 0 };
        if table.len() != inputs * 4 * each || self.side == 1 && info[31] != 0 {
            return None;
        }
        let table = if self.side == 0 { self.moved(keep, table, each, registers(keep) * 4)? } else { Vec::new() };
        info[31 + self.side] = registers(keep) as u8;
        info[28 + self.side] = keep.iter().filter(|&&kept| kept != 0).count() as u8;

        // The names and lists of indices still in use, in their order.
        let entry = if size >= 52 { word(&info, 48)? } else { 0 };
        let used = elements.iter().map_while(|e| word(e, 0)).chain([0, entry]);
        let (mut texts, places) = strings(texts, used, 0)?;
        texts.resize(texts.len().next_multiple_of(4), 0);
        if size >= 52 {
            put(&mut info, 48, places[&entry]);
        }
        let mut lists: BTreeMap<(u32, u8), u32> = elements.iter().map_while(|e| Some(((word(e, 4)?, e[8]), 0))).collect();
        let mut new = Vec::new();
        for (&(from, rows), to) in &mut lists {
            *to = new.len() as u32 / 4;
            new.extend_from_slice(indices.get(from as usize * 4..(from as usize + usize::from(rows)) * 4)?);
        }
        for e in &mut elements {
            let list = lists[&(word(e, 4)?, e[8])];
            let name = places[&word(e, 0)?];
            put(e, 0, name);
            put(e, 4, list);
        }
        let mut out = old[..4].to_vec();
        out.extend(info);
        out.extend(resources);
        out.extend((texts.len() as u32).to_le_bytes());
        out.extend(texts);
        out.extend((new.len() as u32 / 4).to_le_bytes());
        out.extend(new);
        if !elements.is_empty() {
            out.extend(16u32.to_le_bytes());
            out.extend(elements.concat());
        }
        out.extend(table);
        Some(out)
    }
}

/// A container of `parts`.
pub(super) fn whole(parts: &[(Name, Cow<'_, [u8]>)]) -> Vec<u8> {
    let mut out = b"DXBC".to_vec();
    out.extend([0; 16]);
    // The version, the size, the number of parts.
    for word in [1, 0, parts.len() as u32] {
        out.extend(word.to_le_bytes());
    }
    let mut at = 32 + 4 * parts.len();
    for (_, data) in parts {
        out.extend((at as u32).to_le_bytes());
        at += 8 + data.len();
    }
    put(&mut out, 24, at as u32);
    for (name, data) in parts {
        out.extend(name);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    }
    let digest = digest(&out);
    out[4..20].copy_from_slice(&digest);
    out
}

/// The value of an integer constant's record.
pub(super) fn integer(record: &[u64]) -> Option<i64> {
    match *record {
        [2] => Some(0),
        [4, value] => Some((value >> 1) as i64 * if value & 1 == 0 { 1 } else { -1 }),
        _ => None,
    }
}

fn text(text: &str) -> Vec<u64> {
    text.bytes().map(u64::from).collect()
}

pub(super) type Name = [u8; 4];
pub(super) const DXIL: Name = *b"DXIL";
pub(super) const PSV0: Name = *b"PSV0";
const ISG1: Name = *b"ISG1";
const OSG1: Name = *b"OSG1";
const PSG1: Name = *b"PSG1";
pub(super) const HASH: Name = *b"HASH";

pub(super) struct Part<'a> {
    pub(super) fourcc: Name,
    pub(super) data: &'a [u8],
    #[cfg(test)]
    offset: usize,
}

/// A container: its parts, in their order.
pub(super) struct Container<'a> {
    raw: &'a [u8],
    pub(super) parts: Vec<Part<'a>>,
}

impl<'a> Container<'a> {
    pub(super) fn parse(raw: &'a [u8]) -> Option<Self> {
        if raw.get(..4)? != b"DXBC" || word(raw, 24)? as usize != raw.len() {
            return None;
        }
        let part = |i: usize| {
            let offset = word(raw, 32 + 4 * i)? as usize;
            let len = word(raw, offset + 4)? as usize;
            Some(Part {
                fourcc: raw.get(offset..offset + 4)?.try_into().ok()?,
                data: raw.get(offset + 8..(offset + 8).checked_add(len)?)?,
                #[cfg(test)]
                offset,
            })
        };
        let parts = (0..word(raw, 28)? as usize).map(part).collect::<Option<_>>()?;
        Some(Self { raw, parts })
    }

    fn part(&self, name: Name) -> Option<&Part<'a>> {
        self.parts.iter().find(|p| p.fourcc == name)
    }
}

/// The sum D3D12 looks at, of a whole container.
fn digest(container: &[u8]) -> [u8; 16] {
    hash(container.get(20..).unwrap_or_default())
}

const MD5_K: [u32; 64] = [
    0xd76a_a478, 0xe8c7_b756, 0x2420_70db, 0xc1bd_ceee,
    0xf57c_0faf, 0x4787_c62a, 0xa830_4613, 0xfd46_9501,
    0x6980_98d8, 0x8b44_f7af, 0xffff_5bb1, 0x895c_d7be,
    0x6b90_1122, 0xfd98_7193, 0xa679_438e, 0x49b4_0821,
    0xf61e_2562, 0xc040_b340, 0x265e_5a51, 0xe9b6_c7aa,
    0xd62f_105d, 0x0244_1453, 0xd8a1_e681, 0xe7d3_fbc8,
    0x21e1_cde6, 0xc337_07d6, 0xf4d5_0d87, 0x455a_14ed,
    0xa9e3_e905, 0xfcef_a3f8, 0x676f_02d9, 0x8d2a_4c8a,
    0xfffa_3942, 0x8771_f681, 0x6d9d_6122, 0xfde5_380c,
    0xa4be_ea44, 0x4bde_cfa9, 0xf6bb_4b60, 0xbebf_bc70,
    0x289b_7ec6, 0xeaa1_27fa, 0xd4ef_3085, 0x0488_1d05,
    0xd9d4_d039, 0xe6db_99e5, 0x1fa2_7cf8, 0xc4ac_5665,
    0xf429_2244, 0x432a_ff97, 0xab94_23a7, 0xfc93_a039,
    0x655b_59c3, 0x8f0c_cc92, 0xffef_f47d, 0x8584_5dd1,
    0x6fa8_7e4f, 0xfe2c_e6e0, 0xa301_4314, 0x4e08_11a1,
    0xf753_7e82, 0xbd3a_f235, 0x2ad7_d2bb, 0xeb86_d391,
];

/// The container hash D3D12 checks: MD5 whose last block carries the bit
/// count first and `2 × bytes + 1` last instead of standard padding.
fn hash(data: &[u8]) -> [u8; 16] {
    let len = data.len();
    let left = len % 64;
    let mut tail = [0u8; 128];
    let tail_len = if left < 56 {
        tail[..4].copy_from_slice(&((len as u32) << 3).to_le_bytes());
        tail[4..4 + left].copy_from_slice(&data[len - left..]);
        tail[4 + left] = 0x80;
        tail[60..64].copy_from_slice(&(((len as u32) << 1) | 1).to_le_bytes());
        64
    } else {
        tail[..left].copy_from_slice(&data[len - left..]);
        tail[left] = 0x80;
        tail[64..68].copy_from_slice(&((len as u32) << 3).to_le_bytes());
        tail[124..128].copy_from_slice(&(((len as u32) << 1) | 1).to_le_bytes());
        128
    };
    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for block in data[..len - left]
        .as_chunks::<64>()
        .0
        .iter()
        .chain(tail[..tail_len].as_chunks::<64>().0)
    {
        md5_block(&mut state, block);
    }
    let mut out = [0; 16];
    for (o, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        o.copy_from_slice(&s.to_le_bytes());
    }
    out
}

#[inline]
fn md5_block(state: &mut [u32; 4], block: &[u8; 64]) {
    const S0: [u32; 4] = [7, 12, 17, 22];
    const S1: [u32; 4] = [5, 9, 14, 20];
    const S2: [u32; 4] = [4, 11, 16, 23];
    const S3: [u32; 4] = [6, 10, 15, 21];

    let mut x = [0u32; 16];
    for (dst, chunk) in x.iter_mut().zip(block.as_chunks::<4>().0) {
        *dst = u32::from_le_bytes(*chunk);
    }
    let [mut a, mut b, mut c, mut d] = *state;

    for i in 0..16 {
        let f = (b & c) | (!b & d);
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[i])
            .wrapping_add(x[i])
            .rotate_left(S0[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for i in 16..32 {
        let f = (d & b) | (!d & c);
        let g = (5 * i + 1) & 15;
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[i])
            .wrapping_add(x[g])
            .rotate_left(S1[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for i in 32..48 {
        let f = b ^ c ^ d;
        let g = (3 * i + 5) & 15;
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[i])
            .wrapping_add(x[g])
            .rotate_left(S2[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }
    for i in 48..64 {
        let f = c ^ (b | !d);
        let g = (7 * i) & 15;
        let r = a
            .wrapping_add(f)
            .wrapping_add(MD5_K[i])
            .wrapping_add(x[g])
            .rotate_left(S3[i & 3]);
        (a, b, c, d) = (d, b.wrapping_add(r), b, c);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
}

#[cfg(test)]
mod tests {
    use super::*;

    enum Node {
        Block(u32, Vec<Node>),
        Record(Vec<u64>),
        /// Values and their widths.
        Fields(Vec<(u64, u32)>),
    }
    use Node::*;

    fn write(out: &mut Out, nodes: &[Node], width: u32) {
        for node in nodes {
            match node {
                Record(record) => out.record(record, width),
                Fields(fields) => fields.iter().for_each(|&(value, width)| out.fixed(value, width)),
                Block(number, inner) => {
                    out.fixed(1, width);
                    out.vbr(u64::from(*number), 8);
                    out.vbr(4, 4);
                    out.align();
                    let at = out.bytes.len();
                    out.fixed(0, 32);
                    write(out, inner, 4);
                    out.fixed(0, 4);
                    out.align();
                    let words = (out.bytes.len() - at) / 4 - 1;
                    put(&mut out.bytes, at, words as u32);
                }
            }
        }
    }

    fn words(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn named(code: u64, name: &str) -> Vec<u64> {
        [vec![code], text(name)].concat()
    }

    /// Name, index, system value, register, columns, those used.
    type Element = (&'static str, u32, u32, u32, u8, u8);

    /// The names of `elements`, each once, and where each one's starts.
    fn names(elements: &[Element], start: usize) -> (Vec<u8>, Vec<u32>) {
        let mut names: Vec<u8> = Vec::new();
        let place = |e: &Element| {
            let name = [e.0.as_bytes(), &[0]].concat();
            let at = names.windows(name.len()).position(|w| w == name).unwrap_or(names.len());
            if at == names.len() {
                names.extend(name);
            }
            (start + at) as u32
        };
        let places = elements.iter().map(place).collect();
        (names, places)
    }

    /// A program that writes (`side` 1) or reads (0) the used columns of `elements`, for 128
    /// vertices and primitives. Its last instruction has metadata attached. `more` stands behind
    /// the other blocks.
    fn program(side: usize, elements: &[Element], more: Vec<Node>) -> Vec<u8> {
        let packed = elements.iter().map(|e| e.3 * 4 + 8 - e.4.leading_zeros()).max().unwrap();
        let registers = packed.div_ceil(4);
        // Which of the pixel program's four outputs column n goes into: the low bits of n.
        let table: Vec<u32> = (0..packed).map(|n| n % 16).collect();
        let state = if side == 1 { vec![0, packed, 0] } else { [&[packed, 4][..], &table].concat() };

        // The values: two functions, the i32 0 to 40 from 2 on and 171, the i8 0 to 4 from 44
        // on, a float, the array. Those of the function start at 51.
        let number = |n: u64| Record(if n == 0 { vec![2] } else { vec![4, n * 2] });
        let mut constants = vec![Record(vec![1, 1])];
        constants.extend((0..=40).chain([171]).map(number));
        constants.push(Record(vec![1, 2]));
        constants.extend((0..=4).map(number));
        let array = [vec![7], state.iter().map(|&n| u64::from(n) + 2).collect()].concat();
        constants.extend([vec![1, 3], vec![6, 0], vec![1, 7], array].map(Record));

        let mut metadata: Vec<Node> = Vec::new();
        let mut add = |record: Vec<u64>| {
            metadata.push(Record(record));
            metadata.len() as u64
        };
        let mut list = vec![3];
        for (i, &(name, index, system, register, mask, used)) in elements.iter().enumerate() {
            let first = mask.trailing_zeros();
            let [id, index, rows, register, tag, used] =
                [i as u32, index, 1, register, 3, (used >> first).into()].map(|n| add(vec![2, 1, u64::from(n) + 2]));
            let [kind, columns, first] =
                [system.min(3), mask.count_ones(), first].map(|n| add(vec![2, 2, u64::from(n) + 44]));
            let (name, index, usage) = (add(named(1, name)), add(vec![3, index]), add(vec![3, tag, used]));
            list.push(add(vec![3, id, name, kind, kind, index, kind, rows, columns, register, first, usage]));
        }
        let list = add(list);
        let signatures = add(if side == 1 { vec![3, 0, list, 0] } else { vec![3, list, 0, 0] });
        let (main, name) = (add(vec![2, 4, 0]), add(named(1, "main")));
        let entry = add(vec![3, main, name, signatures, 0, 0]);
        let state_value = add(vec![2, 7, 50]);
        let state_node = add(vec![3, state_value]);
        for (name, node) in [("dx.entryPoints", entry), ("dx.viewIdState", state_node)] {
            metadata.extend([named(4, name), vec![10, node - 1]].map(Record));
        }

        let (mut next, mut body) = (51, vec![Record(vec![1, 1])]);
        for (i, &(_, _, _, _, mask, used)) in elements.iter().enumerate() {
            for column in (0..4).filter(|c| used >> c & 1 != 0) {
                let column = u64::from(column - mask.trailing_zeros());
                // The type, the function, the operation, the element, the row, the column.
                let mut call = vec![34, 0, 1 << 15, 5, next - 1, next - 43, next - 2 - i as u64, next - 2, next - 44 - column];
                call.extend(if side == 1 { vec![next - 49, next - 2] } else { vec![next - 2] });
                body.push(Record(call));
                next += 1 - side as u64;
            }
        }
        let calls = body.len() as u64 - 1;
        body.extend([Record(vec![10]), Block(ATTACHMENTS, vec![Record(vec![11, calls, 0, 0])])]);
        let (op, returns) = if side == 1 { ("dx.op.storeVertexOutput.f32", 0) } else { ("dx.op.loadInput.f32", 3) };
        let types = [
            vec![1, 8], vec![2], vec![7, 32], vec![7, 8], vec![3], vec![21, 0, 0], vec![21, 0, returns, 1, 1, 1, 2],
            vec![16], vec![11, state.len() as u64, 1],
        ];
        let mut module = vec![
            Record(vec![1, 1]),
            Block(TYPES, types.map(Record).into()),
            Record(vec![8, 4, 0, 0, 0]),
            Record(vec![8, 5, 0, 1, 0]),
            Block(CONSTANTS, constants),
            Block(METADATA, metadata),
            Block(SYMBOLS, [[vec![1, 0], text("main")].concat(), [vec![1, 1], text(op)].concat()].map(Record).into()),
            Block(FUNCTION, body),
        ];
        module.extend(more);
        let mut code = Out::default();
        code.fixed(0xdec0_4342, 32);
        write(&mut code, &[Block(MODULE, module)], 2);
        let size = code.bytes.len() as u32;
        let dxil = [words(&[0x6_0066, 6 + size / 4, 0x4c49_5844, 0x106, 16, size]), code.bytes].concat();

        let (text, places) = names(elements, 8 + 32 * elements.len());
        let mut signature = words(&[elements.len() as u32, 8]);
        for (&(_, index, system, register, mask, used), name) in elements.iter().zip(places) {
            signature.extend(words(&[0, name, index, system, 3, register]));
            signature.extend([mask, if side == 1 { !used & 15 } else { used }, 0, 0, 0, 0, 0, 0]);
        }
        signature.extend(text);

        let mut validation = words(&[48, 0, 0, 0, 128 | 128 << 16, 0, 0]);
        let (count, registers) = (elements.len() as u8, registers as u8);
        let counts = if side == 1 { [0, count, 0, 0, registers] } else { [count, 0, 0, registers, 1] };
        validation.extend([&[0; 4][..], &counts, &[0; 15]].concat());
        let (mut text, places) = names(elements, 1);
        text.insert(0, 0);
        text.resize(text.len().next_multiple_of(4), 0);
        let mut indices: Vec<u32> = elements.iter().map(|e| e.1).collect();
        indices.sort_unstable();
        indices.dedup();
        validation.extend([words(&[0, text.len() as u32]), text, words(&[indices.len() as u32])].concat());
        validation.extend(words(&indices));
        validation.extend(words(&[16]));
        for (&(_, index, _, register, mask, _), name) in elements.iter().zip(places) {
            let columns = (mask.trailing_zeros() << 4 | mask.count_ones() | 0x40) as u8;
            validation.extend(words(&[name, indices.partition_point(|&i| i < index) as u32]));
            validation.extend([1, register as u8, columns, 0, 3, 2, 0, 0]);
        }
        if side == 0 {
            validation.extend(words(&table));
            validation.resize(validation.len() + (usize::from(registers) * 4 - table.len()) * 4, 0);
        }
        whole(&[
            ([ISG1, OSG1][side], signature.into()),
            (PSV0, validation.into()),
            (DXIL, dxil.into()),
        ])
    }

    /// What `reference` says, with all it leads to.
    fn told(p: &Program, reference: u64) -> String {
        match p.meta(reference) {
            None => "none".to_owned(),
            Some([1, name @ ..]) => format!("{name:?}"),
            Some(&[2, kind, value]) => format!("{:?} {:?}", p.module.record(p.types[kind as usize]), p.integer(value)),
            Some(node) => node[1..].iter().map(|&r| format!("({})", told(p, r))).collect(),
        }
    }

    /// All that a container says of one side of its interface.
    #[derive(Debug, PartialEq)]
    struct Interface {
        entry: String,
        view_state: Vec<i64>,
        uses: Vec<(usize, u32)>,
        attached: Vec<u64>,
        signature: Vec<u8>,
        validation: Vec<u8>,
    }

    fn interface(bytes: &[u8], side: usize) -> Interface {
        let container = Container::parse(bytes).unwrap();
        assert_eq!(bytes[4..20], digest(bytes));
        let [signature, validation] =
            [[ISG1, OSG1][side], PSV0].map(|name| part(&container, name).unwrap());
        let rows = rows(signature).unwrap();
        let p = Program::read(&container, side, &rows).unwrap();
        let node = p.module.record(p.named[&text("dx.viewIdState")])[1] + 1;
        let &[2, kind, value] = p.meta(p.meta(node).unwrap()[1]).unwrap() else { panic!() };
        let view_state: Vec<i64> = match p.module.record(p.constants[&value].1) {
            [7, values @ ..] => values.iter().map(|&v| p.integer(v).unwrap()).collect(),
            [22, values @ ..] => values.iter().map(|&v| v as i64).collect(),
            other => panic!("{other:?}"),
        };
        assert_eq!(p.module.record(p.types[kind as usize]), [11, view_state.len() as u64, 1]);
        let attached = |i: &usize| p.module.items[*i].block == ATTACHMENTS && !p.module.record(*i).is_empty();
        Interface {
            entry: told(&p, p.entry),
            view_state,
            uses: p.uses.iter().map(|u| (u.element, u.column)).collect(),
            attached: p.module.record((0..p.module.items.len()).find(attached).unwrap()).to_vec(),
            signature: signature.to_vec(),
            validation: validation.to_vec(),
        }
    }

    /// 32 components: two groups at a time.
    const OUTPUTS: [Element; 9] = [
        ("SV_Position", 0, 1, 0, 0b1111, 0b1111),
        ("TEXCOORD", 0, 0, 1, 0b1111, 0b1111),
        ("TEXCOORD", 1, 0, 2, 0b1111, 0b1111),
        ("TEXCOORD", 2, 0, 3, 0b0111, 0b0111),
        ("TEXCOORD", 3, 0, 3, 0b1000, 0b1000),
        ("NORMAL", 0, 0, 4, 0b1111, 0b1111),
        ("NORMAL", 1, 0, 5, 0b1111, 0b0111),
        ("COLOR", 0, 0, 6, 0b1111, 0b1111),
        ("COLOR", 1, 0, 7, 0b1111, 0b1111),
    ];
    /// The columns a pixel program reads of each.
    const READ: [u8; 9] = [0b0011, 0b0101, 0, 0b0010, 0b1000, 0b0111, 0, 0b0001, 0];

    fn inputs(read: [u8; 9]) -> [Element; 9] {
        std::array::from_fn(|i| {
            let (name, index, system, register, mask, _) = OUTPUTS[i];
            (name, index, system, register, mask, read[i])
        })
    }

    #[test]
    fn simultaneous_rewrites_share_bit_exact_containers_and_negative_results() {
        let (mesh, pixel) = (program(1, &OUTPUTS, Vec::new()), program(0, &inputs(READ), Vec::new()));
        let cache = Cache::default();
        let expected = trimmed(&mesh, &pixel, ENOUGH).unwrap();
        let get = || cache.rewrite(&mesh, &pixel, ENOUGH, false).unwrap();
        let pairs = std::thread::scope(|s| {
            let runs: Vec<_> = (0..16).map(|_| s.spawn(get)).collect();
            runs.into_iter().map(|r| r.join().unwrap()).collect::<Vec<_>>()
        });
        assert_eq!(*pairs[0], expected);
        assert!(pairs.iter().all(|p| Arc::ptr_eq(p, &pairs[0])));
        for _ in 0..2 {
            assert!(cache.rewrite(&mesh, &pixel, 0, false).is_none());
            assert_eq!(cache.rewrite(&mesh, &pixel, ENOUGH, true).as_deref(), rewrite(&mesh, &pixel, ENOUGH, true).as_ref());
        }
        assert_eq!(cache.rewrites.read().unwrap().finished.len(), 3);
        let mut unsigned = mesh.clone();
        unsigned[4..20].fill(0);
        assert!(marks(&unsigned, &pixel).is_none());
        assert_eq!(cache.rewrite(&unsigned, &pixel, ENOUGH, false).as_deref(), trimmed(&unsigned, &pixel, ENOUGH).as_ref());
    }

    #[test]
    fn weighted_inputs_match_an_uncached_rewrite_across_workers() {
        let mesh = program(1, &OUTPUTS, Vec::new());
        let elements = [&inputs(READ)[..], &[("SV_Barycentrics", 0, 23, 9, 0b0111, 0b0001)]].concat();
        let mut pixel = program(0, &elements, Vec::new());
        let at = Container::parse(&pixel).unwrap().part(ISG1).unwrap().offset;
        pixel[at + 16 + 32 + 25] = 0; // The bitcode still reads two columns here.
        pixel[4..20].fill(0); // No digest, so even the column cache is bypassed.
        let expected = trimmed(&mesh, &pixel, ENOUGH).unwrap();
        let mark = digest(&pixel);
        pixel[4..20].copy_from_slice(&mark);
        let cache = Cache::default();
        let start = std::sync::Barrier::new(22);
        std::thread::scope(|s| {
            for _ in 0..22 {
                s.spawn(|| {
                    start.wait();
                    // All workers consult the same column cache, then the same rewrite cache.
                    assert_eq!(trimmed(&mesh, &pixel, ENOUGH).as_ref(), Some(&expected));
                    for _ in 0..4 {
                        assert_eq!(cache.rewrite(&mesh, &pixel, ENOUGH, false).as_deref(), Some(&expected));
                    }
                });
            }
        });
        assert_eq!(cache.rewrites.read().unwrap().finished.len(), 1);
    }

    #[test]
    fn a_trimmed_pair_says_what_one_written_so_does() {
        let (mesh, pixel) = (program(1, &OUTPUTS, Vec::new()), program(0, &inputs(READ), Vec::new()));
        let pair = trimmed(&mesh, &pixel, ENOUGH).unwrap();
        // The registers stay, the columns read move together.
        let mut left = [
            ("SV_Position", 0, 1, 0, 0b1111, 0b1111),
            ("TEXCOORD", 0, 0, 1, 0b0011, 0b0011),
            ("TEXCOORD", 2, 0, 3, 0b0001, 0b0001),
            ("TEXCOORD", 3, 0, 3, 0b1000, 0b1000),
            ("NORMAL", 0, 0, 4, 0b0111, 0b0111),
            ("COLOR", 0, 0, 6, 0b0001, 0b0001),
        ];
        assert_eq!(interface(&pair[0], 1), interface(&program(1, &left, Vec::new()), 1));

        left[0].5 = 0b0011;
        let mut asked = interface(&program(0, &left, Vec::new()), 0);
        // The outputs a column goes into are those of the column it was.
        let was = [(0, 0), (1, 1), (2, 2), (3, 3), (4, 4), (5, 6), (12, 13), (15, 15), (16, 16), (17, 17), (18, 18), (24, 24)];
        let mut table = [0; 28];
        for (now, before) in was {
            table[now] = before % 16;
        }
        asked.view_state = [25, 4].into_iter().chain(table[..25].iter().map(|&n| n.into())).collect();
        asked.validation.truncate(asked.validation.len() - 4 * table.len());
        asked.validation.extend(words(&table));
        assert_eq!(interface(&pair[1], 0), asked);
        // Nothing is left to do then.
        assert!(trimmed(&pair[0], &pair[1], u32::MAX).is_none());
    }

    #[test]
    fn a_pair_stays_as_it_is() {
        let (mesh, pixel) = (program(1, &OUTPUTS, Vec::new()), program(0, &inputs(READ), Vec::new()));
        // All of it is read.
        assert!(trimmed(&mesh, &program(0, &inputs(OUTPUTS.map(|e| e.4)), Vec::new()), u32::MAX).is_none());
        // Ten groups at a time as it is.
        let small = program(1, &OUTPUTS[..2], Vec::new());
        let few = program(0, &inputs([0b0011, 0, 0, 0, 0, 0, 0, 0, 0])[..2], Vec::new());
        assert!(trimmed(&small, &few, ENOUGH).is_none());
        assert!(trimmed(&small, &few, u32::MAX).is_some());
        // A block that is not known.
        let odd = || vec![Block(18, Vec::new())];
        assert!(trimmed(&program(1, &OUTPUTS, odd()), &pixel, u32::MAX).is_none());
        assert!(trimmed(&mesh, &program(0, &inputs(READ), odd()), u32::MAX).is_none());
        // The program reads a column that its signature does not list.
        let mut hidden = pixel;
        let at = Container::parse(&hidden).unwrap().part(ISG1).unwrap().offset;
        assert_eq!(std::mem::replace(&mut hidden[at + 16 + 32 + 25], 0b0001), 0b0101);
        assert!(trimmed(&mesh, &hidden, u32::MAX).is_none());
    }

    #[test]
    fn a_value_may_lie_elsewhere_in_the_pixel_program() {
        let mesh = program(1, &OUTPUTS, Vec::new());
        let mut elsewhere = inputs(READ);
        // Another register, and the first column of its own in the place of the last beside another value.
        (elsewhere[5].3, elsewhere[4].3, elsewhere[4].4, elsewhere[4].5) = (9, 8, 0b0001, 0b0001);
        let pair = trimmed(&mesh, &program(0, &elsewhere, Vec::new()), ENOUGH).unwrap();
        let usual = trimmed(&mesh, &program(0, &inputs(READ), Vec::new()), ENOUGH).unwrap();
        assert!(pair[0] == usual[0]);
        let (one, other) = (interface(&pair[1], 0), interface(&usual[1], 0));
        assert_eq!(one.uses, other.uses);
        let of = |bytes: &[u8]| rows(part(&Container::parse(bytes).unwrap(), ISG1).unwrap()).unwrap().iter().map(|r| (r.register(), r.mask())).collect::<Vec<_>>();
        assert_eq!((of(&pair[1])[3], of(&pair[1])[4]), ((Some(8), 0b0001), (Some(9), 0b0111)));
        assert_eq!(room(&mesh, &program(0, &elsewhere, Vec::new())), room(&mesh, &program(0, &inputs(READ), Vec::new())));
    }

    #[test]
    fn what_the_program_weighs_itself_is_read_though_the_signature_is_silent() {
        let mesh = program(1, &OUTPUTS, Vec::new());
        let elements = [&inputs(READ)[..], &[("SV_Barycentrics", 0, 23, 9, 0b0111, 0b0110)]].concat();
        let said = program(0, &elements, Vec::new());
        let mut silent = said.clone();
        let at = Container::parse(&silent).unwrap().part(ISG1).unwrap().offset;
        assert_eq!(std::mem::replace(&mut silent[at + 16 + 32 + 25], 0), 0b0101);
        // (As the compiler would have marked it.)
        let mark = digest(&silent);
        silent[4..20].copy_from_slice(&mark);
        assert_eq!(room(&mesh, &silent), room(&mesh, &said));
        let [one, other] = [&said, &silent].map(|pixel| trimmed(&mesh, pixel, ENOUGH).unwrap());
        assert!(one[0] == other[0]);
        assert_eq!(interface(&one[1], 0).uses, interface(&other[1], 0).uses);
    }

    #[test]
    fn the_switch_says_which_pairs_take_part() {
        assert_eq!(["", "0", "1", " on ", "all"].map(asked), [ENOUGH, 0, ENOUGH, ENOUGH, u32::MAX]);
    }

    #[test]
    fn groups_follow_from_what_is_declared() {
        let held = [(9, 9), (23, 4), (24, 3), (31, 3), (32, 2), (47, 2), (48, 1), (62, 1)];
        for (components, n) in held {
            assert_eq!(groups(128, 128, components), n, "{components}");
        }
    }

    #[test]
    fn abbreviated_records_are_read_and_written_whole() {
        // For the constants: code 22, then an array of seven bits each.
        let abbreviation = [(2, 4), (3, 5), (1, 1), (22, 8), (0, 1), (3, 3), (0, 1), (1, 3), (7, 5)];
        let record = [(4, 4), (3, 6), (65, 7), (0, 7), (127, 7)];
        let module = vec![
            Block(INFO, vec![Record(vec![1, CONSTANTS.into()]), Fields(abbreviation.to_vec())]),
            Block(CONSTANTS, vec![Fields(record.to_vec()), Record(vec![1, 1 << 40])]),
        ];
        let mut out = Out::default();
        out.fixed(0xdec0_4342, 32);
        write(&mut out, &[Block(MODULE, module)], 2);
        let module = Module::parse(&out.bytes).unwrap();
        let at = (0..module.items.len()).find(|&i| !module.record(i).is_empty()).unwrap();
        assert_eq!((module.record(at), module.record(at + 1)), (&[22, 65, 0, 127][..], &[1, 1 << 40][..]));
        assert_eq!(module.with(&Edits::default()).unwrap(), out.bytes);

        let edits = [(at, vec![vec![22, 1 << 33], vec![2]])].into_iter().collect();
        let new = module.with(&edits).unwrap();
        let new = Module::parse(&new).unwrap();
        let records: Vec<_> = (0..new.items.len()).map(|i| new.record(i)).filter(|r| !r.is_empty()).collect();
        assert_eq!(records, [&[22, 1 << 33][..], &[2], &[1, 1 << 40]]);
        // Cut short.
        assert!(Module::parse(&out.bytes[..out.bytes.len() - 4]).is_none());
    }

    /// Pairs of the game's programs, from the list of its pipelines: what is trimmed and how long it takes. With `LARP_TEST_MESH_PAIRS=<folder>`
    /// some of them go there, for the SDK's validator to look at.
    #[test]
    #[ignore = "needs the pack of the game's programs"]
    fn pairs_of_the_game() {
        use super::super::desc::Stage;
        use super::super::pack::{Pack, tests::real};
        let pack = Pack::open(&real()).unwrap();
        let folder = std::env::var_os("LARP_TEST_MESH_PAIRS").map(std::path::PathBuf::from);
        let list = std::fs::read_to_string(std::env::var_os("LARP_TEST_MESH_LIST").expect("lines of two hashes")).unwrap();
        let (mut asked, mut can, mut new, mut time, mut looking) = (0, 0, 0, std::time::Duration::ZERO, std::time::Duration::ZERO);
        for line in list.lines() {
            let mut hashes = line.split_whitespace().map(|h| u64::from_str_radix(h, 16).unwrap());
            let (mesh, pixel) = (hashes.next().unwrap(), hashes.next().unwrap());
            let (Some(m), Some(p)) = (pack.find(mesh, Stage::Mesh), pack.find(pixel, Stage::Pixel)) else { continue };
            asked += 1;
            let start = std::time::Instant::now();
            let may = may(&m.code, &p.code);
            looking += start.elapsed();
            if !may {
                continue;
            }
            can += 1;
            let start = std::time::Instant::now();
            let pair = trimmed(&m.code, &p.code, ENOUGH);
            time += start.elapsed();
            let Some(pair) = pair else {
                println!("not trimmed: {line}");
                continue;
            };
            new += 1;
            assert!(!super::super::values::misfit(&super::super::values::handed_on(&pair[0]).unwrap(), &super::super::values::taken(&pair[1]).unwrap(), true).is_some_and(|why| panic!("{line}: {why}")));
            if let Some(folder) = &folder {
                for (bytes, stage) in pair.iter().zip(["mesh", "pixel"]) {
                    std::fs::write(folder.join(format!("{mesh:016x}-{pixel:016x}.{stage}")), bytes).unwrap();
                }
                std::fs::write(folder.join(format!("{mesh:016x}-{pixel:016x}.said")), vertices_said(&m.code).unwrap_or_default()).unwrap();
            }
        }
        println!("{asked} pairs, {can} hold too few groups, {new} trimmed in {time:?}, looked at in {looking:?}");
    }
}
