// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The sites of a program found from its code, without the table: the first stage of reading the
//! walks by rule in place of listing them by hand (`LARP_SITES_DERIVE=1`: one `RT-DERIVE` line a
//! site in the log, for every program with a node test; nothing is substituted from it yet).
//!
//! Found here, each as [`super::check_site`] and [`super::memory_check`] later demand it:
//! - the node tests (`image_bvh64_intersect_ray`, or `image_bvh_intersect_ray` twice, top and
//!   bottom level);
//! - the walk: of the loops around a node test, outermost first, the first that holds only one
//!   site's node tests, is entered from outside at one block (E) and leaves to one block (X),
//!   with W the blocks reachable from E without passing X;
//! - the ray's registers, from the first node test's operands;
//! - the structure view: the `s_load_dwordx4` whose descriptor the node test takes its nodes from.
//!
//! - the root loads: the dword loads outside the walks through the view's descriptor.
//!
//! - the query's flags, instance mask and t min ([`query`]).
//!
//! Not found yet (the table's other fields): the outputs and
//! their meanings, the field loads, the candidate bodies, the pairs.
//!
//! For a program in the table the line says whether each found site is the listed one: the
//! table is the ground the finder is measured on.

use super::{Fields, HashSet, Inst, Program, Reg, follow, inst_at, regs_of, table};

/// A site as found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Found {
    pub entry: usize,
    pub exit: usize,
    pub test: usize,
    pub bottom: Option<usize>,
    pub ray: [u8; 7],
    /// Every view load whose descriptor reaches the node test.
    pub views: Vec<usize>,
    /// The view load taken: the last of them before E in the code.
    pub view: Option<usize>,
    /// The loads outside the walks through that view's descriptor (the root pointer's), each given
    /// to the next site of its view after it in the code.
    pub roots: Vec<usize>,
    /// Each root load with the view load whose descriptor it goes through.
    pub root_views: Vec<(usize, usize)>,
    /// W, by block.
    pub walk: Vec<bool>,
}

fn reach(p: &Program, from: usize, allowed: &[bool], back: bool) -> Vec<bool> {
    let mut seen = vec![false; p.blocks.len()];
    let mut work = vec![from];
    seen[from] = true;
    while let Some(b) = work.pop() {
        let next = if back { p.blocks[b].preds.clone() } else { p.blocks[b].exit.successors().to_vec() };
        for s in next {
            if allowed[s] && !seen[s] {
                seen[s] = true;
                work.push(s);
            }
        }
    }
    seen
}

/// The loops around block `t`, outermost first: the blocks strongly connected with `t`, then
/// those still so once the blocks entered from outside are taken away, and so on.
fn loops_around(p: &Program, reached: &[bool], t: usize) -> Vec<Vec<bool>> {
    let mut allowed = reached.to_vec();
    let mut chain = Vec::new();
    loop {
        let fwd = reach(p, t, &allowed, false);
        let bwd = reach(p, t, &allowed, true);
        let scc: Vec<bool> = fwd.iter().zip(&bwd).map(|(a, b)| *a && *b).collect();
        let cyclic = p.blocks[t].exit.successors().iter().any(|&s| scc[s]);
        if !cyclic {
            return chain;
        }
        let heads: Vec<usize> = (0..p.blocks.len())
            .filter(|&b| scc[b] && p.blocks[b].preds.iter().any(|&q| reached[q] && allowed[q] && !scc[q]))
            .collect();
        chain.push(scc.clone());
        if heads.is_empty() || heads.contains(&t) || chain.len() > 16 {
            return chain;
        }
        allowed = scc;
        for h in heads {
            allowed[h] = false;
        }
    }
}

fn node_test(inst: &Inst) -> bool {
    inst.name().starts_with("image_bvh")
}

/// The walk a loop is, if it is one: E, X and W.
fn walk_of(p: &Program, reached: &[bool], scc: &[bool]) -> Option<(usize, usize, Vec<bool>)> {
    let entries: Vec<usize> =
        (0..p.blocks.len()).filter(|&b| scc[b] && p.blocks[b].preds.iter().any(|&q| reached[q] && !scc[q])).collect();
    let [e] = entries[..] else { return None };
    let mut exits: Vec<usize> =
        (0..p.blocks.len()).filter(|&b| scc[b]).flat_map(|b| p.blocks[b].exit.successors()).filter(|&s| !scc[s]).collect();
    exits.sort_unstable();
    exits.dedup();
    // X is the block W, reached from E without passing it, leaves to and to no other: one of
    // the blocks the loop leaves to, or, where the loop leaves to several (the 32-bit form: its
    // ways out meet again), the first block every way out comes to. Of the blocks that do, the
    // one with the smallest W.
    let all = vec![true; p.blocks.len()];
    let mut common = vec![true; p.blocks.len()];
    for &t in &exits {
        let from = reach(p, t, &all, false);
        common.iter_mut().zip(&from).for_each(|(c, f)| *c &= *f);
    }
    let mut best: Option<(usize, usize, Vec<bool>)> = None;
    for x in (0..p.blocks.len()).filter(|&x| common[x] && !scc[x]) {
        let mut allowed = vec![true; p.blocks.len()];
        allowed[x] = false;
        let w = reach(p, e, &allowed, false);
        let one_exit = (0..p.blocks.len()).filter(|&b| w[b]).all(|b| p.blocks[b].exit.successors().iter().all(|&s| w[s] || s == x));
        let one_entry = (0..p.blocks.len()).filter(|&b| w[b] && b != e).all(|b| p.blocks[b].preds.iter().all(|&q| w[q] || !reached[q]));
        let reaches = (0..p.blocks.len()).filter(|&b| w[b]).any(|b| p.blocks[b].exit.successors().contains(&x));
        let size = w.iter().filter(|&&k| k).count();
        if one_exit && one_entry && reaches && best.as_ref().is_none_or(|(_, _, old)| size < old.iter().filter(|&&k| k).count()) {
            best = Some((e, x, w));
        }
    }
    // A block that only branches on is not where the code after the walk begins: X is where it
    // goes (the 32-bit form leaves through an `s_branch` over the code of the lanes that did
    // not walk).
    best.map(|(e, mut x, w)| {
        let mut moved = false;
        for _ in 0..8 {
            let block = &p.blocks[x];
            let next = block.exit.successors();
            if next.len() == 1 && next[0] != x && !scc[next[0]] && block.insts.iter().all(|i| i.name() == "s_branch") {
                x = next[0];
                moved = true;
            } else {
                break;
            }
        }
        if !moved {
            return (e, x, w);
        }
        let mut allowed = vec![true; p.blocks.len()];
        allowed[x] = false;
        let w = reach(p, e, &allowed, false);
        (e, x, w)
    })
}

/// The sites of `p`, by entry offset, and the node tests no walk was found for.
pub(super) fn find(p: &Program) -> (Vec<Found>, Vec<usize>) {
    let mut reached = vec![false; p.blocks.len()];
    for b in crate::ir::reverse_postorder(&p.blocks) {
        reached[b] = true;
    }
    let tests: Vec<(usize, usize, bool)> = p
        .blocks
        .iter()
        .enumerate()
        .filter(|(b, _)| reached[*b])
        .flat_map(|(b, block)| block.insts.iter().filter(|i| node_test(i)).map(move |i| (b, i.machine.offset, i.name() == "image_bvh64_intersect_ray")))
        .collect();
    // The view loads, each with the values its descriptor reaches.
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut views: Vec<(usize, HashSet<super::Value>)> = Vec::new();
    for block in &p.blocks {
        for inst in block.insts.iter().filter(|i| i.name() == "s_load_dwordx4") {
            let mut from: HashSet<super::Value> = inst.writes.iter().map(|w| w.1).collect();
            while order.iter().fold(false, |c, &b| follow(&p.blocks[b], &mut from) | c) {}
            views.push((inst.machine.offset, from));
        }
    }
    let mut found: Vec<Found> = Vec::new();
    let mut lost: Vec<usize> = Vec::new();
    for &(b, offset, wide) in &tests {
        if found.iter().any(|f| f.test == offset || f.bottom == Some(offset)) {
            continue;
        }
        let want = if wide { 1 } else { 2 };
        // (the innermost loop that is such a walk: a program may loop over its rays around it)
        let site = loops_around(p, &reached, b)
            .into_iter()
            .filter_map(|scc| {
                let (e, x, w) = walk_of(p, &reached, &scc)?;
                let mut inside: Vec<usize> =
                    (0..p.blocks.len()).filter(|&k| w[k]).flat_map(|k| p.blocks[k].insts.iter()).filter(|i| node_test(i)).map(|i| i.machine.offset).collect();
                inside.sort_unstable();
                inside.dedup();
                (inside.len() == want && inside.contains(&offset)).then_some((e, x, inside))
            })
            .last();
        let Some((e, x, inside)) = site else {
            if std::env::var_os("LARP_SITES_DERIVE_WHY").is_some() {
                for (n, scc) in loops_around(p, &reached, b).iter().enumerate() {
                    let blocks: Vec<usize> = (0..p.blocks.len()).filter(|&k| scc[k]).collect();
                    let entries: Vec<String> = blocks.iter().filter(|&&k| p.blocks[k].preds.iter().any(|&q| reached[q] && !scc[q])).map(|&k| format!("{:#x}", p.blocks[k].offset)).collect();
                    let mut exits: Vec<String> = blocks.iter().flat_map(|&k| p.blocks[k].exit.successors()).filter(|&s| !scc[s]).map(|s| format!("{:#x}", p.blocks[s].offset)).collect();
                    exits.sort();
                    exits.dedup();
                    let tests: Vec<String> = blocks.iter().flat_map(|&k| p.blocks[k].insts.iter()).filter(|i| node_test(i)).map(|i| format!("{:#x}", i.machine.offset)).collect();
                    eprintln!("RT-DERIVE-WHY test {offset:#x} loop {n}: {} blocks, entries {entries:?}, exits {exits:?}, tests {tests:?}, walk {}", blocks.len(), walk_of(p, &reached, scc).is_some());
                }
            }
            lost.push(offset);
            continue;
        };
        // The top level's test is the one whose nodes come from a view (the 32-bit form); the
        // 64-bit form has one.
        let feeds = |test: &Inst, from: &HashSet<super::Value>| match &test.fields {
            Fields::Image { addr, rsrc, .. } if wide => {
                let _ = rsrc;
                addr.iter().flat_map(regs_of).take(2).any(|r| test.read(r).is_some_and(|v| from.contains(&v)))
            }
            Fields::Image { rsrc, .. } => regs_of(rsrc).first().is_some_and(|&r| test.read(r).is_some_and(|v| from.contains(&v))),
            _ => false,
        };
        let top = inside[0];
        let Some((_, test)) = inst_at(p, top) else { continue };
        let Fields::Image { addr, .. } = &test.fields else { continue };
        let regs: Vec<u8> = addr
            .iter()
            .flat_map(regs_of)
            .filter_map(|r| match r {
                Reg::V(v) => Some(v),
                _ => None,
            })
            .collect();
        let skip = if wide { 2 } else { 1 };
        let Some(ray) = regs.get(skip..skip + 7).and_then(|r| <[u8; 7]>::try_from(r).ok()) else {
            lost.push(offset);
            continue;
        };
        let seen: Vec<usize> = views.iter().filter(|(_, from)| feeds(test, from)).map(|(o, _)| *o).collect();
        let entry = p.blocks[e].offset;
        let view = seen.iter().copied().filter(|&o| o < entry).max().or_else(|| seen.iter().copied().min());
        let mut allowed = vec![true; p.blocks.len()];
        allowed[x] = false;
        let walk = reach(p, e, &allowed, false);
        found.push(Found { entry, exit: p.blocks[x].offset, test: top, bottom: inside.get(1).copied(), ray, views: seen, view, roots: Vec::new(), root_views: Vec::new(), walk });
    }
    found.sort_by_key(|f| f.entry);
    // The root loads: outside every walk, a scalar or global dword load whose address comes from a
    // view's descriptor, followed outside the walks.
    let in_walk: Vec<bool> = (0..p.blocks.len()).map(|b| found.iter().any(|f| f.walk[b])).collect();
    let inside = |b: usize| in_walk[b];
    let mut loads: Vec<(usize, usize)> = Vec::new();
    for (view, _) in &views {
        // (any view a site's test is fed from: the one loaded nearest before a walk is not
        // always its own)
        if !found.iter().any(|f| f.views.contains(view)) {
            continue;
        }
        let Some((_, load)) = inst_at(p, *view) else { continue };
        let mut from: HashSet<super::Value> = load.writes.iter().map(|w| w.1).collect();
        while order.iter().filter(|&&b| !inside(b)).fold(false, |c, &b| follow(&p.blocks[b], &mut from) | c) {}
        for (b, block) in p.blocks.iter().enumerate().filter(|(b, _)| reached[*b] && !inside(*b)) {
            let _ = b;
            for inst in &block.insts {
                if matches!(inst.name(), "global_load_dword" | "s_load_dword") && inst.reads.iter().any(|(_, v)| from.contains(v)) {
                    loads.push((*view, inst.machine.offset));
                }
            }
        }
    }
    loads.sort_unstable();
    loads.dedup();
    // A root load is a site's when the pointer it loads reaches the site's walk (it is where the
    // walk starts); the site's view is then that load's. (A root is loaded once and may serve
    // sites far below it.)
    for (view, offset) in loads {
        let Some((_, load)) = inst_at(p, offset) else { continue };
        // The pointer itself, through joins and copies outside the walks (not what is worked out
        // from it: the program's own loops would carry that into every walk).
        let mut from: HashSet<super::Value> = load.writes.iter().map(|w| w.1).collect();
        loop {
            let mut grew = false;
            for &b in order.iter().filter(|&&b| !inside(b)) {
                for ph in &p.blocks[b].phis {
                    if !from.contains(&ph.value) && ph.args.iter().any(|a| from.contains(a)) {
                        grew |= from.insert(ph.value);
                    }
                }
                for inst in &p.blocks[b].insts {
                    if inst.name().ends_with("_mov_b32") && inst.reads.iter().any(|(_, v)| from.contains(v)) {
                        for w in &inst.writes {
                            grew |= from.insert(w.1);
                        }
                    }
                }
            }
            if !grew {
                break;
            }
        }
        for f in found.iter_mut().filter(|f| f.views.contains(&view)) {
            let read = (0..p.blocks.len()).filter(|&b| f.walk[b]).any(|b| {
                p.blocks[b].phis.iter().any(|ph| ph.args.iter().any(|a| from.contains(a)))
                    || p.blocks[b].insts.iter().any(|i| i.reads.iter().any(|(_, v)| from.contains(v)))
            });
            if read {
                f.root_views.push((view, offset));
                f.roots.push(offset);
                if f.roots.len() == 1 {
                    f.view = Some(view);
                }
            }
        }
    }
    for f in &mut found {
        f.roots.sort_unstable();
        f.roots.dedup();
    }
    (found, lost)
}

/// `LARP_SITES_DERIVE_DUMP=<hash>`: the code of each walk of that program, of the 0x180 bytes
/// before its entry and of the 0x140 from its exit on, with where each block goes, a line an instruction, for reading the forms the next stages look for.
pub(super) fn dump(hash: u64, p: &Program) {
    static WHICH: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
    let which = WHICH.get_or_init(|| {
        std::env::var("LARP_SITES_DERIVE_DUMP").unwrap_or_default().split(',').filter_map(|h| u64::from_str_radix(h.trim(), 16).ok()).collect()
    });
    if !which.contains(&hash) {
        return;
    }
    let (found, _) = find(p);
    for (k, f) in found.iter().enumerate() {
        let mut lines: Vec<(usize, String)> = Vec::new();
        for (b, block) in p.blocks.iter().enumerate() {
            let before = block.offset < f.entry && block.offset + 0x180 >= f.entry;
            // (and the 0x140 bytes from X on: what the code after the walk does first)
            // (`LARP_SITES_DERIVE_DUMP_AFTER=<hex>`: that many bytes from X on instead)
            static AFTER: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
            let span = *AFTER.get_or_init(|| std::env::var("LARP_SITES_DERIVE_DUMP_AFTER").ok().and_then(|v| usize::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok()).unwrap_or(0x140));
            let after = block.offset >= f.exit && block.offset < f.exit + span;
            if !(f.walk[b] || before || after) {
                continue;
            }
            let mark = if f.walk[b] { 'W' } else if after { 'X' } else { '-' };
            for inst in &block.insts {
                lines.push((inst.machine.offset, format!("{mark} b{b} {:#07x} {}", inst.machine.offset, inst.machine.text(p.wave64))));
            }
            // (where the block goes)
            let end = block.insts.last().map_or(block.offset, |i| i.machine.offset) + 1;
            let to: Vec<String> = block.exit.successors().iter().map(|&t| format!("b{t}@{:#x}", p.blocks[t].offset)).collect();
            lines.push((end, format!("{mark} b{b}   -> {}", to.join(", "))));
        }
        lines.sort();
        lines.dedup();
        for (_, line) in lines {
            eprintln!("RT-DUMP {hash:016x} site {k}: {line}");
        }
    }
}

/// What a walk's code says of the query: its flags, its instance mask and its t min, each `None`
/// where the code has not the form read here; and the forms seen, as text, for the log.
///
/// The forms (the console compiler's inlined traversal, its constants folded):
/// - the instance mask: in the block the walk enters for an instance node (after
///   `v_cmpx_eq_u32 exec, 6, kind` and its branch), an AND of instance +48 with a literal of the
///   top byte alone (the mask), or a shift right by 24 + n (the one bit n); neither: every
///   instance (0xff);
/// - the face cull: the constant the winding product is multiplied by (`v_mul_i32_i24 d, C, d`):
///   0 none, 1 back faces, -1 front faces;
/// - opacity: what is OR'd to the two winding bits (`v_and_or_b32 d, d, 3, Z`, or an AND with 3
///   then an OR): 8 force non-opaque, 4 force opaque, a register the instance's own; and whether
///   the triangle path tests the opaque bit at all (`v_and_or_b32 d, x, 1, y` then
///   `v_cmpx_ne_u32 exec, 1, d`): without the test every triangle commits, which is force opaque;
/// - first hit: in the block that compares the candidate's t with the ray's t max, the walk's
///   action is set to 0 where the triangle is taken (`v_cndmask_b32 a, 0, 3, taken`);
/// - t min: the other compare of that t in the block: with 0, or with a register.
pub(super) struct Query {
    pub flags: Option<u32>,
    pub mask: Option<u32>,
    /// The register and the compare's offset; `None` in a `Some`: the constant 0.
    pub tmin: Option<Option<(u8, usize)>>,
    /// The register that holds flags per lane ([`super::Site::lane_flags`]).
    pub lane_flags: Option<u8>,
    pub seen: String,
}

fn query(p: &Program, f: &Found) -> Query {
    let ops = |t: &str| -> Vec<String> { t.split_once(' ').map_or_else(Vec::new, |(_, o)| o.split(", ").map(|x| x.split(' ').next().unwrap_or("").to_string()).collect()) };
    let name_of = |t: &str| t.split(' ').next().unwrap_or("").to_string();
    let blocks: Vec<usize> = (0..p.blocks.len()).filter(|&b| f.walk[b]).collect();
    let text = |b: usize| -> Vec<(usize, String)> { p.blocks[b].insts.iter().map(|i| (i.machine.offset, i.machine.text(p.wave64))).collect() };
    let tmax = format!("v{}", f.ray[0]);
    let (mut masks, mut culls, mut opq, mut first, mut tmins) = (Vec::<(u32, usize)>::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut bit_regs, mut bit_tests, mut literal_masks) = (Vec::<String>::new(), Vec::<String>::new(), Vec::<(u32, usize)>::new());
    let mut seen_blocks: HashSet<usize> = HashSet::new();
    for &b in &blocks {
        // A block and its copies share their code: read each offset once.
        if !seen_blocks.insert(p.blocks[b].offset) {
            continue;
        }
        let lines = text(b);
        // The instance block: entered where the node's kind is 6.
        if let [.., (_, c), (o, br)] = &lines[..]
            && c.starts_with("v_cmpx_eq_u32 exec_lo, 6, ")
            && br.starts_with("s_cbranch_execz")
        {
            let next = p.blocks[b].exit.successors().into_iter().filter(|&s| p.blocks[s].offset > *o).min_by_key(|&s| p.blocks[s].offset);
            if let Some(n) = next {
                let mut found_mask = None;
                for (o, t) in text(n) {
                    let a = ops(&t);
                    if found_mask.is_none()
                        && matches!(name_of(&t).as_str(), "v_lshrrev_b32" | "s_lshr_b32")
                        && a.len() == 3
                        && let Some(n) = a.iter().skip(1).find_map(|x| x.parse::<u32>().ok())
                        && (24..32).contains(&n)
                    {
                        found_mask = Some((1 << (n - 24), o));
                    }
                }
                if let Some(m) = found_mask {
                    masks.push(m);
                }
            }
        }
        for (k, (o, t)) in lines.iter().enumerate() {
            let (name, a) = (name_of(t), ops(t));
            if name == "v_mul_i32_i24" && a.len() == 3 && matches!(a[1].as_str(), "0" | "1" | "-1") {
                culls.push((a[1].clone(), *o));
            }
            if name == "v_and_or_b32" && a.len() == 4 && a[2] == "3" {
                opq.push((a[3].clone(), *o));
            }
            if name == "v_and_b32" && a.len() == 3 && a[1] == "3" && a[0] == a[2] {
                // The OR may stand a few instructions on.
                for (o2, t2) in lines.iter().skip(k + 1).take(4) {
                    let b2 = ops(t2);
                    if t2.starts_with("v_or_b32") && b2.len() == 3 && b2[0] == a[0] && b2[2] == a[0] {
                        opq.push((b2[1].clone(), *o2));
                        break;
                    }
                }
            }
            if name == "v_and_or_b32" && a.len() == 4 && a[2] == "1" {
                bit_regs.push(a[0].clone());
            }
            if name == "v_cmpx_ne_u32" && a.len() == 3 && a[1] == "1" {
                bit_tests.push(a[2].clone());
            }
            // An AND with a literal of the top byte alone, anywhere in the walk (the 32-bit form
            // tests the mask in scalar code, outside the instance block of the 64-bit form).
            if matches!(name.as_str(), "v_and_b32" | "s_and_b32") {
                for x in &a {
                    if let Some(h) = x.strip_prefix("lit(0x").and_then(|h| h.strip_suffix(')')).and_then(|h| u32::from_str_radix(h, 16).ok())
                        && h & 0x00ff_ffff == 0
                        && h != 0
                    {
                        literal_masks.push((h >> 24, *o));
                    }
                }
            }
        }
        // The block that compares a candidate's t with t max.
        let t_reg = lines.iter().find_map(|(_, t)| {
            let (name, a) = (name_of(t), ops(t));
            (name.starts_with("v_cmp") && name.ends_with("_f32") && a.len() == 3 && (a[1] == tmax || a[2] == tmax)).then(|| if a[1] == tmax { a[2].clone() } else { a[1].clone() })
        });
        if let Some(t_reg) = t_reg {
            let mut action = None;
            for (o, t) in &lines {
                let (name, a) = (name_of(t), ops(t));
                // The 64-bit form: the action 0 where the triangle is taken, in this block.
                if name == "v_cndmask_b32" && a.len() == 4 && ((a[1] == "0" && a[2] == "3") || (a[1] == "3" && a[2] == "0")) {
                    first.push(*o);
                }
                if name == "v_mov_b32" && a.len() == 2 && a[1] == "3" {
                    action = Some(a[0].clone());
                }
                if matches!(name.as_str(), "v_cmp_gt_f32" | "v_cmp_le_f32") && a.len() == 3 && a[2] == t_reg && a[1] != tmax {
                    tmins.push((a[1].clone(), *o));
                }
                if matches!(name.as_str(), "v_cmp_ge_f32" | "v_cmp_lt_f32") && a.len() == 3 && a[1] == t_reg && a[2] != tmax {
                    tmins.push((a[2].clone(), *o));
                }
            }
            // The 32-bit form: the action is 3 in this block and 0 in the block the taken
            // triangles go on to (the next in the code).
            if let (Some(action), Some((last, _))) = (action, lines.last()) {
                let next = p.blocks[b].exit.successors().into_iter().filter(|&s| p.blocks[s].offset > *last).min_by_key(|&s| p.blocks[s].offset);
                if let Some(n) = next {
                    for (o, t) in text(n) {
                        if t == format!("v_mov_b32 {action}, 0") {
                            first.push(o);
                        }
                    }
                }
            }
        }
    }
    let one = |v: &[(String, usize)]| -> Option<String> {
        let mut all: Vec<&String> = v.iter().map(|x| &x.0).collect();
        all.sort();
        all.dedup();
        (all.len() == 1).then(|| all[0].clone())
    };
    let tests = bit_tests.iter().filter(|r| bit_regs.contains(r)).count();
    // The 32-bit form tests the mask in scalar code after the top level's node test: the first of
    // an AND with a top-byte literal, a sign test of instance +48 (bit 31: 0x80), a test of one
    // bit from 24 up.
    // The 64-bit form's threshold test: `v_cmp_lt_u32 m, lit(K), w` (or `gt` the other way round), K
    // low ones from bit 24 up, w the instance's +48 as loaded (`v_or_b32 a, 48, a`, then the load
    // through a): the instance is taken where a mask bit above K's is set.
    for &b in &blocks {
        let tb = text(b);
        for (k, (o, t)) in tb.iter().enumerate() {
            let (name, a) = (name_of(t), ops(t));
            if !matches!(name.as_str(), "v_cmp_lt_u32" | "v_cmp_gt_u32") || a.len() != 3 {
                continue;
            }
            let (lit, word) = if name == "v_cmp_lt_u32" { (&a[1], &a[2]) } else { (&a[2], &a[1]) };
            let Some(kv) = lit.strip_prefix("lit(0x").and_then(|h| h.strip_suffix(')')).and_then(|h| u32::from_str_radix(h, 16).ok()) else { continue };
            if kv < 0x00ff_ffff || !kv.wrapping_add(1).is_power_of_two() {
                continue;
            }
            // (the word's load, in the walk: through an address +48 was OR'd into)
            let wn = word.trim_start_matches('v');
            let loaded = blocks.iter().any(|&lb| {
                let lt = text(lb);
                lt.iter().enumerate().any(|(i, (_, u))| {
                    let la = ops(u);
                    name_of(u).starts_with("global_load_dword")
                        && la.first().is_some_and(|d| d == word || d.starts_with(&format!("v[{wn}:")))
                        && la.get(1).is_some_and(|ad| {
                            let an = ad.trim_start_matches("v[").split(':').next().unwrap_or("").to_string();
                            lt[..i].iter().rev().take(6).any(|(_, v)| name_of(v) == "v_or_b32" && ops(v) == vec![format!("v{an}"), "48".to_string(), format!("v{an}")])
                        })
                })
            });
            let _ = k;
            if loaded {
                literal_masks.push((!(kv >> 24) & 0xff, *o));
            }
        }
    }
    // The mask the program picks at run time, in a scalar: `s_lshl_b32 t, sM, 24`, then
    // `v_and_b32 d, t, w` (w the instance's +48) and a compare of d with 0: the mask is sM's value
    // (`MASK_SGPR | M`), where the walk does not write sM.
    for &b in &blocks {
        let tb = text(b);
        for (k, (o, t)) in tb.iter().enumerate() {
            let a = ops(t);
            if name_of(t) != "s_lshl_b32" || a.len() != 3 || a[2] != "24" {
                continue;
            }
            let Some(m) = a[1].strip_prefix('s').and_then(|n| n.parse::<u8>().ok()) else { continue };
            // (the 32-bit form tests it in scalars: `s_and_b32 d, t, w`)
            let used = tb.iter().skip(k + 1).take(6).any(|(_, u)| matches!(name_of(u).as_str(), "v_and_b32" | "s_and_b32") && ops(u).iter().skip(1).any(|x| *x == a[0]));
            let written = blocks.iter().any(|&wb| p.blocks[wb].insts.iter().any(|i| i.write(Reg::S(m)).is_some()));
            if used && !written {
                literal_masks.push((super::MASK_SGPR | u32::from(m), *o));
            }
        }
    }
    let mut scalar_mask = None;
    let mut seen_word: Vec<String> = Vec::new();
    if f.bottom.is_some() {
        let mut all: Vec<(usize, String)> = blocks.iter().flat_map(|&b| text(b)).filter(|(o, _)| *o > f.test).collect();
        all.sort();
        all.dedup();
        // The word tested is instance +48 as the walk loads it: the address is made by
        // `s_or_b32 a, base, 48`, the load through `a` gives the word's register, and the test is
        // the first on that register before it is written again. No test: every instance.
        // (The address may pass through a register of the wave on its way: `v_mov_b32 v, a`, a
        // select that keeps one of two addresses, `v_readfirstlane_b32 s, v`.)
        let mut addr: Option<String> = None;
        let mut carried: Vec<String> = Vec::new();
        let mut word: Option<String> = None;
        for (k, (o, t)) in all.iter().enumerate() {
            let (o, t) = (*o, t.clone());
            let (name, a) = (name_of(&t), ops(&t));
            if word.is_none() {
                if name == "s_or_b32" && a.len() == 3 && a[2] == "48" {
                    addr = Some(a[0].clone());
                    carried.clear();
                } else if addr.as_ref().is_some_and(|ad| name == "v_mov_b32" && a.len() == 2 && a[1] == *ad) {
                    carried.push(a[0].clone());
                } else if name == "v_readfirstlane_b32" && a.len() == 2 && carried.contains(&a[1]) {
                    addr = Some(a[0].clone());
                } else if a.first().is_some_and(|d| carried.contains(d)) && !(name == "v_cndmask_b32" && a[1..].contains(&a[0])) {
                    carried.retain(|c| *c != a[0]);
                } else if let Some(ad) = &addr
                    && name.starts_with("s_load_dword")
                    && a.len() >= 2
                    && (a[1] == *ad || a[1].starts_with(&format!("s[{}:", ad.trim_start_matches('s'))))
                {
                    word = Some(a[0].strip_prefix("s[").and_then(|r| r.split(':').next()).map_or_else(|| a[0].clone(), |n| format!("s{n}")));
                }
                continue;
            }
            let w = word.clone().unwrap_or_default();
            let reads = a.iter().skip(if name.starts_with("s_cmp") || name.starts_with("s_bitcmp") { 0 } else { 1 }).any(|x| *x == w);
            if reads {
                let literal = a.iter().find_map(|x| x.strip_prefix("lit(0x").and_then(|h| h.strip_suffix(')')).and_then(|h| u32::from_str_radix(h, 16).ok()));
                let number = a.last().and_then(|x| x.parse::<u32>().ok());
                let found = match name.as_str() {
                    "s_and_b32" => literal.filter(|h| h & 0x00ff_ffff == 0 && *h != 0).map(|h| h >> 24),
                    "s_cmp_lt_i32" | "s_cmp_ge_i32" | "s_cmp_gt_i32" | "s_cmp_le_i32" if a.len() == 2 && matches!(a[1].as_str(), "0" | "-1") => Some(0x80),
                    "s_bitcmp1_b32" | "s_bitcmp0_b32" => number.filter(|n| (24..32).contains(n)).map(|n| 1 << (n - 24)),
                    // The word against a threshold of low ones (`s_cmp_lt_u32 K, w`, K made just
                    // before by `s_brev_b32 k, C` or a literal move): past it where a mask bit above
                    // K's is set.
                    "s_cmp_lt_u32" | "s_cmp_gt_u32" if a.len() == 2 => {
                        let other = if a[0] == w { &a[1] } else { &a[0] };
                        let made = all[..k].iter().rev().map(|(_, u)| (name_of(u), ops(u))).find(|(_, b)| b.first() == Some(other));
                        let k_value = made.and_then(|(n2, b)| {
                            let lit = b.get(1).and_then(|x| x.strip_prefix("lit(0x").and_then(|h| h.strip_suffix(')')).and_then(|h| u32::from_str_radix(h, 16).ok()).or_else(|| x.parse::<i32>().ok().map(|v| v as u32)));
                            match n2.as_str() {
                                "s_brev_b32" => lit.map(u32::reverse_bits),
                                "s_mov_b32" => lit,
                                _ => None,
                            }
                        });
                        // (or K the compare's own literal)
                        let k_value = k_value.or(literal);
                        k_value.filter(|k| *k >= 0x00ff_ffff && (k.wrapping_add(1)).is_power_of_two()).map(|k| !(k >> 24) & 0xff)
                    }
                    // A field of one bit: the literal is the width in the high half, the place in the low.
                    "s_bfe_u32" => literal.filter(|h| h >> 16 == 1 && (24..32).contains(&(h & 0xffff))).map(|h| 1 << ((h & 0xffff) - 24)),
                    // A shift right by 24 + n: the one bit n where the next use of the result takes
                    // its lowest bit (`s_and_b32 x, d, 1`), else every bit from n up.
                    "s_lshr_b32" if a.len() == 3 && a[1] == w => number.filter(|n| (24..32).contains(n)).map(|n| {
                        let d = &a[0];
                        let next = all.iter().skip(k + 1).map(|(_, u)| (name_of(u), ops(u))).find(|(_, b)| b.iter().skip(1).any(|x| x == d) || (b.len() == 2 && b[0] == *d));
                        let one_bit = next.is_some_and(|(n2, b)| n2 == "s_and_b32" && b.len() == 3 && b.iter().skip(1).any(|x| x == "1"));
                        if one_bit { 1 << (n - 24) } else { (0xffu32 << (n - 24)) & 0xff }
                    }),
                    _ => None,
                };
                if let Some(m) = found {
                    scalar_mask = Some((m, o));
                    break;
                }
                seen_word.push(format!("{t}@{o:#x}"));
            }
            if !name.starts_with("s_cmp") && !name.starts_with("s_bitcmp") && a.first().is_some_and(|d| *d == w) {
                break;
            }
        }
        // Where the word's load has another form (four dwords through an address made
        // elsewhere): one bit of a word the walk loads in scalars, shifted down and compared with
        // 1 (`s_lshr_b32 d, w, 24 + n`, `s_and_b32 d, 1, d`, `s_cmp_eq_u32 d, 1`): the mask's bit n.
        if scalar_mask.is_none() && word.is_none() {
            let loaded = |w: &str| {
                let n = w.trim_start_matches('s');
                all.iter().any(|(_, t)| name_of(t).starts_with("s_load_dword") && ops(t).first().is_some_and(|d| d == w || d.starts_with(&format!("s[{n}:"))))
            };
            let mut bits: Vec<(u32, usize)> = Vec::new();
            for (k, (o, t)) in all.iter().enumerate() {
                let a = ops(t);
                if name_of(t) != "s_lshr_b32" || a.len() != 3 || !loaded(&a[1]) {
                    continue;
                }
                let Some(n) = a[2].parse::<u32>().ok().filter(|n| (24..32).contains(n)) else { continue };
                let and = all.get(k + 1).is_some_and(|(_, u)| name_of(u) == "s_and_b32" && ops(u).first() == Some(&a[0]) && ops(u).iter().skip(1).any(|x| x == "1"));
                let cmp = all.get(k + 2).is_some_and(|(_, u)| name_of(u) == "s_cmp_eq_u32" && ops(u) == vec![a[0].clone(), "1".to_string()]);
                if and && cmp {
                    bits.push((1 << (n - 24), *o));
                }
            }
            if let [one] = bits[..] {
                scalar_mask = Some(one);
            }
        }
        if scalar_mask.is_none() && word.is_some() && seen_word.is_empty() {
            scalar_mask = Some((0xff, 0));
        }
    }
    let picked: Vec<(u32, usize)> = literal_masks.iter().copied().filter(|m| m.0 & super::MASK_SGPR != 0).collect();
    if !picked.is_empty() {
        masks = picked;
    } else if let Some(m) = scalar_mask {
        masks = vec![m];
    } else if f.bottom.is_some() && !seen_word.is_empty() {
        // The word is read in a form not known here: not read.
        masks.clear();
    } else if !literal_masks.is_empty() {
        masks = literal_masks;
    } else if masks.is_empty() {
        masks.push((0xff, 0));
    }
    let cull = one(&culls).and_then(|c| match c.as_str() {
        "0" => Some(0),
        "1" => Some(super::CULL_BACK_FACING_TRIANGLES),
        "-1" => Some(super::CULL_FRONT_FACING_TRIANGLES),
        _ => None,
    });
    // The opaque bit compared for being set (`v_cmp_eq_u32 m, 1, bit`, the lanes it holds in go on
    // to the triangle's compares): a candidate that is not opaque is passed over, CULL_NON_OPAQUE.
    let only_opaque = blocks.iter().any(|&b| {
        text(b).iter().any(|(_, t)| {
            let a = ops(t);
            name_of(t) == "v_cmp_eq_u32" && a.len() == 3 && a[1] == "1" && bit_regs.contains(&a[2])
        })
    });
    let opacity = one(&opq).map(|z| match z.as_str() {
        "8" => super::FORCE_NON_OPAQUE,
        "4" => super::FORCE_OPAQUE,
        _ if tests == 0 && only_opaque => super::CULL_NON_OPAQUE,
        _ if tests == 0 => super::FORCE_OPAQUE,
        _ => 0,
    });
    let mut flags = cull.zip(opacity).map(|(c, o)| c | o | if first.is_empty() { 0 } else { super::ACCEPT_FIRST_HIT_AND_END_SEARCH });
    // Flags per lane: the walk takes its cull from bits 4-5 of a register it does not write
    // (`v_bfe_i32 d, R, 4, 2`: 0, 1 or -1, D3D's cull flags as they lie), made before the walk as
    // `v_or_b32 R, lit(K), x`: K the flags every lane has, R the lane's.
    let mut lane_flags = None;
    for &b in &blocks {
        for (_, t) in text(b) {
            let a = ops(&t);
            if name_of(&t) == "v_bfe_i32" && a.len() == 4 && a[2] == "4" && a[3] == "2" {
                lane_flags = a[1].strip_prefix('v').and_then(|n| n.parse::<u8>().ok());
            }
        }
    }
    if let Some(r) = lane_flags {
        let reg = format!("v{r}");
        let written = blocks.iter().any(|&b| p.blocks[b].insts.iter().any(|i| i.write(Reg::V(r)).is_some()));
        let mut made: Option<(usize, u32)> = None;
        for (b, block) in p.blocks.iter().enumerate().filter(|(b, _)| !f.walk[*b]) {
            if block.offset >= f.entry {
                continue;
            }
            for (o, t) in text(b) {
                let a = ops(&t);
                if name_of(&t) == "v_or_b32" && a.len() == 3 && a[0] == reg {
                    let k = a[1..].iter().find_map(|x| x.strip_prefix("lit(0x").and_then(|h| u32::from_str_radix(h.trim_end_matches(')'), 16).ok()));
                    if let Some(k) = k && made.is_none_or(|m| o > m.0) {
                        // The other operand a select of two numbers: the bits both carry are
                        // every lane's too.
                        let x = a[1..].iter().find(|x| x.starts_with('v'));
                        let both = x.and_then(|x| {
                            text(b).into_iter().filter(|(o2, _)| *o2 < o).map(|(_, t)| (name_of(&t), ops(&t))).filter(|(n, b)| n == "v_cndmask_b32" && b.len() == 4 && b[0] == *x).last()
                        }).and_then(|(_, b)| {
                            let num = |x: &String| x.strip_prefix("lit(0x").and_then(|h| u32::from_str_radix(h.trim_end_matches(')'), 16).ok()).or_else(|| x.parse::<u32>().ok());
                            Some(num(&b[1])? & num(&b[2])?)
                        });
                        made = Some((o, k | both.unwrap_or(0)));
                    }
                }
            }
        }
        match made {
            Some((_, k)) if !written => flags = Some(k),
            _ => {
                lane_flags = None;
            }
        }
    }
    let mut ms: Vec<u32> = masks.iter().map(|m| m.0).collect();
    ms.sort_unstable();
    ms.dedup();
    let mask = (ms.len() == 1).then(|| ms[0]);
    let tmin = one(&tmins).and_then(|t| match t.as_str() {
        "0" => Some(None),
        r => r.strip_prefix('v').and_then(|n| n.parse::<u8>().ok()).map(|n| Some((n, tmins[0].1))),
    });
    let masks_note = if seen_word.is_empty() { String::new() } else { format!(" (instance +48 read by {seen_word:?})") };
    let seen = format!("masks {masks:x?}{masks_note} culls {culls:x?} opacity {opq:x?} opaque tests {tests} first-hit {first:x?} t min {tmins:x?}");
    Query { flags, mask, tmin, lane_flags, seen }
}

/// A site's commit as the walk's code shows it (the 64-bit form): the candidate body, where it has
/// one, and the registers a commit copies the candidate into, each with what it then holds.
///
/// The forms: the block that takes a triangle (the t block: `v_rcp_f32 r, den`, the candidate's t
/// `v_mul_legacy_f32 t, r, x`, its compares with t min and t max) either commits there
/// (`v_cndmask_b32 c, s, c, rejected`: the committed register `c` takes `s`), or goes on to a set-up
/// block that works out the candidate's barycentrics (`v_mul_legacy_f32 d, r, x`, twice: J, then
/// I), its hit kind (`v_mov_b32 k, 0xfe`, 0xff by the sign), copies its triangle and instance
/// pointers, and tests the opaque bit (`v_and_or_b32 d, x, 1, y`, `v_cmpx_ne_u32 exec, 1, d`, a
/// branch): the body starts after that branch (C) and ends at the test of its decision
/// (`v_cmp_eq_u32 vcc, -1, decision`: J), after which each `v_cndmask_b32 s, c, s, vcc` keeps the
/// candidate's `s` for the committed `c`.
#[derive(Debug, Default)]
pub(super) struct Committed {
    pub body: Option<(usize, usize, u8)>,
    /// (register, meaning) of the committed registers.
    pub outputs: Vec<(u8, super::Meaning)>,
    /// (register, meaning) of what the body is given.
    pub candidates: Vec<(u8, super::Meaning)>,
    /// Registers the body shifts right by 3 (a node pointer made a record's index).
    pub shifted: Vec<u8>,
    /// (SGPR, meaning) of the scalar registers the body is given ([`super::Body::scalars`]: the
    /// 32-bit form keeps the candidate's instance in scalars).
    pub scalars: Vec<(u8, super::Meaning)>,
    /// The body commits where its decision is not 0xfe (the short form: the hit kind decides), not
    /// where it is all ones.
    pub ne: bool,
    pub seen: String,
}

fn committed(p: &Program, f: &Found) -> Committed {
    use super::Meaning;
    let ops = |t: &str| -> Vec<String> { t.split_once(' ').map_or_else(Vec::new, |(_, o)| o.split(", ").map(|x| x.split(' ').next().unwrap_or("").to_string()).collect()) };
    let name_of = |t: &str| t.split(' ').next().unwrap_or("").to_string();
    let vreg = |x: &str| x.strip_prefix('v').and_then(|n| n.parse::<u8>().ok());
    let mut all: Vec<(usize, usize, String)> = Vec::new();
    for b in (0..p.blocks.len()).filter(|&b| f.walk[b]) {
        for inst in &p.blocks[b].insts {
            all.push((inst.machine.offset, p.blocks[b].offset, inst.machine.text(p.wave64)));
        }
    }
    all.sort();
    all.dedup();
    let tmax = format!("v{}", f.ray[0]);
    let mut out = Committed::default();
    // The t block: the block of the compare with t max; r and t from it.
    let Some(tb) = all.iter().find_map(|(_, b, t)| {
        let (n, a) = (name_of(t), ops(t));
        (n.starts_with("v_cmp") && n.ends_with("_f32") && a.len() == 3 && (a[1] == tmax || a[2] == tmax)).then_some(*b)
    }) else {
        out.seen = "no compare with t max".into();
        return out;
    };
    let in_block = |b: usize| all.iter().filter(move |x| x.1 == b);
    let rcp = in_block(tb).find_map(|(_, _, t)| (name_of(t) == "v_rcp_f32").then(|| ops(t)[0].clone()));
    let t_reg = in_block(tb).find_map(|(_, _, t)| {
        let (n, a) = (name_of(t), ops(t));
        (n.starts_with("v_cmp") && n.ends_with("_f32") && a.len() == 3 && (a[1] == tmax || a[2] == tmax)).then(|| if a[1] == tmax { a[2].clone() } else { a[1].clone() })
    });
    let (Some(rcp), Some(t_reg)) = (rcp, t_reg) else {
        out.seen = "no reciprocal or no t in the t block".into();
        return out;
    };
    // The opaque test and the set-up block it ends.
    let mut bit_regs: Vec<String> = Vec::new();
    let mut setup: Option<(usize, usize)> = None;
    for (k, (o, b, t)) in all.iter().enumerate() {
        let (n, a) = (name_of(t), ops(t));
        if n == "v_and_or_b32" && a.len() == 4 && a[2] == "1" {
            bit_regs.push(a[0].clone());
        }
        if n == "v_cmpx_ne_u32" && a.len() == 3 && a[1] == "1" && bit_regs.contains(&a[2])
            && let Some((bo, _, bt)) = all.get(k + 1)
            && bt.starts_with("s_cbranch_execz")
        {
            let _ = o;
            // The body starts at the block the branch falls into (its first instruction may be a
            // no-op the program's blocks leave out: the block's own offset).
            let fall = (0..p.blocks.len()).filter(|&n| f.walk[n] && p.blocks[n].offset > *bo).map(|n| p.blocks[n].offset).min().unwrap_or(*bo + 4);
            setup = Some((*b, fall));
            break;
        }
    }
    let pairs_after = |from: usize, own: bool| -> Vec<(u8, String)> {
        // own: `v_cndmask_b32 c, s, c, m` (the committed register takes s); else `v_cndmask_b32 s, c, s, m`.
        let mut pairs = Vec::new();
        for (_, _, t) in all.iter().filter(|x| x.0 > from) {
            let (n, a) = (name_of(t), ops(t));
            // (after a body the candidate's instance may be a scalar: the 32-bit form)
            let reg = |x: &String| x.starts_with('v') || (x.starts_with('s') && x[1..].chars().all(|c| c.is_ascii_digit()));
            let select = n == "v_cndmask_b32" && a.len() == 4 && a[1].starts_with('v') && reg(&a[2]) && (!own || a[0] == a[2] || a[0] == a[1]);
            if !select {
                // (a select between constants among them is no pair, and does not end them)
                if n == "v_cndmask_b32" || (pairs.is_empty() && (n.starts_with("v_cmp") || n.starts_with("s_"))) {
                    continue;
                }
                break;
            }
            // own: the committed register is the destination and takes the other source; else the
            // candidate's register is the destination and the committed one the other source.
            if own {
                let other = if a[0] == a[2] { a[1].clone() } else { a[2].clone() };
                if let Some(c) = vreg(&a[0]) {
                    pairs.push((c, other));
                }
            } else if let Some(c) = vreg(&a[1]) {
                // After a body: `v_cndmask_b32 d, committed, candidate, commits`.
                pairs.push((c, a[2].clone()));
            }
        }
        pairs
    };
    // The short body: the opaque test narrows EXEC without a branch, the hit kind is worked out
    // (`v_cndmask_b32 k, 0xff, tmp, sign`), and the title's code that follows ends in
    // `v_cmp_eq_u32 s, 0xfe, k`: where the kind is 0xfe the committed registers stay. C is the
    // instruction after the kind's select; J the first select after the compare that takes the
    // candidate's t or a pointer the block copied; each select from J on is
    // `v_cndmask_b32 d, candidate, committed, s`.
    if setup.is_none() {
        let test = all.iter().enumerate().find(|(_, (_, _, t))| {
            let a = ops(t);
            name_of(t) == "v_cmpx_ne_u32" && a.len() == 3 && a[1] == "1" && bit_regs.contains(&a[2])
        });
        if let Some((k0, (_, sb, _))) = test {
            let block: Vec<&(usize, usize, String)> = all.iter().skip(k0).filter(|x| x.1 == *sb).collect();
            let kind_at = block.iter().position(|(_, _, t)| name_of(t) == "v_cndmask_b32" && ops(t).get(1).is_some_and(|x| x == "lit(0x000000ff)"));
            let decide = block.iter().position(|(_, _, t)| name_of(t) == "v_cmp_eq_u32" && ops(t).get(1).is_some_and(|x| x == "lit(0x000000fe)"));
            let copies: Vec<(String, String)> = all.iter().filter(|x| x.1 == *sb).filter_map(|(_, _, t)| { let a = ops(t); (name_of(t) == "v_mov_b32" && a.len() == 2 && a[1].starts_with('v')).then(|| (a[0].clone(), a[1].clone())) }).collect();
            if let (Some(ka), Some(da)) = (kind_at, decide)
                && ka < da
                && let Some(kind) = vreg(&ops(&block[ka].2)[0])
                && ops(&block[da].2).get(2).and_then(|x| vreg(x)) == Some(kind)
                && let Some(c_at) = block.get(ka + 1)
            {
                let pointer = |x: &String| copies.iter().any(|(_, s)| s == x);
                let j_at = block.iter().enumerate().skip(da + 1).find(|(_, (_, _, t))| {
                    let a = ops(t);
                    name_of(t) == "v_cndmask_b32" && a.len() == 4 && (a[1] == t_reg || pointer(&a[1]))
                });
                if let Some((jk, (j, _, _))) = j_at {
                    let mut first_pointer = true;
                    for (_, _, t) in block.iter().skip(jk) {
                        let a = ops(t);
                        if name_of(t) != "v_cndmask_b32" || a.len() != 4 {
                            break;
                        }
                        let Some(cm) = vreg(&a[2]) else { continue };
                        if a[1] == t_reg {
                            out.outputs.push((cm, Meaning::CommittedTOrEntry));
                        } else if pointer(&a[1]) {
                            let m = if first_pointer { Meaning::Hit } else { Meaning::Instance };
                            first_pointer = false;
                            out.outputs.push((cm, m));
                            if let Some(r) = vreg(&a[1]) {
                                out.candidates.push((r, m));
                            }
                        }
                    }
                    out.candidates.push((kind, Meaning::HitKind));
                    if let Some(t) = vreg(&t_reg) {
                        out.candidates.push((t, Meaning::T));
                    }
                    out.body = Some((c_at.0, *j, kind));
                    out.ne = true;
                    // The 32-bit form of it: the instance's flags are in a scalar (`v_bfe_u32 w,
                    // sN, 1, 1`, the winding bit, between the opaque test and the kind's select),
                    // which a body is given as 0; so the body starts right after the opaque test
                    // and makes the kind itself, from the candidate's face (the reciprocal whose
                    // sign `v_cmp_lt_f32 vcc, 0, r` reads: `Meaning::Facing`) and that scalar.
                    let winding = block[1..=ka].iter().find_map(|(_, _, t)| {
                        let a = ops(t);
                        (name_of(t) == "v_bfe_u32" && a.len() == 4 && a[2] == "1" && a[3] == "1").then(|| a[1].strip_prefix('s').and_then(|n| n.parse::<u8>().ok())).flatten()
                    });
                    let face = block[1..=ka].iter().find_map(|(_, _, t)| {
                        let a = ops(t);
                        (name_of(t) == "v_cmp_lt_f32" && a.len() == 3 && a[1] == "0").then(|| vreg(&a[2])).flatten()
                    });
                    // (so in every walk of the 32-bit form; where the flags are in a VGPR there, the
                    // lanes name it and it is a candidate read as 0)
                    if let (true, Some(face), Some(first)) = (f.bottom.is_some(), face, block.get(1)) {
                        out.body = Some((first.0, *j, kind));
                        out.candidates.retain(|c| c.1 != Meaning::HitKind);
                        out.candidates.push((face, Meaning::Facing));
                        out.scalars = winding.map(|sreg| (sreg, Meaning::Zero)).into_iter().collect();
                    }
                    out.seen = format!("short body; t {t_reg} kind v{kind} copies {copies:?}");
                    return out;
                }
            }
        }
    }
    // The same body where the opaque test has another form (flags per lane: the opacity comes
    // from the lane's flags, and the set-up block ends in `s_and_saveexec` and a branch): found
    // from its end. J is `v_cmp_eq_u32 vcc, -1, decision` followed by selects on that mask; the
    // block after J's is where the lanes that skipped the body come back, and the set-up block
    // is the one before J that branches there on an empty EXEC and falls into the body (C).
    if setup.is_none() {
        let j_at = all.iter().enumerate().find(|(k, (_, b, t))| {
            let a = ops(t);
            name_of(t) == "v_cmp_eq_u32"
                && a.len() == 3
                && a[1] == "-1"
                && all.get(k + 1).is_some_and(|(_, nb, nt)| nb == b && name_of(nt) == "v_cndmask_b32" && ops(nt).get(3) == Some(&a[0]))
                // (one of the selects keeps the candidate's t for the committed t, which the walk
                // holds in the t max register)
                && all.iter().skip(k + 1).take_while(|x| x.1 == *b).any(|(_, _, st)| {
                    let sa = ops(st);
                    name_of(st) == "v_cndmask_b32" && sa.len() == 4 && sa[1] == tmax && sa[2] == t_reg
                })
        });
        if let Some((_, (_, jb, _))) = j_at
            && let Some(jblock) = (0..p.blocks.len()).find(|&n| f.walk[n] && p.blocks[n].offset == *jb)
            && let [after] = p.blocks[jblock].exit.successors()[..]
        {
            let set_up = (0..p.blocks.len())
                .filter(|&n| f.walk[n] && p.blocks[n].offset < *jb)
                .filter(|&n| {
                    let next = p.blocks[n].exit.successors();
                    next.len() == 2 && next.contains(&after) && p.blocks[n].insts.last().is_some_and(|i| i.name() == "s_cbranch_execz")
                })
                .max_by_key(|&n| p.blocks[n].offset);
            if let Some(n) = set_up
                && let Some(&fall) = p.blocks[n].exit.successors().iter().find(|&&x| x != after)
            {
                setup = Some((p.blocks[n].offset, p.blocks[fall].offset));
            }
        }
    }
    match setup {
        None => {
            // No body: the commit is in the t block, after the compare with t max.
            let from = in_block(tb).filter(|(_, _, t)| t.contains(&tmax) && t.starts_with("v_cmp")).map(|x| x.0).max().unwrap_or(0);
            for (c, src) in pairs_after(from, true) {
                // (the instance from a scalar: the 32-bit form)
                let m = if src == t_reg { Meaning::CommittedTOrEntry } else if src.starts_with('s') { Meaning::Instance } else { Meaning::Hit };
                out.outputs.push((c, m));
            }
            // Or the lanes that take the triangle are left alone in EXEC (`s_and_saveexec` after
            // the compares) and the committed registers are written outright: the hit kind
            // (`v_mov_b32 k, 0xfe`, 0xff by the sign, XORed with the instance's winding bit), the
            // barycentrics (products with the reciprocal: the higher numerator is J's), the
            // triangle's pointer and then the instance's (copies), and t (a copy of the
            // candidate's t). A later write of a register is what it holds.
            if out.outputs.is_empty() {
                let narrowed = in_block(tb).filter(|(o, _, t)| *o > from && name_of(t).starts_with("s_and_saveexec")).map(|x| x.0).min();
                if let Some(start) = narrowed {
                    let mut means: Vec<(u8, Meaning)> = Vec::new();
                    let set = |r: u8, m: Meaning, means: &mut Vec<(u8, Meaning)>| {
                        means.retain(|x| x.0 != r);
                        means.push((r, m));
                    };
                    let mut bary: Vec<(u8, u8)> = Vec::new();
                    let mut pointers = 0;
                    for (_, _, t) in in_block(tb).filter(|x| x.0 > start) {
                        let (n, a) = (name_of(t), ops(t));
                        let Some(d) = a.first().and_then(|x| vreg(x)) else { continue };
                        match n.as_str() {
                            "v_mov_b32" if a.len() == 2 && a[1] == "lit(0x000000fe)" => set(d, Meaning::HitKind, &mut means),
                            "v_mov_b32" if a.len() == 2 && a[1] == t_reg => set(d, Meaning::CommittedTOrEntry, &mut means),
                            // (the instance from a scalar: the top level walked by the wave together)
                            "v_mov_b32" if a.len() == 2 && a[1].starts_with('s') && a[1][1..].chars().all(|c| c.is_ascii_digit()) => set(d, Meaning::Instance, &mut means),
                            "v_mov_b32" if a.len() == 2 && a[1].starts_with('v') => {
                                set(d, if pointers == 0 { Meaning::Hit } else { Meaning::Instance }, &mut means);
                                pointers += 1;
                            }
                            "v_xor_b32" if a.len() == 3 && a[1..].iter().filter_map(|x| vreg(x)).any(|r| means.iter().any(|m| m.0 == r && m.1 == Meaning::HitKind)) => {
                                set(d, Meaning::HitKind, &mut means);
                            }
                            "v_mul_legacy_f32" | "v_mul_f32" if a.len() == 3 && (a[1] == rcp || a[2] == rcp) => {
                                if let Some(num) = vreg(if a[1] == rcp { &a[2] } else { &a[1] }) {
                                    bary.push((d, num));
                                }
                            }
                            // (the kind's own select keeps it the kind; any other write ends what the
                            // register held)
                            "v_cndmask_b32" if means.iter().any(|m| m.0 == d && m.1 == Meaning::HitKind) => {}
                            _ => means.retain(|x| x.0 != d),
                        }
                    }
                    if let [x, y] = bary[..] {
                        let (i, j) = if x.1 < y.1 { (x.0, y.0) } else { (y.0, x.0) };
                        set(i, Meaning::BaryI, &mut means);
                        set(j, Meaning::BaryJ, &mut means);
                    }
                    // (the kind's working register is no output unless it is still the kind: a
                    // register XORed from it is)
                    let kinds: Vec<u8> = means.iter().filter(|m| m.1 == Meaning::HitKind).map(|m| m.0).collect();
                    if kinds.len() > 1 {
                        let keep = *kinds.last().expect("two");
                        means.retain(|m| m.1 != Meaning::HitKind || m.0 == keep);
                    }
                    if means.iter().any(|m| m.1 == Meaning::Hit) {
                        out.outputs = means;
                    }
                }
            }
            out.seen = format!("no body; t {t_reg} r {rcp}");
        }
        Some((sb, branch)) => {
            let c = branch;
            let mut bary: Vec<String> = Vec::new();
            // (each product's numerator: the triangle test leaves t, the denominator, I and J in four
            // registers in a row, so of the two numerators the higher register is J's)
            let mut bary_from: Vec<Option<u8>> = Vec::new();
            let mut kind: Option<String> = None;
            let mut copies: Vec<(String, String)> = Vec::new();
            for (_, _, t) in in_block(sb) {
                let (n, a) = (name_of(t), ops(t));
                // (a register written again holds what it was written last: the block uses its
                // working registers more than once)
                if matches!(n.as_str(), "v_mul_legacy_f32" | "v_mul_f32") && a.len() == 3 && (a[1] == rcp || a[2] == rcp) {
                    if kind.as_ref() == Some(&a[0]) {
                        kind = None;
                    }
                    bary.push(a[0].clone());
                    bary_from.push(vreg(if a[1] == rcp { &a[2] } else { &a[1] }));
                }
                if n == "v_mov_b32" && a.len() == 2 && a[1] == "lit(0x000000fe)" {
                    if let Some(at) = bary.iter().position(|b| *b == a[0]) {
                        bary.remove(at);
                        bary_from.remove(at);
                    }
                    kind = Some(a[0].clone());
                }
                // (the kind goes on through its select by the sign, 0xff for a back face, and
                // through the XOR with the instance's winding bit, each into a register of its own
                // or the same)
                if let Some(k) = kind.clone() {
                    let select = n == "v_cndmask_b32" && a.len() == 4 && a[1] == "lit(0x000000ff)" && a[2] == k;
                    let wound = n == "v_xor_b32" && a.len() == 3 && (a[1] == k || a[2] == k);
                    if select || wound {
                        kind = Some(a[0].clone());
                    }
                }
                if n == "v_mov_b32" && a.len() == 2 && a[1].starts_with('v') {
                    copies.push((a[0].clone(), a[1].clone()));
                }
            }
            if let (Some(Some(first)), Some(Some(second))) = (bary_from.first(), bary_from.get(1))
                && bary.len() == 2
                && first < second
            {
                // (`bary` is J, then I)
                bary.swap(0, 1);
            }
            // J: the first test of a register against all ones after C that selects follow.
            let tests = |strict: bool| {
                all.iter().enumerate().find_map(|(k, (o, b, t))| {
                    let a = ops(t);
                    (*o > c
                        && name_of(t) == "v_cmp_eq_u32"
                        && a.len() == 3
                        && a[1] == "-1"
                        && all.get(k + 1).is_some_and(|x| x.2.starts_with("v_cndmask_b32"))
                        // (strict: one of its selects keeps the candidate's t for the committed t;
                        // a body with a loop of its own has such tests before its last)
                        && (!strict
                            || all.iter().skip(k + 1).take_while(|x| x.1 == *b).any(|(_, _, st)| {
                                let sa = ops(st);
                                name_of(st) == "v_cndmask_b32" && sa.len() == 4 && sa[1] == tmax && sa[2] == t_reg
                            })))
                    .then(|| (*o, a[2].clone()))
                })
            };
            let j = tests(true).or_else(|| tests(false));
            let Some((j, decision)) = j else {
                out.seen = format!("a body from {c:#x} without its decision test");
                return out;
            };
            let selects = pairs_after(j, false);
            // A candidate's value may reach its select through a copy made in the set-up block:
            // each select's source as the register the walk made it in.
            let origin = |r: &str| -> String { copies.iter().find(|(d, _)| d == r).map_or_else(|| r.to_string(), |(_, s)| s.clone()) };
            let known = |r: &String| *r == t_reg || bary.contains(r) || kind.as_ref() == Some(r);
            // The pointers, in the order the set-up block copies them: the triangle's, then the
            // instance's.
            let mut pointers: Vec<String> = Vec::new();
            for (_, src) in &copies {
                if !known(src) && selects.iter().any(|(_, s)| origin(s) == *src || s == src) && !pointers.contains(src) {
                    pointers.push(src.clone());
                }
            }
            for (cm, src) in selects {
                let src = if known(&src) { src } else { origin(&src) };
                // The candidate's instance held in a scalar (the whole wave at one instance).
                if let Some(sreg) = src.strip_prefix('s').and_then(|n| n.parse::<u8>().ok()) {
                    out.outputs.push((cm, Meaning::Instance));
                    if !out.scalars.iter().any(|c| c.0 == sreg) {
                        out.scalars.push((sreg, Meaning::Instance));
                    }
                    continue;
                }
                let m = if src == t_reg {
                    Some(Meaning::CommittedTOrEntry)
                } else if bary.first() == Some(&src) {
                    Some(Meaning::BaryJ)
                } else if bary.get(1) == Some(&src) {
                    Some(Meaning::BaryI)
                } else if kind.as_ref() == Some(&src) {
                    Some(Meaning::HitKind)
                } else {
                    match pointers.iter().position(|p| *p == src) {
                        Some(0) | None => Some(Meaning::Hit),
                        Some(_) => Some(Meaning::Instance),
                    }
                };
                if let Some(m) = m {
                    out.outputs.push((cm, m));
                    if matches!(m, Meaning::Hit | Meaning::Instance)
                        && let Some(r) = vreg(&src)
                        && !out.candidates.iter().any(|c| c.0 == r)
                    {
                        out.candidates.push((r, m));
                    }
                }
            }
            // The candidate's barycentrics as the set-up block makes them (J, then I).
            for (k, m) in [(0, Meaning::BaryJ), (1, Meaning::BaryI)] {
                if let Some(r) = bary.get(k).and_then(|b| vreg(b))
                    && !out.candidates.iter().any(|c| c.0 == r)
                {
                    out.candidates.push((r, m));
                }
            }
            // What the body may be given, by register (which of them it reads: the checker's lanes).
            if let Some(k) = kind.as_ref().and_then(|k| vreg(k))
                && !out.candidates.iter().any(|c| c.0 == k)
            {
                out.candidates.push((k, Meaning::HitKind));
            }
            // The registers some instruction from C up to J shifts right by 3: a node pointer made
            // an index of its 64-byte record (the instance's, where the body reads its fields).
            for (o, _, t) in &all {
                let a = ops(t);
                if *o >= c && *o < j && name_of(t) == "v_lshrrev_b32" && a.len() == 3 && a[1] == "3"
                    && let Some(r) = vreg(&a[2])
                {
                    out.shifted.push(r);
                }
            }
            if let Some(t) = vreg(&t_reg)
                && !out.candidates.iter().any(|c| c.0 == t)
            {
                out.candidates.push((t, Meaning::T));
            }
            // The other scalars the body is given: SGPRs the walk outside the body writes and the
            // body reads only in scalar address arithmetic without writing them (the candidate
            // instance's node offset, `Meaning::Offset`).
            let in_body = |o: usize| o >= c && o <= j;
            let mut offsets: Vec<u8> = Vec::new();
            for b in (0..p.blocks.len()).filter(|&b| f.walk[b]) {
                for inst in p.blocks[b].insts.iter().filter(|i| in_body(i.machine.offset)) {
                    for &(r, _) in &inst.reads {
                        if let Reg::S(n) = r
                            && n < crate::ir::VCC
                            && !offsets.contains(&n)
                        {
                            offsets.push(n);
                        }
                    }
                }
            }
            let walk_insts = || (0..p.blocks.len()).filter(|&b| f.walk[b]).flat_map(|b| p.blocks[b].insts.iter());
            offsets.retain(|&n| {
                let r = Reg::S(n);
                let made_outside = walk_insts().any(|i| !in_body(i.machine.offset) && i.write(r).is_some());
                let written_inside = walk_insts().any(|i| in_body(i.machine.offset) && i.write(r).is_some());
                let arithmetic = walk_insts()
                    .filter(|i| in_body(i.machine.offset) && i.read(r).is_some())
                    .all(|i| matches!(i.name(), "s_add_u32" | "s_addc_u32" | "s_add_i32" | "s_or_b32" | "s_and_b32" | "s_mov_b32"));
                made_outside && !written_inside && arithmetic && !out.scalars.iter().any(|c| c.0 == n)
            });
            offsets.sort_unstable();
            out.scalars.extend(offsets.into_iter().map(|n| (n, Meaning::Offset)));
            out.scalars.sort_by_key(|c| (c.1 == Meaning::Instance, c.0));
            out.body = vreg(&decision).map(|d| (c, j, d));
            out.seen = format!("t {t_reg} r {rcp} bary {bary:?} kind {kind:?} copies {copies:?} scalars {:?}", out.scalars);
        }
    }
    out
}

/// The field of a load of the console's structure, from the offset OR'd (or added) into its
/// address and whether the address is made from a base loaded before (the triangle's data is
/// reached through the instance's base): straight from the instance's pointer +48 the instance ID,
/// +52 the contribution, +56 or +60 a base for further loads, +112 the instance's index; from a
/// base +48 the geometry, and with no constant (+52 or +56 by the pointer's kind) the primitive.
fn field_of(offset: Option<u32>, based: bool) -> Option<super::Field> {
    use super::Field;
    match (offset, based) {
        (Some(48), false) => Some(Field::InstanceId),
        (Some(52), false) => Some(Field::Contribution),
        (Some(56 | 60), false) => Some(Field::Base),
        // (+112 cannot be OR'd into a record's address: it is added from a scalar the program set)
        (Some(112) | None, false) => Some(Field::InstanceIndex),
        (Some(48), true) => Some(Field::Geometry),
        (None | Some(52 | 56), true) => Some(Field::Primitive),
        _ => None,
    }
}

/// The constant a load's address was given last, and the value it was given to: the load is
/// `global_load_dword d, v[a:b], ..`, and the write of `va` before it in its block is
/// `v_or_b32 va, K, x` (or an add of K): K and x's value.
fn address_offset(p: &Program, b: usize, i: usize) -> (Option<u32>, Option<super::Value>) {
    let text = p.blocks[b].insts[i].machine.text(p.wave64);
    let Some(addr) = text.split_once(", v[").and_then(|x| x.1.split(':').next()) else { return (None, None) };
    let reg = format!("v{addr}");
    for inst in p.blocks[b].insts[..i].iter().rev() {
        let t = inst.machine.text(p.wave64);
        let Some((name, rest)) = t.split_once(' ') else { continue };
        let a: Vec<&str> = rest.split(", ").map(|x| x.split(' ').next().unwrap_or("")).collect();
        if a.first().copied() != Some(reg.as_str()) {
            continue;
        }
        let number = |x: &&str| x.parse::<u32>().ok().or_else(|| x.strip_prefix("lit(0x").and_then(|h| h.strip_suffix(')')).and_then(|h| u32::from_str_radix(h, 16).ok()));
        let source = a.iter().skip(1).filter_map(|x| x.strip_prefix('v').and_then(|n| n.parse::<u8>().ok())).find_map(|n| inst.read(Reg::V(n)));
        return match name {
            "v_or_b32" | "v_add_nc_u32" => (a.iter().skip(1).find_map(number), source),
            "v_add_co_u32" => (a.iter().skip(2).find_map(number), None),
            // The address made in scalars (the 32-bit form's candidate instance: `s_or_b32 s, base,
            // K`, then `v_mov_b32 va, s`): K and the base's value.
            "v_mov_b32" if a.get(1).is_some_and(|x| x.starts_with('s')) => {
                let Some(sreg) = a[1].strip_prefix('s').and_then(|n| n.parse::<u8>().ok()) else { return (None, None) };
                let at = inst.machine.offset;
                for made in p.blocks[b].insts.iter().rev().filter(|m| m.machine.offset < at) {
                    if made.write(Reg::S(sreg)).is_none() {
                        continue;
                    }
                    let mt = made.machine.text(p.wave64);
                    let Some((mname, mrest)) = mt.split_once(' ') else { break };
                    let ma: Vec<&str> = mrest.split(", ").map(|x| x.split(' ').next().unwrap_or("")).collect();
                    if !matches!(mname, "s_or_b32" | "s_add_u32" | "s_add_i32") {
                        break;
                    }
                    let base = ma.iter().skip(1).filter_map(|x| x.strip_prefix('s').and_then(|n| n.parse::<u8>().ok())).find_map(|n| made.read(Reg::S(n)));
                    return (ma.iter().skip(1).find_map(number), base);
                }
                (None, None)
            }
            _ => (None, None),
        };
    }
    (None, None)
}

/// A load's field: whether its address is made from a base is asked of the value the constant
/// was OR'd to where there is one (the address's high half may carry a base the low half does
/// not), else of the load's own operands.
fn field_at(p: &Program, b: usize, i: usize, tri: &HashSet<super::Value>) -> Option<super::Field> {
    let (offset, source) = address_offset(p, b, i);
    let inst = &p.blocks[b].insts[i];
    let based = source.map_or_else(|| super::reads_any(p, inst, tri), |v| tri.contains(&v));
    match (inst.name(), offset, based) {
        // Four dwords from the instance's +0, +16 or +32: its object-to-world matrix, by element.
        ("global_load_dwordx4", None | Some(0 | 16 | 32), false) => Some(super::Field::ObjectToWorld((offset.unwrap_or(0) / 4) as u8)),
        // Three dwords from the triangle's node: a corner (numbered by the caller: 0, 3, 6 in the
        // loads' order).
        ("global_load_dwordx3", _, true) => Some(super::Field::TriangleVertex(u8::MAX)),
        // +60 from a base: of the triangle's node (the base with the node's offset added) the
        // corners' order; of the bottom structure's header (the base alone, shifted) the scale.
        ("global_load_dword", Some(60), true) => {
            let made_by_add = source.is_some_and(|v| {
                p.blocks.iter().flat_map(|bl| bl.insts.iter()).any(|x| x.writes.iter().any(|w| w.1 == v) && x.name().starts_with("v_add"))
            });
            Some(if made_by_add { super::Field::TriangleOrder } else { super::Field::Scale })
        }
        ("global_load_dword", ..) => field_of(offset, based),
        _ => None,
    }
}

/// A site's field loads: (after X, in the body), each with its field where the address shows it,
/// and for the loads after X the other sites whose pointers also reach them (a pair).
type Loads = (Vec<(usize, Option<super::Field>)>, Vec<(usize, Option<super::Field>)>);

fn field_loads(p: &Program, found: &[Found], sites: &[super::Site]) -> Vec<Loads> {
    use super::Meaning;
    let in_walk: Vec<bool> = (0..p.blocks.len()).map(|b| found.iter().any(|f| f.walk[b])).collect();
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut all = Vec::new();
    for (k, site) in sites.iter().enumerate() {
        let w = &found[k].walk;
        let range = site.body.as_ref().and_then(|b| super::body_range(site, b, p, w).ok());
        let regs = |list: &[(u8, Meaning)], m: Meaning| -> Vec<super::Reg> { list.iter().filter(|o| o.1 == m).map(|o| super::Reg::V(o.0)).collect() };
        // After X: what is worked out, outside the walks, from the committed pointers and from the
        // bases loaded through them.
        let mut unknown: Vec<String> = Vec::new();
        let mut tri: HashSet<super::Value> = HashSet::new();
        let mut any = super::walk_values(p, w, range.as_ref(), &regs(site.outputs, Meaning::Instance));
        any.extend(super::walk_values(p, w, range.as_ref(), &regs(site.outputs, Meaning::Hit)));
        let mut after: Vec<(usize, Option<super::Field>)> = Vec::new();
        let mut after_at: Vec<(usize, usize)> = Vec::new();
        loop {
            while order.iter().filter(|&&b| !in_walk[b]).fold(false, |c, &b| follow(&p.blocks[b], &mut tri) | follow(&p.blocks[b], &mut any) | c) {}
            let mut grew = false;
            for &b in order.iter().filter(|&&b| !in_walk[b]) {
                for (i, inst) in p.blocks[b].insts.iter().enumerate() {
                    if !inst.name().starts_with("global_load_dword") || after.iter().any(|l| l.0 == inst.machine.offset) || !super::reads_any(p, inst, &any) {
                        continue;
                    }
                    let field = field_at(p, b, i, &tri);
                    after.push((inst.machine.offset, field));
                    after_at.push((b, i));
                    if field == Some(super::Field::Base) {
                        // What is made from a base is the triangle's data (`tri`: from a base).
                        grew |= inst.writes.iter().fold(false, |c, w| any.insert(w.1) | tri.insert(w.1) | c);
                    }
                }
            }
            if !grew {
                break;
            }
        }
        // Each load's field once every base is known (a load met before its base was followed is
        // read again).
        while order.iter().filter(|&&b| !in_walk[b]).fold(false, |c, &b| follow(&p.blocks[b], &mut tri) | c) {}
        for (l, &(b, i)) in after.iter_mut().zip(&after_at) {
            // (a +60 taken for the instance's base before its own base was followed: the
            // triangle's corner order, or the structure's scale)
            if l.1 == Some(super::Field::Base)
                && let Some(f @ (super::Field::TriangleOrder | super::Field::Scale)) = field_at(p, b, i, &tri)
            {
                l.1 = Some(f);
            }
            if l.1 != Some(super::Field::Base) {
                l.1 = field_at(p, b, i, &tri);
                if l.1.is_none() {
                    unknown.push(format!("{:#x}: {}", l.0, address_text(p, b, i)));
                }
            }
        }
        after.sort_by_key(|l| l.0);
        // The corners, by the loads' order: elements 0, 3 and 6 (and again for each further set).
        let mut corner = 0u8;
        for l in after.iter_mut() {
            if matches!(l.1, Some(super::Field::TriangleVertex(_))) {
                l.1 = Some(super::Field::TriangleVertex(3 * (corner % 3)));
                corner += 1;
            }
        }
        // In the body: from the candidate pointers, over the body's instructions.
        let mut inside: Vec<(usize, Option<super::Field>)> = Vec::new();
        if let (Some(body), Some(range)) = (&site.body, &range) {
            let mut inside_at: Vec<(usize, usize)> = Vec::new();
            let mut tri: HashSet<super::Value> = HashSet::new();
            let mut any = super::walk_values(p, w, Some(range), &regs(body.candidates, Meaning::Instance));
            any.extend(super::walk_values(p, w, Some(range), &regs(body.candidates, Meaning::Hit)));
            // (the 32-bit form: the candidate's instance and its node offset in scalars)
            let scalars: Vec<super::Reg> = body.scalars.iter().filter(|c| matches!(c.1, Meaning::Instance | Meaning::Offset)).map(|c| super::Reg::S(c.0)).collect();
            any.extend(super::walk_values(p, w, Some(range), &scalars));
            loop {
                while order.iter().filter(|&&b| range.blocks[b]).fold(false, |c, &b| follow(&p.blocks[b], &mut tri) | follow(&p.blocks[b], &mut any) | c) {}
                let mut grew = false;
                for &b in order.iter().filter(|&&b| range.blocks[b]) {
                    for (i, inst) in p.blocks[b].insts.iter().enumerate() {
                        if !range.contains(b, i) || inst.name() != "global_load_dword" || inside.iter().any(|l| l.0 == inst.machine.offset) || !super::reads_any(p, inst, &any) {
                            continue;
                        }
                        let field = field_at(p, b, i, &tri);
                        inside.push((inst.machine.offset, field));
                        inside_at.push((b, i));
                        if field == Some(super::Field::Base) {
                            grew |= inst.writes.iter().fold(false, |c, w| any.insert(w.1) | tri.insert(w.1) | c);
                        }
                    }
                }
                if !grew {
                    break;
                }
            }
            while order.iter().filter(|&&b| range.blocks[b]).fold(false, |c, &b| follow(&p.blocks[b], &mut tri) | c) {}
            for (l, &(b, i)) in inside.iter_mut().zip(&inside_at) {
                if l.1 != Some(super::Field::Base) {
                    l.1 = field_at(p, b, i, &tri);
                    if l.1.is_none() {
                        unknown.push(format!("{:#x}: {}", l.0, address_text(p, b, i)));
                    }
                }
            }
            inside.sort_by_key(|l| l.0);
        }
        if !unknown.is_empty() {
            eprintln!("RT-DERIVE-FIELD site {k}: {unknown:?}");
        }
        all.push((after, inside));
    }
    all
}

/// The instruction that last wrote a load's address register in its block, as text.
fn address_text(p: &Program, b: usize, i: usize) -> String {
    let text = p.blocks[b].insts[i].machine.text(p.wave64);
    let Some(addr) = text.split_once(", v[").and_then(|x| x.1.split(':').next()) else { return text };
    let reg = format!("v{addr},");
    p.blocks[b].insts[..i].iter().rev().map(|x| x.machine.text(p.wave64)).find(|t| t.split(' ').nth(1) == Some(reg.as_str())).unwrap_or_else(|| format!("no write of v{addr} in the block before {text}"))
}

/// Pairs: two sites whose committed pointers reach the same loads after both (one block reads
/// either's hit). The loads stay with the first; the second lists none.
fn pairs(loads: &mut [Loads], found: &[Found], pointers: &[Vec<u8>], bodies: &[bool], apart: &dyn Fn(usize, usize) -> bool) -> Vec<Vec<usize>> {
    // A group: sites that leave a committed pointer in the same register and after whose X
    // some of the same loads are reached (walks to one join: two, or the 32-bit shadow traces'
    // three); each names the others. A load stays with one of them (below).
    let n = loads.len();
    let mut of: Vec<usize> = (0..n).collect();
    for a in 0..n {
        for b in a + 1..n {
            let shared = loads[a].0.iter().any(|x| loads[b].0.iter().any(|y| y.0 == x.0));
            // (the same registers; or one of them, where neither walk is reached from the other's
            // X: two walks of which a lane runs one, each leaving its instance pointer in a
            // register of its own, and the code at the join reads the triangle's)
            let same = !pointers[a].is_empty() && pointers[a] == pointers[b];
            if shared && (same || (pointers[a].iter().any(|r| pointers[b].contains(r)) && apart(a, b))) {
                let (x, y) = (of[a], of[b]);
                of.iter_mut().filter(|g| **g == y).for_each(|g| *g = x);
            }
        }
    }
    let pair: Vec<Vec<usize>> = (0..n).map(|k| (0..n).filter(|&m| m != k && of[m] == of[k]).collect()).collect();
    // A load two unpaired sites' pointers reach is listed once, with the first of them; a load of
    // some site's body is that body's alone.
    let in_bodies: Vec<usize> = loads.iter().flat_map(|l| l.1.iter().map(|x| x.0)).collect();
    // Of several sites after whose X a load is reached, it is the one whose X is nearest before it.
    let holders: Vec<Vec<usize>> = loads.iter().map(|l| l.0.iter().map(|x| x.0).collect()).collect();
    for k in 0..loads.len() {
        loads[k].0.retain(|x| {
            if in_bodies.contains(&x.0) {
                return false;
            }
            let near = |j: usize| (found[j].exit <= x.0, if found[j].exit <= x.0 { found[j].exit } else { 0 });
            let owner = (0..holders.len()).filter(|&j| holders[j].contains(&x.0)).max_by_key(|&j| (near(j), std::cmp::Reverse(j)));
            owner == Some(k)
        });
    }
    // A group with a walk that has no body: its query at E writes the committed fields, and the
    // loads after them all are listed with the group's first site (the others list none).
    for k in 0..n {
        let first = pair[k].iter().copied().chain([k]).min().unwrap_or(k);
        let without_body = pair[k].iter().copied().chain([k]).any(|m| !bodies[m]);
        // (likewise where they read the matrix or the corners: the table lists those with the first)
        let extended = loads[k].0.iter().any(|x| matches!(x.1, Some(super::Field::ObjectToWorld(_) | super::Field::TriangleVertex(_))));
        if first != k && (without_body || extended) && !pair[k].is_empty() {
            let moved = std::mem::take(&mut loads[k].0);
            loads[first].0.extend(moved);
            loads[first].0.sort_by_key(|x| x.0);
        }
    }
    pair
}

/// Stage 3, first part: the VGPRs the walk of site `k` writes whose value something outside the
/// walk reads (the candidates for the table's outputs), and the dword loads outside the walks
/// whose address is worked out from such a value (the candidates for its field loads).
fn after(p: &Program, found: &[Found], k: usize) -> (Vec<u8>, Vec<usize>) {
    let w = &found[k].walk;
    let inside = |b: usize| found.iter().any(|f| f.walk[b]);
    let mut made: HashSet<super::Value> = HashSet::new();
    for b in (0..p.blocks.len()).filter(|&b| w[b]) {
        made.extend(p.blocks[b].phis.iter().map(|ph| ph.value));
        made.extend(p.blocks[b].insts.iter().flat_map(|i| i.writes.iter().map(|w| w.1)));
    }
    let mut regs: Vec<u8> = Vec::new();
    for b in (0..p.blocks.len()).filter(|&b| !w[b]) {
        for ph in &p.blocks[b].phis {
            if let Reg::V(v) = ph.reg
                && ph.args.iter().any(|a| made.contains(a))
            {
                regs.push(v);
            }
        }
        for inst in &p.blocks[b].insts {
            for (r, v) in &inst.reads {
                if let Reg::V(n) = r
                    && made.contains(v)
                {
                    regs.push(*n);
                }
            }
        }
    }
    regs.sort_unstable();
    regs.dedup();
    // What is worked out from the walk's values outside the walks, and the loads through it.
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut from = made;
    while order.iter().filter(|&&b| !inside(b)).fold(false, |c, &b| follow(&p.blocks[b], &mut from) | c) {}
    let mut loads: Vec<usize> = Vec::new();
    for &b in order.iter().filter(|&&b| !inside(b)) {
        for inst in &p.blocks[b].insts {
            if inst.name() == "global_load_dword" && inst.reads.iter().any(|(_, v)| from.contains(v)) {
                loads.push(inst.machine.offset);
            }
        }
    }
    loads.sort_unstable();
    loads.dedup();
    (regs, loads)
}

// The lines of `LARP_SITES_DERIVE=1` for program `hash`: nothing for a program without a node
// test.
thread_local! {
    /// The loops after the walks that [`report_once`] lists as taken pass by pass (`Entry::unrolled`).
    static UNROLLED: std::cell::Cell<&'static [usize]> = const { std::cell::Cell::new(&[]) };
}

/// [`report_once`]; and where the entry as found is not accepted, once more with every loop
/// outside the walks whose pass count the program fixes ([`super::loop_passes`] takes it) listed
/// to be taken pass by pass: the checks then follow each pass's values apart, which is the same
/// program (the checker's own proof, no assertion).
pub(super) fn report(hash: u64, native: &crate::NativeProgram, p: &Program) -> Vec<String> {
    let lines = report_all(hash, native, p);
    // The entry, where the checker accepts it, to a file of the folder `LARP_SITES_WRITE` names
    // ([`super::local`]): with what it asserts said in the file.
    // (a program the table lists has its entry there: written only where `LARP_SITES_WRITE_LISTED=1`)
    let wanted = !super::LISTED.iter().any(|e| e.hash == hash) || std::env::var("LARP_SITES_WRITE_LISTED").is_ok_and(|v| v.trim() == "1");
    if wanted && lines.iter().any(|l| l.starts_with("check: the entry as found: ACCEPTED")) {
        let text: Vec<&str> = lines.iter().filter_map(|l| l.strip_prefix("entry: ")).collect();
        let notes: Vec<String> = lines.iter().filter(|l| l.starts_with("asserted, not shown") || l.starts_with("unrolled: ")).cloned().collect();
        super::local::write(hash, &text.join("\n"), &notes);
    } else if wanted && lines.iter().any(|l| l.starts_with("check: ")) {
        let why: Vec<String> = lines.iter().filter(|l| l.starts_with("check: ") || l.contains("node tests without a walk") || l.contains("not read")).cloned().collect();
        super::local::refused(hash, &why);
    }
    lines
}

fn report_all(hash: u64, native: &crate::NativeProgram, p: &Program) -> Vec<String> {
    UNROLLED.with(|u| u.set(&[]));
    let first = report_once(hash, native, p);
    if first.iter().any(|l| l.starts_with("check: the entry as found: ACCEPTED")) || !first.iter().any(|l| l.starts_with("check: ")) {
        return first;
    }
    let (found, _) = find(p);
    let heads: Vec<usize> = p
        .blocks
        .iter()
        .enumerate()
        .filter(|(b, _)| !found.iter().any(|f| f.walk[*b]))
        .map(|(_, block)| block.offset)
        .filter(|&o| super::loop_passes(p, o).is_ok())
        .collect();
    if heads.is_empty() {
        return first;
    }
    let accepted = |lines: &[String]| lines.iter().any(|l| l.starts_with("check: the entry as found: ACCEPTED"));
    let with = |heads: &[usize]| {
        UNROLLED.with(|u| u.set(Box::leak(heads.to_vec().into_boxed_slice())));
        let lines = report_once(hash, native, p);
        UNROLLED.with(|u| u.set(&[]));
        lines
    };
    let mut heads = heads;
    let mut second = with(&heads);
    // (no more of them than the entry needs: each left out in turn, and kept out where the entry
    // is accepted without it)
    if accepted(&second) {
        let mut k = 0;
        while heads.len() > 1 && k < heads.len() {
            let mut fewer = heads.clone();
            fewer.remove(k);
            let lines = with(&fewer);
            if accepted(&lines) {
                heads = fewer;
                second = lines;
            } else {
                k += 1;
            }
        }
    }
    if accepted(&second) {
        second.push(format!("unrolled: {heads:x?} (loops after the walks whose pass count the program fixes, taken pass by pass)"));
        second
    } else {
        first
    }
}

fn report_once(hash: u64, native: &crate::NativeProgram, p: &Program) -> Vec<String> {
    let (found, lost) = find(p);
    if found.is_empty() && lost.is_empty() {
        return Vec::new();
    }
    let listed = table().iter().find(|e| e.hash == hash);
    let mut lines = Vec::new();
    // The sites as found so far, for the checker's lanes: which registers must be outputs, which
    // candidates. Asked again with what the answer listed, until it stays (a register listed as an
    // output is written where the query ends, a candidate where the body is entered, which ends
    // reads the first answer still saw).
    let mut commits: Vec<Committed> = found.iter().map(|f| committed(p, f)).collect();
    let classes: Vec<(Vec<(u8, super::Meaning)>, Vec<(u8, super::Meaning)>)> = commits.iter().map(|c| (c.outputs.clone(), c.candidates.clone())).collect();
    // Asked with nothing listed but the candidate triangle pointer (which a commit needs): each
    // answer names what is read and not yet listed.
    for c in &mut commits {
        c.outputs.clear();
        c.candidates.retain(|x| x.1 == super::Meaning::Hit);
    }
    let mut asked: Result<(), String> = Ok(());
    // Registers taken as not read after X though the lanes cannot show it (`Entry::unread`): a
    // body's candidate register (its t, a barycentric, its kind) that the answer also names as
    // read after X. The table's entries give a reason for each in words; here it is an
    // assertion, said in a line of its own, for a reader to check.
    let mut unread: Vec<u8> = Vec::new();
    // First-lane reads in a body taken as each lane's own (`Entry::own_lanes`): where the final
    // check refuses a wave64 body for one, it is listed and the check made again. The check
    // then proves the read's uses stay with the lane; that the lanes share the value on the
    // console is the assertion (said in a line of its own).
    let mut own_lanes: Vec<usize> = Vec::new();
    // The registers the commit gives no meaning are taken as outputs only once the meant ones and
    // every site's candidates have settled: until a later site lists a register as its candidate
    // (written where its body is entered), an earlier walk's write of it still reaches that body.
    let mut any = false;
    // The committed hit's kind where the body reads it (below).
    let mut kinds: Vec<Vec<u8>> = vec![Vec::new(); found.len()];
    for _ in 0..10 {
        let provisional: Vec<super::Site> = found
            .iter()
            .zip(&commits)
            .map(|(f, cm)| {
                let q = query(p, f);
                super::Site {
                    entry: f.entry,
                    exit: f.exit,
                    test: f.test,
                    bottom: f.bottom,
                    ray: rays(p, f),
                    lane_flags: q.lane_flags,
                    view: f.view.map_or(0, |o| heap_view(p, o)),
                    roots: Box::leak(f.roots.clone().into_boxed_slice()),
                    flags: q.flags.unwrap_or(0),
                    mask: q.mask.unwrap_or(0xff),
                    tmin: super::Tmin::Const(0.0),
                    outputs: Box::leak(cm.outputs.clone().into_boxed_slice()),
                    loads: &[],
                    body: cm.body.map(|(c, j, decision)| super::Body { c, j, decision, commit: if cm.ne { super::Commit::Ne(0xfe) } else { super::Commit::Eq(u32::MAX) }, candidates: Box::leak(cm.candidates.clone().into_boxed_slice()), loads: &[], scalars: Box::leak(cm.scalars.clone().into_boxed_slice()) }),
                    group: &[],
                }
            })
            .collect();
        // The body's loads as they read so far (the checks of a body's first-lane reads need
        // them listed).
        let mut provisional = provisional;
        let read = field_loads(p, &found, &provisional);
        for (site, loads) in provisional.iter_mut().zip(&read) {
            if let Some(body) = &mut site.body {
                body.loads = Box::leak(loads.1.iter().filter_map(|l| l.1.map(|f| (l.0, f))).collect::<Vec<_>>().into_boxed_slice());
            }
        }
        let entry: &'static super::Entry = Box::leak(Box::new(super::Entry { hash, unread: Box::leak(unread.clone().into_boxed_slice()), own_lanes: &[], unrolled: UNROLLED.with(std::cell::Cell::get), sites: Box::leak(provisional.into_boxed_slice()) }));
        super::FOUND.with(|f| f.set(Some(entry)));
        // (as the checks are made: on the program with the entry's listed loops taken pass by pass)
        let taken = super::unrolled(entry, p).ok().flatten();
        let sets = match super::live_sets(entry, native, taken.as_ref().unwrap_or(p)) {
            Ok(sets) => sets,
            Err(why) => {
                asked = Err(why);
                break;
            }
        };
        let v = |r: &Reg| match r {
            Reg::V(n) => Some(*n),
            _ => None,
        };
        let mut changed = false;
        for (k, (out, into)) in sets.iter().enumerate() {
            let cm = &mut commits[k];
            let (out_classes, cand_classes) = &classes[k];
            // What is already listed stays listed (it is written at the query's end, so the answer
            // no longer names it); what the answer adds is added.
            // The outputs are what the answer names (a listed output still read is still named):
            // first only the registers the commit gives a meaning, then every one.
            let mut next_out: Vec<(u8, super::Meaning)> = Vec::new();
            for r in out.iter().filter_map(v) {
                let class = out_classes.iter().find(|o| o.0 == r).map(|o| o.1);
                if class.is_some() || any {
                    next_out.push((r, class.unwrap_or(super::Meaning::Zero)));
                }
            }
            for &r in &kinds[k] {
                next_out.retain(|o| o.0 != r);
                next_out.push((r, super::Meaning::HitKind));
            }
            next_out.sort_by_key(|o| o.0);
            let mut old_out = cm.outputs.clone();
            old_out.retain(|o| o.1 != super::Meaning::Hit || next_out.iter().any(|n| n.0 == o.0));
            old_out.sort_by_key(|o| o.0);
            if old_out != next_out {
                cm.outputs = next_out;
                changed = true;
            }
            // The hit's register is an output whatever reads it (a site has exactly one).
            if let Some(hit) = out_classes.iter().find(|o| o.1 == super::Meaning::Hit)
                && !cm.outputs.iter().any(|o| o.0 == hit.0)
            {
                cm.outputs.push(*hit);
                changed = true;
            }

            let has_instance = cand_classes.iter().any(|c| c.1 == super::Meaning::Instance);
            if cm.body.is_some() {
                for r in into.iter().filter_map(v) {
                    // A register both read after X and in the body is the output.
                    if cm.candidates.iter().any(|c| c.0 == r) || cm.outputs.iter().any(|o| o.0 == r) {
                        continue;
                    }
                    // A register the walk writes only past J, by a move, and compares with 0xfe:
                    // the committed hit's kind, which the body reads as it stands (an output, not
                    // something the body is given).
                    let committed_kind = cm.body.is_some_and(|(_, j, _)| {
                        let name = format!("v{r}");
                        let (mut past, mut before, mut compared) = (false, false, false);
                        for b in (0..p.blocks.len()).filter(|&b| found[k].walk[b]) {
                            for inst in &p.blocks[b].insts {
                                let t = inst.machine.text(p.wave64);
                                if inst.write(Reg::V(r)).is_some() {
                                    if inst.machine.offset >= j && t.starts_with("v_mov_b32 ") {
                                        past = true;
                                    } else {
                                        before = true;
                                    }
                                }
                                compared |= t.starts_with("v_cmp") && t.contains("lit(0x000000fe)") && t.split(", ").any(|x| x.trim() == name);
                            }
                        }
                        past && !before && compared
                    });
                    if committed_kind {
                        kinds[k].push(r);
                        // (the candidate's kind then is no register the body is given: it is
                        // listed again below if the body reads it)
                        cm.candidates.retain(|c| c.1 != super::Meaning::HitKind);
                        cm.outputs.push((r, super::Meaning::HitKind));
                        changed = true;
                        continue;
                    }
                    // (with the committed kind an output, the code past J that selects between it and
                    // the candidate's is the query's own: the candidate's kind is not given)
                    if !kinds[k].is_empty() && cand_classes.iter().any(|o| o.0 == r && o.1 == super::Meaning::HitKind) {
                        continue;
                    }
                    let m = cand_classes.iter().find(|o| o.0 == r).map_or(if cm.shifted.contains(&r) && !has_instance { super::Meaning::Instance } else { super::Meaning::Zero }, |o| o.1);
                    cm.candidates.push((r, m));
                    changed = true;
                }
                // The scalars the answer names (the 32-bit form): a part of the candidate
                // instance's node address where the body reads it only in scalar arithmetic
                // (`Meaning::Offset`), else read as 0 (`Meaning::Zero`: the instance's flags).
                if let Some((c, j, _)) = cm.body {
                    let w = &found[k].walk;
                    for n in into.iter().filter_map(|r| match r {
                        Reg::S(n) if *n < crate::ir::VCC => Some(*n),
                        _ => None,
                    }) {
                        if cm.scalars.iter().any(|x| x.0 == n) {
                            continue;
                        }
                        let arithmetic = (0..p.blocks.len())
                            .filter(|&b| w[b])
                            .flat_map(|b| p.blocks[b].insts.iter())
                            .filter(|i| i.machine.offset >= c && i.machine.offset <= j && i.read(Reg::S(n)).is_some())
                            .all(|i| {
                                let name = i.name();
                                !name.contains("xor") && !name.starts_with("s_bitcmp")
                            });
                        // (the candidate's instance, kept in a scalar the body only asks whether it
                        // is one: compared in scalars)
                        let compared = (0..p.blocks.len())
                            .filter(|&b| w[b])
                            .flat_map(|b| p.blocks[b].insts.iter())
                            .any(|i| i.machine.offset >= c && i.machine.offset <= j && i.read(Reg::S(n)).is_some() && i.name().starts_with("s_cmp"));
                        let has_instance = cm.scalars.iter().any(|x| x.1 == super::Meaning::Instance);
                        cm.scalars.push((n, if compared && !has_instance { super::Meaning::Instance } else if arithmetic { super::Meaning::Offset } else { super::Meaning::Zero }));
                        cm.scalars.sort_by_key(|x| (x.1 == super::Meaning::Instance, x.0));
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            if any {
                break;
            }
            any = true;
        }
    }
    if let Err(why) = &asked {
        lines.push(format!("lanes: not asked: {why}"));
    }

    // The field loads, with the outputs and candidates as they now stand.
    let settled: Vec<super::Site> = found
        .iter()
        .zip(&commits)
        .map(|(f, cm)| super::Site {
            entry: f.entry,
            exit: f.exit,
            test: f.test,
            bottom: f.bottom,
            ray: rays(p, f),
                    lane_flags: None,
            view: f.view.map_or(0, |o| heap_view(p, o)),
            roots: &[],
            flags: 0,
            mask: 0xff,
            tmin: super::Tmin::Const(0.0),
            outputs: Box::leak(cm.outputs.clone().into_boxed_slice()),
            loads: &[],
            body: cm.body.map(|(c, j, decision)| super::Body { c, j, decision, commit: if cm.ne { super::Commit::Ne(0xfe) } else { super::Commit::Eq(u32::MAX) }, candidates: Box::leak(cm.candidates.clone().into_boxed_slice()), loads: &[], scalars: Box::leak(cm.scalars.clone().into_boxed_slice()) }),
            group: &[],
        })
        .collect();
    let mut field_loads = if asked.is_ok() { field_loads(p, &found, &settled) } else { Vec::new() };
    let pointers: Vec<Vec<u8>> = settled
        .iter()
        .map(|s| {
            let mut v: Vec<u8> = s.outputs.iter().filter(|o| matches!(o.1, super::Meaning::Hit | super::Meaning::Instance)).map(|o| o.0).collect();
            v.sort_unstable();
            v
        })
        .collect();
    let paired = if field_loads.is_empty() { Vec::new() } else { {
        let all = vec![true; p.blocks.len()];
        let at = |o: usize| p.blocks.iter().position(|b| b.offset == o);
        let apart = |a: usize, b: usize| {
            let one = |x: usize, y: usize| match (at(found[x].exit), at(found[y].entry)) {
                (Some(from), Some(to)) => reach(p, from, &all, false)[to],
                _ => true,
            };
            !one(a, b) && !one(b, a)
        };
        pairs(&mut field_loads, &found, &pointers, &commits.iter().map(|c| c.body.is_some()).collect::<Vec<_>>(), &apart)
    } };
    let mut field_loads_same = 0usize;
    // The whole entry as found, given to the checker that judges the table's entries: accepted, the
    // program's walks could be made host queries from the code alone.
    if asked.is_ok() && !found.is_empty() {
        // Loads the checker's own derivation finds and the finder's did not (it names one at a time,
        // "an unlisted access"): each given to the first site with a body whose pointers it accepts.
        let mut extra: Vec<(usize, usize, super::Field)> = Vec::new();
        let bodied: Vec<usize> = (0..found.len()).filter(|&k| commits[k].body.is_some()).collect();
        let mut verdict = String::new();
        for _ in 0..24 {
            let all_loads: Vec<usize> = field_loads.iter().flat_map(|l| l.0.iter().chain(&l.1).map(|x| x.0)).chain(extra.iter().map(|x| x.1)).collect();
            let mut missing: Vec<String> = Vec::new();
            let all_outputs = std::env::var("LARP_SITES_DERIVE_ALL_OUTPUTS").is_ok_and(|v| v.trim() == "1");
            let sites: Vec<super::Site> = found
                .iter()
                .zip(&commits)
                .enumerate()
                .map(|(k, (f, cm))| {
                    let q = query(p, f);
                    if q.flags.is_none() || q.mask.is_none() || q.tmin.is_none() {
                        missing.push(format!("site {k}: flags, mask or t min not read"));
                    }
                    let (mut after_x, in_body) = field_loads.get(k).cloned().unwrap_or_default();
                    after_x.extend(extra.iter().filter(|x| x.0 == k).map(|x| (x.1, Some(x.2))));
                    after_x.sort_by_key(|x| x.0);
                    if after_x.iter().chain(&in_body).any(|l| l.1.is_none()) {
                        missing.push(format!("site {k}: a field load whose field is not read"));
                    }
                    let fields = |l: &[(usize, Option<super::Field>)]| -> &'static [(usize, super::Field)] { Box::leak(l.iter().filter_map(|x| x.1.map(|f| (x.0, f))).collect::<Vec<_>>().into_boxed_slice()) };
                    // A load that is a field of some site's hit is no root. Of the rest, the site's view is
                    // that of the root nearest before E, and its roots are that view's.
                    // (nor is one that lies among a site's field loads after its X)
                    // (but a load of a header's +48 is a root wherever it lies)
                    let header = |o: usize| super::unique_inst(p, o).is_some_and(|(b, i)| address_offset(p, b, i).0 == Some(48));
                    let amid = |o: usize| !header(o) && field_loads.iter().any(|l| l.0.len() > 1 && l.0.iter().map(|x| x.0).min() < Some(o) && Some(o) < l.0.iter().map(|x| x.0).max());
                    let rest: Vec<(usize, usize)> = f.root_views.iter().copied().filter(|r| !all_loads.contains(&r.1) && !amid(r.1)).collect();
                    let nearest = rest.iter().filter(|r| r.1 < f.entry).max_by_key(|r| r.1).or_else(|| rest.iter().min_by_key(|r| r.1)).copied();
                    let view_now = nearest.map(|r| r.0).or(f.view);
                    let mut roots: Vec<usize> = rest.iter().filter(|r| Some(r.0) == view_now).map(|r| r.1).collect();
                    roots.sort_unstable();
                    roots.dedup();
                    // A root two sites reach is the root of the site it lies nearest before (each
                    // walk loads its own just before it); with another of its own, a site leaves it.
                    let nearest_of = |g: &Found| {
                        let rest: Vec<(usize, usize)> = g.root_views.iter().copied().filter(|r| !all_loads.contains(&r.1) && !amid(r.1)).collect();
                        rest.iter().filter(|r| r.1 < g.entry).max_by_key(|r| r.1).or_else(|| rest.iter().min_by_key(|r| r.1)).map(|r| r.1)
                    };
                    if roots.len() > 1 {
                        let mine = nearest_of(f);
                        roots.retain(|r| Some(*r) == mine || !found.iter().any(|g| !std::ptr::eq(g, f) && nearest_of(g) == Some(*r)));
                    }
                    super::Site {
                        entry: f.entry,
                        exit: f.exit,
                        test: f.test,
                        bottom: f.bottom,
                        ray: rays(p, f),
                    lane_flags: q.lane_flags,
                        view: view_now.map_or(0, |o| heap_view(p, o)),
                        roots: Box::leak(roots.into_boxed_slice()),
                        flags: q.flags.unwrap_or(0),
                        mask: q.mask.unwrap_or(0xff),
                        tmin: match q.tmin {
                            Some(Some((reg, test))) => super::Tmin::Reg { reg, test },
                            _ => super::Tmin::Const(0.0),
                        },
                        outputs: Box::leak(
                            cm.outputs
                                .iter()
                                .copied()
                                // (a walk without a body: a register it writes lane by lane is its
                                // wave stack, `Meaning::Stack`)
                                .map(|o| if o.1 == super::Meaning::Zero && cm.body.is_none() && stack(p, f, o.0) { (o.0, super::Meaning::Stack) } else { o })
                                // (and the registers the commit writes with a meaning though no lane
                                // reads them after X, as the table lists them: experiment)
                                .chain(if all_outputs { classes[k].0.iter().copied().filter(|o| !cm.outputs.iter().any(|x| x.0 == o.0)).collect::<Vec<_>>() } else { Vec::new() })
                                .filter(|o| !unread.contains(&o.0))
                                .collect::<Vec<_>>()
                                .into_boxed_slice(),
                        ),
                        loads: fields(&after_x),
                        body: cm.body.map(|(c, j, decision)| super::Body {
                            c,
                            j,
                            decision,
                            commit: if cm.ne { super::Commit::Ne(0xfe) } else { super::Commit::Eq(u32::MAX) },
                            candidates: Box::leak(cm.candidates.clone().into_boxed_slice()),
                            loads: fields(&in_body),
                            scalars: Box::leak(cm.scalars.clone().into_boxed_slice()),
                        }),
                        group: Box::leak(paired.get(k).cloned().unwrap_or_default().into_boxed_slice()),
                    }
                })
                .collect();
            let entry: &'static super::Entry = Box::leak(Box::new(super::Entry { hash, unread: Box::leak(unread.clone().into_boxed_slice()), own_lanes: Box::leak(own_lanes.clone().into_boxed_slice()), unrolled: UNROLLED.with(std::cell::Cell::get), sites: Box::leak(sites.into_boxed_slice()) }));
            super::FOUND.with(|f| f.set(Some(entry)));
            if !missing.is_empty() {
                verdict = format!("NOT GIVEN: {}", missing.join("; "));
                break;
            }
            let taken = match super::unrolled(entry, p) {
                Ok(t) => t,
                Err(why) => {
                    verdict = format!("REFUSED: {why}");
                    break;
                }
            };
            match super::check_all(entry, native, taken.as_ref().unwrap_or(p)) {
                Ok(plan) => {
                    // Accepted is not the same as right: the checks do not prove the flags, the
                    // mask or a field's kind. Where the program is in the table, whether the
                    // entry as found is the listed one, field for field.
                    if let Some(l) = listed {
                        let differ: Vec<usize> = (0..entry.sites.len().max(l.sites.len()))
                            .filter(|&k| (k < entry.sites.len()).then(|| same(entry.sites, k, p, false)) != (k < l.sites.len()).then(|| same(l.sites, k, p, false)))
                            .collect();
                        let rest = (entry.unread, entry.own_lanes, entry.unrolled) == (l.unread, l.own_lanes, l.unrolled);
                        lines.push(if differ.is_empty() && rest {
                            "equal: the entry as found is the listed one".to_string()
                        } else if alike(entry, l, p) {
                            "equal: ALIKE: the listed entry but for registers no lane reads (outputs the table lists besides, Zero or unread ones, a scalar read as 0 either way)".to_string()
                        } else {
                            format!("equal: NO, sites that differ {differ:?}{}", if rest { "" } else { "; unread, own lanes or unrolled differ" })
                        });
                        // (the first site that differs, both ways, word by word)
                        // (the first site that is not alike either, if there is one)
                        let first = differ.iter().copied().find(|&k| k < entry.sites.len() && k < l.sites.len() && !alike_site(entry, l, k, p)).or(differ.first().copied());
                        if let Some(k) = first
                            && k < entry.sites.len()
                            && k < l.sites.len()
                        {
                            // (word by word without the registers' lists where those differ only in
                            // them; then the lists themselves)
                            let (lx, ly) = (same(entry.sites, k, p, true), same(l.sites, k, p, true));
                            if lx == ly {
                                let (fs, ls) = (&entry.sites[k], &l.sites[k]);
                                lines.push(format!(
                                    "unequal {k}: registers: found outputs {:?} candidates {:?} scalars {:?} | listed outputs {:?} candidates {:?} scalars {:?}",
                                    fs.outputs, fs.body.as_ref().map(|b| b.candidates), fs.body.as_ref().map(|b| b.scalars), ls.outputs, ls.body.as_ref().map(|b| b.candidates), ls.body.as_ref().map(|b| b.scalars)
                                ));
                            }
                            let (x, y) = if lx == ly { (String::new(), String::new()) } else { (lx, ly) };
                            let (xs, ys): (Vec<&str>, Vec<&str>) = (x.split(' ').collect(), y.split(' ').collect());
                            let at = xs.iter().zip(&ys).position(|(a, b)| a != b).unwrap_or(xs.len().min(ys.len()));
                            lines.push(format!("unequal {k}: from word {at}: found {} | listed {}", xs[at..].iter().take(14).copied().collect::<Vec<_>>().join(" "), ys[at..].iter().take(14).copied().collect::<Vec<_>>().join(" ")));
                        }
                    }
                    lines.extend(rust(entry).lines().map(|l| format!("entry: {l}")));
                    verdict = format!("ACCEPTED, {} sites{}", plan.len(), if extra.is_empty() { String::new() } else { format!(" (loads the checker named: {extra:x?})") });
                    break;
                }
                Err(why) => {
                    let named = |mark: &str| why.split_once(mark).and_then(|x| x.1.strip_prefix("0x")).and_then(|x| usize::from_str_radix(x.split(|c: char| !c.is_ascii_hexdigit()).next().unwrap_or(""), 16).ok());
                    if why.contains("an unlisted access at") && why.contains("(global_load_dword)")
                        && let Some(o) = named("an unlisted access at ")
                        && !extra.iter().any(|x| x.1 == o)
                        && let Some(&first) = bodied.first()
                        && let Some((b, i)) = super::unique_inst(p, o)
                    {
                        // Its field from the constant alone (which base it is made from is not followed
                        // here): none, the instance's index.
                        let field = field_of(address_offset(p, b, i).0, false).unwrap_or(super::Field::InstanceIndex);
                        extra.push((first, o, field));
                        continue;
                    }
                    if let Some(last) = extra.last_mut()
                        && named("the load at ") == Some(last.1)
                        && why.contains("does not take its address")
                        && let Some(next) = bodied.iter().copied().find(|&k| k > last.0)
                    {
                        last.0 = next;
                        continue;
                    }
                    // A candidate register the lanes also name as read after X: listed as both
                    // it is refused. Taken as not read after X (`Entry::unread`), which is an
                    // assertion (said in a line of its own).
                    if let Some(r) = why.split_once("meanings: v").and_then(|x| x.1.split_once(" is both an output and a candidate register")).and_then(|x| x.0.parse::<u8>().ok())
                        && !unread.contains(&r)
                    {
                        unread.push(r);
                        unread.sort_unstable();
                        continue;
                    }
                    if let Some(o) = why
                        .split_once("the first lane's read at 0x")
                        .filter(|x| x.1.contains("nor listed as the lane's own"))
                        .and_then(|x| usize::from_str_radix(x.1.split(|c: char| !c.is_ascii_hexdigit()).next().unwrap_or(""), 16).ok())
                        && !own_lanes.contains(&o)
                        && own_lanes.len() < 16
                    {
                        own_lanes.push(o);
                        own_lanes.sort_unstable();
                        continue;
                    }
                    verdict = format!("REFUSED: {why}");
                    break;
                }
            }
        }
        lines.push(format!("check: the entry as found: {verdict}"));
        if !unread.is_empty() {
            lines.push(format!("asserted, not shown: v{unread:?} taken as not read after X (candidate registers the lanes name there)"));
        }
        if !own_lanes.is_empty() {
            lines.push(format!("asserted, not shown: the first-lane reads at {own_lanes:x?} taken as each lane's own (a wave64 body)"));
        }
    } else if let Err(why) = &asked {
        lines.push(format!("check: the entry as found: NOT GIVEN: {why}"));
    }
    let mut same = 0;
    let mut queries_same = 0;
    let (mut outputs_same, mut loads_same, mut bodies_same, mut candidates_same) = (0usize, 0usize, 0usize, 0usize);
    for (k, f) in found.iter().enumerate() {
        let against = match listed {
            None => String::new(),
            Some(entry) => match entry.sites.iter().find(|s| s.entry == f.entry) {
                None => " NOT LISTED".into(),
                Some(s) => {
                    let mut differs = Vec::new();
                    if s.exit != f.exit {
                        differs.push(format!("exit {:#x}", s.exit));
                    }
                    if s.test != f.test || s.bottom != f.bottom {
                        differs.push(format!("test {:#x} bottom {:x?}", s.test, s.bottom));
                    }
                    if s.ray != rays(p, f) {
                        differs.push(format!("ray {:?}", s.ray));
                    }
                    if f.view.map(|o| heap_view(p, o)) != Some(s.view) {
                        differs.push(format!("view {:#x}", s.view));
                    }
                    if f.roots != s.roots {
                        differs.push(format!("roots {:x?}", s.roots));
                    }
                    if differs.is_empty() {
                        same += 1;
                        " as listed".into()
                    } else {
                        format!(" DIFFERS, listed: {}", differs.join(", "))
                    }
                }
            },
        };
        let q = query(p, f);
        let said = match listed.and_then(|e| e.sites.iter().find(|s| s.entry == f.entry)) {
            None => String::new(),
            Some(s) => {
                let tmin_same = match (q.tmin, s.tmin) {
                    (Some(None), super::Tmin::Const(c)) => c == 0.0,
                    (Some(Some((reg, test))), super::Tmin::Reg { reg: r, test: t }) => reg == r && test == t,
                    _ => false,
                };
                if q.flags == Some(s.flags) && q.lane_flags == s.lane_flags && q.mask == Some(s.mask) && tmin_same {
                    queries_same += 1;
                    " as listed".to_string()
                } else {
                    format!(" DIFFERS, listed: flags {:#x} mask {:#x} tmin {:?}; {}", s.flags, s.mask, s.tmin, q.seen)
                }
            }
        };
        let (regs, loads) = after(p, &found, k);
        let said_after = match listed.and_then(|e| e.sites.iter().find(|s| s.entry == f.entry)) {
            None => String::new(),
            Some(s) => {
                let mut want: Vec<u8> = s.outputs.iter().map(|o| o.0).collect();
                want.sort_unstable();
                let mut want_loads: Vec<usize> = s.loads.iter().map(|l| l.0).collect();
                want_loads.sort_unstable();
                let (a, b) = (want == regs, want_loads == loads);
                loads_same += usize::from(b);
                format!(
                    "{}{}",
                    if a { " outputs as listed".to_string() } else { format!(" OUTPUTS DIFFER, listed {want:?}") },
                    if b { " loads as listed".to_string() } else { format!(" LOADS DIFFER, listed {want_loads:x?} pair {:?}", s.group.first().copied()) }
                )
            }
        };
        let _ = (regs, said_after);
        let cm = &commits[k];
        let said_commit = match listed.and_then(|e| e.sites.iter().find(|s| s.entry == f.entry)) {
            None => String::new(),
            Some(s) => {
                let key = |l: &[(u8, super::Meaning)]| -> Vec<String> {
                    let mut v: Vec<String> = l.iter().map(|o| format!("{} {:?}", o.0, o.1)).collect();
                    v.sort();
                    v
                };
                let body_same = match (&s.body, cm.body) {
                    (None, None) => true,
                    (Some(b), Some((c, j, d))) => b.c == c && b.j == j && b.decision == d && b.commit == if cm.ne { super::Commit::Ne(0xfe) } else { super::Commit::Eq(u32::MAX) },
                    _ => false,
                };
                let out_same = key(s.outputs) == key(&cm.outputs);
                let cand_same = s.body.as_ref().is_none_or(|b| key(b.candidates) == key(&cm.candidates));
                bodies_same += usize::from(body_same);
                outputs_same += usize::from(out_same);
                candidates_same += usize::from(cand_same);
                if body_same && out_same && cand_same {
                    " as listed".to_string()
                } else {
                    format!(
                        " DIFFERS{}{}{}; {}",
                        if body_same { String::new() } else { format!(", listed body {:x?}", s.body.as_ref().map(|b| (b.c, b.j, b.decision, b.commit))) },
                        if out_same { String::new() } else { format!(", listed outputs {:?}", s.outputs) },
                        if cand_same { String::new() } else { format!(", listed candidates {:?}", s.body.as_ref().map(|b| b.candidates)) },
                        cm.seen
                    )
                }
            }
        };
        if let Some((after_x, in_body)) = field_loads.get(k) {
            let show = |l: &[(usize, Option<super::Field>)]| l.iter().map(|(o, f)| format!("{o:#x} {}", f.map_or_else(|| "?".to_string(), |f| format!("{f:?}")))).collect::<Vec<_>>().join(", ");
            let said = match listed.and_then(|e| e.sites.iter().find(|s| s.entry == f.entry)) {
                None => String::new(),
                Some(s) => {
                    let want = |l: &[(usize, super::Field)]| { let mut v: Vec<(usize, Option<super::Field>)> = l.iter().map(|x| (x.0, Some(x.1))).collect(); v.sort_by_key(|x| x.0); v };
                    let a = want(s.loads) == *after_x && paired.get(k).map(Vec::as_slice).unwrap_or(&[]) == s.group;
                    let b = s.body.as_ref().is_none_or(|body| want(body.loads) == *in_body);
                    if a && b {
                        field_loads_same += 1;
                        " as listed".to_string()
                    } else {
                        format!(
                            " DIFFERS{}{} pair {:?}",
                            if a { String::new() } else { format!(", listed after X [{}]", s.loads.iter().map(|(o, f)| format!("{o:#x} {f:?}")).collect::<Vec<_>>().join(", ")) },
                            if b { String::new() } else { format!(", listed in the body [{}]", s.body.as_ref().map_or_else(String::new, |x| x.loads.iter().map(|(o, f)| format!("{o:#x} {f:?}")).collect::<Vec<_>>().join(", "))) },
                            s.group.first().copied()
                        )
                    }
                }
            };
            lines.push(format!("fields {k}: E {:#x} pair {:?} after X [{}] in the body [{}]{said}", f.entry, paired.get(k), show(after_x), show(in_body)));
        }
        lines.push(format!("commit {k}: E {:#x} body {:x?} outputs {:?} candidates {:?} loads after {loads:x?}{said_commit}", f.entry, cm.body, cm.outputs, cm.candidates));
        lines.push(format!("query {k}: E {:#x} flags {:x?} mask {:x?} tmin {:x?}{said}", f.entry, q.flags, q.mask, q.tmin));
        if q.flags.is_none() || q.mask.is_none() || q.tmin.is_none() {
            lines.push(format!("query {k}: not read: {}", q.seen));
        }
        lines.push(format!(
            "site {k}: E {:#x} X {:#x} test {:#x} bottom {:x?} ray {:?} view {:x?} of {:x?} roots {:x?}{against}",
            f.entry, f.exit, f.test, f.bottom, f.ray, f.view, f.views, f.roots
        ));
    }
    for o in &lost {
        lines.push(format!("node test {o:#x}: no walk found around it"));
    }
    let of = match listed {
        Some(entry) => format!("; table: {} sites, {same} found as listed, {queries_same} queries as listed, {bodies_same} bodies, {outputs_same} outputs, {candidates_same} candidates, {loads_same} loads, {field_loads_same} field loads", entry.sites.len()),
        None => "; not in the table".into(),
    };
    lines.push(format!("{} sites found, {} node tests without a walk{of}", found.len(), lost.len()));
    lines
}

/// An entry as the text of [`super::TABLE`]'s file.
pub(super) fn rust(entry: &super::Entry) -> String {
    use std::fmt::Write;
    let pairs = |l: &[(u8, super::Meaning)]| l.iter().map(|(r, m)| format!("({r}, Meaning::{m:?})")).collect::<Vec<_>>().join(", ");
    let loads = |l: &[(usize, super::Field)]| l.iter().map(|(o, f)| format!("({o:#x}, Field::{f:?})")).collect::<Vec<_>>().join(", ");
    let mut t = String::new();
    let _ = writeln!(t, "Entry {{");
    let _ = writeln!(t, "    hash: {:#x},", entry.hash);
    let _ = writeln!(t, "    unread: &{:?},", entry.unread);
    let _ = writeln!(t, "    own_lanes: &{:?},", entry.own_lanes);
    let _ = writeln!(t, "    unrolled: &{:?},", entry.unrolled);
    let _ = writeln!(t, "    sites: &[");
    for s in entry.sites {
        let _ = writeln!(t, "        Site {{");
        let _ = writeln!(t, "            entry: {:#x},", s.entry);
        let _ = writeln!(t, "            exit: {:#x},", s.exit);
        let _ = writeln!(t, "            test: {:#x},", s.test);
        let _ = writeln!(t, "            bottom: {},", s.bottom.map_or("None".into(), |b| format!("Some({b:#x})")));
        let _ = writeln!(t, "            ray: {:?},", s.ray);
        let _ = writeln!(t, "            view: {:#x},", s.view);
        let _ = writeln!(t, "            roots: &[{}],", s.roots.iter().map(|r| format!("{r:#x}")).collect::<Vec<_>>().join(", "));
        let _ = writeln!(t, "            flags: {:#x},", s.flags);
        let _ = writeln!(t, "            lane_flags: {:?},", s.lane_flags);
        let _ = writeln!(t, "            mask: {:#x},", s.mask);
        let _ = match s.tmin {
            super::Tmin::Const(c) => writeln!(t, "            tmin: Tmin::Const({c:?}),"),
            super::Tmin::Reg { reg, test } => writeln!(t, "            tmin: Tmin::Reg {{ reg: {reg}, test: {test:#x} }},"),
        };
        let _ = writeln!(t, "            outputs: &[{}],", pairs(s.outputs));
        let _ = writeln!(t, "            loads: &[{}],", loads(s.loads));
        match &s.body {
            None => {
                let _ = writeln!(t, "            body: None,");
            }
            Some(b) => {
                let _ = writeln!(t, "            body: Some(Body {{");
                let _ = writeln!(t, "                c: {:#x},", b.c);
                let _ = writeln!(t, "                j: {:#x},", b.j);
                let _ = writeln!(t, "                decision: {},", b.decision);
                let _ = match b.commit {
                    super::Commit::Eq(v) => writeln!(t, "                commit: Commit::Eq({v:#x}),"),
                    super::Commit::Ne(v) => writeln!(t, "                commit: Commit::Ne({v:#x}),"),
                };
                let _ = writeln!(t, "                candidates: &[{}],", pairs(b.candidates));
                let _ = writeln!(t, "                loads: &[{}],", loads(b.loads));
                let _ = writeln!(t, "                scalars: &[{}],", b.scalars.iter().map(|(r, m)| format!("({r}, Meaning::{m:?})")).collect::<Vec<_>>().join(", "));
                let _ = writeln!(t, "            }}),");
            }
        }
        let _ = writeln!(t, "            group: &{:?},", s.group);
        let _ = writeln!(t, "        }},");
    }
    let _ = writeln!(t, "    ],");
    let _ = writeln!(t, "}},");
    t
}

/// Site `k` of `sites` as text with its lists in one order, to compare two entries: C as the
/// start of its block (the table names a body's first block by its offset or by its first
/// instruction, 4 bytes on, where the block begins with a no-op), and a group's loads after X as
/// the group's together (each is listed with one member, either will do).
fn same(sites: &[super::Site], k: usize, p: &Program, loose: bool) -> String {
    let s = &sites[k];
    // (loose: the registers' lists are compared apart, [`alike`])
    let sorted = |l: &[(u8, super::Meaning)]| {
        let mut v: Vec<String> = if loose { Vec::new() } else { l.iter().map(|x| format!("{x:?}")).collect() };
        v.sort();
        v
    };
    let loads = |l: Vec<(usize, super::Field)>| {
        let mut v: Vec<String> = l.iter().map(|x| format!("{x:?}")).collect();
        v.sort();
        v
    };
    let block_start = |o: usize| match super::unique_inst(p, o) {
        Some((b, 0)) => p.blocks[b].offset,
        _ => o,
    };
    let body = s.body.as_ref().map(|b| format!("{:x} {:x} {} {:?} {:?} {:?} {:?}", block_start(b.c), b.j, b.decision, b.commit, sorted(b.candidates), loads(b.loads.to_vec()), sorted(b.scalars)));
    let mut roots = s.roots.to_vec();
    roots.sort_unstable();
    let mut group = s.group.to_vec();
    group.sort_unstable();
    let together: Vec<(usize, super::Field)> = std::iter::once(k).chain(s.group.iter().copied()).filter_map(|m| sites.get(m)).flat_map(|m| m.loads.iter().copied()).collect();
    format!(
        "{:x} {:x} {:x} {:?} {:?} {:x} {roots:x?} {:x} {:?} {:x} {:?} {:?} {:?} {body:?} {group:?}",
        s.entry, s.exit, s.test, s.bottom, s.ray, s.view, s.flags, s.lane_flags, s.mask, s.tmin, sorted(s.outputs), loads(together)
    )
}

/// A view load's place as the table names it: with [`super::HEAP_VIEW`] where the load reads the
/// view heap at an index the program computes (`s_load_dwordx4 d, base, sN`: a register for its
/// offset), which the query then takes its structure from.
fn heap_view(p: &Program, offset: usize) -> usize {
    let picked = super::unique_inst(p, offset).is_some_and(|(b, i)| {
        let t = p.blocks[b].insts[i].machine.text(p.wave64);
        t.starts_with("s_load_dword") && t.rsplit(", ").next().is_some_and(|last| last.starts_with('s') && last[1..].chars().all(|c| c.is_ascii_digit()))
    });
    if picked { offset | super::HEAP_VIEW } else { offset }
}

/// Whether the entry as found does what the listed one does, where they are not the same text:
/// everything equal but the registers' lists, and of those
/// - the found outputs with a meaning are listed with that meaning (the table may list more: an
///   output no lane reads after X, which the finder, taking only what the lanes name, leaves out);
/// - outputs of `Zero` and the entry's `unread` registers are not compared (a register the lanes
///   name and the table says is not read: written 0 or left, nothing reads it by the table's word);
/// - the found candidates are listed with their meaning (the table may list more);
/// - the scalars are the same registers, `Instance` where listed so (`Zero` and `Offset` both read 0).
fn alike(found: &super::Entry, listed: &super::Entry, p: &Program) -> bool {
    if found.sites.len() != listed.sites.len() || found.own_lanes != listed.own_lanes || found.unrolled != listed.unrolled {
        return false;
    }
    (0..found.sites.len()).all(|k| alike_site(found, listed, k, p))
}

/// [`alike`] for site `k`.
fn alike_site(found: &super::Entry, listed: &super::Entry, k: usize, p: &Program) -> bool {
    use super::Meaning;
    let within = |a: &[(u8, Meaning)], b: &[(u8, Meaning)]| a.iter().filter(|x| x.1 != Meaning::Zero).all(|x| b.contains(x));
    {
        let (f, l) = (&found.sites[k], &listed.sites[k]);
        let bodies = match (&f.body, &l.body) {
            (None, None) => true,
            (Some(fb), Some(lb)) => {
                let regs = |s: &[(u8, Meaning)], m: bool| {
                    let mut v: Vec<u8> = s.iter().filter(|x| (x.1 == Meaning::Instance) == m).map(|x| x.0).collect();
                    v.sort_unstable();
                    v
                };
                within(fb.candidates, lb.candidates) && regs(fb.scalars, true) == regs(lb.scalars, true) && regs(fb.scalars, false) == regs(lb.scalars, false)
            }
            _ => false,
        };
        same(found.sites, k, p, true) == same(listed.sites, k, p, true) && within(f.outputs, l.outputs) && bodies
    }
}

/// A site's ray as the table names it: an element the walk copies into the test's VGPR from a
/// scalar just before the top level's node test (`v_mov_b32 vX, sN` in the test's block, the
/// write that reaches the test) is that scalar's (`RAY_SGPR | N`): the 32-bit form keeps what the
/// whole wave shares in scalars.
fn rays(p: &Program, f: &Found) -> [u16; 7] {
    // (the element's write that reaches the top level's node test, in the test's block)
    let Some((tb, ti)) = super::unique_inst(p, f.test) else { return f.ray.map(u16::from) };
    f.ray.map(|v| {
        let last = p.blocks[tb].insts[..ti].iter().rev().find(|i| i.write(Reg::V(v)).is_some()).map(|i| i.machine.text(p.wave64));
        let from = last.and_then(|t| t.strip_prefix(&format!("v_mov_b32 v{v}, s")).and_then(|n| n.split(' ').next().unwrap_or("").parse::<u8>().ok()));
        match from {
            Some(n) => super::RAY_SGPR | u16::from(n),
            None => u16::from(v),
        }
    })
}

/// Whether the walk writes `v<reg>` with `v_writelane_b32` (its wave stack: [`super::Meaning::Stack`]).
fn stack(p: &Program, f: &Found, reg: u8) -> bool {
    (0..p.blocks.len()).filter(|&b| f.walk[b]).flat_map(|b| p.blocks[b].insts.iter()).any(|i| i.name() == "v_writelane_b32" && i.write(Reg::V(reg)).is_some())
}
