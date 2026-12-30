// sun_leaf_alpha.hlsli: an alpha test for the sun's shadow rays that the console code does not have, used
// by the replacements of the twenty RTShadowTrace32HQ / RTShadowTrace32TemporalHQ programs (the sun's
// ray-traced shadows above the title's own setting).
//
// What the console does (every candidate body of those programs; the reading is in the note above
// candidate_decision in e8c962358d862e3f.compute.hlsl): for a non-opaque candidate with the hit record
// r = (instance +52 & 0x3FFF) + the triangle's geometry index of the 116-byte records R,
// - R[r] +4 bit 5 set: the material's texture at a UV made from the candidate's world position decides;
// - else R[r] & 7 == 3: the candidate commits, the whole triangle;
// - else it is rejected.
// No body reads the triangle's own texture coordinates, so a leaf card of the second kind shadows as its
// whole triangles. The local lights' programs do read them (trace_shadow_rays.hlsli, alpha test 1).
//
// What this adds: sun_leaf_alpha() is called where a body takes the second path and has found
// R[r] & 7 == 3, and the candidate commits only if it also passes. It is alpha test 1 of
// shadow_rays_body_at() in trace_shadow_rays.hlsli on the same record, with the same reads:
// - no test, the console's commit stands, where R[r] & 0x3C000 is not 0 or R[r] +84 (the threshold) is
//   not above 0: the cases in which that body runs no alpha test either;
// - the triangle's three vertices from the buffer at R[r] +12 by the candidate's primitive index (the
//   primitive's word: three 7-bit places in its cluster's list of 16-bit vertex numbers), their order
//   by R[r] +4 bit 6;
// - each vertex's UV from the buffer at R[r] +16: its stream word +12 gives the kind (2: two floats;
//   else two signed 16-bit fractions times the scale at +124), the stride and the first byte;
// - the UV at the candidate's barycentrics, times and plus R[r] +68..+83, into the texture at R[r] +52;
//   the candidate passes where its alpha (channel 4) is at least R[r] +84.
// So far the test can only take shadow away from a triangle the console shadows whole.
//
// What this adds for the third path: in the twenty programs the same test also decides a candidate of any
// other kind (R[r] & 7 != 3), which the console's body rejects, where the test is one the local lights'
// body would make (R[r] & 0x3C000 is 0 and R[r] +84 is above 0): such a candidate commits where its alpha
// passes. That adds shadow the console's sun code does not cast: a cut-out that is not of kind 3 shadows
// by its alpha, as it does from a local light. A candidate of another kind for which no test is made
// stays rejected (the local lights' body commits it whole where R[r] +84 is not above 0; that is not
// taken over: a see-through triangle without a test would shadow as a solid one). The first path is
// untouched.
//
// Which see-through hits the third path counts: those the game's own alpha pass counts (3d121c93c7f9a057,
// GatherAlphaVBuffer, the candidate body of its site 1, which traces with no culling): a hit on the
// triangle's front face unless R[r] bit 9 is set, one on its back face only where bit 8 is set and bit 9 is
// not. Bit 8 is the material's two-sidedness. Counted in play (RTX 4090, RT sun shadows Ultra), 99% or more
// of the third path's commits on a grating and on a fence grating had it set, and 99.5% or more of those on
// a road marking had it clear (each looked at alone, then the fence with a marking beside it). A decal's
// front faces out from the surface it lies on, so the sun's ray from that surface meets its back: a
// one-sided decal no longer shadows the road under it, and a two-sided cut-out (a fence, a grating) shadows
// from either side as before. The candidate's face comes from the program's loop (sun_note_front, in its
// test before the site's body).
//
// Departures from trace_shadow_rays.hlsli's test, all ours:
// - the texture's level is 0. The local lights' level rises with the ray's t by a factor of their pass
//   (ShadowRaysPass.lod_scale), which the sun's programs do not have;
// - the sampler is the body's own (the one of its first path), and the UV is taken into 0..1 before the
//   sample, as the local lights' sampler would repeat it: the body's sampler words are not read;
// - alpha test 2 (R[r] bit 18: a second texture through a palette of the local lights' pass, table
//   slot 0 +0x1C0) is not made: where the sun's pass has that palette is not read, so such a candidate
//   is decided by test 1 alone.
// Not established: that every record that reaches the test names buffers and a texture as the local
// lights' body expects (it makes the same reads for any record that passes the two conditions above,
// whatever its low bits, but its rays take instances by another mask, 0xD5, than the sun's, 0xE5 near
// and 0xA0 far); what the kinds other than 3 are, and so what now shadows that did not; nothing here was
// run on a card.
//
// A block of leaves keeps its ray rate: an addition of ours to the other side of the same twenty programs,
// the flags they leave for the next frame.
// What the console does: a program's groups are 32 lanes, 8x4 pixels, and each writes flags for the 8x8
// pixel block it lies in (the texture at the pass table +352). Bit 4, the value 16, is the mark of leaves:
// a lane of the group hit something, and no lane's hit is of a record that is not a leaf's
// (3 == (R[r] & 23)); lanes that hit nothing do not count. The pass that classes the 16 pixel tiles of the
// next frame (9991e29feaa26e3e) reads the flags of the four blocks a tile reprojects to. Where all four
// carry the mark and bit 27 of its feature word (the first word of the buffer at its table +448) is set,
// it lowers the tile's rays: to the class 48, which is also the class of a tile whose four blocks are all
// lit or all in shadow (bits 32 and 128, under bit 26), or, under two further conditions, to the class 16.
// The classes are read as one pixel in eight and one in two a frame, the other pixels keeping what they
// had.
// What that does to a tree: where the tree moves every frame, a pixel of its leaves' shadow is traced
// again only on its turn, and a tile joins and leaves the class as one ray hits a branch or does not. With
// sun_alpha_commits above, leaves no longer shadow as whole triangles, so a tile of leaves is not the
// blot that so few rays could draw: it holds the detail that moves.
// What this adds: SUN_LEAF_BLOCK_MARK, below, is what the twenty programs write for the mark, and it is 0.
// The mark is never set, so the classing pass takes a block of leaves as any other block; its other rules,
// the uniform one among them, are untouched, and so is each program's test for the mark.
// Not established: that bit 27 is set in play, and so that these classes are what a player sees as tree
// shadows that move slower than their trees (it is what the code does where the bit is set; the other
// reading is that the game refreshes a tree's ray-traced shape only every few frames, which this does not
// touch); that no other pass reads the mark; what the rays now traced under trees cost; nothing here was
// run on a card.
//
// Needs, from the file that includes it: view_heap_layout.hlsli (NULL_SLOT, TITLE_LIMIT) and
// `view_shifts`, the program's t253 space1. It binds nothing of its own: the heap views are read as
// the bodies already read them (README "Descriptors"), buffers raw, and the sampler is the body's.

#ifndef LARP_SUN_LEAF_ALPHA_INCLUDED
#define LARP_SUN_LEAF_ALPHA_INCLUDED

// What the twenty programs write for the mark of a block of leaves, bit 4 of the block's flags, where the
// console writes 16u ("A block of leaves keeps its ray rate" above).
static const uint SUN_LEAF_BLOCK_MARK = 0u;

// The face of the candidate the program's loop is testing (RayQuery CandidateTriangleFrontFace), noted in its
// test before the site's body runs; read by the third path (sun_alpha_commits).
static bool sun_cand_front = true;

bool sun_note_front(bool front)
{
    sun_cand_front = front;
    return true;
}

ByteAddressBuffer sun_leaf_raw(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
Texture2D<float4> sun_leaf_tex(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }

// raw_window (descriptor/host.rs) starts a raw view 0, 4, 8 or 12 bytes
// before the data. Add that shift once per view. The slots are already
// bounded by NULL_SLOT or TITLE_LIMIT. Only the primitive and index list
// offsets can reach the translation's cap. Clamp those before shifting.
uint sun_leaf_shift(uint slot)
{
    return view_shifts.Load(slot * 4u);
}

uint sun_leaf_slot(uint word)
{
    return min(word & 0x07ffffffu, TITLE_LIMIT);
}

// One of the cluster's 16-bit indices. Keep the original sign-bit mask,
// dword alignment and half selection even for a wrapped list offset.
uint sun_leaf_vertex(ByteAddressBuffer geometry, uint shift, uint at)
{
    uint w = geometry.Load(shift + min(at & 0x7ffffffcu, 2147483584u));
    return (1u == (1u & (at >> 1u))) ? (w >> 16u) : (65535u & w);
}

// Each vertex is 16 bits, stride <= 60, first <= 0x1fffffc. Both dwords
// of a float pair are aligned and well below the cap. For packed UVs
// fetch just the original single dword and preserve the precise decode.
float2 sun_leaf_uv(ByteAddressBuffer uvs, uint at, bool floats, float scale)
{
    if (floats)
    {
        return asfloat(uvs.Load2(at));
    }
    uint w = uvs.Load(at);
    precise float x = float(int(uint(int((w & 65535u) << 16u) >> int(16u)))) / 32767.0f;
    precise float y = float(int(uint(int(((w >> 16u) & 65535u) << 16u) >> int(16u)))) / 32767.0f;
    precise float u = scale * max(x, -1.0f);
    precise float v = scale * max(y, -1.0f);
    return float2(u, v);
}

// Whether a candidate of the body's second or third path (R[r] +4 bit 5 clear) commits. `whole`: the
// console's own decision, R[r] & 7 == 3, which stands where no alpha test is made; where one is made the
// candidate commits where its triangle's alpha passes, whatever `whole` is. `records`: the view heap slot
// of R as the body has it; `at`: 116 r, the record's byte offset in R; `primitive` and `bary`: the
// candidate's primitive index and barycentrics; `s`: the body's sampler. The header says what is read and
// what differs from the local lights' test.
bool sun_alpha_commits(bool whole, uint records, uint at, uint primitive, float2 bary, SamplerState s)
{
    // All sites use 116 * (geometry's low 24 bits + contribution's low
    // 14 bits), so even the last field at +84 is below 2147483584.
    ByteAddressBuffer material = sun_leaf_raw(records);
    uint recordAt = at + sun_leaf_shift(records);
    uint kinds = material.Load(recordAt);
    float threshold = asfloat(material.Load(recordAt + 84u));
    if ((0u != (245760u & kinds)) || !(0.0f < threshold))
    {
        return whole;
    }
    // The third path counts a see-through hit as the game's alpha pass does (header): never with R[r] bit 9,
    // and on the triangle's back face only where the material is two-sided (bit 8).
    if (!whole && ((0u != (512u & kinds)) || (!sun_cand_front && (0u == (256u & kinds)))))
    {
        return false;
    }
    // The triangle's vertices: the primitive's word p of the buffer at R[r] +12, whose cluster header
    // (two dwords at 12 + (p >> 17 & 0x7FF0)) places the cluster's list of 16-bit vertex numbers.
    uint2 streams = material.Load2(recordAt + 12u);
    uint geomSlot = sun_leaf_slot(streams.x);
    ByteAddressBuffer geometry = sun_leaf_raw(NonUniformResourceIndex(geomSlot));
    uint geomShift = sun_leaf_shift(geomSlot);
    uint2 head = geometry.Load2(geomShift);
    uint words = ((head.x << 4u) & 2097136u) | 12u;
    uint p = geometry.Load(geomShift + min((primitive << 2u) + words, 2147483584u));
    uint cluster = 12u + (32752u & (p >> 17u));
    uint2 pair = geometry.Load2(geomShift + cluster);
    uint list = (words + (head.y << 2u)) + ((((pair.x << 2u) & 65536u) | (65535u & pair.y)) << 1u);
    uint corner0 = sun_leaf_vertex(geometry, geomShift, list + (254u & (p << 1u)));
    uint corner1 = sun_leaf_vertex(geometry, geomShift, list + (254u & (p >> 6u)));
    uint corner2 = sun_leaf_vertex(geometry, geomShift, list + (254u & (p >> 13u)));
    bool swapped = 1u == (1u & (material.Load(recordAt + 4u) >> 6u));
    // Their UVs: the stream word of the buffer at R[r] +16.
    uint uvSlot = sun_leaf_slot(streams.y);
    ByteAddressBuffer uvs = sun_leaf_raw(NonUniformResourceIndex(uvSlot));
    uint uvShift = sun_leaf_shift(uvSlot);
    uint stream = uvs.Load(uvShift + 12u);
    bool floats = 2u == (15u & stream);
    uint stride = 60u & (stream >> 3u);
    uint first = uvShift + (33554428u & (stream >> 7u));
    float scale = floats ? 0.0f : asfloat(uvs.Load(uvShift + 124u));
    float2 uv0 = sun_leaf_uv(uvs, (swapped ? corner2 : corner0) * stride + first, floats, scale);
    float2 uv1 = sun_leaf_uv(uvs, corner1 * stride + first, floats, scale);
    float2 uv2 = sun_leaf_uv(uvs, (swapped ? corner0 : corner2) * stride + first, floats, scale);
    // The candidate's UV (the weights 1 - I - J, I, J), through the record's scale and offset.
    precise float w1 = 1.0f - bary.x;
    precise float w0 = w1 - bary.y;
    precise float u01 = (w0 * uv0.x) + (bary.x * uv1.x);
    precise float v01 = (w0 * uv0.y) + (bary.x * uv1.y);
    precise float u = (bary.y * uv2.x) + u01;
    precise float v = (bary.y * uv2.y) + v01;
    float4 fit = asfloat(material.Load4(recordAt + 68u));
    precise float tu = (fit.x * u) + fit.z;
    precise float tv = (fit.y * v) + fit.w;
    uint image = sun_leaf_slot(material.Load(recordAt + 52u));
    // The local lights' sampler repeats the texture (07c93bfb77fecebb.compute.interface: the address bits
    // of s0's first word are 0). What the body's sampler does outside 0..1 is not read, so the UV is taken
    // into 0..1 here.
    float2 wrapped = float2(tu - floor(tu), tv - floor(tv));
    float alpha = sun_leaf_tex(NonUniformResourceIndex(image)).SampleLevel(s, wrapped, 0.0f).w;
    return alpha >= threshold;
}

// The test for a candidate the console's body commits whole (R[r] & 7 == 3) and for no other: whether it
// passes its triangle's alpha test, or no test is made.
bool sun_leaf_alpha(uint records, uint at, uint primitive, float2 bary, SamplerState s)
{
    return sun_alpha_commits(true, records, at, primitive, bary, s);
}

#endif
