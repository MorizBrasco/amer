// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) VODKA / Tequila / Hustler contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Runtime DXIL rewriter for NVIDIA's promoted constant-buffer stale-row bug
//! (VODKA v0.9.0 `b66448fd9`, `#3894`, GPL-3.0-or-later).
//!
//! NVIDIA drivers (RTX 20–50, drivers 566–621) can return stale values for reads of promoted
//! constant buffers (`b128+`, `space1`) at a compile-time constant row index, causing clothing,
//! building facades, and shadows to flicker. Adding the host's runtime zero dword
//! (`Source::Zero` in `b0, space0`, already present from LarpCity `#2811`) to each promoted
//! CBV row hides the constant from NVIDIA's compiler without changing any binding, root
//! signature, or shader output.
//!
//! Rewriting finished DXIL containers in memory (reusing the LLVM 3.7 bitcode reader/writer
//! from [`super::meshtrim`]) fixes existing `render.pack` files without forcing a rebuild,
//! while remaining idempotent on future packs that already have VODKA `#3894` baked in.
//!
//! Active on NVIDIA (`0x10de`) graphics stages only (`Compute` is skipped).
//! Opt-out kill-switch: `LARP_PROMOTED_ROW_ZERO=0`.

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, OnceLock, PoisonError, RwLock};

use super::bindings::Bindings;
use super::desc::Stage;
use super::fast::Map;
use super::meshtrim::{
    ATTACHMENTS, CONSTANTS, Container, DXIL, Edits, FUNCTION, HASH, METADATA, MODULE, Module, PSV0, SYMBOLS, TYPES, What, integer, part, put, whole, word,
};
use super::plan::Source;

/// Promoted root CBV base register in `space1` (`larp_shader::emit::shader::PROMOTED_CBV_BASE`).
const PROMOTED_CBV_BASE: i64 = 128;
/// DXIL resource class for constant buffers (`CBuffer`).
const CLASS_CBV: i64 = 2;
/// `PSV0` resource type for constant buffers (`PSVResourceType::CBV`).
const PSV_TYPE_CBV: u32 = 2;

/// Bump when the rewritten DXIL output changes.
const VERSION: &[u8] = b"promoted cbv rows hidden 1";

pub(super) fn version() -> &'static [u8] {
    VERSION
}

/// Whether promoted-CBV row hiding is active on this card (`NVIDIA` + `LARP_PROMOTED_ROW_ZERO != 0`).
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| wanted("LARP_PROMOTED_ROW_ZERO"))
}

fn wanted(switch: &str) -> bool {
    let nvidia = super::card::get().is_none_or(|c| c.vendor == 0x10de);
    nvidia && asked(&std::env::var(switch).unwrap_or_default())
}

fn asked(value: &str) -> bool {
    !matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
}

/// Unique shader containers rewritten with hidden promoted-CBV rows.
static REWRITTEN: AtomicU64 = AtomicU64::new(0);

/// Summary line for the renderer's periodic stats log.
pub(super) fn line() -> String {
    format!("{} shaders with hidden promoted CBV rows", REWRITTEN.load(Relaxed))
}

fn zero_index(bindings: &Bindings) -> Option<u32> {
    bindings.words.iter().find_map(|&(idx, src)| matches!(src, Source::Zero).then_some(idx))
}

/// Fast O(bindings) pre-filter on `PSV0` (no bitcode parsing) checking whether `code` declares
/// both `b0, space0` (`UserData`) and at least one promoted root CBV (`b128+, space1`).
pub(super) fn has_promoted_cbv_and_b0(code: &[u8]) -> bool {
    let check = || -> Option<bool> {
        let container = Container::parse(code)?;
        let psv = part(&container, PSV0)?;
        let info_size = word(psv, 0)? as usize;
        let table = psv.get(4usize.checked_add(info_size)?..)?;
        let count = word(table, 0)? as usize;
        if count == 0 {
            return Some(false);
        }
        let stride = word(table, 4)? as usize;
        if stride < 16 {
            return None;
        }
        let records = table.get(8..)?.get(..count.checked_mul(stride)?)?;
        let mut has_b0 = false;
        let mut has_promoted = false;
        for r in records.chunks_exact(stride) {
            if word(r, 0) != Some(PSV_TYPE_CBV) {
                continue;
            }
            match (word(r, 4), word(r, 8)) {
                (Some(0), Some(0)) => has_b0 = true,
                (Some(1), Some(reg)) if i64::from(reg) >= PROMOTED_CBV_BASE => has_promoted = true,
                _ => {}
            }
        }
        Some(has_b0 && has_promoted)
    };
    check().unwrap_or(false)
}

/// Fast check used by pipeline cache naming (`Recipe::name_with`): whether `code` is eligible
/// for promoted-CBV row hiding on this card.
pub(super) fn may(stage: Stage, code: &[u8], bindings: &Bindings) -> bool {
    may_with(stage, code, bindings, enabled())
}

fn may_with(stage: Stage, code: &[u8], bindings: &Bindings, on: bool) -> bool {
    on && stage != Stage::Compute && zero_index(bindings).is_some() && has_promoted_cbv_and_b0(code)
}

type CacheKey = ([u8; 16], u32);
type Rewrite = Option<Arc<Vec<u8>>>;

fn digest_of(code: &[u8]) -> Option<[u8; 16]> {
    let digest = *code.strip_prefix(b"DXBC")?.first_chunk::<16>()?;
    (digest != [0; 16]).then_some(digest)
}

#[derive(Default)]
struct Rewrites {
    by_key: Map<CacheKey, Arc<OnceLock<Rewrite>>>,
    finished: VecDeque<(CacheKey, usize)>,
    bytes: usize,
}

static CACHE: LazyLock<RwLock<Rewrites>> = LazyLock::new(RwLock::default);

fn rewrite_budget() -> usize {
    if super::only_compiles().is_some() { 32 << 20 } else { 8 << 20 }
}

/// Rewrites `code` so every promoted CBV load adds `Source::Zero` from `b0, space0`.
/// Returns `None` when disabled, not applicable, already hidden, or on any unexpected bitcode form.
pub(super) fn hide(stage: Stage, code: &[u8], bindings: &Bindings) -> Option<Arc<Vec<u8>>> {
    if !enabled() || stage == Stage::Compute {
        return None;
    }
    let zero_idx = zero_index(bindings)?;
    if !has_promoted_cbv_and_b0(code) {
        return None;
    }
    let Some(mark) = digest_of(code) else {
        let out = rewrite(code, zero_idx)?;
        REWRITTEN.fetch_add(1, Relaxed);
        return Some(Arc::new(out));
    };
    let key = (mark, zero_idx);
    let slot = {
        let guard = CACHE.read().unwrap_or_else(PoisonError::into_inner);
        guard.by_key.get(&key).cloned()
    };
    let slot = slot.unwrap_or_else(|| {
        let mut guard = CACHE.write().unwrap_or_else(PoisonError::into_inner);
        guard.by_key.entry(key).or_insert_with(|| Arc::new(OnceLock::new())).clone()
    });
    let mut made_now = false;
    let out = slot
        .get_or_init(|| {
            made_now = true;
            rewrite(code, zero_idx).map(|bytes| {
                REWRITTEN.fetch_add(1, Relaxed);
                Arc::new(bytes)
            })
        })
        .clone();
    if made_now {
        let size = out.as_ref().map_or(0, |b| b.len());
        let mut guard = CACHE.write().unwrap_or_else(PoisonError::into_inner);
        guard.finished.push_back((key, size));
        guard.bytes += size;
        let budget = rewrite_budget();
        while guard.bytes > budget && guard.finished.len() > 1 {
            let Some((old, old_size)) = guard.finished.pop_front() else { break };
            guard.bytes = guard.bytes.saturating_sub(old_size);
            guard.by_key.remove(&old);
        }
    }
    out
}

/// Pure container rewriter (independent of card/env/cache) for testing and validation.
pub(super) fn rewrite(code: &[u8], zero_idx: u32) -> Option<Vec<u8>> {
    let container = Container::parse(code)?;
    let old = part(&container, DXIL)?;
    if word(old, 16)? != 16 || (word(old, 20)? as usize).checked_add(24)? != old.len() {
        return None;
    }
    let module = Module::parse(&old[24..])?;
    let body = Body::read(&module)?;
    let edits = body.hide_promoted_rows(zero_idx)?;
    let bits = module.with(&edits)?;
    let mut dxil = old[..24].to_vec();
    put(&mut dxil, 4, ((24 + bits.len()) / 4) as u32);
    put(&mut dxil, 20, bits.len() as u32);
    dxil.extend(bits);
    let parts = container.parts.iter().map(|p| {
        let data = match p.fourcc {
            DXIL => Cow::Borrowed(&dxil[..]),
            // Zeroed HASH, matching `meshtrim` and `larp-shader`.
            HASH => Cow::Owned(vec![0; p.data.len()]),
            _ => Cow::Borrowed(p.data),
        };
        (p.fourcc, data)
    });
    Some(whole(&parts.collect::<Vec<_>>()))
}

// LLVM 3.7 function block instruction codes.
const BINARY: u64 = 2;
const CAST: u64 = 3;
const RET: u64 = 10;
const BRANCH: u64 = 11;
const SWITCH: u64 = 12;
const UNREACHABLE: u64 = 15;
const PHI: u64 = 16;
const ALLOCA: u64 = 19;
const LOAD: u64 = 20;
const EXTRACT: u64 = 26;
const COMPARE: u64 = 28;
const SELECT: u64 = 29;
const CALL: u64 = 34;
const ATOMICRMW: u64 = 38;
const GEP: u64 = 43;
const STORE: u64 = 44;
const CMPXCHG: u64 = 46;
const BINOP_ADD: u64 = 0;

struct Line {
    item: usize,
    /// Value ID produced by this instruction (if it produces one), or the next value ID otherwise.
    next: u64,
    /// Basic block index (0 = entry block).
    block: u64,
}

struct Body<'a> {
    module: &'a Module<'a>,
    types: Vec<usize>,
    /// Named functions: `value_id -> name`.
    functions: Map<u64, String>,
    /// Function type index for each declared/defined function: `value_id -> type_idx`.
    func_types: Map<u64, u64>,
    /// Integer constants of any width (`i1`, `i8`, `i16`, `i32`, `i64`): `value_id -> value`.
    integers: Map<u64, i64>,
    /// Module-level integer constants by `(type_idx, value) -> value_id`.
    mod_ints: Map<(u64, i64), u64>,
    /// Aggregate constants `[v0, v1, v2, v3]` (used for `%dx.types.ResBind`).
    aggregates: Map<u64, Vec<u64>>,
    /// Module-level aggregate constants by `(type_idx, elems) -> value_id`.
    mod_aggs: Map<(u64, Vec<u64>), u64>,
    /// Metadata nodes in order (1-based references in metadata records).
    metadata: Vec<usize>,
    /// Named metadata `name_bytes -> record item index`.
    named_md: Map<Vec<u64>, usize>,
    /// End of module-level constants (first function-local value ID).
    consts_end: u64,
    /// Item index of the last record in the module-level `CONSTANTS` block, and its active `SETTYPE`.
    last_mod_const: Option<(usize, u64)>,
    lines: Vec<Line>,
    /// Maps value ID -> index in `lines`.
    makes: Map<u64, usize>,
}

/// Range of relative-value operand indices in an instruction record (excluding `PHI`).
fn counted(record: &[u64]) -> Option<Range<usize>> {
    let end = match record {
        [CAST | LOAD | EXTRACT, _, ..] | [RET, _] => 2,
        [BINARY | COMPARE | ATOMICRMW | STORE, _, _, ..] => 3,
        [SELECT | CMPXCHG, _, _, _, ..] => 4,
        [GEP, _, _, _, ..] => return Some(3..record.len()),
        // Call with explicit function type, without fast-math flags.
        [CALL, _, flags, _, _, ..] if flags >> 15 & 1 != 0 && flags >> 17 & 1 == 0 => return Some(4..record.len()),
        // Call with explicit function type and fast-math flags (`flags >> 17 & 1 != 0`).
        [CALL, _, flags, _, _, _, ..] if flags >> 15 & 1 != 0 && flags >> 17 & 1 != 0 => return Some(5..record.len()),
        [BRANCH, _] | [RET | UNREACHABLE] | [ALLOCA, ..] => return Some(0..0),
        [BRANCH, _, _, _] => return Some(3..4),
        [SWITCH, _, _, _, ..] => return Some(2..3),
        _ => return None,
    };
    Some(1..end)
}

fn signed(back: u64) -> i64 {
    let far = (back >> 1) as i64;
    if back & 1 == 0 { far } else { -far }
}

fn unsigned(back: i64) -> u64 {
    back.unsigned_abs() << 1 | u64::from(back < 0)
}

fn text(s: &str) -> Vec<u64> {
    s.bytes().map(u64::from).collect()
}

fn int_const_record(val: i64) -> Vec<u64> {
    if val == 0 {
        vec![2]
    } else {
        vec![4, unsigned(val)]
    }
}

impl<'a> Body<'a> {
    fn read(module: &'a Module<'a>) -> Option<Self> {
        let mut body = Self {
            module,
            types: Vec::new(),
            functions: Map::default(),
            func_types: Map::default(),
            integers: Map::default(),
            mod_ints: Map::default(),
            aggregates: Map::default(),
            mod_aggs: Map::default(),
            metadata: Vec::new(),
            named_md: Map::default(),
            consts_end: 0,
            last_mod_const: None,
            lines: Vec::new(),
            makes: Map::default(),
        };
        let (mut inside, mut bodies) = (false, 0usize);
        let (mut next, mut kind, mut block) = (0u64, 0u64, 0u64);
        let mut md_name: &[u64] = &[];

        for (i, item) in module.items.iter().enumerate() {
            if let (What::Enter | What::Leave, FUNCTION) = (&item.what, item.block) {
                inside = matches!(item.what, What::Enter);
                if inside {
                    body.consts_end = next;
                }
                bodies += usize::from(inside);
            }
            let r = module.record(i);
            let of = |k: u64| Some(module.record(*body.types.get(k as usize)?));
            match (item.block, r) {
                (_, []) => {}
                (TYPES, [1 | 19, ..]) => {}
                (TYPES, _) => body.types.push(i),
                (MODULE, [1, version @ ..]) if version != [1] => return None,
                (MODULE, [7 | 9 | 14, ..]) => next += 1,
                (MODULE, [8, ty, _, declared, ..]) => {
                    // Entry function with a body must take 0 parameters.
                    if *declared == 0 && of(*ty)?.len() != 3 {
                        return None;
                    }
                    body.func_types.insert(next, *ty);
                    next += 1;
                }
                (CONSTANTS, [1, ty]) => {
                    kind = *ty;
                    if !inside {
                        body.last_mod_const = Some((i, kind));
                    }
                }
                (CONSTANTS, r) => {
                    if !inside {
                        body.last_mod_const = Some((i, kind));
                    }
                    if let (Some([7, _width]), Some(value)) = (of(kind), integer(r)) {
                        body.integers.insert(next, value);
                        if !inside {
                            body.mod_ints.entry((kind, value)).or_insert(next);
                        }
                    } else if let [7, elems @ ..] = r {
                        let v = elems.to_vec();
                        if !inside {
                            body.mod_aggs.entry((kind, v.clone())).or_insert(next);
                        }
                        body.aggregates.insert(next, v);
                    }
                    next += 1;
                }
                (METADATA, _) if inside => return None,
                (METADATA, [1 | 2 | 3 | 5, ..]) => body.metadata.push(i),
                (METADATA, [4, name @ ..]) => md_name = name,
                (METADATA, [10, ..]) => {
                    body.named_md.insert(md_name.to_vec(), i);
                }
                (METADATA, [6, ..]) => {}
                (METADATA, _) => return None,
                (SYMBOLS, [1, value, name @ ..]) if !inside => {
                    body.functions.insert(*value, name.iter().map(|&c| char::from(c as u8)).collect());
                }
                (FUNCTION, [1 | 33 | 35, ..]) => {}
                (FUNCTION, r) => {
                    let makes = match r {
                        [CALL, _, flags, ty, _, ..] if flags >> 15 & 1 != 0 && flags >> 17 & 1 == 0 => {
                            let &[21, _, returns, ..] = of(*ty)? else { return None };
                            of(returns)? != [2]
                        }
                        [CALL, _, flags, _, ty, _, ..] if flags >> 15 & 1 != 0 && flags >> 17 & 1 != 0 => {
                            let &[21, _, returns, ..] = of(*ty)? else { return None };
                            of(returns)? != [2]
                        }
                        [CALL, ..] => return None,
                        [code, ..] => ![RET, BRANCH, SWITCH, UNREACHABLE, STORE].contains(code),
                        [] => return None,
                    };
                    if r[0] != PHI && !r[counted(r)?].iter().all(|&back| (1..=next).contains(&back)) {
                        return None;
                    }
                    if makes {
                        body.makes.insert(next, body.lines.len());
                    }
                    body.lines.push(Line { item: i, next, block });
                    next += u64::from(makes);
                    block += u64::from(matches!(r[0], RET | BRANCH | SWITCH | UNREACHABLE));
                }
                _ => {}
            }
        }
        (bodies == 1 && !body.lines.is_empty()).then_some(body)
    }

    fn record(&self, line: &Line) -> &'a [u64] {
        self.module.record(line.item)
    }

    fn takes(&self, line: &Line) -> Vec<u64> {
        let r = self.record(line);
        match r[0] {
            PHI => r.iter().skip(2).step_by(2).map(|&back| line.next.wrapping_add_signed(-signed(back))).collect(),
            _ => counted(r).map_or_else(Vec::new, |places| r[places].iter().map(|back| line.next - back).collect()),
        }
    }

    fn meta(&self, reference: u64) -> Option<&'a [u64]> {
        Some(self.module.record(*self.metadata.get(reference.checked_sub(1)? as usize)?))
    }

    fn meta_int(&self, reference: u64) -> Option<i64> {
        match *self.meta(reference)? {
            [2, _, value] => self.integers.get(&value).copied(),
            _ => None,
        }
    }

    /// Reads the byte size of `b0, space0` (`UserData`) directly from `!dx.resources` metadata.
    fn user_data_bytes(&self) -> Option<i64> {
        let &named_item = self.named_md.get(&text("dx.resources"))?;
        let &[10, res_node] = self.module.record(named_item) else { return None };
        let res = self.meta(res_node + 1)?;
        // `!dx.resources = !{!{srvs, uavs, cbvs, samplers}}` -> cbvs is field 3 (`res[3]`).
        let cbv_list = *res.get(3)?;
        if cbv_list == 0 {
            return None;
        }
        for &cbv_ref in &self.meta(cbv_list)?[1..] {
            // CBV record: `[3, id, undef_ptr, name, space, lower, range, size_bytes, extra]`
            let cbv = self.meta(cbv_ref)?;
            if cbv.len() < 8 {
                continue;
            }
            if self.meta_int(cbv[4]) == Some(0) && self.meta_int(cbv[5]) == Some(0) {
                return self.meta_int(cbv[7]);
            }
        }
        None
    }

    fn find_func(&self, name: &str) -> Option<(u64, u64)> {
        let (&id, _) = self.functions.iter().find(|(_, n)| n.as_str() == name)?;
        let &ty = self.func_types.get(&id)?;
        Some((id, ty))
    }

    /// True if `val` is already `add i32 <x>, <zero>` or `add i32 <zero>, <x>`.
    fn already_adds_zero(&self, val: u64, zero_val: u64) -> bool {
        let Some(&idx) = self.makes.get(&val) else { return false };
        let line = &self.lines[idx];
        let &[BINARY, a, b, BINOP_ADD, ..] = self.record(line) else { return false };
        line.next - a == zero_val || line.next - b == zero_val
    }

    /// Builds bitcode edits that insert `add i32 <row>, <zero>` immediately before every promoted
    /// CBV `dx.op.cbufferLoadLegacy.*` call whose row does not already add `<zero>`.
    fn hide_promoted_rows(&self, zero_idx: u32) -> Option<Edits> {
        let zero_row = i64::from(zero_idx / 4);
        let zero_lane = u64::from(zero_idx % 4);

        // Track singleton bindings `(reg, space, class)` for `createHandleFromBinding` + `annotateHandle`.
        let mut handles: Map<u64, (i64, i64, i64)> = Map::default();
        let mut zero_loads: HashSet<u64> = HashSet::new();
        let mut existing_zero: Option<(usize, u64)> = None;
        let mut promoted_loads: Vec<(usize, u64)> = Vec::new();

        for (idx, line) in self.lines.iter().enumerate() {
            let r = self.record(line);
            match r[0] {
                CALL => {
                    let takes = self.takes(line);
                    let Some(name) = takes.first().and_then(|f| self.functions.get(f)) else { continue };
                    if name == "dx.op.createHandleFromBinding" && takes.len() == 5 {
                        if let Some(elems) = self.aggregates.get(&takes[2])
                            && let &[lo_v, hi_v, sp_v, cl_v] = elems.as_slice()
                            && let (Some(&lo), Some(&hi), Some(&sp), Some(&cl), Some(&index), Some(&nonuniform)) = (
                                self.integers.get(&lo_v),
                                self.integers.get(&hi_v),
                                self.integers.get(&sp_v),
                                self.integers.get(&cl_v),
                                self.integers.get(&takes[3]),
                                self.integers.get(&takes[4]),
                            )
                            && lo == hi
                            && index == lo
                            && nonuniform == 0
                        {
                            handles.insert(line.next, (lo, sp, cl));
                        }
                    } else if name == "dx.op.annotateHandle" && takes.len() == 4 {
                        if let Some(&binding) = handles.get(&takes[2]) {
                            handles.insert(line.next, binding);
                        }
                    } else if name.starts_with("dx.op.cbufferLoadLegacy.") && takes.len() == 4 {
                        if let Some(&(reg, space, class)) = handles.get(&takes[2]) {
                            if class == CLASS_CBV && space == 0 && reg == 0 && line.block == 0 {
                                if self.integers.get(&takes[3]) == Some(&zero_row) {
                                    zero_loads.insert(line.next);
                                }
                            } else if class == CLASS_CBV && space == 1 && reg >= PROMOTED_CBV_BASE {
                                promoted_loads.push((idx, takes[3]));
                            }
                        }
                    }
                }
                EXTRACT if line.block == 0 && existing_zero.is_none() => {
                    if let &[EXTRACT, back, lane] = r
                        && lane == zero_lane
                        && zero_loads.contains(&(line.next - back))
                    {
                        existing_zero = Some((idx, line.next));
                    }
                }
                _ => {}
            }
        }

        if promoted_loads.is_empty() {
            return None;
        }

        // Filter out loads already hidden by VODKA #3894 (idempotent).
        let mut targets: Vec<(usize, u64)> = Vec::with_capacity(promoted_loads.len());
        for (line_idx, row_val) in promoted_loads {
            if let Some((_, z_val)) = existing_zero
                && self.already_adds_zero(row_val, z_val)
            {
                continue;
            }
            targets.push((line_idx, row_val));
        }
        if targets.is_empty() {
            return None;
        }

        // Can we reuse `existing_zero` directly (defined in block 0 strictly before every target)?
        let first_target = targets[0].0;
        let can_reuse = existing_zero.is_some_and(|(z_line, _)| z_line < first_target);

        let mut edits = Edits::default();
        let mut const_shift = 0u64;
        let mut prepend_insts: Vec<Vec<u64>> = Vec::new();

        // Value ID of `zero` in the *new* numbering!
        let new_zero_id: u64 = if can_reuse {
            // `existing_zero` is strictly before every target and no constants are added.
            existing_zero?.1
        } else {
            // Entry block must not start with a PHI (illegal in LLVM IR).
            if self.record(&self.lines[0])[0] == PHI {
                return None;
            }
            // Synthesize 4 entry instructions at the very start of block 0:
            //   %h0 = createHandleFromBinding(217, {0, 0, 0, 2}, 0, false)
            //   %h1 = annotateHandle(216, %h0, {13, ud_bytes})
            //   %ld = cbufferLoadLegacy.i32(59, %h1, zero_row)
            //   %z  = extractvalue %ld, zero_lane
            let (create_fn, create_ty) = self.find_func("dx.op.createHandleFromBinding")?;
            let (annot_fn, annot_ty) = self.find_func("dx.op.annotateHandle")?;
            let (load_fn, load_ty) = self.find_func("dx.op.cbufferLoadLegacy.i32")?;
            let ud_bytes = self.user_data_bytes()?;
            let (last_const_item, mut cur_ty) = self.last_mod_const?;

            // Extract exact type indices from the already-declared DXIL intrinsic signatures:
            //   createHandleFromBinding: fn(i32, %ResBind, i32, i1) -> %Handle
            //   annotateHandle:          fn(i32, %Handle, %ResProps) -> %Handle
            let &[21, _, _, i32_ty, resbind_ty, _, i1_ty] = self.module.record(*self.types.get(create_ty as usize)?) else {
                return None;
            };
            let &[21, _, _, _, _, props_ty] = self.module.record(*self.types.get(annot_ty as usize)?) else {
                return None;
            };
            // `%ResBind = type { i32, i32, i32, i8 }` -> field 3 is `i8_ty`.
            let i8_ty = match self.module.record(*self.types.get(resbind_ty as usize)?) {
                [18 | 20, _, _, _, _, f3] => *f3,
                _ => return None,
            };

            let mut mod_ints = self.mod_ints.clone();
            let mut mod_aggs = self.mod_aggs.clone();
            let mut new_const_records: Vec<Vec<u64>> = vec![self.module.record(last_const_item).to_vec()];
            let mut next_const_id = self.consts_end;

            let mut ensure_int = |ty: u64, val: i64| -> u64 {
                if let Some(&id) = mod_ints.get(&(ty, val)) {
                    return id;
                }
                if cur_ty != ty {
                    new_const_records.push(vec![1, ty]);
                    cur_ty = ty;
                }
                new_const_records.push(int_const_record(val));
                let id = next_const_id;
                next_const_id += 1;
                mod_ints.insert((ty, val), id);
                id
            };

            let c_op_create = ensure_int(i32_ty, 217);
            let c_op_annot = ensure_int(i32_ty, 216);
            let c_op_load = ensure_int(i32_ty, 59);
            let c_i32_0 = ensure_int(i32_ty, 0);
            let c_i32_13 = ensure_int(i32_ty, 13);
            let c_ud_bytes = ensure_int(i32_ty, ud_bytes);
            let c_zero_row = ensure_int(i32_ty, zero_row);
            let c_i8_2 = ensure_int(i8_ty, CLASS_CBV);
            let c_i1_0 = ensure_int(i1_ty, 0);

            let mut ensure_agg = |ty: u64, elems: Vec<u64>| -> u64 {
                if let Some(&id) = mod_aggs.get(&(ty, elems.clone())) {
                    return id;
                }
                if cur_ty != ty {
                    new_const_records.push(vec![1, ty]);
                    cur_ty = ty;
                }
                let mut rec = Vec::with_capacity(1 + elems.len());
                rec.push(7);
                rec.extend_from_slice(&elems);
                new_const_records.push(rec);
                let id = next_const_id;
                next_const_id += 1;
                mod_aggs.insert((ty, elems), id);
                id
            };

            let c_resbind = ensure_agg(resbind_ty, vec![c_i32_0, c_i32_0, c_i32_0, c_i8_2]);
            let c_props = ensure_agg(props_ty, vec![c_i32_13, c_ud_bytes]);

            const_shift = next_const_id - self.consts_end;
            if const_shift > 0 {
                edits.insert(last_const_item, new_const_records);
            }

            // Build the 4 prepended instructions starting at `base = lines[0].next + const_shift`.
            let base = self.lines[0].next + const_shift;
            let h0 = base;
            let h1 = base + 1;
            let ld = base + 2;
            let z = base + 3;

            prepend_insts.push(vec![
                CALL,
                0,
                1 << 15,
                create_ty,
                h0 - create_fn,
                h0 - c_op_create,
                h0 - c_resbind,
                h0 - c_i32_0,
                h0 - c_i1_0,
            ]);
            prepend_insts.push(vec![
                CALL,
                0,
                1 << 15,
                annot_ty,
                h1 - annot_fn,
                h1 - c_op_annot,
                1, // `%h0` is immediately before `%h1`
                h1 - c_props,
            ]);
            prepend_insts.push(vec![
                CALL,
                0,
                1 << 15,
                load_ty,
                ld - load_fn,
                ld - c_op_load,
                1, // `%h1` is immediately before `%ld`
                ld - c_zero_row,
            ]);
            prepend_insts.push(vec![EXTRACT, 1, zero_lane]);
            z
        };

        let prepend_count = prepend_insts.len() as u64;
        let first_inst_old = self.lines[0].next;

        // Strict monotonicity: every `cbufferLoadLegacy` produces a value, so `old_next` strictly increases.
        let target_lines: Vec<usize> = targets.iter().map(|&(l, _)| l).collect();
        let target_nexts: Vec<u64> = targets.iter().map(|&(l, _)| self.lines[l].next).collect();
        debug_assert!(target_nexts.windows(2).all(|w| w[0] < w[1]));

        // Map an old value ID `v` to its new value ID after:
        //  - `const_shift` new module constants appended at `self.consts_end`
        //  - `prepend_count` new entry instructions prepended at `first_inst_old`
        //  - 1 `add` instruction inserted before each target in `target_nexts`.
        let shift_val = |v: u64| -> u64 {
            let mut out = v;
            if v >= self.consts_end {
                out += const_shift;
            }
            if v >= first_inst_old {
                out += prepend_count;
            }
            out += target_nexts.partition_point(|&tn| tn <= v) as u64;
            out
        };

        let mut next_target = 0usize;

        for (n, line) in self.lines.iter().enumerate() {
            let is_target = target_lines.get(next_target) == Some(&n);
            let old = self.record(line);
            let mut r = old.to_vec();

            let before_line = next_target as u64;
            let new_next = line.next + const_shift + prepend_count + before_line + u64::from(is_target);

            let mut all = Vec::with_capacity(if n == 0 { prepend_insts.len() } else { 0 } + if is_target { 2 } else { 1 });
            if n == 0 && !prepend_insts.is_empty() {
                all.extend(prepend_insts.drain(..));
            }

            if is_target {
                let row_old = targets[next_target].1;
                let add_id = line.next + const_shift + prepend_count + before_line;
                let row_new = shift_val(row_old);
                if row_new >= add_id || new_zero_id >= add_id {
                    return None;
                }
                all.push(vec![BINARY, add_id - row_new, add_id - new_zero_id, BINOP_ADD]);
                next_target += 1;
            }

            if r[0] == PHI {
                for back in r.iter_mut().skip(2).step_by(2) {
                    let old_val = line.next.wrapping_add_signed(-signed(*back));
                    let new_val = shift_val(old_val);
                    *back = unsigned(new_next as i64 - new_val as i64);
                }
            } else {
                let range = counted(old)?;
                let row_pos = if is_target { Some(range.end - 1) } else { None };
                for pos in range {
                    if Some(pos) == row_pos {
                        // The new `add` sits immediately before this call (relative distance 1).
                        r[pos] = 1;
                    } else {
                        let old_val = line.next.checked_sub(old[pos])?;
                        let new_val = shift_val(old_val);
                        r[pos] = new_next.checked_sub(new_val)?;
                    }
                }
            }

            if !all.is_empty() || r != old {
                all.push(r);
                edits.insert(line.item, all);
            }
        }

        // Update value/instruction indices in function-local `SYMBOLS` and `ATTACHMENTS`.
        let mut inside = false;
        for (i, item) in self.module.items.iter().enumerate() {
            if let (What::Enter | What::Leave, FUNCTION) = (&item.what, item.block) {
                inside = matches!(item.what, What::Enter);
            }
            let r = self.module.record(i);
            match (item.block, r) {
                (SYMBOLS, [1, value, ..]) if inside => {
                    let new_v = shift_val(*value);
                    if new_v != *value {
                        let mut edited = r.to_vec();
                        edited[1] = new_v;
                        edits.insert(i, vec![edited]);
                    }
                }
                (ATTACHMENTS, [_, inst_idx, ..]) if r.len() % 2 == 0 => {
                    let delta = prepend_count + target_lines.partition_point(|&t| t <= *inst_idx as usize) as u64;
                    if delta != 0 {
                        let mut edited = r.to_vec();
                        edited[1] = inst_idx.wrapping_add(delta);
                        edits.insert(i, vec![edited]);
                    }
                }
                _ => {}
            }
        }

        Some(edits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::bindings::tests::{Data, PIXEL};

    #[test]
    fn env_switch_parses_defaults_and_opt_out() {
        assert!(asked(""));
        assert!(asked("1"));
        assert!(asked("on"));
        assert!(!asked("0"));
        assert!(!asked("off"));
        assert!(!asked("FALSE"));
        assert!(!asked("no"));
    }

    fn validate_pair(
        val: &mut larp_shader::emit::validator::Validator,
        orig: &[u8],
        out: &mut [u8],
        label: &str,
        validated: &mut usize,
        pre_existing_flag_err: &mut usize,
    ) {
        let mut orig_copy = orig.to_vec();
        match (val.validate(&mut orig_copy), val.validate(out)) {
            (Ok(()), Ok(())) => *validated += 1,
            (Ok(()), Err(e)) => panic!("dxil.dll NEW validation failure on {label}: {e}"),
            (Err(orig_e), Err(new_e)) if orig_e == new_e => {
                *pre_existing_flag_err += 1;
                *validated += 1;
            }
            (Err(orig_e), Err(new_e)) => panic!("dxil.dll error CHANGED on {label}:\n  orig: {orig_e}\n  new:  {new_e}"),
            (Err(_), Ok(())) => *validated += 1,
        }
    }

    fn reads_any_promoted(code: &[u8]) -> bool {
        let Some(c) = Container::parse(code) else { return false };
        let Some(dxil) = part(&c, DXIL) else { return false };
        let Some(m) = Module::parse(&dxil[24..]) else { return false };
        let Some(body) = Body::read(&m) else { return false };
        let mut handles: Map<u64, (i64, i64, i64)> = Map::default();
        for line in &body.lines {
            if body.record(line)[0] != CALL {
                continue;
            }
            let takes = body.takes(line);
            let Some(name) = takes.first().and_then(|f| body.functions.get(f)) else { continue };
            if name == "dx.op.createHandleFromBinding" && takes.len() == 5 {
                if let Some(elems) = body.aggregates.get(&takes[2])
                    && let &[lo_v, hi_v, sp_v, cl_v] = elems.as_slice()
                    && let (Some(&lo), Some(&hi), Some(&sp), Some(&cl), Some(&index), Some(&nu)) = (
                        body.integers.get(&lo_v),
                        body.integers.get(&hi_v),
                        body.integers.get(&sp_v),
                        body.integers.get(&cl_v),
                        body.integers.get(&takes[3]),
                        body.integers.get(&takes[4]),
                    )
                    && lo == hi
                    && index == lo
                    && nu == 0
                {
                    handles.insert(line.next, (lo, sp, cl));
                }
            } else if name == "dx.op.annotateHandle" && takes.len() == 4 {
                if let Some(&b) = handles.get(&takes[2]) {
                    handles.insert(line.next, b);
                }
            } else if name.starts_with("dx.op.cbufferLoadLegacy.") && takes.len() == 4 {
                if let Some(&(reg, space, class)) = handles.get(&takes[2])
                    && class == CLASS_CBV
                    && space == 1
                    && reg >= PROMOTED_CBV_BASE
                {
                    return true;
                }
            }
        }
        false
    }

    #[test]
    fn real_render_pack_sample_validates_with_dxil_and_meshtrim() {
        let Some(pack_path) = std::env::var_os("HUSTLER_TEST_PACK").map(std::path::PathBuf::from) else {
            eprintln!("skipped: set HUSTLER_TEST_PACK to a render.pack path");
            return;
        };
        if !pack_path.exists() {
            eprintln!("skipped: no pack at {}", pack_path.display());
            return;
        }
        let pack = super::super::pack::Pack::open(&pack_path).expect("open render.pack");
        let validator_path = larp_shader::emit::validator::Validator::default_path();
        let mut validator = validator_path.as_deref().map(|p| larp_shader::emit::validator::Validator::load(Some(p)).expect("load dxil.dll"));

        let mut validated = 0usize;
        let mut pre_existing = 0usize;
        let mut per_stage = [0usize; 5];

        // 1. Validate a representative sample from every graphics stage (Quad, Vertex, Pixel, Mesh).
        for (hash, stage) in pack.programs() {
            if stage == Stage::Compute || per_stage[stage as usize] >= 15 {
                continue;
            }
            let Ok(prog) = pack.finished(hash, stage) else { continue };
            let Some(z_idx) = zero_index(&prog.bindings) else { continue };
            if !has_promoted_cbv_and_b0(&prog.code) {
                continue;
            }
            if let Some(mut out) = rewrite(&prog.code, z_idx) {
                assert!(rewrite(&out, z_idx).is_none(), "not idempotent on {stage:?} {hash:016x}");
                if let Some(ref mut val) = validator {
                    validate_pair(val, &prog.code, &mut out, &format!("{stage:?} {hash:016x}"), &mut validated, &mut pre_existing);
                }
                per_stage[stage as usize] += 1;
            } else {
                assert!(!reads_any_promoted(&prog.code), "failed rewrite on active promoted CBV {stage:?} {hash:016x}");
            }
        }

        // 2. Explicit edge cases:
        //    - `001159bb19434797` (standard reuse path, heavy G-buffer PS)
        //    - `006794232f2fade3` (synthesized `b0` path where `b0` reads were DCE'd)
        //    - `039978e593fea2a1` (dead promoted CBV declarations — must cleanly return `None`)
        for (hash, expect_some, label) in [
            (0x0011_59bb_1943_4797, true, "Pixel 001159bb19434797 (reuse)"),
            (0x0067_9423_2f2f_ade3, true, "Pixel 006794232f2fade3 (synthesize b0)"),
            (0x0399_78e5_93fe_a2a1, false, "Pixel 039978e593fea2a1 (dead promoted CBV)"),
        ] {
            if let Ok(prog) = pack.finished(hash, Stage::Pixel) {
                let z_idx = zero_index(&prog.bindings).unwrap();
                let res = rewrite(&prog.code, z_idx);
                assert_eq!(res.is_some(), expect_some, "{label}");
                if let Some(mut out) = res {
                    assert!(rewrite(&out, z_idx).is_none(), "idempotent {label}");
                    if let Some(ref mut val) = validator {
                        validate_pair(val, &prog.code, &mut out, label, &mut validated, &mut pre_existing);
                    }
                }
            }
        }

        // 3. Composition with `meshtrim`: trim a real MS+PS pair first, then run `promoted_rows_opt`,
        //    and validate BOTH resulting containers with `dxil.dll` and `values::misfit`.
        let mut meshes = Vec::new();
        let mut pixels = Vec::new();
        for (hash, stage) in pack.programs() {
            if stage == Stage::Mesh && meshes.len() < 40 {
                if let Ok(p) = pack.finished(hash, stage)
                    && zero_index(&p.bindings).is_some()
                    && has_promoted_cbv_and_b0(&p.code)
                {
                    meshes.push((hash, p));
                }
            } else if stage == Stage::Pixel && pixels.len() < 80 {
                if let Ok(p) = pack.finished(hash, stage)
                    && zero_index(&p.bindings).is_some()
                    && has_promoted_cbv_and_b0(&p.code)
                {
                    pixels.push((hash, p));
                }
            }
            if meshes.len() >= 40 && pixels.len() >= 80 {
                break;
            }
        }
        let mut composed = 0usize;
        'outer: for (mh, m) in &meshes {
            let Ok(handed) = super::super::values::handed_on(&m.code) else { continue };
            for (ph, p) in &pixels {
                let Ok(taken) = super::super::values::taken(&p.code) else { continue };
                if super::super::values::misfit(&handed, &taken, true).is_some() {
                    continue;
                }
                if !super::super::meshtrim::may(&m.code, &p.code) {
                    continue;
                }
                if let Some([tm, tp]) = super::super::meshtrim::trim(&m.code, &p.code).as_deref() {
                    let zm = zero_index(&m.bindings).unwrap();
                    let zp = zero_index(&p.bindings).unwrap();
                    let mut rm = rewrite(&tm, zm).unwrap_or_else(|| tm.clone());
                    let mut rp = rewrite(&tp, zp).unwrap_or_else(|| tp.clone());
                    assert_eq!(
                        super::super::values::misfit(
                            &super::super::values::handed_on(&rm).unwrap(),
                            &super::super::values::taken(&rp).unwrap(),
                            true,
                        ),
                        None,
                        "meshtrim + promoted_rows_opt broke MS/PS interface {mh:016x}/{ph:016x}"
                    );
                    if let Some(ref mut val) = validator {
                        validate_pair(val, &tm, &mut rm, &format!("meshtrim+promoted MS {mh:016x}"), &mut validated, &mut pre_existing);
                        validate_pair(val, &tp, &mut rp, &format!("meshtrim+promoted PS {ph:016x}"), &mut validated, &mut pre_existing);
                    }
                    composed += 1;
                    if composed >= 5 {
                        break 'outer;
                    }
                }
            }
        }

        eprintln!(
            "promoted_rows_opt sample audit: per_stage={per_stage:?}, composed_meshtrim={composed}, dxil_validated={validated} (pre_existing={pre_existing})"
        );
        assert!(per_stage.iter().sum::<usize>() >= 50);

        let dummy_bind = Bindings::read(&Data::of(PIXEL).written()).unwrap();
        assert!(!may_with(Stage::Compute, b"DXBC", &dummy_bind, true));
        assert!(!may_with(Stage::Pixel, b"DXBC", &dummy_bind, false));
    }

    #[test]
    #[ignore = "exhaustive full-pack audit across all ~19.5k graphics shaders (run with --release -- --ignored --nocapture)"]
    fn exhaustive_render_pack_audit() {
        let Some(pack_path) = std::env::var_os("HUSTLER_TEST_PACK").map(std::path::PathBuf::from) else {
            eprintln!("skipped: set HUSTLER_TEST_PACK to a render.pack path");
            return;
        };
        let pack = super::super::pack::Pack::open(&pack_path).expect("open render.pack");
        let validator_path = larp_shader::emit::validator::Validator::default_path();
        let mut validator = validator_path.as_deref().map(|p| larp_shader::emit::validator::Validator::load(Some(p)).expect("load dxil.dll"));

        let mut eligible = 0usize;
        let mut rewritten = 0usize;
        let mut dead_promoted = 0usize;
        let mut failed = 0usize;
        let mut validated = 0usize;
        let mut pre_existing = 0usize;
        let validate_all = std::env::var("HUSTLER_VALIDATE_ALL").is_ok_and(|v| v.trim() == "1");
        let cap = if validate_all { usize::MAX } else { 500 };
        let mut per_stage_val = [0usize; 5];

        for (hash, stage) in pack.programs() {
            if stage == Stage::Compute {
                continue;
            }
            let Ok(prog) = pack.finished(hash, stage) else { continue };
            let Some(z_idx) = zero_index(&prog.bindings) else { continue };
            if !has_promoted_cbv_and_b0(&prog.code) {
                continue;
            }
            eligible += 1;
            match rewrite(&prog.code, z_idx) {
                Some(mut out) => {
                    rewritten += 1;
                    assert!(rewrite(&out, z_idx).is_none(), "not idempotent on {stage:?} {hash:016x}");
                    let s_idx = stage as usize;
                    if let Some(ref mut val) = validator
                        && per_stage_val[s_idx] < cap
                    {
                        validate_pair(val, &prog.code, &mut out, &format!("{stage:?} {hash:016x}"), &mut validated, &mut pre_existing);
                        per_stage_val[s_idx] += 1;
                    }
                }
                None => {
                    if reads_any_promoted(&prog.code) {
                        failed += 1;
                        eprintln!("FAILED active promoted CBV {stage:?} {hash:016x} (zero_idx={z_idx})");
                    } else {
                        dead_promoted += 1;
                    }
                }
            }
        }

        let mut joined_rewritten = 0usize;
        for stage in [Stage::Pixel, Stage::Quad] {
            for hash in pack.joined_keys(stage) {
                let Ok(usual) = pack.finished(hash, stage) else { continue };
                let Some(code) = pack.joined(hash, stage) else { continue };
                let Some(z_idx) = zero_index(&usual.bindings) else { continue };
                if !has_promoted_cbv_and_b0(&code) {
                    continue;
                }
                if let Some(mut out) = rewrite(&code, z_idx) {
                    assert!(rewrite(&out, z_idx).is_none());
                    if let Some(ref mut val) = validator {
                        validate_pair(val, &code, &mut out, &format!("Joined {stage:?} {hash:016x}"), &mut validated, &mut pre_existing);
                    }
                    joined_rewritten += 1;
                } else {
                    assert!(!reads_any_promoted(&code), "FAILED joined {stage:?} {hash:016x}");
                }
            }
        }

        eprintln!(
            "EXHAUSTIVE render.pack audit: eligible={eligible}, rewritten={rewritten}, dead_promoted={dead_promoted}, failed={failed}, joined_rewritten={joined_rewritten}, dxil_validated={validated} (pre_existing={pre_existing}, per_stage={per_stage_val:?})"
        );
        assert_eq!(failed, 0, "every active promoted CBV shader must rewrite cleanly");
        assert!(rewritten > 19_000);
    }
}
