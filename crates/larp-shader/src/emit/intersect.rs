// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The console's ray-tracing node test, `image_bvh_intersect_ray` and
//! `image_bvh64_intersect_ray`, as inline DXIL: the host has no instruction
//! that tests one ray against one node of the title's own structures.
//!
//! [`crate::bvh`] says what the instruction computes. The code made here
//! does its float operations in a fixed order (DXIL float operations carry
//! no fast-math flags, so the host may not reorder or fuse them).
//!
//! The title's nodes are in title memory, named by address: they are read
//! through the host's copies of title memory ([`Lower::memory`]), one look
//! in its directory per node (two for a 128-byte box node).
//!
//! Shape of the code, under the instruction's lane guard:
//!
//! ```text
//! kind = pointer & 7
//! box (4, 5):  4 child pointers; 24 box floats (kind 5) or 24 halves widened (kind 4);
//!              four slab tests; the sorting network
//! triangle (0-3): the id dword, three vertices at the bytes it names; the watertight test
//! other (6, 7): a triangle miss
//! ```
//!
//! Each lane reads only the dwords its node's kind needs: 28 for a 32-bit
//! box node, 16 for a 16-bit one, 10 for a triangle.

use super::{Attr, Bin, Cast, Fields, Inst, Lower, Operand, Reg, Shader, Term, V, Why, flags, pred};
use crate::bvh;
use crate::resource::BvhNodes;

/// Where the instruction's node is.
#[derive(Clone, Copy)]
enum NodeAt {
    /// At this byte of a raw buffer of the host.
    Buffer { handle: V, byte: V },
    /// In title memory: the raw view of the host copy holding the node's
    /// first 64 bytes and the node's byte in it ([`Lower::memory`]),
    /// and the node's address, for the second half of a 128-byte node.
    Memory { handle: V, byte: V, low: V, high: V },
}

/// The ray operands, as floats.
struct Ray {
    extent: V,
    origin: [V; 3],
    direction: [V; 3],
    inverse: [V; 3],
}

impl<'a> Lower<'a> {
    /// `image_bvh_intersect_ray` and `image_bvh64_intersect_ray`.
    pub(super) fn bvh(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Image {
            data,
            addr,
            rsrc,
            dmask,
            a16,
            d16,
            tfe,
            lwe,
            ..
        } = &inst.fields
        else {
            unreachable!()
        };
        if *a16 || *d16 || *tfe || *lwe || *dmask != 0xf {
            return Err("a ray-tracing node test with 16-bit operands or a partial result");
        }
        let wide = inst.name() == "image_bvh64_intersect_ray";
        // Operand VGPRs in order: the node pointer (two dwords in the
        // 64-bit form), the ray's extent, origin, direction and inverse
        // direction.
        let mut regs = Vec::new();
        for a in addr {
            if let Operand::Vector { reg, dwords } = *a {
                regs.extend((0..dwords).map(|k| reg + k));
            }
        }
        if regs.len() != if wide { 12 } else { 11 } {
            return Err("a ray-tracing node test's operands");
        }
        let Operand::Vector { reg: dst, .. } = *data else {
            return Err("a ray-tracing node test's result");
        };
        let site = (b, i);
        let nodes = self
            .x
            .res
            .bvh
            .iter()
            .find(|n| n.0 == site)
            .map(|n| n.1)
            .ok_or("an untracked ray-tracing structure")?;
        let (sort, barycentrics) = match nodes {
            BvhNodes::Resource => (true, true),
            BvhNodes::Memory { word1, word3 } => (
                word1 & bvh::BOX_SORT != 0,
                word3 & bvh::RETURN_BARYCENTRICS != 0,
            ),
        };
        if !barycentrics {
            // Mode 0 returns a triangle id and a hit status in the last two
            // dwords; no program of the title asks for it.
            return Err("a ray-tracing structure that returns triangle ids");
        }
        let guard = self.guard(b, i)?;
        let mut x = Vec::with_capacity(regs.len());
        for &r in &regs {
            let v = inst.read(Reg::V(r)).ok_or("an unread operand")?;
            x.push(self.i32_of(v)?);
        }
        let pointer = x[0];
        let pointer_high = wide.then(|| x[1]);
        let f: Vec<V> = x[1 + usize::from(wide)..]
            .iter()
            .map(|&v| self.as_float(v))
            .collect();
        let ray = Ray {
            extent: f[0],
            origin: [f[1], f[2], f[3]],
            direction: [f[4], f[5], f[6]],
            inverse: [f[7], f[8], f[9]],
        };
        let c = self.cur;
        let at = match nodes {
            BvhNodes::Resource => {
                let src = self
                    .descriptors
                    .get(&(site, false))
                    .copied()
                    .ok_or("an untracked ray-tracing structure")?;
                let handle = self.handle(site, src, false, (11, 0))?;
                // (pointer >> 3) << 6 from the buffer's start.
                let (kind_bits, k3) = (self.s.m.i32(!7), self.s.m.i32(3));
                let byte = self.s.m.bin(c, Bin::And, pointer, kind_bits);
                let byte = self.s.m.bin(c, Bin::Shl, byte, k3);
                // Plus the bytes the host's raw view begins early by, as
                // every raw read through a view from a table or the heap
                // (`shader.rs` `SLOT_SHIFTS`).
                let byte = match self.view_shift(src)? {
                    Some(shift) => self.shifted(byte, shift),
                    None => byte,
                };
                NodeAt::Buffer { handle, byte }
            }
            BvhNodes::Memory { .. } => {
                let Operand::Scalar { code, .. } = *rsrc else {
                    return Err("a ray-tracing structure descriptor not in SGPRs");
                };
                let mut words = [pointer; 2];
                for (k, w) in words.iter_mut().enumerate() {
                    let v = inst
                        .read(Reg::S(code + k as u8))
                        .ok_or("an unread operand")?;
                    *w = self.i32_of(v)?;
                }
                let (low, high) = self.bvh_address(words[0], words[1], pointer, pointer_high);
                // One look for the node's copy, before the branches: a
                // node is 64 bytes on 64, so its first half lies in one
                // 64 KiB page whatever its kind.
                let (handle, byte) = self.memory(low, high, guard);
                NodeAt::Memory {
                    handle,
                    byte,
                    low,
                    high,
                }
            }
        };
        let zero = self.s.m.i32(0);
        let gate = self.begin_guarded(guard);
        let head = self.cur;
        let (k4, k6, k7) = (self.s.m.i32(4), self.s.m.i32(6), self.s.m.i32(7));
        let kind = self.s.m.bin(head, Bin::And, pointer, k7);
        let pair = self.s.m.bin(head, Bin::And, pointer, k6);
        let is_box = self.s.m.cmp(head, pred::EQ, pair, k4);
        let is_triangle = self.s.m.cmp(head, pred::IULT, kind, k4);
        let (box_block, leaf_block) = (self.s.m.new_block(), self.s.m.new_block());
        let (triangle_block, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s
            .m
            .terminate(head, Term::CondBr(is_box, box_block, leaf_block));
        self.s
            .m
            .terminate(leaf_block, Term::CondBr(is_triangle, triangle_block, join));
        self.cur = box_block;
        let boxes = self.bvh_boxes(at, kind, &ray, sort);
        let box_end = self.cur;
        self.s.m.terminate(box_end, Term::Br(join));
        self.cur = triangle_block;
        let triangle = self.bvh_triangle(at, kind, &ray);
        let triangle_end = self.cur;
        self.s.m.terminate(triangle_end, Term::Br(join));
        self.cur = join;
        // Kinds 6 and 7 (an instance, a procedural primitive): not known
        // what the console returns; the title's programs do not read it.
        let other = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));
        let i32t = self.s.t.i32;
        let mut results = Vec::with_capacity(4);
        for k in 0..4 {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(
                phi,
                vec![
                    (boxes[k], box_end),
                    (triangle[k], triangle_end),
                    (other[k], leaf_block),
                ],
            );
            results.push((phi, zero));
        }
        let results = self.end_guarded(gate, &results);
        for (k, &r) in results.iter().enumerate() {
            self.write(inst, Reg::V(dst + k as u8), r, guard);
        }
        Ok(())
    }

    /// `count` dwords of the node from its byte `base` + `offset` (`base`
    /// computed, `offset` fixed; none of the node's bytes past 127), read
    /// four at a time. Bytes from 64 on end in another block
    /// ([`Lower::memory`]): `self.cur` is where they are.
    fn bvh_node_words(&mut self, at: NodeAt, base: Option<V>, offset: u32, count: u32) -> Vec<V> {
        let mut second = None;
        self.bvh_node_words_with(at, &mut second, base, offset, count)
    }

    /// Like [`Self::bvh_node_words`], sharing `second` across chunked reads of
    /// the same 128-byte node so the second 64-byte half's [`Lower::memory`]
    /// lookup is emitted at most once.
    fn bvh_node_words_with(
        &mut self,
        at: NodeAt,
        second: &mut Option<(V, V)>,
        base: Option<V>,
        offset: u32,
        count: u32,
    ) -> Vec<V> {
        let (undef, align) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        // The second half of a 128-byte node may lie in the next 64 KiB
        // page, which may be in another copy: its own look, made once.
        let mut out = Vec::with_capacity(count as usize);
        for start in (0..count).step_by(4) {
            let n = (count - start).min(4);
            let node_byte = offset + 4 * start;
            let (handle, mut byte) = match at {
                NodeAt::Buffer { handle, byte } => (handle, byte),
                NodeAt::Memory { handle, byte, .. } if node_byte < 64 => (handle, byte),
                NodeAt::Memory { low, high, .. } => *second.get_or_insert_with(|| {
                    let (low, high) = self.address_plus(low, high, 64);
                    // Every lane in this block runs the instruction.
                    let (handle, byte) = self.memory(low, high, None);
                    let k64 = self.s.m.i32(64);
                    (handle, self.s.m.bin(self.cur, Bin::Sub, byte, k64))
                }),
            };
            let c = self.cur;
            if let Some(b) = base {
                byte = self.s.m.bin(c, Bin::Add, byte, b);
            }
            let k = self.s.m.i32(node_byte);
            let byte = self.s.m.bin(c, Bin::Add, byte, k);
            let mask = self.s.m.i8((1u8 << n) - 1);
            let r = self.s.op(
                c,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                self.s.t.res_ret,
                139,
                &[handle, byte, undef, mask, align],
            );
            for k in 0..n {
                let f = self.s.m.extract(c, r, k);
                out.push(self.as_int(f));
            }
        }
        out
    }

    /// The node's title address: the descriptor's
    /// base (dword 0 and the low byte of dword 1, in 256-byte units) plus
    /// `(pointer >> 3) << 6`.
    fn bvh_address(&mut self, word0: V, word1: V, pointer: V, pointer_high: Option<V>) -> (V, V) {
        let c = self.cur;
        let i64t = self.s.m.int(64);
        let (zero, byte) = (self.s.m.i32(0), self.s.m.i32(0xff));
        let base_high = self.s.m.bin(c, Bin::And, word1, byte);
        let base = self.join64(word0, base_high);
        let k8 = self.s.m.int_const(i64t, 8);
        let base = self.s.m.bin(c, Bin::Shl, base, k8);
        let p = self.join64(pointer, pointer_high.unwrap_or(zero));
        let (k3, k6) = (self.s.m.int_const(i64t, 3), self.s.m.int_const(i64t, 6));
        let p = self.s.m.bin(c, Bin::LShr, p, k3);
        let p = self.s.m.bin(c, Bin::Shl, p, k6);
        let a = self.s.m.bin(c, Bin::Add, base, p);
        self.s.flags |= flags::INT64;
        self.split64(a)
    }

    /// The box test: four result dwords, the child pointers of the boxes the
    /// ray enters before its extent ([`bvh::NONE`] for the others), nearest
    /// entry first when `sort`, in child order otherwise; a box whose
    /// minimum x is NaN is switched off. Starts in the current block and
    /// leaves `self.cur` at the block it ends in.
    ///
    /// Streams one child box at a time inside the kind-5 (f32) and kind-4
    /// (f16) branches so bounds are loaded, tested, and folded immediately,
    /// reducing `join` from 24 f32 PHIs to 8 PHIs (4 `i32` ids + 4 `f32`
    /// distances when `sort`, or 4 `i32` ids when `!sort`).
    fn bvh_boxes(&mut self, at: NodeAt, kind: V, ray: &Ray, sort: bool) -> [V; 4] {
        struct LowerNode<'a, 'b> {
            lower: &'b mut Lower<'a>,
            at: NodeAt,
            second: Option<(V, V)>,
        }
        impl BvhBoxEmitter for LowerNode<'_, '_> {
            fn shader(&mut self) -> &mut Shader {
                &mut self.lower.s
            }
            fn cur(&self) -> usize {
                self.lower.cur
            }
            fn set_cur(&mut self, block: usize) {
                self.lower.cur = block;
            }
            fn reset_second(&mut self) {
                self.second = None;
            }
            fn load_words(&mut self, offset: u32, count: u32) -> Vec<V> {
                self.lower
                    .bvh_node_words_with(self.at, &mut self.second, None, offset, count)
            }
        }
        let mut node = LowerNode {
            lower: self,
            at,
            second: None,
        };
        emit_bvh_boxes(&mut node, kind, ray, sort)
    }

    /// The triangle test: four result dwords, made in the current block: the
    /// hit distance's numerator, the denominator, and the numerators of the
    /// weights I and J; [`bvh::MISS`] otherwise. Watertight: the vertices
    /// are sheared so the ray runs along its largest axis, and the signs of
    /// the three edge functions decide, so a ray between two triangles that
    /// share an edge cannot miss both. Any NaN misses, and so does a
    /// triangle seen edge-on.
    fn bvh_triangle(&mut self, at: NodeAt, kind: V, ray: &Ray) -> [V; 4] {
        let c = self.cur;
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        // The triangle's byte of the dword at byte 60: which of its
        // vertices barycentric I and J weigh.
        let id = self.bvh_node_words(at, None, 60, 1)[0];
        let (k2, k3, k12, k15) = (k(self, 2), k(self, 3), k(self, 12), k(self, 15));
        let shift = self.s.m.bin(c, Bin::Shl, kind, k3);
        let id = self.s.m.bin(c, Bin::LShr, id, shift);
        let i = self.s.m.bin(c, Bin::And, id, k3);
        let j = self.s.m.bin(c, Bin::LShr, id, k2);
        let j = self.s.m.bin(c, Bin::And, j, k3);
        let first = self.s.m.bin(c, Bin::Sub, k3, i);
        let first = self.s.m.bin(c, Bin::Sub, first, j);
        let first = self.s.m.bin(c, Bin::And, first, k3);
        // The node's vertices the triangle is made of, four bits each.
        let (k0, k1) = (k(self, 0), k(self, 1));
        let maps: [V; 4] = std::array::from_fn(|n| k(self, bvh::vertex_map(n as u32)));
        let (is0, is1, is2) = (
            self.s.m.cmp(c, pred::EQ, kind, k0),
            self.s.m.cmp(c, pred::EQ, kind, k1),
            self.s.m.cmp(c, pred::EQ, kind, k2),
        );
        let map = self.s.m.select(c, is2, maps[2], maps[3]);
        let map = self.s.m.select(c, is1, maps[1], map);
        let map = self.s.m.select(c, is0, maps[0], map);
        let mut p = Vec::with_capacity(3);
        for n in [first, i, j] {
            let nibble = self.s.m.bin(c, Bin::Shl, n, k2);
            let vertex = self.s.m.bin(c, Bin::LShr, map, nibble);
            let vertex = self.s.m.bin(c, Bin::And, vertex, k15);
            let byte = self.s.m.bin(c, Bin::Mul, vertex, k12);
            let words = self.bvh_node_words(at, Some(byte), 0, 3);
            // Relative to the ray's origin.
            let r: Vec<V> = (0..3)
                .map(|a| {
                    let f = self.as_float(words[a]);
                    self.s.m.bin(c, Bin::Sub, f, ray.origin[a])
                })
                .collect();
            p.push([r[0], r[1], r[2]]);
        }
        // The ray's largest axis z, and x and y after it in an order that
        // keeps the winding.
        let fzero = self.s.m.f32(0);
        let size = ray.direction.map(|d| self.unary(6, d));
        let xy = self.s.m.cmp(c, pred::OGE, size[0], size[1]);
        let xz = self.s.m.cmp(c, pred::OGE, size[0], size[2]);
        let yz = self.s.m.cmp(c, pred::OGE, size[1], size[2]);
        let z0 = self.s.m.bin(c, Bin::And, xy, xz);
        let on = self.s.m.bool(true);
        let not_xy = self.s.m.bin(c, Bin::Xor, xy, on);
        let z1 = self.s.m.bin(c, Bin::And, not_xy, yz);
        // Component (kz + n) % 3 of `q`.
        let pick = |l: &mut Self, q: [V; 3], n: usize| {
            let rest = l.s.m.select(c, z1, q[(1 + n) % 3], q[(2 + n) % 3]);
            l.s.m.select(c, z0, q[n % 3], rest)
        };
        let dz = pick(self, ray.direction, 0);
        let backwards = self.s.m.cmp(c, pred::OLT, dz, fzero);
        // (x, y, z) of `q`: the two after the largest axis, swapped for a
        // ray that runs backwards along it.
        let axes = |l: &mut Self, q: [V; 3]| {
            let (x, y) = (pick(l, q, 1), pick(l, q, 2));
            [
                l.s.m.select(c, backwards, y, x),
                l.s.m.select(c, backwards, x, y),
                pick(l, q, 0),
            ]
        };
        let d = axes(self, ray.direction);
        let sz = pick(self, ray.inverse, 0);
        let sx = self.s.m.bin(c, Bin::Mul, d[0], sz);
        let sy = self.s.m.bin(c, Bin::Mul, d[1], sz);
        let mut sheared = Vec::with_capacity(3);
        for r in p {
            let r = axes(self, r);
            let x = self.s.m.bin(c, Bin::Mul, sx, r[2]);
            let x = self.s.m.bin(c, Bin::Sub, r[0], x);
            let y = self.s.m.bin(c, Bin::Mul, sy, r[2]);
            let y = self.s.m.bin(c, Bin::Sub, r[1], y);
            let z = self.s.m.bin(c, Bin::Mul, sz, r[2]);
            sheared.push((x, y, z));
        }
        let [(ax, ay, az), (bx, by, bz), (cx, cy, cz)] = sheared[..] else {
            unreachable!()
        };
        // p * q - r * s.
        let cross = |l: &mut Self, p: V, q: V, r: V, s: V| {
            let a = l.s.m.bin(c, Bin::Mul, p, q);
            let b = l.s.m.bin(c, Bin::Mul, r, s);
            l.s.m.bin(c, Bin::Sub, a, b)
        };
        let u = cross(self, cx, by, cy, bx);
        let v = cross(self, ax, cy, ay, cx);
        let w = cross(self, bx, ay, by, ax);
        let any = |l: &mut Self, p: u8| {
            let a = l.s.m.cmp(c, p, u, fzero);
            let b = l.s.m.cmp(c, p, v, fzero);
            let d = l.s.m.cmp(c, p, w, fzero);
            let a = l.s.m.bin(c, Bin::Or, a, b);
            l.s.m.bin(c, Bin::Or, a, d)
        };
        let behind = any(self, pred::OLT);
        let before = any(self, pred::OGT);
        let outside = self.s.m.bin(c, Bin::And, behind, before);
        let inside = self.s.m.bin(c, Bin::Xor, outside, on);
        let det = self.s.m.bin(c, Bin::Add, v, w);
        let det = self.s.m.bin(c, Bin::Add, u, det);
        let t = self.s.m.bin(c, Bin::Mul, u, az);
        let t2 = self.s.m.bin(c, Bin::Mul, v, bz);
        let t = self.s.m.bin(c, Bin::Add, t, t2);
        let t2 = self.s.m.bin(c, Bin::Mul, w, cz);
        let t = self.s.m.bin(c, Bin::Add, t, t2);
        // The distance is not negative: the numerator has the
        // denominator's sign (or is 0). Ordered compares: a denominator
        // of 0 or a NaN is a miss.
        let front = self.s.m.cmp(c, pred::OGT, det, fzero);
        let front_ahead = self.s.m.cmp(c, pred::OGE, t, fzero);
        let front = self.s.m.bin(c, Bin::And, front, front_ahead);
        let back = self.s.m.cmp(c, pred::OLT, det, fzero);
        let back_ahead = self.s.m.cmp(c, pred::OLE, t, fzero);
        let back = self.s.m.bin(c, Bin::And, back, back_ahead);
        let ahead = self.s.m.bin(c, Bin::Or, front, back);
        let hit = self.s.m.bin(c, Bin::And, inside, ahead);
        let miss = bvh::MISS.map(|f| self.s.m.f32(f.to_bits()));
        let out = [t, det, v, w];
        std::array::from_fn(|n| {
            let f = self.s.m.select(c, hit, out[n], miss[n]);
            self.as_int(f)
        })
    }
}

/// Minimal emitter interface shared by [`Lower::bvh_boxes`] and unit tests so
/// tests exercise the exact production `emit_bvh_boxes` IR generation.
trait BvhBoxEmitter {
    fn shader(&mut self) -> &mut Shader;
    fn cur(&self) -> usize;
    fn set_cur(&mut self, block: usize);
    fn reset_second(&mut self);
    fn load_words(&mut self, offset: u32, count: u32) -> Vec<V>;
}

fn emit_binary(s: &mut Shader, c: usize, op: u32, a: V, b: V) -> V {
    s.op(c, "binary.f32", Attr::ReadNone, s.t.f32, op, &[a, b])
}

/// Matches [`Lower::is_nan_f32`] bit-for-bit: integer NaN test so host drivers
/// cannot fold `fcmp uno` away under fast-math.
fn emit_is_nan_f32(s: &mut Shader, c: usize, f: V) -> V {
    let bits = s.m.cast(c, Cast::Bitcast, f, s.t.i32);
    let mask = s.m.i32(0x7FFF_FFFF);
    let abs = s.m.bin(c, Bin::And, bits, mask);
    let inf = s.m.i32(0x7F80_0000);
    s.m.cmp(c, pred::IUGT, abs, inf)
}

/// Unpacks three dwords (six 16-bit floats, low half first) into one child
/// box's `[min_x, min_y, min_z, max_x, max_y, max_z]` in `c`.
fn emit_unpack_box_f16(s: &mut Shader, c: usize, words: [V; 3], k16: V) -> [V; 6] {
    let f32t = s.t.f32;
    std::array::from_fn(|n| {
        let mut h = words[n / 2];
        if n % 2 == 1 {
            h = s.m.bin(c, Bin::LShr, h, k16);
        }
        // The conversion reads the low 16 bits.
        s.op(c, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[h])
    })
}

/// Slab test for one child box `[min_x, min_y, min_z, max_x, max_y, max_z]` in
/// `c`. Preserves exact IEEE-754 operation order, `NaN` / `-0.0` semantics,
/// and `t_max` culling (`enter < ray.extent`).
#[allow(clippy::too_many_arguments)]
fn emit_box_slab(
    s: &mut Shader,
    c: usize,
    bx: [V; 6],
    child: V,
    ray: &Ray,
    inverse: [V; 3],
    none: V,
    infinity: V,
    fzero: V,
    need_dist: bool,
) -> (V, Option<V>) {
    let (mut near, mut far) = ([fzero; 3], [fzero; 3]);
    for a in 0..3 {
        let low = s.m.bin(c, Bin::Sub, bx[a], ray.origin[a]);
        let low = s.m.bin(c, Bin::Mul, low, inverse[a]);
        let high = s.m.bin(c, Bin::Sub, bx[3 + a], ray.origin[a]);
        let high = s.m.bin(c, Bin::Mul, high, inverse[a]);
        near[a] = emit_binary(s, c, 36, low, high);
        far[a] = emit_binary(s, c, 35, low, high);
    }
    let enter = emit_binary(s, c, 35, near[0], near[1]);
    let enter = emit_binary(s, c, 35, enter, near[2]);
    let leave = emit_binary(s, c, 36, far[0], far[1]);
    let leave = emit_binary(s, c, 36, leave, far[2]);
    let from = emit_binary(s, c, 35, enter, fzero);
    // Ordered compares: a NaN anywhere is a miss.
    let through = s.m.cmp(c, pred::OGE, leave, from);
    let before = s.m.cmp(c, pred::OLT, enter, ray.extent);
    let off = emit_is_nan_f32(s, c, bx[0]);
    let on = s.m.bool(true);
    let on = s.m.bin(c, Bin::Xor, off, on);
    let hit = s.m.bin(c, Bin::And, through, before);
    let hit = s.m.bin(c, Bin::And, hit, on);
    let id = s.m.select(c, hit, child, none);
    let dist = need_dist.then(|| s.m.select(c, hit, enter, infinity));
    (id, dist)
}

/// Streamed BVH box-node evaluation: tests one child at a time inside each
/// format branch (kind 5 f32 / kind 4 f16) so only the 4 child ids (+ 4 hit
/// distances when `sort`) cross `join` as PHIs (`24 -> 8` PHIs, or `4` when
/// `!sort`), instead of holding all 24 box coordinates live across `join`.
fn emit_bvh_boxes<E: BvhBoxEmitter>(e: &mut E, kind: V, ray: &Ray, sort: bool) -> [V; 4] {
    let children = e.load_words(0, 4);
    let head = e.cur();
    // The inverse direction held finite: an infinite inverse (a direction
    // component of 0) would turn an origin exactly on a box's face into a NaN.
    // (Maximum then minimum: a NaN becomes the lower bound, where a clamp
    // would keep it.)
    let (inverse, none, infinity, fzero, k5, k16, wide, wide_block, half_block, join) = {
        let s = e.shader();
        let (most, least) = (
            s.m.f32(f32::MAX.to_bits()),
            s.m.f32((-f32::MAX).to_bits()),
        );
        let inverse = ray.inverse.map(|x| {
            let x = emit_binary(s, head, 35, x, least);
            emit_binary(s, head, 36, x, most)
        });
        let (none, infinity, fzero) = (
            s.m.i32(bvh::NONE),
            s.m.f32(f32::INFINITY.to_bits()),
            s.m.f32(0),
        );
        let (k5, k16) = (s.m.i32(5), s.m.i32(16));
        let wide = s.m.cmp(head, pred::EQ, kind, k5);
        let (wide_block, half_block) = (s.m.new_block(), s.m.new_block());
        let join = s.m.new_block();
        s.m.terminate(head, Term::CondBr(wide, wide_block, half_block));
        (
            inverse, none, infinity, fzero, k5, k16, wide, wide_block, half_block, join,
        )
    };
    let _ = (k5, wide);

    // 32-bit floats: 24 dwords from byte 16 across 6 vector4 loads, folded
    // child by child (peak live box coords: 8 instead of 24).
    e.set_cur(wide_block);
    e.reset_second();
    let w0 = e.load_words(16, 4);
    let w1 = e.load_words(32, 4);
    let (wid0, wd0) = {
        let c = e.cur();
        let s = e.shader();
        let bx = [w0[0], w0[1], w0[2], w0[3], w1[0], w1[1]]
            .map(|w| s.m.cast(c, Cast::Bitcast, w, s.t.f32));
        emit_box_slab(s, c, bx, children[0], ray, inverse, none, infinity, fzero, sort)
    };
    let w2 = e.load_words(48, 4);
    let (wid1, wd1) = {
        let c = e.cur();
        let s = e.shader();
        let bx = [w1[2], w1[3], w2[0], w2[1], w2[2], w2[3]]
            .map(|w| s.m.cast(c, Cast::Bitcast, w, s.t.f32));
        emit_box_slab(s, c, bx, children[1], ray, inverse, none, infinity, fzero, sort)
    };
    // Bytes 64..111 share one second-half memory lookup via `e`.
    let w3 = e.load_words(64, 4);
    let w4 = e.load_words(80, 4);
    let (wid2, wd2) = {
        let c = e.cur();
        let s = e.shader();
        let bx = [w3[0], w3[1], w3[2], w3[3], w4[0], w4[1]]
            .map(|w| s.m.cast(c, Cast::Bitcast, w, s.t.f32));
        emit_box_slab(s, c, bx, children[2], ray, inverse, none, infinity, fzero, sort)
    };
    let w5 = e.load_words(96, 4);
    let (wid3, wd3) = {
        let c = e.cur();
        let s = e.shader();
        let bx = [w4[2], w4[3], w5[0], w5[1], w5[2], w5[3]]
            .map(|w| s.m.cast(c, Cast::Bitcast, w, s.t.f32));
        emit_box_slab(s, c, bx, children[3], ray, inverse, none, infinity, fzero, sort)
    };
    let wide_ids = [wid0, wid1, wid2, wid3];
    let wide_dists = [wd0, wd1, wd2, wd3];
    // The second half's look ends in a block of its own.
    let wide_end = e.cur();
    e.shader().m.terminate(wide_end, Term::Br(join));

    // 16-bit floats: 24 halves in 12 dwords from byte 16 across 3 vector4
    // loads, unpacked and folded child by child (peak live floats: 6 vs 24).
    e.set_cur(half_block);
    e.reset_second();
    let h0 = e.load_words(16, 4);
    let (hid0, hd0) = {
        let c = e.cur();
        let s = e.shader();
        let bx = emit_unpack_box_f16(s, c, [h0[0], h0[1], h0[2]], k16);
        emit_box_slab(s, c, bx, children[0], ray, inverse, none, infinity, fzero, sort)
    };
    let h1 = e.load_words(32, 4);
    let (hid1, hd1) = {
        let c = e.cur();
        let s = e.shader();
        let bx = emit_unpack_box_f16(s, c, [h0[3], h1[0], h1[1]], k16);
        emit_box_slab(s, c, bx, children[1], ray, inverse, none, infinity, fzero, sort)
    };
    let h2 = e.load_words(48, 4);
    let (hid2, hd2) = {
        let c = e.cur();
        let s = e.shader();
        let bx = emit_unpack_box_f16(s, c, [h1[2], h1[3], h2[0]], k16);
        emit_box_slab(s, c, bx, children[2], ray, inverse, none, infinity, fzero, sort)
    };
    let (hid3, hd3) = {
        let c = e.cur();
        let s = e.shader();
        let bx = emit_unpack_box_f16(s, c, [h2[1], h2[2], h2[3]], k16);
        emit_box_slab(s, c, bx, children[3], ray, inverse, none, infinity, fzero, sort)
    };
    let half_ids = [hid0, hid1, hid2, hid3];
    let half_dists = [hd0, hd1, hd2, hd3];
    let half_end = e.cur();
    e.shader().m.terminate(half_end, Term::Br(join));

    e.set_cur(join);
    let s = e.shader();
    let (i32t, f32t) = (s.t.i32, s.t.f32);
    let mut ids = [none; 4];
    for n in 0..4 {
        let phi = s.m.phi(join, i32t);
        s.m.set_phi(phi, vec![(wide_ids[n], wide_end), (half_ids[n], half_end)]);
        ids[n] = phi;
    }
    if sort {
        let mut distances = [infinity; 4];
        for n in 0..4 {
            let phi = s.m.phi(join, f32t);
            s.m.set_phi(
                phi,
                vec![
                    (wide_dists[n].expect("sort distance"), wide_end),
                    (half_dists[n].expect("sort distance"), half_end),
                ],
            );
            distances[n] = phi;
        }
        let c = join;
        for (a, b) in [(0, 1), (2, 3), (0, 2), (1, 3), (1, 2)] {
            let swap = s.m.cmp(c, pred::OLT, distances[b], distances[a]);
            let (da, db) = (distances[a], distances[b]);
            distances[a] = s.m.select(c, swap, db, da);
            distances[b] = s.m.select(c, swap, da, db);
            let (ia, ib) = (ids[a], ids[b]);
            ids[a] = s.m.select(c, swap, ib, ia);
            ids[b] = s.m.select(c, swap, ia, ib);
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BufferBoxEmitter {
        s: Shader,
        cur: usize,
        handle: V,
        byte: V,
    }

    impl BvhBoxEmitter for BufferBoxEmitter {
        fn shader(&mut self) -> &mut Shader {
            &mut self.s
        }
        fn cur(&self) -> usize {
            self.cur
        }
        fn set_cur(&mut self, block: usize) {
            self.cur = block;
        }
        fn reset_second(&mut self) {}
        fn load_words(&mut self, offset: u32, count: u32) -> Vec<V> {
            let c = self.cur;
            let undef = self.s.m.undef(self.s.t.i32);
            let align = self.s.m.i32(4);
            let mut out = Vec::with_capacity(count as usize);
            for start in (0..count).step_by(4) {
                let n = (count - start).min(4);
                let node_byte = offset + 4 * start;
                let k = self.s.m.i32(node_byte);
                let byte = self.s.m.bin(c, Bin::Add, self.byte, k);
                let mask = self.s.m.i8((1u8 << n) - 1);
                let r = self.s.op(
                    c,
                    "rawBufferLoad.f32",
                    Attr::ReadOnly,
                    self.s.t.res_ret,
                    139,
                    &[self.handle, byte, undef, mask, align],
                );
                for j in 0..n {
                    let f = self.s.m.extract(c, r, j);
                    out.push(self.s.m.cast(c, Cast::Bitcast, f, self.s.t.i32));
                }
            }
            out
        }
    }

    /// Builds a standalone SM 6.6 compute shader that reads `(kind, ray, node)`
    /// per thread from SRV `t0` (stride 192 bytes per test case: 16 dwords of
    /// `[kind, extent, origin.xyz, dir.xyz, inv.xyz, pad*5]` followed by 32
    /// dwords of node bytes) and stores the 4 result dwords of `emit_bvh_boxes`
    /// to UAV `u0` at `tid * 16`.
    fn build_bvh_boxes_test_shader(sort: bool) -> Vec<u8> {
        let mut s = Shader::new(false);
        s.threads = Some([1, 1, 1]);
        s.user_data = 0;
        let entry = s.entry;
        let i32t = s.t.i32;
        let f32t = s.t.f32;
        let h_srv = s.root_srv_handle(0);
        let h_uav = s.root_uav_handle(0);
        let zero = s.m.i32(0);
        let tid = s.op(
            entry,
            "threadId.i32",
            Attr::ReadNone,
            i32t,
            93,
            &[zero],
        );
        let case_stride = s.m.i32(192);
        let case_base = s.m.bin(entry, Bin::Mul, tid, case_stride);
        let undef = s.m.undef(i32t);
        let align = s.m.i32(4);
        let mask4 = s.m.i8(0xF);
        let load4 = |s: &mut Shader, off: u32| -> [V; 4] {
            let k = s.m.i32(off);
            let addr = s.m.bin(entry, Bin::Add, case_base, k);
            let r = s.op(
                entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h_srv, addr, undef, mask4, align],
            );
            std::array::from_fn(|j| s.m.extract(entry, r, j as u32))
        };
        let hdr0 = load4(&mut s, 0);
        let hdr1 = load4(&mut s, 16);
        let hdr2 = load4(&mut s, 32);
        let kind = s.m.cast(entry, Cast::Bitcast, hdr0[0], i32t);
        let ray = Ray {
            extent: hdr0[1],
            origin: [hdr0[2], hdr0[3], hdr1[0]],
            direction: [hdr1[1], hdr1[2], hdr1[3]],
            inverse: [hdr2[0], hdr2[1], hdr2[2]],
        };
        let k64 = s.m.i32(64);
        let node_byte = s.m.bin(entry, Bin::Add, case_base, k64);
        let mut emitter = BufferBoxEmitter {
            s,
            cur: entry,
            handle: h_srv,
            byte: node_byte,
        };
        let ids = emit_bvh_boxes(&mut emitter, kind, &ray, sort);
        let end = emitter.cur;
        let k4 = emitter.s.m.i32(4);
        let out_off = emitter.s.m.bin(end, Bin::Shl, tid, k4);
        let _ = f32t;
        emitter.s.op(
            end,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            emitter.s.t.void,
            140,
            &[
                h_uav, out_off, undef, ids[0], ids[1], ids[2], ids[3], mask4, align,
            ],
        );
        emitter.s.m.terminate(end, Term::Ret);
        emitter
            .s
            .m
            .verify()
            .expect("pre-opt IR verify must pass for emit_bvh_boxes");
        emitter.s.finish()
    }

    /// Counts `FUNC_CODE_INST_PHI` (record code 16 inside `FUNCTION_BLOCK_ID`
    /// = 12) directly in the emitted DXIL LLVM 3.7 bitcode stream.
    fn count_dxil_phis(container_bytes: &[u8]) -> usize {
        let mut phis = 0usize;
        super::super::super::bitcode::for_each_record(container_bytes, |block_id, code, _| {
            if block_id == Some(12) && code == 16 {
                phis += 1;
            }
        });
        phis
    }

    fn validate_dxil_if_available(container: &mut [u8]) {
        if let Ok(mut v) = super::super::super::validator::Validator::load(None) {
            v.validate(container)
                .unwrap_or_else(|e| panic!("dxil.dll rejected bvh_boxes shader: {e}"));
        }
    }

    #[test]
    fn bvh_boxes_streaming_cuts_join_phis_24_to_8_and_validates_dxil() {
        // Before streaming: `join` merged 24 f32 box coordinates (24 PHIs
        // regardless of `sort`).
        // After streaming:
        // - `sort = true`:  4 i32 id PHIs + 4 f32 distance PHIs = 8 PHIs (-16, -66.7%).
        // - `sort = false`: 4 i32 id PHIs only = 4 PHIs (-20, -83.3%).
        let mut sorted = build_bvh_boxes_test_shader(true);
        let sorted_phis = count_dxil_phis(&sorted);
        assert_eq!(
            sorted_phis, 8,
            "streamed bvh_boxes (sort=true) must emit exactly 8 PHIs at join (down from 24)"
        );
        validate_dxil_if_available(&mut sorted);

        let mut unsorted = build_bvh_boxes_test_shader(false);
        let unsorted_phis = count_dxil_phis(&unsorted);
        assert_eq!(
            unsorted_phis, 4,
            "streamed bvh_boxes (sort=false) must emit exactly 4 PHIs at join (down from 24)"
        );
        validate_dxil_if_available(&mut unsorted);
    }

    /// IEEE-754 half-precision (`f16`) to `f32` decode matching DXIL
    /// `legacyF16ToF32` (op 131).
    fn f16_to_f32(h: u16) -> f32 {
        let sign = u32::from(h >> 15) << 31;
        let exp = u32::from((h >> 10) & 0x1F);
        let frac = u32::from(h & 0x3FF);
        let bits = if exp == 0 {
            if frac == 0 {
                sign
            } else {
                // Subnormal
                let mut e = 127 - 14;
                let mut m = frac;
                while (m & 0x400) == 0 {
                    m <<= 1;
                    e -= 1;
                }
                sign | (e << 23) | ((m & 0x3FF) << 13)
            }
        } else if exp == 31 {
            // Inf or NaN
            sign | (0xFF << 23) | (frac << 13)
        } else {
            sign | ((exp + (127 - 15)) << 23) | (frac << 13)
        };
        f32::from_bits(bits)
    }

    /// Encode normal/special `f32` into IEEE-754 `f16` for test vectors.
    fn f32_to_f16(v: f32) -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xFF) as i32;
        let frac = bits & 0x7F_FFFF;
        if exp == 255 {
            if frac == 0 {
                sign | 0x7C00
            } else {
                sign | 0x7E00 | ((frac >> 13) as u16 & 0x01FF)
            }
        } else if exp == 0 {
            sign
        } else {
            let e = exp - 127 + 15;
            assert!((1..=30).contains(&e), "test f16 out of normal range: {v}");
            sign | ((e as u16) << 10) | ((frac >> 13) as u16)
        }
    }

    /// DXIL `binary.f32` FMin (op 36) / FMax (op 35): IEEE minNum/maxNum
    /// (returns the non-NaN operand if only one is NaN).
    fn dxil_fmin(a: f32, b: f32) -> f32 {
        a.min(b)
    }
    fn dxil_fmax(a: f32, b: f32) -> f32 {
        a.max(b)
    }

    /// Exact reference model of the original unstreamed `bvh_boxes` algorithm.
    fn reference_bvh_boxes(
        kind: u32,
        extent: f32,
        origin: [f32; 3],
        inverse_raw: [f32; 3],
        node_words: &[u32; 32],
        sort: bool,
    ) -> [u32; 4] {
        let children = [node_words[0], node_words[1], node_words[2], node_words[3]];
        let mut coords = [0.0f32; 24];
        if kind == 5 {
            for n in 0..24 {
                coords[n] = f32::from_bits(node_words[4 + n]);
            }
        } else {
            for n in 0..24 {
                let w = node_words[4 + n / 2];
                let h = if n % 2 == 1 {
                    (w >> 16) as u16
                } else {
                    (w & 0xFFFF) as u16
                };
                coords[n] = f16_to_f32(h);
            }
        }
        let inverse = inverse_raw.map(|x| dxil_fmin(dxil_fmax(x, -f32::MAX), f32::MAX));
        let mut ids = [bvh::NONE; 4];
        let mut distances = [f32::INFINITY; 4];
        for n in 0..4 {
            let bx = &coords[6 * n..6 * n + 6];
            let (mut near, mut far) = ([0.0f32; 3], [0.0f32; 3]);
            for a in 0..3 {
                let low = (bx[a] - origin[a]) * inverse[a];
                let high = (bx[3 + a] - origin[a]) * inverse[a];
                near[a] = dxil_fmin(low, high);
                far[a] = dxil_fmax(low, high);
            }
            let enter = dxil_fmax(dxil_fmax(near[0], near[1]), near[2]);
            let leave = dxil_fmin(dxil_fmin(far[0], far[1]), far[2]);
            let from = dxil_fmax(enter, 0.0);
            let through = leave >= from;
            let before = enter < extent;
            let off = (bx[0].to_bits() & 0x7FFF_FFFF) > 0x7F80_0000;
            let hit = through && before && !off;
            ids[n] = if hit { children[n] } else { bvh::NONE };
            distances[n] = if hit { enter } else { f32::INFINITY };
        }
        if sort {
            for (a, b) in [(0, 1), (2, 3), (0, 2), (1, 3), (1, 2)] {
                if distances[b] < distances[a] {
                    distances.swap(a, b);
                    ids.swap(a, b);
                }
            }
        }
        ids
    }

    fn pack_f32_node(children: [u32; 4], boxes: [[f32; 6]; 4]) -> [u32; 32] {
        let mut w = [0u32; 32];
        w[..4].copy_from_slice(&children);
        for n in 0..4 {
            for k in 0..6 {
                w[4 + 6 * n + k] = boxes[n][k].to_bits();
            }
        }
        w
    }

    fn pack_f16_node(children: [u32; 4], boxes: [[f32; 6]; 4]) -> [u32; 32] {
        let mut w = [0u32; 32];
        w[..4].copy_from_slice(&children);
        let mut halves = [0u16; 24];
        for n in 0..4 {
            for k in 0..6 {
                halves[6 * n + k] = f32_to_f16(boxes[n][k]);
            }
        }
        for i in 0..12 {
            w[4 + i] = u32::from(halves[2 * i]) | (u32::from(halves[2 * i + 1]) << 16);
        }
        w
    }

    struct BoxCase {
        name: &'static str,
        kind: u32,
        extent: f32,
        origin: [f32; 3],
        dir: [f32; 3],
        inv: [f32; 3],
        node: [u32; 32],
        expect_sorted: [u32; 4],
        expect_unsorted: [u32; 4],
    }

    fn edge_cases() -> Vec<BoxCase> {
        let c = [0x10u32, 0x20, 0x30, 0x40];
        let miss_box = [10.0, 10.0, 10.0, 11.0, 11.0, 11.0];
        let box_at = |z0: f32, z1: f32| [-1.0, -1.0, z0, 1.0, 1.0, z1];
        let ray_z = ([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [f32::INFINITY, f32::INFINITY, 1.0]);
        let neg_zero_ray = (
            [-0.0, -0.0, -0.0],
            [-0.0, -0.0, 1.0],
            [f32::NEG_INFINITY, f32::NEG_INFINITY, 1.0],
        );

        let f32_unsorted_4 = [box_at(8.0, 9.0), box_at(2.0, 3.0), box_at(6.0, 7.0), box_at(4.0, 5.0)];
        let f32_tie = [box_at(5.0, 6.0), box_at(2.0, 3.0), box_at(2.0, 4.0), box_at(2.0, 5.0)];
        let f32_nan_min_x = [
            [f32::NAN, -1.0, 1.0, 1.0, 1.0, 2.0],
            box_at(3.0, 4.0),
            [-1.0, f32::NAN, 1.0, 1.0, 1.0, 2.0],
            box_at(1.0, 2.0),
        ];
        let f32_tmax_and_behind = [
            box_at(-5.0, -1.0), // behind ray (leave < 0 -> miss)
            box_at(-2.0, 1.0),  // origin inside (enter=-2, leave=1 >= 0 -> hit, dist=-2)
            box_at(5.0, 6.0),   // enter == extent (5.0 < 5.0 is false -> miss!)
            box_at(4.5, 6.0),   // enter < extent (4.5 < 5.0 -> hit, dist=4.5)
        ];
        let f32_empty_children = [box_at(4.0, 5.0), box_at(1.0, 2.0), box_at(2.0, 3.0), miss_box];
        let f32_on_face = [
            [0.0, 0.0, 2.0, 1.0, 1.0, 3.0], // origin exactly on min_x=0, min_y=0 with dir=(0,0,1)
            miss_box,
            [0.0, 0.0, 1.0, 1.0, 1.0, 2.0],
            miss_box,
        ];

        vec![
            BoxCase {
                name: "f32_all_miss",
                kind: 5,
                extent: 100.0,
                origin: ray_z.0,
                dir: ray_z.1,
                inv: ray_z.2,
                node: pack_f32_node(c, [miss_box; 4]),
                expect_sorted: [bvh::NONE; 4],
                expect_unsorted: [bvh::NONE; 4],
            },
            BoxCase {
                name: "f32_four_hits_sort_order",
                kind: 5,
                extent: 100.0,
                origin: ray_z.0,
                dir: ray_z.1,
                inv: ray_z.2,
                node: pack_f32_node(c, f32_unsorted_4),
                expect_sorted: [0x20, 0x40, 0x30, 0x10],
                expect_unsorted: [0x10, 0x20, 0x30, 0x40],
            },
            BoxCase {
                name: "f16_four_hits_sort_order",
                kind: 4,
                extent: 100.0,
                origin: ray_z.0,
                dir: ray_z.1,
                inv: ray_z.2,
                node: pack_f16_node(c, f32_unsorted_4),
                expect_sorted: [0x20, 0x40, 0x30, 0x10],
                expect_unsorted: [0x10, 0x20, 0x30, 0x40],
            },
            BoxCase {
                name: "f32_tie_break_matches_sorting_network",
                kind: 5,
                extent: 100.0,
                origin: ray_z.0,
                dir: ray_z.1,
                inv: ray_z.2,
                node: pack_f32_node(c, f32_tie),
                expect_sorted: [0x20, 0x40, 0x30, 0x10],
                expect_unsorted: [0x10, 0x20, 0x30, 0x40],
            },
            BoxCase {
                name: "f16_tie_break_matches_sorting_network",
                kind: 4,
                extent: 100.0,
                origin: ray_z.0,
                dir: ray_z.1,
                inv: ray_z.2,
                node: pack_f16_node(c, f32_tie),
                expect_sorted: [0x20, 0x40, 0x30, 0x10],
                expect_unsorted: [0x10, 0x20, 0x30, 0x40],
            },
            BoxCase {
                name: "f32_nan_min_x_and_other_axis_rejected",
                kind: 5,
                extent: 100.0,
                origin: ray_z.0,
                dir: ray_z.1,
                inv: ray_z.2,
                node: pack_f32_node(c, f32_nan_min_x),
                expect_sorted: [0x40, 0x20, bvh::NONE, bvh::NONE],
                expect_unsorted: [bvh::NONE, 0x20, bvh::NONE, 0x40],
            },
            BoxCase {
                name: "f16_nan_min_x_and_other_axis_rejected",
                kind: 4,
                extent: 100.0,
                origin: ray_z.0,
                dir: ray_z.1,
                inv: ray_z.2,
                node: pack_f16_node(c, f32_nan_min_x),
                expect_sorted: [0x40, 0x20, bvh::NONE, bvh::NONE],
                expect_unsorted: [bvh::NONE, 0x20, bvh::NONE, 0x40],
            },
            BoxCase {
                name: "f32_tmax_exact_and_behind_and_inside",
                kind: 5,
                extent: 5.0,
                origin: ray_z.0,
                dir: ray_z.1,
                inv: ray_z.2,
                node: pack_f32_node(c, f32_tmax_and_behind),
                expect_sorted: [0x20, 0x40, bvh::NONE, bvh::NONE],
                expect_unsorted: [bvh::NONE, 0x20, bvh::NONE, 0x40],
            },
            BoxCase {
                name: "f32_neg_zero_on_face_pos_inf_inv_clamped_hits",
                kind: 5,
                extent: 10.0,
                origin: neg_zero_ray.0,
                dir: ray_z.1,
                inv: ray_z.2,
                node: pack_f32_node(c, f32_on_face),
                expect_sorted: [0x30, 0x10, bvh::NONE, bvh::NONE],
                expect_unsorted: [0x10, bvh::NONE, 0x30, bvh::NONE],
            },
            BoxCase {
                name: "f32_neg_zero_on_face_neg_inf_inv_clamped_misses",
                kind: 5,
                extent: 10.0,
                origin: neg_zero_ray.0,
                dir: neg_zero_ray.1,
                inv: neg_zero_ray.2,
                node: pack_f32_node(c, f32_on_face),
                expect_sorted: [bvh::NONE; 4],
                expect_unsorted: [bvh::NONE; 4],
            },
            BoxCase {
                name: "f32_empty_child_slots",
                kind: 5,
                extent: 10.0,
                origin: ray_z.0,
                dir: ray_z.1,
                inv: ray_z.2,
                node: pack_f32_node([0x10, bvh::NONE, 0x30, bvh::NONE], f32_empty_children),
                expect_sorted: [bvh::NONE, 0x30, 0x10, bvh::NONE],
                expect_unsorted: [0x10, bvh::NONE, 0x30, bvh::NONE],
            },
        ]
    }

    #[test]
    fn bvh_boxes_bit_exact_semantics_edge_cases() {
        let cases = edge_cases();
        // 1. Verify software reference matches every expected edge case.
        for tc in &cases {
            let ref_sorted =
                reference_bvh_boxes(tc.kind, tc.extent, tc.origin, tc.inv, &tc.node, true);
            assert_eq!(ref_sorted, tc.expect_sorted, "ref sorted mismatch: {}", tc.name);
            let ref_unsorted =
                reference_bvh_boxes(tc.kind, tc.extent, tc.origin, tc.inv, &tc.node, false);
            assert_eq!(
                ref_unsorted, tc.expect_unsorted,
                "ref unsorted mismatch: {}",
                tc.name
            );
        }

        // 2. On Windows with a SM 6.6 D3D12 adapter, dispatch the ACTUAL
        //    emitted DXIL compute shaders (both `sort=true` and `sort=false`)
        //    on the GPU and assert 100% bit-exact output for every edge case.
        #[cfg(windows)]
        {
            use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
            use windows::Win32::Graphics::Direct3D12::*;
            use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

            let mut device: Option<ID3D12Device> = None;
            // SAFETY: probe default D3D12 adapter.
            if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_err() {
                return;
            }
            let Some(device) = device else { return };
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            // SAFETY: valid CheckFeatureSupport call.
            if unsafe {
                device.CheckFeatureSupport(
                    D3D12_FEATURE_SHADER_MODEL,
                    (&raw mut sm).cast(),
                    size_of_val(&sm) as u32,
                )
            }
            .is_err()
                || sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0
            {
                return;
            }

            let make_buf = |bytes: u64, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES| {
                let props = D3D12_HEAP_PROPERTIES {
                    Type: heap,
                    ..Default::default()
                };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bytes,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: if heap == D3D12_HEAP_TYPE_DEFAULT {
                        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                    } else {
                        D3D12_RESOURCE_FLAG_NONE
                    },
                    ..Default::default()
                };
                let mut r: Option<ID3D12Resource> = None;
                // SAFETY: valid D3D12 buffer creation.
                unsafe {
                    device.CreateCommittedResource(
                        &props,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        state,
                        None,
                        &mut r,
                    )
                }
                .expect("CreateCommittedResource");
                r.expect("buffer")
            };

            let transition =
                |r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES| {
                    D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            Transition: std::mem::ManuallyDrop::new(
                                D3D12_RESOURCE_TRANSITION_BARRIER {
                                    // SAFETY: borrowed pointer outlived by command list execution.
                                    pResource: unsafe { std::mem::transmute_copy(r) },
                                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                    StateBefore: from,
                                    StateAfter: to,
                                },
                            ),
                        },
                    }
                };

            let params = [
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR {
                            ShaderRegister: 0,
                            RegisterSpace: super::super::super::ROOT_CBV_SPACE,
                        },
                    },
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR {
                            ShaderRegister: 0,
                            RegisterSpace: super::super::super::ROOT_CBV_SPACE,
                        },
                    },
                },
            ];
            let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                ..Default::default()
            };
            let mut blob = None;
            let mut err_blob = None;
            // SAFETY: valid root signature serialization.
            unsafe {
                D3D12SerializeRootSignature(
                    &rs_desc,
                    D3D_ROOT_SIGNATURE_VERSION_1,
                    &mut blob,
                    Some(&mut err_blob),
                )
            }
            .expect("D3D12SerializeRootSignature");
            let blob = blob.expect("root sig blob");
            // SAFETY: valid root signature creation.
            let root_sig: ID3D12RootSignature = unsafe {
                device.CreateRootSignature(
                    0,
                    std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    ),
                )
            }
            .expect("CreateRootSignature");

            // Pack all cases into one SRV upload buffer (192 bytes per case).
            let mut input_dwords = Vec::with_capacity(cases.len() * 48);
            for tc in &cases {
                let hdr: [u32; 16] = [
                    tc.kind,
                    tc.extent.to_bits(),
                    tc.origin[0].to_bits(),
                    tc.origin[1].to_bits(),
                    tc.origin[2].to_bits(),
                    tc.dir[0].to_bits(),
                    tc.dir[1].to_bits(),
                    tc.dir[2].to_bits(),
                    tc.inv[0].to_bits(),
                    tc.inv[1].to_bits(),
                    tc.inv[2].to_bits(),
                    0,
                    0,
                    0,
                    0,
                    0,
                ];
                input_dwords.extend_from_slice(&hdr);
                input_dwords.extend_from_slice(&tc.node);
            }
            let in_bytes = (input_dwords.len() * 4) as u64;
            let out_bytes = (cases.len() * 16) as u64;
            let in_buf = make_buf(
                in_bytes,
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            // SAFETY: upload buffer map & write.
            unsafe {
                let mut ptr = std::ptr::null_mut();
                in_buf.Map(0, None, Some(&mut ptr)).expect("Map input");
                std::ptr::copy_nonoverlapping(
                    input_dwords.as_ptr(),
                    ptr.cast::<u32>(),
                    input_dwords.len(),
                );
                in_buf.Unmap(0, None);
            }
            let out_gpu = make_buf(
                out_bytes,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let out_read = make_buf(
                out_bytes,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );

            // SAFETY: standard D3D12 queue / allocator / list / fence setup.
            let queue: ID3D12CommandQueue = unsafe {
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
            }
            .expect("CreateCommandQueue");
            let alloc: ID3D12CommandAllocator = unsafe {
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            }
            .expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList = unsafe {
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
            }
            .expect("CreateCommandList");
            unsafe { list.Close() }.expect("Close initial list");
            let fence: ID3D12Fence =
                unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("CreateFence");
            let mut fence_val = 0u64;

            for sort in [true, false] {
                let mut dxil = build_bvh_boxes_test_shader(sort);
                validate_dxil_if_available(&mut dxil);
                let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(root_sig.clone())),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: dxil.as_ptr().cast(),
                        BytecodeLength: dxil.len(),
                    },
                    ..Default::default()
                };
                // SAFETY: valid compute PSO creation.
                let pso: ID3D12PipelineState =
                    unsafe { device.CreateComputePipelineState(&pso_desc) }
                        .expect("CreateComputePipelineState");
                // SAFETY: drop cloned ManuallyDrop root signature handle.
                unsafe { std::mem::ManuallyDrop::drop(&mut { pso_desc.pRootSignature }) };

                // SAFETY: record and execute compute dispatch.
                unsafe {
                    alloc.Reset().expect("Reset alloc");
                    list.Reset(&alloc, &pso).expect("Reset list");
                    list.SetComputeRootSignature(&root_sig);
                    list.SetComputeRootShaderResourceView(0, in_buf.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(1, out_gpu.GetGPUVirtualAddress());
                    list.Dispatch(cases.len() as u32, 1, 1);
                    let to_copy = [transition(
                        &out_gpu,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )];
                    list.ResourceBarrier(&to_copy);
                    list.CopyResource(&out_read, &out_gpu);
                    let back_uav = [transition(
                        &out_gpu,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    )];
                    list.ResourceBarrier(&back_uav);
                    list.Close().expect("Close list");
                    queue.ExecuteCommandLists(&[Some(list.clone().into())]);
                    fence_val += 1;
                    queue.Signal(&fence, fence_val).expect("Signal");
                    while fence.GetCompletedValue() < fence_val {
                        std::thread::yield_now();
                    }

                    let mut ptr = std::ptr::null_mut();
                    out_read
                        .Map(0, None, Some(&mut ptr))
                        .expect("Map readback");
                    let got = std::slice::from_raw_parts(ptr.cast::<u32>(), cases.len() * 4);
                    for (idx, tc) in cases.iter().enumerate() {
                        let actual = [
                            got[idx * 4],
                            got[idx * 4 + 1],
                            got[idx * 4 + 2],
                            got[idx * 4 + 3],
                        ];
                        let expected = if sort {
                            tc.expect_sorted
                        } else {
                            tc.expect_unsorted
                        };
                        assert_eq!(
                            actual, expected,
                            "GPU DXIL bit-exact mismatch (sort={sort}) for case {}",
                            tc.name
                        );
                    }
                    out_read.Unmap(0, None);
                }
            }
        }
    }
}
