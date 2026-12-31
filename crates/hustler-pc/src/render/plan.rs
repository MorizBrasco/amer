// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What a pipeline of ours wants set before a draw or dispatch.
//!
//! The finished programs name their inputs by registers; the root signature gives each a root parameter; the plan says for every
//! root parameter where its value comes from in the engine's terms: a **slot** is a root parameter of the title's root signature (a table,
//! the root constants or a root view), an **entry** the number of a 32-byte record in that table.
use super::desc::Stage;

/// The registers t252 to t255 in space 1, in one descriptor table of four that every stage shares: the tables of view numbers, the byte
/// shifts of raw views, one unused and the strides. The four descriptors are written once, so the parameter is set once per root signature.
pub const SYSTEM_VIEWS: u32 = 4;

/// Where one word of a program's `b0, space0` comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// Word `dword` of the title's root constants (root parameter `slot`).
    Constant { slot: u8, dword: u32 },
    /// The word that names the table at the title's root parameter `slot`: its place in t252 in bytes, times eight. `packed`: the program
    /// takes a raw view's byte shift from bits 28 and 29 of the table's word (its binding data's flag bit 0) and not from t253; a program
    /// without the flag needs the word without them, so the two read copies of the table of their own when a view has a shift.
    Table { slot: u8, packed: bool },
    Zero,
    /// The quad mask of the draw as the program wants it.
    QuadMask,
    /// Two bits for each promoted raw view: its byte shift behind a multiple of 16, divided by four.
    RawShifts,
    /// The first group in x of the dispatch.
    FirstGroupX,
    /// Half of the address of the structure for rays at entry `entry` of the table at the title's root parameter `slot`, bits 32 and up
    /// where `high`. The programs tell by it which structure a hit is in; they read nothing there.
    Address { slot: u8, entry: u32, high: bool },
    /// The word of entry `entry` of the table at the title's root parameter `slot`, as the table's words have it: one look-up less for the program
    /// ([`super::fidelity`]; no program of the pack asks for it).
    Entry { slot: u8, entry: u32 },
    /// One of the renderer's own words, where the title's program reads nothing of its own ([`super::fidelity`]).
    Said(super::fidelity::words::Word),
    /// A word none of the finished programs asked for when this was written (its number, for the log).
    Other(u32),
}

/// Where a stage's words are set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordsAt {
    /// Root constants of parameter `param`.
    Constants { param: u32 },
    /// A root constant view of parameter `param` (the pipelines whose constants do not fit the 64 words of a root signature): the
    /// recorder puts the words into upload memory.
    View { param: u32 },
}

/// `count` words of `b0, space0`; `from[i]` makes word `from[i].0` (words nobody makes are zero).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words {
    pub at: WordsAt,
    pub count: u32,
    pub from: Vec<(u32, Source)>,
}

/// A root view of the title's own (root parameter `slot`), as a root descriptor of ours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootView {
    pub slot: u8,
    pub param: u32,
}

/// The constant view at an entry of a table, as a root constant view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableCbv {
    pub slot: u8,
    pub entry: u32,
    pub param: u32,
}

/// The raw buffer at an entry of a table, as a root shader view: the address on 16 bytes, the rest as two bits of the word
/// [`Source::RawShifts`] at `2 * shift_index`. A view of more than `max_bytes` (0: any) must not be read past them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableRawSrv {
    pub shift_index: u8,
    pub slot: u8,
    pub entry: u32,
    pub max_bytes: u32,
    pub param: u32,
}

/// The structure for rays at an entry of a table, as a root shader view; and, for a program that looks up the triangles it hits, where in the
/// pool each instance's are, as a root unordered view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableStructure {
    pub slot: u8,
    pub entry: u32,
    pub param: u32,
    pub places: Option<u32>,
}

/// The view at an entry of a table, as a descriptor of a root descriptor table. `shape` as the binding data has it (low six bits: 10 a
/// typed buffer, 11 a raw one, else a texture: 1 of one dimension, 2 of two, 4 of three, 5 a cube, 7 an array of two; the finished
/// programs have no structured views); for a raw one `shift_index` as in [`TableRawSrv`], else 0xff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableView {
    pub shift_index: u8,
    pub slot: u8,
    pub entry: u32,
    pub shape: u8,
}

/// `count` descriptors in one run of the view heap from parameter `param`; `views` are the ones a program reads, by their place in the run
/// (a place nobody names wants a null view).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub param: u32,
    pub count: u32,
    pub views: Vec<(u32, TableView)>,
}

/// `count` samplers from entry `first` of a table, in one run of the sampler heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Samplers {
    pub slot: u8,
    pub first: u32,
    pub count: u32,
    pub param: u32,
}

/// One program's part of the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagePlan {
    pub stage: Stage,
    pub words: Option<Words>,
    pub root_srvs: Vec<RootView>,
    pub root_uavs: Vec<RootView>,
    pub root_cbvs: Vec<RootView>,
    pub cbvs: Vec<TableCbv>,
    pub raw_srvs: Vec<TableRawSrv>,
    pub structures: Vec<TableStructure>,
    /// The pool of the structures' triangles, when one of them wants places in it.
    pub pool: Option<u32>,
    /// Single views (a run of one) and the bundle.
    pub srvs: Vec<Run>,
    pub uavs: Vec<Run>,
    pub samplers: Vec<Samplers>,
    /// Entries (slot, entry) whose 16-bit float or signed buffer views are shown as the unsigned format of the same layout.
    pub halves: Vec<(u8, u32)>,
}

/// The plan of a pipeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Entries (slot, entry) of tables whose word some stage takes as a place in the view heap and nothing else (`slot_views` of the
    /// binding data, all stages together, sorted, each once): the recorder gives these a descriptor and never the short form that names
    /// bytes of the constants' ring.
    pub slot_entries: Vec<(u8, u32)>,
    /// Tables (slots) of which some stage takes the words of all buffers so, at places it works out itself. Sorted, each once.
    pub slot_tables: Vec<u8>,
    /// Some stage finds its textures by the words of its tables alone: those on their way are waited for there.
    pub by_words: bool,
    /// The parameter of the table of [`SYSTEM_VIEWS`], when a program reads one of them.
    pub system: Option<u32>,
    /// The parameter of the 1-descriptor NVAPI extension UAV table (`u127, space99`), when any stage uses NVAPI op98.
    pub nvapi_extn: Option<u32>,
    pub stages: Vec<StagePlan>,
    /// The words of the root signature all this takes (at most 64).
    pub dwords: u32,
}

impl Plan {
    /// Whether its program knows of parts of a dispatch: it adds the first group's number to its own.
    pub fn in_parts(&self) -> bool {
        self.stages.iter().filter_map(|s| s.words.as_ref()).any(|w| w.from.iter().any(|&(_, from)| from == Source::FirstGroupX))
    }
}
