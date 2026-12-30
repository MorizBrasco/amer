// sun_rr.hlsli: the sun's shadow while DLSS Ray Reconstruction takes the frame, an addition of ours and not
// the console's, used by the replacements of the eight full-rate sun shadow programs:
// RTShadowTrace32TemporalHQ and RTShadowTrace32HQ in their plain, _Tiled, FarOnly and _TiledFarOnly forms;
// and, through the _Tiled and _TiledFarOnly forms of RTShadowTrace32TemporalHQ, by the two tiled half-rate
// programs, which run their code (ffd9788ba9fec033.compute.hlsl, a41f0b553a07e79d.compute.hlsl).
//
// What the console does with a pixel's sun visibility (read in these programs and in the translations of
// the passes that follow them):
// - a TemporalHQ program keeps a mean of a pixel's last results: count = min(1 + history's count, cap),
//   value = history + (this frame's - history) / count, the cap 4, or 1 for the pixels the program itself
//   takes no history for;
// - every program writes, for each 8 x 8 block, the width the passes after it blur the block's pixels
//   with: float4(width, 0 where the block is all lit or all shadowed else 1, width, width), the width in
//   pixels / 48, wider the shorter the history. Those passes (a 3 x 3 tent of the widths, then three
//   filter passes) store a pixel unchanged where its width is under half a pixel;
// - a pixel's ray goes toward the point of the sun's disc its noise picks: a 128 x 128 pattern over the
//   screen in 8 slices, the frame's slice (frame & 7), but always slice 0 in a block whose flags have bit 1
//   as the program finds them. There every frame's rays are the same, and the pattern they leave in the
//   picture is for the blur to smooth.
// The lighting gets the blurred mean.
//
// What this changes, only while Ray Reconstruction takes the frames (sun_rr): the cap is 1, so a pixel
// takes this frame's result alone; the width written is 0, so the passes after it change nothing; each
// pixel draws its own texel of the noise each frame (sun_rr_noise), because a pattern that is the same every
// frame, or over the screen, is not noise to a denoiser that works over space and time, it is a picture, and
// without the blur it would stand in every soft shadow (sun_rr_same_noise still gives every block the frame's
// slice, which the drawn texel does not read); and a pixel's three extra rays (sun_supersample.hlsli) are its
// own point of the sun's disc turned round the disc's centre, not its neighbours' points (sun_rr_turn). The
// lighting then gets each pixel's result of this frame, not averaged and not blurred, and Ray
// Reconstruction, which is a denoiser of its own over space and time, gets the samples and not a picture
// another denoiser has already made of them (NVIDIA's DLSS-RR guide, 3.5: it "allows turning off other
// denoising passes"). Without Ray Reconstruction nothing changes: the word below is 0.
//
// Why each pixel draws its own texel: NVIDIA's DLSS-RR guide (version 08, 3.5) has Ray Reconstruction take
// samples with "minimal correlation both spatially and temporally", from a hash of good quality and white
// noise, and lists "sharing of sampling patterns across the screen" among what to avoid. The console's
// pattern is shared both ways: one 128 x 128 square over the whole screen, and 8 slices in turn, which come
// round in step with the camera's jitter (with Ray Reconstruction the layer has the title use 32 jitter
// phases or more, crate::rr::jitter_phases, a multiple of 8), so a ray's coin toss at a soft edge can look
// like a detail of the surface that the jitter keeps finding where it was. The fourth version of this header
// moved the pattern each frame, so a pixel's draws no longer came round, but each frame was still one
// pattern over the screen. So while Ray Reconstruction takes the frames each pixel's texel is drawn from the
// whole table (sun_rr_noise): xxHash32 of the pixel's x and y and the frame's seed, which the layer writes
// (crates/larp-gpu/src/rr/sun.rs), the hash the guide gives as its example. The texels are the console's;
// only which one a pixel takes is ours. Where the console has a pixel take the texel of another pixel of its
// 2 x 2 quad (the first texel of a pixel whose depth is 0, beside one whose depth is not, in two of the three
// copies of the code), the hash is of that pixel's x and y, so the two still take the same texel.
//
// Why the extra rays turn: sun_supersample.hlsli traces three more rays a pixel, toward the points of the
// disc the next three active lanes of the wave drew. A wave of 32 is a tile of 8 by 4 pixels, so those are
// mostly the next three pixels of the row: two pixels side by side share three of their four directions, and
// what each gets is a mean over a run of about four pixels, a pattern of the screen again. So while Ray
// Reconstruction takes the frames the three are the pixel's own point turned round the disc's centre, a
// quarter, a half and three quarters of a turn (sun_rr_turn, which the sites of the eight programs reach
// through sun_ss_direction with the word). Each is a point of the disc as likely as the pixel's own, so the
// mean of the four is still the disc's visibility on average, and no two pixels share a ray. The centre is
// the program's own for the pixel's ray: of the sum the program makes the ray's direction from, the part
// along the light's axis (its rows' z, negated, times the cosine the program takes for the point), which the
// replacement names at each site; the rest is the point's offset along the two tangent rows.
//
// Why not the lower rates' own code: the twelve RTShadowTrace32TemporalHQ_OneOver{2,4,8}RPP programs trace
// one pixel in two, four or eight of a tile each frame and give the others their history as it stands, so
// what they store is not a sample of this frame. The fourth version of this header took their mean and
// blur off too, and with nothing to move them those pixels stood still on the ground while a shadow's
// caster moved, and whatever moved under them (its history refused) showed one raw ray spread over two,
// four or eight pixels: the static seen on a walking character. So the passes that sort the screen's tiles
// by ray rate give every traced tile the class of level 0, the fullest rate, with Ray Reconstruction or
// without it (their rules in crates/larp-shader/src/emit/by_hash/code.rs, 67353810417f6c19 and
// 4e9b58cc637d9272). Which program takes that class is the CPU's choice, in its dispatch's constants: in a
// run of December 15 (DLSS Ultra Quality) it was RTShadowTrace32TemporalHQ_OneOver2RPP_Tiled, and none of
// the eight ran. So that program and its far-only form run the code of their full-rate siblings, which
// traces every pixel of their tiles, and take this header with it. A tile that still reaches another
// lower-rate program keeps the console's mean and blur.
//
// The word: user-data dword 0, which none of the eight programs reads (they read dwords 4 and up), nor do
// the two half-rate ones in their own code. The layer writes SUN_RR_ON there for these ten programs while
// the last upscaler dispatch was Ray Reconstruction's, and 0 while it was not (crates/larp-gpu/src/rr/sun.rs).
// The seed: user-data dword 1, which none of them reads either. The layer writes the frame's there for the
// same ten programs while it writes SUN_RR_ON, 0 while it writes 0: a count of upscaler dispatches, a new
// value each frame.
//
// Of what these programs write, the pass that classes the screen's tiles for the next frame reads the flags
// they store for each 8 x 8 block (bit 7 all shadowed, bit 5 all lit, bit 4 a block of leaves, bit 1 from a
// test of the block's own), at where the block was a frame before (9991e29feaa26e3e, in the translations a
// run saved). None of the flags is made from the cap, the width or the noise's slice. A block is all lit or
// all shadowed where this frame's results agree; it took the means to agree before.
//
// Not established (nothing here was run on a card):
// - that the full-rate code runs in the half-rate programs' dispatches as the code reads: each of their
//   groups running two of the full-rate program's, with the same bindings, user data, tile lists and
//   outputs (ffd9788ba9fec033.compute.hlsl);
// - how Ray Reconstruction takes the hashed texels and the turned rays where a shadow's edge is soft: that
//   they settle where the console's 8 slices in turn, and the fourth version's moved pattern, left static is
//   what a run is to show;
// - that the table's texels are points spread evenly over the disc: the console made them for a pattern of
//   blue noise, and a draw of the whole table takes each of its 131072 texels as likely, so each point as
//   often as the table holds it;
// - that the light's axis is at right angles to the two tangent rows, as the program's construction of a
//   ray of length 1 takes it to be (sun_rr_turn turns only the part of the offset across the axis, and keeps
//   a part along it as it is);
// - the cost: a hash a texel and a few products a site, no ray added; not measured;
// - bit 1 of a block's flags still decides the rest of what the console has it decide (whether a group
//   whose first rays agree traces its second, which the blur's flags come from): only the noise's slice is
//   taken from it here;
// - what reads the mark the filter passes leave in a tile's word where they blur widely (bit 14): no
//   program read does, and with a width of 0 the mark is never left;
// - a frame Ray Reconstruction hands back to Super Resolution after its shadows were traced gets them
//   unblurred once.
//
// It binds nothing of its own.

#ifndef LARP_SUN_RR_INCLUDED
#define LARP_SUN_RR_INCLUDED

// crate::rr::sun::ON.
static const uint SUN_RR_ON = 0x52523173u;

// Whether Ray Reconstruction takes the frames. `word`: user-data dword 0.
bool sun_rr(uint word)
{
    return SUN_RR_ON == word;
}

// The most results a pixel's mean holds, as a float's bits. `cap`: the console's (the bits of 4.0).
uint sun_rr_frames(uint word, uint cap)
{
    return sun_rr(word) ? 1065353216u : cap;
}

// What a block's blur width is stored as. `width`: the console's four values.
float4 sun_rr_width(uint word, float4 width)
{
    return sun_rr(word) ? float4(0.0f, width.y, 0.0f, 0.0f) : width;
}

// Whether a block's rays take the same slice of the noise every frame. `same`: the console's choice (bit 1
// of the block's flags as the program read them).
bool sun_rr_same_noise(uint word, bool same)
{
    return sun_rr(word) ? false : same;
}

// One 4-byte word of an input to xxHash32 (Collet's): the accumulator, the word added and mixed in.
uint sun_rr_xxhash32_word(uint h, uint word)
{
    h = h + word * 3266489917u;
    return ((h << 17u) | (h >> 15u)) * 668265263u;
}

// xxHash32 of the 12 bytes of x, y and z (each little-endian, in that order), with a seed of 0: the
// accumulator starts at PRIME32_5 + the input's length, takes the three words, and is mixed at the end.
uint sun_rr_xxhash32(uint x, uint y, uint z)
{
    uint h = 374761393u + 12u;
    h = sun_rr_xxhash32_word(h, x);
    h = sun_rr_xxhash32_word(h, y);
    h = sun_rr_xxhash32_word(h, z);
    h = (h ^ (h >> 15u)) * 2246822519u;
    h = (h ^ (h >> 13u)) * 3266489917u;
    return h ^ (h >> 16u);
}

// The texel of the noise a ray takes. `index`: the console's (x in bits 0 to 6, y in 7 to 13, the slice in
// 14 to 16); `seed`: user-data dword 1; `x`, `y`: the pixel the console takes the index's x and y from, whole
// (the index has their low 7 bits). While Ray Reconstruction takes the frames, a texel of the whole table:
// the low 17 bits of xxHash32 of the pixel and the seed, as x, y and the slice.
uint sun_rr_noise(uint word, uint seed, uint index, uint x, uint y)
{
    return sun_rr(word) ? ((sun_rr_xxhash32(x, y, seed) & 131071u) | (index & 4294836224u)) : index;
}

// The direction of the k-th extra ray of a pixel (k from 1) while Ray Reconstruction takes the frames: the
// pixel's own point of the sun's disc turned round the disc's centre, a quarter of a turn for k 1, a half for
// 2, three quarters for 3. `base`: the direction to the disc's centre as the program scales it for the
// pixel's point (the light's axis times the point's cosine); `direction`: the pixel's ray, base + the point's
// offset. The turn keeps the ray's length. Where `base` is 0 (no axis), the pixel's own ray.
float3 sun_rr_turn(float3 base, float3 direction, uint k)
{
    float size = length(base);
    float3 axis = (0.0f < size) ? (base / size) : float3(0.0f, 0.0f, 0.0f);
    float3 offset = direction - base;
    float3 along = axis * dot(axis, offset);
    float3 across = offset - along;
    float3 side = cross(axis, across);
    float3 turned = (1u == k) ? side : ((2u == k) ? -across : -side);
    return (0.0f < size) ? (base + along + turned) : direction;
}

#endif
