// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! DXIL bitcode IR verifier (`LARP_VERIFY=1`) and pass-bisect controls
//! (`LARP_OPT_BISECT=<N>`, `LARP_OPT_BISECT_TRACE=1`) for `amer-native-v6` Gate 0.
//!
//! Verifies structural soundness of a [`Module`] without external tools:
//! - Reachable block terminators & branch targets in bounds
//! - Unique instruction definitions & PHI placement (`phis` vs `body`)
//! - Operand value & type index bounds
//! - Strict SSA dominance & intra-block def-before-use
//! - PHI predecessor completeness & edge dominance
//! - Thread-group shared memory (`addrspace(3)`) `<= 32,768` byte DXIL limit

use std::fmt;
use std::sync::OnceLock;

use super::{Module, Op, Term, Ty, TypeDef, V};

fn dominates(idom: &[usize], a: usize, b: usize) -> bool {
    Module::dominates(idom, a, b)
}

/// Hard D3D12 DXIL thread-group shared memory (`addrspace(3)`) cap for CS (32 KiB).
pub(crate) const MAX_TGSM_BYTES_CS: u64 = 32 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VerifyError {
    EmptyModule,
    MissingTerminator { block: usize },
    BlockOutOfBounds { block: usize, target: usize },
    InstOutOfBounds { block: usize, inst: u32 },
    ValueOutOfBounds { block: usize, at: Option<u32>, value: V },
    TypeOutOfBounds { block: usize, inst: u32, ty: Ty },
    DuplicateDef { inst: u32, first_block: usize, second_block: usize },
    MisplacedPhi { block: usize, inst: u32, in_phis: bool },
    CondNotI1 { block: usize, value: V, ty: Ty },
    UseBeforeDef { block: usize, user: u32, operand: u32 },
    UseOfUndefined { block: usize, user: Option<u32>, operand: u32 },
    NotDominated { block: usize, user: Option<u32>, def_block: usize, operand: u32 },
    PhiMissingPred { block: usize, phi: u32, pred: usize },
    PhiInvalidPred { block: usize, phi: u32, pred: usize },
    PhiEdgeNotDominated { block: usize, phi: u32, pred: usize, def_block: usize, operand: u32 },
    TgsmOverflow { bytes: u64, limit: u64 },
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyModule => write!(f, "module has no basic blocks"),
            Self::MissingTerminator { block } => {
                write!(f, "reachable block bb{block} has no terminator")
            }
            Self::BlockOutOfBounds { block, target } => {
                write!(f, "bb{block} branches to out-of-bounds target bb{target}")
            }
            Self::InstOutOfBounds { block, inst } => {
                write!(f, "bb{block} references out-of-bounds instruction id %{inst}")
            }
            Self::ValueOutOfBounds { block, at, value } => {
                write!(f, "bb{block} (at {at:?}) references out-of-bounds value {value:?}")
            }
            Self::TypeOutOfBounds { block, inst, ty } => {
                write!(f, "bb{block} %{inst} has out-of-bounds type {ty:?}")
            }
            Self::DuplicateDef { inst, first_block, second_block } => write!(
                f,
                "instruction %{inst} is defined in both bb{first_block} and bb{second_block}"
            ),
            Self::MisplacedPhi { block, inst, in_phis } => {
                if *in_phis {
                    write!(f, "bb{block} phis list contains non-Phi %{inst}")
                } else {
                    write!(f, "bb{block} body contains Phi %{inst}")
                }
            }
            Self::CondNotI1 { block, value, ty } => {
                write!(f, "bb{block} CondBr condition {value:?} has non-i1 type {ty:?}")
            }
            Self::UseBeforeDef { block, user, operand } => {
                write!(f, "bb{block} %{user} uses %{operand} before its definition in the same block")
            }
            Self::UseOfUndefined { block, user, operand } => {
                write!(f, "bb{block} ({user:?}) uses %{operand} which is not defined in any reachable block")
            }
            Self::NotDominated { block, user, def_block, operand } => write!(
                f,
                "bb{block} ({user:?}) uses %{operand} defined in non-dominating bb{def_block}"
            ),
            Self::PhiMissingPred { block, phi, pred } => {
                write!(f, "bb{block} phi %{phi} is missing reachable predecessor bb{pred}")
            }
            Self::PhiInvalidPred { block, phi, pred } => {
                write!(f, "bb{block} phi %{phi} lists bb{pred} which does not branch to bb{block}")
            }
            Self::PhiEdgeNotDominated { block, phi, pred, def_block, operand } => write!(
                f,
                "bb{block} phi %{phi} incoming %{operand} from bb{pred} is defined in non-dominating bb{def_block}"
            ),
            Self::TgsmOverflow { bytes, limit } => {
                write!(f, "addrspace(3) TGSM size {bytes} bytes exceeds DXIL limit {limit} bytes")
            }
        }
    }
}

fn parse_env_bool(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// Whether `LARP_VERIFY=1` is enabled for post-pass IR verification.
#[inline]
pub(crate) fn verify_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| parse_env_bool("LARP_VERIFY"))
}

/// Optional pass-step cap from `LARP_OPT_BISECT=<N>` for binary-search pass isolation.
#[inline]
pub(crate) fn bisect_limit() -> Option<u32> {
    static LIMIT: OnceLock<Option<u32>> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var("LARP_OPT_BISECT")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
    })
}

/// Whether `LARP_OPT_BISECT_TRACE=1` is enabled to print executed pass steps to stderr.
#[inline]
pub(crate) fn bisect_trace_enabled() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| parse_env_bool("LARP_OPT_BISECT_TRACE"))
}

/// Lightweight per-call tracker for `LARP_OPT_BISECT` and `LARP_VERIFY` inside
/// [`Module::optimise_with_stage`]. Zero overhead when neither env var is set.
pub(crate) struct PassGate {
    verify: bool,
    limit: Option<u32>,
    trace: bool,
    step: u32,
}

impl PassGate {
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            verify: verify_enabled(),
            limit: bisect_limit(),
            trace: bisect_trace_enabled(),
            step: 0,
        }
    }

    /// Returns `true` if the next pass step is allowed to run under `LARP_OPT_BISECT`.
    #[inline]
    pub(crate) fn allow(&mut self, name: &str) -> bool {
        if let Some(lim) = self.limit {
            if self.step >= lim {
                return false;
            }
            if self.trace {
                eprintln!("[larp-opt-bisect] step {}: {}", self.step, name);
            }
            self.step = self.step.saturating_add(1);
        }
        true
    }

    /// Verifies `m` after `stage` when `LARP_VERIFY=1` is active.
    #[inline]
    pub(crate) fn check(&self, m: &Module, stage: &str) {
        if self.verify {
            m.verify_or_panic(stage);
        }
    }
}

/// Visit every [`V`] operand of an [`Op`] (excluding PHI incoming edges, which
/// are checked with edge-specific dominance).
fn for_each_non_phi_operand(op: &Op, mut f: impl FnMut(V)) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            f(*a);
            f(*b);
        }
        Op::Cast(_, a) | Op::Extract(a, _) | Op::Load(a) => f(*a),
        Op::Select(c, a, b) | Op::CmpXchg(c, a, b) => {
            f(*c);
            f(*a);
            f(*b);
        }
        Op::Call(_, args) => {
            for &a in args {
                f(a);
            }
        }
        Op::Gep(_, ptr, idxs) => {
            f(*ptr);
            for &ix in idxs {
                f(ix);
            }
        }
        Op::Phi(_) => {}
    }
}

fn type_size_bytes(types: &[TypeDef], ty: Ty, depth: u32) -> Option<u64> {
    if depth > 16 {
        return None;
    }
    match types.get(ty.0 as usize)? {
        TypeDef::Void => Some(0),
        TypeDef::Int(bits) => Some((u64::from(*bits) + 7) / 8),
        TypeDef::Half => Some(2),
        TypeDef::Float => Some(4),
        TypeDef::Double => Some(8),
        TypeDef::Ptr(_, _) => Some(8),
        TypeDef::Array(len, elem) | TypeDef::Vector(len, elem) => {
            let es = type_size_bytes(types, *elem, depth + 1)?;
            u64::from(*len).checked_mul(es)
        }
        TypeDef::Struct(_, fields) => {
            let mut sum = 0u64;
            for &ft in fields {
                sum = sum.checked_add(type_size_bytes(types, ft, depth + 1)?)?;
            }
            Some(sum)
        }
        TypeDef::Func(_, _) => Some(0),
    }
}

/// Compute reachable RPO, predecessor lists, and immediate dominators from bb0.
fn compute_cfg_and_idom(m: &Module) -> (Vec<bool>, Vec<usize>, Vec<Vec<usize>>, Vec<usize>) {
    let n = m.blocks.len();
    let mut visited = vec![false; n];
    let mut postorder = Vec::with_capacity(n);

    // Iterative DFS to avoid stack overflow on deep CFGs.
    if n > 0 {
        let mut stack: Vec<(usize, u8)> = vec![(0, 0)];
        visited[0] = true;
        while let Some((b, state)) = stack.pop() {
            if state == 1 {
                postorder.push(b);
                continue;
            }
            stack.push((b, 1));
            if let Some(term) = m.blocks[b].term {
                let succs: [Option<usize>; 2] = match term {
                    Term::Br(t) => [Some(t), None],
                    Term::CondBr(_, t, f) => [Some(f), Some(t)],
                    Term::Ret => [None, None],
                };
                for s in succs.into_iter().flatten() {
                    if s < n && !visited[s] {
                        visited[s] = true;
                        stack.push((s, 0));
                    }
                }
            }
        }
    }

    postorder.reverse();
    let rpo = postorder;
    let mut rpo_num = vec![usize::MAX; n];
    for (idx, &b) in rpo.iter().enumerate() {
        rpo_num[b] = idx;
    }

    let mut preds = vec![Vec::new(); n];
    for &b in &rpo {
        if let Some(term) = m.blocks[b].term {
            match term {
                Term::Br(t) if t < n => preds[t].push(b),
                Term::CondBr(_, t, f) => {
                    if t < n {
                        preds[t].push(b);
                    }
                    if f < n && f != t {
                        preds[f].push(b);
                    }
                }
                _ => {}
            }
        }
    }

    let mut idom = vec![usize::MAX; n];
    if !rpo.is_empty() {
        idom[0] = 0;
        let intersect = |mut a: usize, mut b: usize, idom: &[usize]| -> usize {
            while a != b {
                while rpo_num[a] > rpo_num[b] {
                    a = idom[a];
                }
                while rpo_num[b] > rpo_num[a] {
                    b = idom[b];
                }
            }
            a
        };

        let mut changed = true;
        while changed {
            changed = false;
            for &b in rpo.iter().skip(1) {
                let mut new_idom = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] != usize::MAX {
                        new_idom = if new_idom == usize::MAX {
                            p
                        } else {
                            intersect(p, new_idom, &idom)
                        };
                    }
                }
                if new_idom != usize::MAX && idom[b] != new_idom {
                    idom[b] = new_idom;
                    changed = true;
                }
            }
        }
    }

    (visited, rpo, preds, idom)
}

impl Module {
    /// Verifies structural, SSA dominance, PHI, and TGSM invariants of this module.
    pub(crate) fn verify(&self) -> Result<(), Vec<VerifyError>> {
        let mut errors = Vec::new();
        if self.blocks.is_empty() {
            errors.push(VerifyError::EmptyModule);
            return Err(errors);
        }

        // 1. Check addrspace(3) TGSM byte cap.
        let mut tgsm_bytes = 0u64;
        for g in &self.globals {
            if g.space == 3 {
                if let Some(sz) = type_size_bytes(&self.types, g.ty, 0) {
                    tgsm_bytes = tgsm_bytes.saturating_add(sz);
                }
            }
        }
        if tgsm_bytes > MAX_TGSM_BYTES_CS {
            errors.push(VerifyError::TgsmOverflow {
                bytes: tgsm_bytes,
                limit: MAX_TGSM_BYTES_CS,
            });
        }

        let (reached, rpo, preds, idom) = compute_cfg_and_idom(self);

        // 2. Check terminators, branch targets, instruction placement, and build def map.
        // def_loc[inst_id] = Some((block, pos_in_body_or_none_if_phi))
        let mut def_loc: Vec<Option<(usize, Option<usize>)>> = vec![None; self.insts.len()];

        for &b in &rpo {
            let blk = &self.blocks[b];
            match blk.term {
                None => errors.push(VerifyError::MissingTerminator { block: b }),
                Some(Term::Br(t)) => {
                    if t >= self.blocks.len() {
                        errors.push(VerifyError::BlockOutOfBounds { block: b, target: t });
                    }
                }
                Some(Term::CondBr(cond, t, f)) => {
                    if t >= self.blocks.len() {
                        errors.push(VerifyError::BlockOutOfBounds { block: b, target: t });
                    }
                    if f >= self.blocks.len() {
                        errors.push(VerifyError::BlockOutOfBounds { block: b, target: f });
                    }
                    if let Some(cty) = self.verify_value_bounds(b, None, cond, &mut errors) {
                        if !matches!(self.types.get(cty.0 as usize), Some(TypeDef::Int(1))) {
                            errors.push(VerifyError::CondNotI1 { block: b, value: cond, ty: cty });
                        }
                    }
                }
                Some(Term::Ret) => {}
            }

            for &id in &blk.phis {
                let idx = id as usize;
                if idx >= self.insts.len() {
                    errors.push(VerifyError::InstOutOfBounds { block: b, inst: id });
                    continue;
                }
                if (self.insts[idx].ty.0 as usize) >= self.types.len() {
                    errors.push(VerifyError::TypeOutOfBounds {
                        block: b,
                        inst: id,
                        ty: self.insts[idx].ty,
                    });
                }
                if !matches!(self.insts[idx].op, Op::Phi(_)) {
                    errors.push(VerifyError::MisplacedPhi { block: b, inst: id, in_phis: true });
                }
                if let Some((prev_b, _)) = def_loc[idx] {
                    errors.push(VerifyError::DuplicateDef {
                        inst: id,
                        first_block: prev_b,
                        second_block: b,
                    });
                } else {
                    def_loc[idx] = Some((b, None));
                }
            }

            for (pos, &id) in blk.body.iter().enumerate() {
                let idx = id as usize;
                if idx >= self.insts.len() {
                    errors.push(VerifyError::InstOutOfBounds { block: b, inst: id });
                    continue;
                }
                if (self.insts[idx].ty.0 as usize) >= self.types.len() {
                    errors.push(VerifyError::TypeOutOfBounds {
                        block: b,
                        inst: id,
                        ty: self.insts[idx].ty,
                    });
                }
                if matches!(self.insts[idx].op, Op::Phi(_)) {
                    errors.push(VerifyError::MisplacedPhi { block: b, inst: id, in_phis: false });
                }
                if let Some((prev_b, _)) = def_loc[idx] {
                    errors.push(VerifyError::DuplicateDef {
                        inst: id,
                        first_block: prev_b,
                        second_block: b,
                    });
                } else {
                    def_loc[idx] = Some((b, Some(pos)));
                }
            }
        }

        // 3. Verify SSA dominance, def-before-use, and PHI predecessor edges.
        for &b in &rpo {
            let blk = &self.blocks[b];

            // 3a. PHIs
            for &id in &blk.phis {
                let Some(inst) = self.insts.get(id as usize) else {
                    continue;
                };
                if let Op::Phi(edges) = &inst.op {
                    // Every reachable predecessor must be present in the PHI.
                    for &p in &preds[b] {
                        if !edges.iter().any(|&(_, eb)| eb == p) {
                            errors.push(VerifyError::PhiMissingPred {
                                block: b,
                                phi: id,
                                pred: p,
                            });
                        }
                    }
                    // Every reachable incoming edge must be a real predecessor and dominate it.
                    for &(val, pred_b) in edges {
                        self.verify_value_bounds(b, Some(id), val, &mut errors);
                        if pred_b >= self.blocks.len() || !reached[pred_b] {
                            continue;
                        }
                        if !preds[b].contains(&pred_b) {
                            errors.push(VerifyError::PhiInvalidPred {
                                block: b,
                                phi: id,
                                pred: pred_b,
                            });
                            continue;
                        }
                        if let V::Inst(op_id) = val {
                            if let Some((def_b, _)) = def_loc.get(op_id as usize).copied().flatten()
                            {
                                if def_b != pred_b && !dominates(&idom, def_b, pred_b) {
                                    errors.push(VerifyError::PhiEdgeNotDominated {
                                        block: b,
                                        phi: id,
                                        pred: pred_b,
                                        def_block: def_b,
                                        operand: op_id,
                                    });
                                }
                            } else if (op_id as usize) < self.insts.len() {
                                errors.push(VerifyError::UseOfUndefined {
                                    block: b,
                                    user: Some(id),
                                    operand: op_id,
                                });
                            }
                        }
                    }
                }
            }

            // 3b. Body instructions
            for (pos, &id) in blk.body.iter().enumerate() {
                let Some(inst) = self.insts.get(id as usize) else {
                    continue;
                };
                if let Op::Call(fid, _) = inst.op {
                    if (fid as usize) >= self.funcs.len() {
                        errors.push(VerifyError::ValueOutOfBounds {
                            block: b,
                            at: Some(id),
                            value: V::Func(fid),
                        });
                    }
                }
                for_each_non_phi_operand(&inst.op, |val| {
                    self.verify_value_bounds(b, Some(id), val, &mut errors);
                    if let V::Inst(op_id) = val {
                        match def_loc.get(op_id as usize).copied().flatten() {
                            Some((def_b, def_pos)) => {
                                if def_b == b {
                                    if let Some(dp) = def_pos {
                                        if dp >= pos {
                                            errors.push(VerifyError::UseBeforeDef {
                                                block: b,
                                                user: id,
                                                operand: op_id,
                                            });
                                        }
                                    }
                                } else if !dominates(&idom, def_b, b) {
                                    errors.push(VerifyError::NotDominated {
                                        block: b,
                                        user: Some(id),
                                        def_block: def_b,
                                        operand: op_id,
                                    });
                                }
                            }
                            None if (op_id as usize) < self.insts.len() => {
                                errors.push(VerifyError::UseOfUndefined {
                                    block: b,
                                    user: Some(id),
                                    operand: op_id,
                                });
                            }
                            None => {}
                        }
                    }
                });
            }

            // 3c. Terminator condition dominance
            if let Some(Term::CondBr(V::Inst(cond_id), _, _)) = blk.term {
                match def_loc.get(cond_id as usize).copied().flatten() {
                    Some((def_b, _)) => {
                        if def_b != b && !dominates(&idom, def_b, b) {
                            errors.push(VerifyError::NotDominated {
                                block: b,
                                user: None,
                                def_block: def_b,
                                operand: cond_id,
                            });
                        }
                    }
                    None if (cond_id as usize) < self.insts.len() => {
                        errors.push(VerifyError::UseOfUndefined {
                            block: b,
                            user: None,
                            operand: cond_id,
                        });
                    }
                    None => {}
                }
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Panics with a formatted diagnostic listing up to 8 errors if verification fails.
    pub(crate) fn verify_or_panic(&self, stage: &str) {
        if let Err(errs) = self.verify() {
            let preview: Vec<String> = errs.iter().take(8).map(|e| format!("  - {e}")).collect();
            panic!(
                "DXIL IR verification failed after `{stage}` ({} error(s)):\n{}",
                errs.len(),
                preview.join("\n")
            );
        }
    }

    fn verify_value_bounds(
        &self,
        block: usize,
        at: Option<u32>,
        v: V,
        errors: &mut Vec<VerifyError>,
    ) -> Option<Ty> {
        match v {
            V::Inst(id) => match self.insts.get(id as usize) {
                Some(i) => Some(i.ty),
                None => {
                    errors.push(VerifyError::ValueOutOfBounds { block, at, value: v });
                    None
                }
            },
            V::Const(id) => match self.consts.get(id as usize) {
                Some(&(ty, _)) => Some(ty),
                None => {
                    errors.push(VerifyError::ValueOutOfBounds { block, at, value: v });
                    None
                }
            },
            V::Global(id) => match self.globals.get(id as usize) {
                Some(g) => Some(g.ptr),
                None => {
                    errors.push(VerifyError::ValueOutOfBounds { block, at, value: v });
                    None
                }
            },
            V::Func(id) => match self.funcs.get(id as usize) {
                Some(f) => Some(f.ty),
                None => {
                    errors.push(VerifyError::ValueOutOfBounds { block, at, value: v });
                    None
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{pred, Bin};

    #[test]
    fn valid_diamond_passes_verify() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let bb0 = m.new_block();
        let bb1 = m.new_block();
        let bb2 = m.new_block();
        let bb3 = m.new_block();

        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let a = m.bin(bb0, Bin::Add, c0, c1);
        let cond = m.cmp(bb0, pred::EQ, a, c1);
        m.terminate(bb0, Term::CondBr(cond, bb1, bb2));

        let b1 = m.bin(bb1, Bin::Add, a, c1);
        m.terminate(bb1, Term::Br(bb3));

        let b2 = m.bin(bb2, Bin::Sub, a, c1);
        m.terminate(bb2, Term::Br(bb3));

        let p = m.phi(bb3, i32t);
        m.set_phi(p, vec![(b1, bb1), (b2, bb2)]);
        let _ = m.bin(bb3, Bin::Add, p, a);
        m.terminate(bb3, Term::Ret);

        assert_eq!(m.verify(), Ok(()));
    }

    #[test]
    fn catches_use_before_def_in_same_block() {
        let mut m = Module::default();
        let bb0 = m.new_block();
        let c1 = m.i32(1);
        let a = m.bin(bb0, Bin::Add, c1, c1);
        let _b = m.bin(bb0, Bin::Add, a, c1);
        m.terminate(bb0, Term::Ret);
        // Swap instructions in body so `_b` comes before `a`.
        m.blocks[bb0].body.swap(0, 1);
        let errs = m.verify().expect_err("must detect use-before-def");
        assert!(errs.iter().any(|e| matches!(e, VerifyError::UseBeforeDef { .. })));
    }

    #[test]
    fn catches_non_dominating_cross_block_use() {
        let mut m = Module::default();
        let bb0 = m.new_block();
        let bb1 = m.new_block();
        let bb2 = m.new_block();
        let c1 = m.i32(1);
        let cond = m.cmp(bb0, pred::EQ, c1, c1);
        m.terminate(bb0, Term::CondBr(cond, bb1, bb2));
        let only_in_bb1 = m.bin(bb1, Bin::Add, c1, c1);
        m.terminate(bb1, Term::Ret);
        // Illegally use `only_in_bb1` in sibling `bb2`.
        let _bad = m.bin(bb2, Bin::Add, only_in_bb1, c1);
        m.terminate(bb2, Term::Ret);
        let errs = m.verify().expect_err("must detect non-dominating use");
        assert!(errs.iter().any(|e| matches!(e, VerifyError::NotDominated { .. })));
    }

    #[test]
    fn catches_missing_phi_predecessor() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let bb0 = m.new_block();
        let bb1 = m.new_block();
        let bb2 = m.new_block();
        let bb3 = m.new_block();
        let c1 = m.i32(1);
        let cond = m.cmp(bb0, pred::EQ, c1, c1);
        m.terminate(bb0, Term::CondBr(cond, bb1, bb2));
        m.terminate(bb1, Term::Br(bb3));
        m.terminate(bb2, Term::Br(bb3));
        let p = m.phi(bb3, i32t);
        m.set_phi(p, vec![(c1, bb1)]); // intentionally missing bb2
        m.terminate(bb3, Term::Ret);
        let errs = m.verify().expect_err("must detect missing PHI predecessor");
        assert!(errs.iter().any(|e| matches!(e, VerifyError::PhiMissingPred { pred: 2, .. })));
    }

    #[test]
    fn catches_tgsm_overflow() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let bb0 = m.new_block();
        m.terminate(bb0, Term::Ret);
        // 8193 * 4 = 32,772 bytes > 32,768 limit.
        let arr = m.array(8193, i32t);
        let _ = m.global("lds_too_big", arr, 3);
        let errs = m.verify().expect_err("must detect TGSM overflow");
        assert!(errs.iter().any(|e| matches!(e, VerifyError::TgsmOverflow { bytes: 32772, .. })));
    }
}
