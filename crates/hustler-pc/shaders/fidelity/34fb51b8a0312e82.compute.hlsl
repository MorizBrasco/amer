// SPDX-License-Identifier: GPL-3.0-or-later
// Fidelity v1.5.2, modified 2026-12-20. Temporal GI resolve for screen probes (34fb51b8a0312e82).
// Adapted from dariusnv/claude-project ce8876e5342a74329986fb88fb6383980409df5f,
// based on sanleesam's skuza-oss/vodka PR #3801 (bbbaa083) and the #4006 translucent clear.
// Earlier work by LarpCeption (793253853), hako (7356eea21) and moritz-eckhard-nickel/VI-M (108eaa596).
// Fidelity also checks the surface of the half-resolution writer as suggested by KrakeKrip on #3801.
// The translation supplies b0, s0/s1, t252/t253 in space1 for the two buffers, and the view heap.
// Each 8 x 4 group covers the same pixels as the translated shader's remapped 32 x 1 group.
// Borrow previous light only for stationary occluders. Moving occluders expose pixels that need
// current light. Keep the optimized shared loop for the 8- and 16-tap paths.

#include "view_heap_layout.hlsli"
cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

ByteAddressBuffer t_tables : register(t252, space1);
ByteAddressBuffer t_shifts : register(t253, space1);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);

static const uint NULL_VIEW_SLOT = NULL_SLOT;
static const uint SHIFT_MAX_SLOT = 2097151u;
static const uint RAW_MAX_OFFSET = 2147483584u;

static const float3 LUMA_WEIGHTS = float3(0.212500006f, 0.715399981f, 0.0720999986f);

uint table_word_at(uint table_dw_base, uint entry_byte_off)
{
    return t_tables.Load(table_dw_base + (entry_byte_off >> 3u));
}

ByteAddressBuffer open_cbv_word(uint w, out uint base_off)
{
    bool hi = (w >> 31u) != 0u;
    base_off = select(hi, w << 4u, 0u);
    uint slot = min(select(hi, HEAP_VIEW_SLOT, w), NULL_VIEW_SLOT);
    ByteAddressBuffer buf = ResourceDescriptorHeap[slot];
    return buf;
}

ByteAddressBuffer open_raw_word(uint w, out uint base_off)
{
    bool hi = (w >> 31u) != 0u;
    uint sh = t_shifts.Load(min(w, SHIFT_MAX_SLOT) << 2u);
    base_off = select(hi, w << 4u, sh);
    uint slot = min(select(hi, HEAP_VIEW_SLOT, w), NULL_VIEW_SLOT);
    ByteAddressBuffer buf = ResourceDescriptorHeap[slot];
    return buf;
}

uint raw_off(uint base_off, uint off)
{
    uint sum = base_off + off;
    return min(select(sum < base_off, off, sum), RAW_MAX_OFFSET);
}

float3 decode_oct(float2 e)
{
    float nz = 1.0f - abs(e.x) - abs(e.y);
    float t  = saturate(-nz);
    float2 xy = e + select(e >= 0.0f, -t, t);
    return normalize(float3(xy, nz));
}

float2 encode_oct_unorm(float3 n)
{
    float invL1 = 1.0f / (abs(n.x) + abs(n.y) + abs(n.z));
    float2 oct = n.xy * invL1;
    float negZ = saturate(-n.z * invL1);
    oct += select(oct >= 0.0f, negZ, -negZ);
    return oct * 0.5f + 0.5f;
}

uint pack_rgb9e5(float3 rgb)
{
    float3 c = min(max(rgb, 0.0f), 65408.0f);
    float maxC = max(1.52587891e-05f, max(c.x, max(c.y, c.z)));
    uint e = (asuint(maxC) + 125845504u) & 2139095040u;
    float bias = asfloat(e);
    uint r = asuint(bias + c.x) & 511u;
    uint g = asuint(bias + c.y);
    uint b = asuint(bias + c.z);
    return ((e << 4u) + 268435456u) | (b << 18u) | (g << 9u) | r;
}

float3 tonemap_fwd(float3 c, float s)
{
    return c / mad(s, dot(c, LUMA_WEIGHTS), 1.0f);
}

float3 tonemap_inv(float3 c, float s)
{
    return c / mad(-dot(c, LUMA_WEIGHTS), s, 1.0f);
}

float3 weighted_gather_rgb(float4 w, float4 gR, float4 gG, float4 gB)
{
    bool4 pos = (w > 0.0f);
    return float3(
        dot(select(pos, gR, 0.0f), w),
        dot(select(pos, gG, 0.0f), w),
        dot(select(pos, gB, 0.0f), w));
}

// Adapted from luoshengjin's Darner #1161 (1ceb03e0). The sign written
// in section 6 is negative only for the probe route. Preserve the original
// geometric weights when all taps are probes. Never mix previous ray color
// into a probe, even if both belong to the same surface.
float4 probe_weights(float4 w, float4 signedDepth)
{
    bool4 keep = signedDepth < 0.0f;
    if (all(keep)) return w;
    float4 valid = select(keep, w, 0.0f);
    float sum = valid.x + valid.y + valid.z + valid.w;
    return valid / (sum > 0.0f ? sum : 1.0f);
}

// What is close by on the same surface, for a pixel that has just come into view. The title starts such a pixel
// from its one raw sample and needs about eight frames to settle: a dark trail with bright specks behind a
// player against a pale wall while the camera turns.
// Taps on a disc round the pixel (16, and 8 for this frame's light alone) give
// - the neighbours' converged light of the frame before (each found by its own motion vector), right where what
//   was in the way stands still in the world, so the light there has not changed;
// - the neighbours' raw light of this frame, which has no memory: for what a moving car or person uncovers, where
//   borrowed light would lag behind as dark copies of its shadow.
struct Nearby
{
    float3 diff;
    float3 spec;
    float  specWeight;
    float3 half655;
    float  halfWeight;
    float  weight;
    float3 fresh;
    float  freshWeight;
    bool   still;   // something nearer stands close by, and none of it moves in the world
};

// The heap slots of the views look_nearby reads, and the previous frame's view-projection rows (cbPrevVP +416).
struct NearbyViews
{
    uint depth, mv, mat, norm, curDiff, prevDepth, prevMeta, prevDiff, prevSpec, prevHalf;
    float4 r0, r1, r2, r3;
};

float3 unpack_655(uint v)
{
    return float3((float)(v & 63u) * 0.0158730168f, (float)((v >> 6u) & 31u) * 0.0322580636f, (float)((v >> 11u) & 31u) * 0.0322580636f);
}

float3 decode_gbuf_normal(float3 rgb)
{
    uint3 b = uint3(255.0f * rgb);
    uint v = b.x | (b.y << 8u) | (b.z << 16u);
    return decode_oct(mad(0.000488400517f, float2(v & 4095u, (v >> 12u) & 4095u), -1.0f));
}

// The kind of surface the title keeps histories apart by.
uint surface_class(uint matFlags)
{
    const uint id = matFlags & 7u;
    return select((matFlags & 3u) == 1u, 1u, select(id == 2u, 2u, select((id == 3u) | ((matFlags & 64u) != 0u), 3u, 0u)));
}

Nearby look_nearby(uint2 pix, float4 screenParams, float3 pos, float3 N, float linearZ, uint surfaceClass,
                   float4 cam8, float4 cam24, float3 cam40, float2 mvScale, float exposure, bool history, bool rrProbe, NearbyViews v)
{
    Texture2D<float4> depthTex     = ResourceDescriptorHeap[min(v.depth, NULL_VIEW_SLOT)];
    Texture2D<float4> mvTex        = ResourceDescriptorHeap[min(v.mv, NULL_VIEW_SLOT)];
    Texture2D<uint4>  gbufMatTex   = ResourceDescriptorHeap[min(v.mat, NULL_VIEW_SLOT)];
    Texture2D<float4> gbufNormTex  = ResourceDescriptorHeap[min(v.norm, NULL_VIEW_SLOT)];
    Texture2D<float4> curDiffTex   = ResourceDescriptorHeap[min(v.curDiff, NULL_VIEW_SLOT)];
    Texture2D<float4> prevDepthTex = ResourceDescriptorHeap[min(v.prevDepth, NULL_VIEW_SLOT)];
    Texture2D<float4> prevMetaTex  = ResourceDescriptorHeap[min(v.prevMeta, NULL_VIEW_SLOT)];
    Texture2D<float4> prevDiffTex  = ResourceDescriptorHeap[min(v.prevDiff, NULL_VIEW_SLOT)];
    Texture2D<float4> prevSpecTex  = ResourceDescriptorHeap[min(v.prevSpec, NULL_VIEW_SLOT)];
    Texture2D<uint4>  prevHalfTex  = ResourceDescriptorHeap[min(v.prevHalf, NULL_VIEW_SLOT)];
    Nearby o;
    o.diff = 0.0f; o.spec = 0.0f; o.specWeight = 0.0f; o.half655 = 0.0f; o.halfWeight = 0.0f; o.weight = 0.0f; o.fresh = 0.0f; o.freshWeight = 0.0f;
    bool stands = false, moves = false;
    const float radius = 0.026f * screenParams.x;
    const int2 last = int2(screenParams.xy) - 1;
    const float turn = 6.2831853f * frac(52.9829189f * frac(dot(float2(pix), float2(0.06711056f, 0.00583715f))));
    const uint taps = history ? 16u : 8u;
    const float share = history ? 0.0625f : 0.125f;
    [loop]
    for (uint i = 0u; i < taps; ++i)
    {
        float r = sqrt(((float)i + 0.5f) * share);
        float sn, cs;
        sincos(turn + 2.39996323f * (float)i, sn, cs);
        int2 q = int2(round(float2(pix) + radius * r * float2(cs, sn)));
        if (any(q < 0) | any(q > last)) continue;
        // The tap's reads are made together, ahead of the tests that use them, so their waits overlap
        // instead of following one another (the values and the sums are the same).
        const int3 q3 = int3(q, 0);
        float2 uvq = (float2(q) + 0.5f) * screenParams.zw;
        float dq = depthTex.Load(q3).x;
        uint matq = gbufMatTex.Load(q3).y;
        float3 normq = gbufNormTex.Load(q3).xyz;
        float3 diffq = curDiffTex.Load(q3).xyz;
        float2 mvq = 0.0f;
        if (history) mvq = mvTex.SampleLevel(s0, uvq, 0.0f).xy;
        if (dq == 0.0f) continue;
        float zq = cam8.x / ((cam8.y + 1.0f) - dq);
        float2 ndcq = float2(mad(uvq.x, 2.0f, -1.0f), mad(uvq.y, -2.0f, 1.0f));
        float3 posq = zq * float3(
            mad(cam8.z,  ndcq.x, mad(cam8.w,  ndcq.y, cam24.x)),
            mad(cam24.y, ndcq.x, mad(cam24.z, ndcq.y, cam24.w)),
            mad(cam40.x, ndcq.x, mad(cam40.y, ndcq.y, cam40.z)));
        bool same = abs(dot(posq - pos, N)) <= 0.012f * linearZ;
        if (!same)
        {
            if (history & (zq < 0.97f * linearZ))
            {
                // In front: does it move in the world, or only with the camera?
                float2 went = mad(mvScale, mvq, uvq);
                float3 c = posq.x * v.r0.xyw + posq.y * v.r1.xyw + posq.z * v.r2.xyw + v.r3.xyw;
                float2 stood = float2(mad(0.5f, c.x / c.z, 0.5f), mad(-0.5f, c.y / c.z, 0.5f));
                // Behind the camera of the frame before, there is nothing to compare with: taken as moving.
                if (!(c.z > 0.0f) || length(went - stood) > 0.002f) moves = true; else stands = true;
            }
            continue;
        }
        // Neither this frame's light nor the last one's from another kind of surface.
        if (surface_class(matq) != surfaceClass) continue;
        float nd = dot(decode_gbuf_normal(normq), N);
        if (nd < 0.85f) continue;
        float near = (1.15f - r) * nd * nd;
        o.fresh += near * diffq * exposure;
        o.freshWeight += near;
        if (!history) continue;
        float2 prevq = mad(mvScale, mvq, uvq);
        if (any(prevq <= 0.0f) | any(prevq >= 1.0f)) continue;
        int3 pq = int3(min(int2(prevq * screenParams.xy), last), 0);
        float signedZ = prevDepthTex.Load(pq).x;
        float pz = abs(signedZ);
        uint meta = asuint(prevMetaTex.Load(pq).x);
        float3 pdiff = prevDiffTex.Load(pq).xyz;
        float3 pspec = prevSpecTex.Load(pq).xyz;
        // The packed texel is written by its even/even pixel (section 9). The
        // reprojection tap can be a different material from that writer.
        int2 halfCoord = pq.xy >> 1;
        uint phalf = prevHalfTex.Load(int3(halfCoord, 0)).x;
        uint writerMeta = asuint(prevMetaTex.Load(int3(halfCoord << 1, 0)).x);
        if ((pz == 0.0f) | (abs(pz - zq) > 0.05f * zq)) continue;
        uint seen = meta & 15u;
        if (((meta >> 6u) != surfaceClass) | (seen < 3u)) continue;
        float w = (float)seen * near;
        o.diff += w * pdiff;
        // Fidelity also borrows nearby history on disocclusion. The diffuse
        // and packed signals keep their original samples and denominators.
        if (!rrProbe || signedZ < 0.0f)
        {
            o.spec += w * pspec;
            o.specWeight += w;
        }
        if ((writerMeta >> 6u) == surfaceClass)
        {
            o.half655 += w * unpack_655(phalf);
            o.halfWeight += w;
        }
        o.weight += w;
    }
    if (o.weight > 0.0f) o.diff *= 1.0f / o.weight;
    if (o.specWeight > 0.0f) o.spec *= 1.0f / o.specWeight;
    if (o.halfWeight > 0.0f) o.half655 /= o.halfWeight;
    if (o.freshWeight > 0.0f) o.fresh /= o.freshWeight;
    o.still = stands & !moves;
    return o;
}

[WaveSize(32)]
[numthreads(8, 4, 1)]
void main(uint3 dtid : SV_DispatchThreadID)
{
    const bool rrProbe = ud[0].x == 0x52525048u;
    const uint2 pix = dtid.xy;
    const float2 pixF = float2(pix);
    const uint t0Base = (ud[1].x >> 5u) << 2u;
    const uint t1Base = (ud[1].y >> 5u) << 2u;

    // 1. Load main CBV and screen-bounds early-out.
    uint cbMainBase;
    ByteAddressBuffer cbMain = open_cbv_word(table_word_at(t1Base, 896u), cbMainBase);
    float4 screenParams = asfloat(cbMain.Load4(min(cbMainBase + 16u, RAW_MAX_OFFSET)));
    float2 maxCoord = screenParams.xy - 1.0f;
    if ((pixF.x > maxCoord.x) | (pixF.y > maxCoord.y))
    {
        return;
    }

    uint4 cbMain32 = cbMain.Load4(min(cbMainBase + 32u, RAW_MAX_OFFSET));
    const uint enableReproj = cbMain32.x;
    const uint packFlag     = cbMain32.w;
    uint cbTonemapBase;
    ByteAddressBuffer cbTonemap = open_cbv_word(table_word_at(t0Base, 3840u), cbTonemapBase);
    const uint packSpecFlag = cbTonemap.Load(min(cbTonemapBase + 672u, RAW_MAX_OFFSET));

    uint camBase;
    ByteAddressBuffer camBuf = open_raw_word(table_word_at(t1Base, 0u), camBase);

    // 2. Depth == 0 or optional 16x16 tile skip mask -> unified early clear.
    Texture2D<float4> depthTex = ResourceDescriptorHeap[min(table_word_at(t0Base, 2752u), NULL_VIEW_SLOT)];
    float depth = depthTex.Load(int3(pix, 0)).x;
    bool doClear = (depth == 0.0f);
    if (!doClear)
    {
        uint cbTileBase;
        ByteAddressBuffer cbTile = open_cbv_word(table_word_at(t0Base, 3936u), cbTileBase);
        uint2 tileEnable = cbTile.Load2(min(cbTileBase + 2520u, RAW_MAX_OFFSET)); // +2512 .zw
        if ((tileEnable.x != 0u) & (tileEnable.y != 0u))
        {
            Texture2D<uint4> tileMaskTex = ResourceDescriptorHeap[min(table_word_at(t0Base, 1792u), NULL_VIEW_SLOT)];
            doClear = (tileMaskTex.Load(int3(pix >> 4u, 0)).x != 0u);
        }
    }

    if (doClear)
    {
        uint4 uavPack = t_tables.Load4(t1Base + 80u); // tab1 + 640, 672, 704, 736
        // The diffuse target by the diffuse pack flag, the translucent one by the packed-specular flag, as below.
        RWTexture2D<float4> outDiffC = ResourceDescriptorHeap[min(select(packFlag != 0u, uavPack.w, uavPack.z), NULL_VIEW_SLOT)];
        RWTexture2D<float4> outSpecC = ResourceDescriptorHeap[min(select(packSpecFlag != 0u, uavPack.x, uavPack.y), NULL_VIEW_SLOT)];
        outDiffC[pix] = 0.0f;
        outSpecC[pix] = 0.0f;

        float clearDepth = asfloat(camBuf.Load(raw_off(camBase, 56u)));
        uint3 uavGbuf = t_tables.Load3(t1Base + 64u); // tab1 + 512, 544, 576
        RWTexture2D<float4> outLinearDepth = ResourceDescriptorHeap[min(uavGbuf.x, NULL_VIEW_SLOT)];
        RWTexture2D<float4> outNormalOct   = ResourceDescriptorHeap[min(uavGbuf.z, NULL_VIEW_SLOT)];
        outLinearDepth[pix] = clearDepth.xxxx;
        outNormalOct[pix]   = 0.0f;
        return;
    }

    // 3. Batch-load tab1 descriptor slots (6 Load4 + 1 Load3 replaces 27 scalar table loads).
    uint3 tab1_032 = t_tables.Load3(t1Base + 4u);  // +32 prevDepth, +64 gbufNorm, +96 curTrans
    uint4 tab1_128 = t_tables.Load4(t1Base + 16u); // +128 prevMeta, +160 prevSpec, +192 gbufRough, +224 halfDepthAo
    uint4 tab1_256 = t_tables.Load4(t1Base + 32u); // +256 giFlags,  +288 prevDiff, +320 prevHalf,  +352 curSpec
    uint4 tab1_384 = t_tables.Load4(t1Base + 48u); // +384 curHalf,  +416 prevTrans,+448 prevNorm,  +480 curDiff
    uint4 tab1_512 = t_tables.Load4(t1Base + 64u); // +512 outZ,     +544 outMeta,  +576 outNorm,   +608 outSpec2P
    uint4 tab1_640 = t_tables.Load4(t1Base + 80u); // +640 outSpecP, +672 outSpecU, +704 outDiffU,  +736 outDiffP
    uint4 tab1_768 = t_tables.Load4(t1Base + 96u); // +768 outSpecA, +800 outSpec2U,+832 outHalf,   +864 cbPrevVP

    const float2 uv = saturate((pixF + 0.5f) * screenParams.zw);

    // 4. Load current G-buffer, exposure, camera basis, and motion vector.
    Texture2D<float4> gbufNormTex  = ResourceDescriptorHeap[min(tab1_032.y, NULL_VIEW_SLOT)];
    Texture2D<uint4> gbufRoughTex = ResourceDescriptorHeap[min(tab1_128.z, NULL_VIEW_SLOT)];
    Texture2D<float4> curDiffTex   = ResourceDescriptorHeap[min(tab1_384.w, NULL_VIEW_SLOT)];
    Texture2D<uint4> gbufMatTex   = ResourceDescriptorHeap[min(table_word_at(t0Base, 1856u), NULL_VIEW_SLOT)];
    Texture2D<float4> mvTex        = ResourceDescriptorHeap[min(table_word_at(t0Base, 2080u), NULL_VIEW_SLOT)];

    uint expBase;
    ByteAddressBuffer expBuf = open_raw_word(table_word_at(t0Base, 736u), expBase);
    float2 expCur = asfloat(expBuf.Load2(raw_off(expBase, 0u)));

    float3 normRGB   = gbufNormTex.Load(int3(pix, 0)).xyz;
    uint   roughWord = gbufRoughTex.Load(int3(pix, 0)).x;
    uint   matFlags  = gbufMatTex.Load(int3(pix, 0)).y;
    float3 curDiff   = curDiffTex.Load(int3(pix, 0)).xyz * expCur.x;
    float2 mv        = mvTex.SampleLevel(s0, uv, 0.0f).xy;

    float4 cam8    = asfloat(camBuf.Load4(raw_off(camBase, 8u)));
    float4 cam24   = asfloat(camBuf.Load4(raw_off(camBase, 24u)));
    float3 cam40   = asfloat(camBuf.Load3(raw_off(camBase, 40u)));
    float2 mvScale = asfloat(camBuf.Load2(raw_off(camBase, 76u)));

    // Decode 24-bit packed 12+12 octahedral normal.
    uint3 n8 = uint3(255.0f * normRGB);
    uint n24 = n8.x | (n8.y << 8u) | (n8.z << 16u);
    float2 octRaw = mad(0.000488400517f, float2(n24 & 4095u, (n24 >> 12u) & 4095u), -1.0f);
    float3 N = decode_oct(octRaw);

    // Decode roughness and material surface class (branchless).
    uint roughBits3 = (roughWord >> 4u) & 7u;
    uint roughBits4 = roughWord & 15u;
    bool roughBit7  = ((roughWord >> 7u) & 1u) != 0u;
    float rough3 = (float)roughBits3 * 0.142857149f;
    float rough4 = (float)roughBits4 * 0.0666666701f;

    uint matId3 = matFlags & 7u;
    uint matId2 = matFlags & 3u;
    bool isMat1 = (matId2 == 1u);
    bool isMat2 = (matId3 == 2u);
    bool isMat1Or2 = isMat1 | isMat2;
    uint surfaceClass = surface_class(matFlags);

    // Reconstruct linear depth and view/world-relative position.
    float2 ndc = float2(mad(uv.x, 2.0f, -1.0f), mad(uv.y, -2.0f, 1.0f));
    float linearZ = cam8.x / ((cam8.y + 1.0f) - depth);
    float3 rayDir = float3(
        mad(cam8.z,  ndc.x, mad(cam8.w,  ndc.y, cam24.x)),
        mad(cam24.y, ndc.x, mad(cam24.z, ndc.y, cam24.w)),
        mad(cam40.x, ndc.x, mad(cam40.y, ndc.y, cam40.z)));
    float3 pos = rayDir * linearZ;

    // Reprojected UV and gather coordinates.
    float2 prevUV = mad(mvScale, mv, uv);
    float2 prevPixF = mad(screenParams.xy, prevUV, -0.5f);
    float2 gatherUV = (floor(prevPixF) + 1.0f) * screenParams.zw;

    // 5. Temporal reprojection and diffuse GI accumulation.
    float4 reprojW = 0.0f;
    float3 diffOut = curDiff;
    float  blendFactor = 0.0f;
    float  specHistFactor = 1.0f;
    int    effHistCount = 1;
    float  negMaxPrevDepth = asfloat(0x80000000u);
    float  prevExp = 0.0f;
    bool   noHistory = true;
    bool   young = false;           // a history of 5 frames or fewer: this frame's light is averaged nearby (5b)
    float3 prevComp = 0.0f;         // the diffuse history, compressed, for that blend

    NearbyViews nv;
    nv.depth = table_word_at(t0Base, 2752u); nv.mv = table_word_at(t0Base, 2080u); nv.mat = table_word_at(t0Base, 1856u);
    nv.norm = tab1_032.y; nv.curDiff = tab1_384.w; nv.prevDepth = tab1_032.x; nv.prevMeta = tab1_128.x;
    nv.prevDiff = tab1_256.y; nv.prevSpec = tab1_128.y; nv.prevHalf = tab1_256.z;
    nv.r0 = 0.0f; nv.r1 = 0.0f; nv.r2 = 0.0f; nv.r3 = 0.0f;

    bool reprojInBounds = (enableReproj != 0u) &
        (abs(mad(prevUV.x, 2.0f, -1.0f)) < 1.0f) &
        (abs(mad(prevUV.y, -2.0f, 1.0f)) < 1.0f);

    if (reprojInBounds)
    {
        Texture2D<float4> prevDepthTex = ResourceDescriptorHeap[min(tab1_032.x, NULL_VIEW_SLOT)];
        Texture2D<float4> prevNormTex  = ResourceDescriptorHeap[min(tab1_384.z, NULL_VIEW_SLOT)];
        Texture2D<float4> prevMetaTex  = ResourceDescriptorHeap[min(tab1_128.x, NULL_VIEW_SLOT)];

        float4 gPrevDepth = abs(prevDepthTex.GatherRed(s0, gatherUV));
        float4 gPrevNormX = prevNormTex.GatherRed(s0, gatherUV);
        float4 gPrevNormY = prevNormTex.GatherGreen(s0, gatherUV);
        uint4  gPrevMeta  = asuint(prevMetaTex.GatherRed(s0, gatherUV));

        // Reproject current position through previous view-projection to gauge parallax speed.
        uint cbPrevVPBase;
        ByteAddressBuffer cbPrevVP = open_cbv_word(tab1_768.w, cbPrevVPBase);
        float4 r0 = asfloat(cbPrevVP.Load4(min(cbPrevVPBase + 416u, RAW_MAX_OFFSET)));
        float4 r1 = asfloat(cbPrevVP.Load4(min(cbPrevVPBase + 432u, RAW_MAX_OFFSET)));
        float4 r2 = asfloat(cbPrevVP.Load4(min(cbPrevVPBase + 448u, RAW_MAX_OFFSET)));
        float4 r3 = asfloat(cbPrevVP.Load4(min(cbPrevVPBase + 464u, RAW_MAX_OFFSET)));

        float3 clipXYW = pos.x * r0.xyw + pos.y * r1.xyw + pos.z * r2.xyw + r3.xyw;
        float2 clipNdc = clipXYW.xy / clipXYW.z;
        float du = mad(-0.5f, clipNdc.x, prevUV.x - 0.5f);
        float dv = prevUV.y - mad(clipNdc.y, -0.5f, 0.5f);
        float uvDiff = sqrt(du * du + dv * dv);
        float motionFactor = saturate(999.999939f * uvDiff);
        float normalMotionTerm = saturate(250.0f * uvDiff);

        float maxPrevDepth = max(max(gPrevDepth.w, gPrevDepth.z), max(gPrevDepth.x, gPrevDepth.y));
        negMaxPrevDepth = -maxPrevDepth;

        float2 cbMain256 = asfloat(cbMain.Load2(min(cbMainBase + 264u, RAW_MAX_OFFSET))); // +256 .zw
        float  depthRejSlow = asfloat(cbMain.Load(min(cbMainBase + 124u, RAW_MAX_OFFSET))); // +112 .w
        float  depthRejScale = select(motionFactor > 0.5f, cbMain256.x, depthRejSlow);
        float  depthBias = cbMain256.y;

        uint3 cbMain128 = cbMain.Load3(min(cbMainBase + 132u, RAW_MAX_OFFSET)); // +128 .yzw
        int   maxHistA = asint(cbMain128.x);
        int   maxHistB = asint(cbMain128.y);
        float normalRejParam = asfloat(cbMain128.z);

        // Vectorized 4-tap bilateral reprojection weights (Gather order: .w=(0,0), .z=(1,0), .x=(0,1), .y=(1,1)).
        int2 basePos = int2(prevPixF);
        int2 maxCoordI = int2(maxCoord);
        bool x0Ok = (basePos.x >= 0) & (basePos.x < maxCoordI.x);
        bool x1Ok = ((basePos.x + 1) >= 0) & ((basePos.x + 1) < maxCoordI.x);
        bool y0Ok = (basePos.y >= 0) & (basePos.y < maxCoordI.y);
        bool y1Ok = ((basePos.y + 1) >= 0) & ((basePos.y + 1) < maxCoordI.y);
        bool4 tapValid = and(bool4(x0Ok & y1Ok, x1Ok & y1Ok, x1Ok & y0Ok, x0Ok & y0Ok), (gPrevDepth != 0.0f));

        float invSafeZ = 1.0f / max(9.99999975e-06f, linearZ);
        float4 dz = gPrevDepth - linearZ;
        float4 relDz = min(abs(dz), abs(dz + depthBias)) * invSafeZ;
        uint4  tapClass = gPrevMeta >> 6u;
        float4 tapRough2 = (float4)((gPrevMeta >> 4u) & 3u) * 0.333333343f;
        float4 tapHist = (float4)(gPrevMeta & 15u);

        float4 disocc = select(tapClass == surfaceClass, saturate(relDz * depthRejScale), 1.0f);
        float accNormalConf = 0.0f;

        if (normalRejParam > 0.0f)
        {
            float4 ex = mad(gPrevNormX, 2.0f, -1.0f);
            float4 ey = mad(gPrevNormY, 2.0f, -1.0f);
            float4 nz = 1.0f - abs(ex) - abs(ey);
            float4 t  = saturate(-nz);
            float4 ox = ex + select(ex >= 0.0f, -t, t);
            float4 oy = ey + select(ey >= 0.0f, -t, t);
            float4 invL = rsqrt(ox * ox + oy * oy + nz * nz);
            float4 ndot = (ox * N.x + oy * N.y + nz * N.z) * invL;
            disocc = select(ndot < 0.75f, 1.0f, disocc);

            float normalMotionScale = normalRejParam * normalMotionTerm;
            float4 nConf = select(tapValid, saturate(100.0f * ((0.00999999978f - normalMotionScale) + ndot)), 0.0f);
            float maxNConf = max(max(nConf.x, nConf.y), max(nConf.z, nConf.w));
            accNormalConf = select((surfaceClass - 1u) < 2u, maxNConf, select(any(tapValid), 1.0f, 0.0f));
        }

        float2 f = frac(prevPixF);
        float2 omf = 1.0f - f;
        float4 bilinW = float4(omf.x * f.y, f.x * f.y, f.x * omf.y, omf.x * omf.y);
        reprojW = select(tapValid, bilinW * (1.0f - disocc), 0.0f);

        float wSum = reprojW.x + reprojW.y + reprojW.z + reprojW.w;
        if (wSum > 0.0f)
        {
            noHistory = false;
            float invWSum = 1.0f / wSum;
            reprojW *= invWSum;

            float histSum = dot(reprojW, tapHist);
            int histCount = (int)mad(histSum, 1.0f, 0.5f) + 1;

            float4 depthPenalty = mad(-0.5f * saturate(64.0f * relDz), motionFactor, 1.0f);
            float reprojConf = dot(reprojW, depthPenalty) * accNormalConf;

            // Load previous exposure, previous diffuse history, and half-res bilateral AO.
            uint prevExpBase;
            ByteAddressBuffer prevExpBuf = open_raw_word(table_word_at(t0Base, 1216u), prevExpBase);
            prevExp = asfloat(prevExpBuf.Load(raw_off(prevExpBase, 0u)));

            Texture2D<float4> prevDiffTex = ResourceDescriptorHeap[min(tab1_256.y, NULL_VIEW_SLOT)];
            float4 gDiffR = prevDiffTex.GatherRed(s1, gatherUV);
            float4 gDiffG = prevDiffTex.GatherGreen(s1, gatherUV);
            float4 gDiffB = prevDiffTex.GatherBlue(s1, gatherUV);
            float3 prevDiff = weighted_gather_rgb(reprojW, gDiffR, gDiffG, gDiffB) * prevExp;

            float3 cbMain512 = asfloat(cbMain.Load3(min(cbMainBase + 512u, RAW_MAX_OFFSET)));
            float  useRoughDisocc = asfloat(cbMain.Load(min(cbMainBase + 220u, RAW_MAX_OFFSET))); // +208 .w
            float  specHistScale  = asfloat(cbMain.Load(min(cbMainBase + 488u, RAW_MAX_OFFSET))); // +480 .z

            float conf = reprojConf;
            if (((matFlags & 23u) != 3u) & (useRoughDisocc > 0.0f) & !roughBit7 & (matId3 != 5u))
            {
                Texture2D<float4> halfDepthAoTex = ResourceDescriptorHeap[min(tab1_128.w, NULL_VIEW_SLOT)];
                float4 gHalfZ = halfDepthAoTex.GatherGreen(s1, uv);
                float2 halfF = frac(mad(cbMain512.xy, uv, -0.5f));
                float2 halfOmf = 1.0f - halfF;
                float invSafeZ2 = 1.0f / max(0.00100000005f, linearZ);

                float4 halfPass = select(abs(gHalfZ - linearZ) * invSafeZ2 < 0.0500000007f, 1.0f, 0.0f);
                float4 hw = halfPass * float4(
                    halfF.y * halfOmf.x,
                    halfF.x * halfF.y,
                    halfF.x * halfOmf.y,
                    halfOmf.x * halfOmf.y);

                float halfAo = 1.0f;
                if (any(hw > 0.0f))
                {
                    float4 gHalfAo = halfDepthAoTex.GatherRed(s1, uv);
                    halfAo = dot(gHalfAo, hw) / (hw.x + hw.y + hw.z + hw.w);
                }

                float ao1 = saturate(halfAo);
                float ao2 = ao1 * ao1;
                float ao4 = ao2 * ao2;
                float prevRough2 = dot(reprojW, tapRough2);
                float2 cbMain176 = asfloat(cbMain.Load2(min(cbMainBase + 184u, RAW_MAX_OFFSET))); // +176 .zw
                float invDenom = 1.0f / (cbMain176.x - cbMain176.y);
                invDenom = select(isinf(invDenom), abs(invDenom), invDenom);
                float roughRamp = saturate((abs(rough3 - prevRough2) - cbMain176.y) * invDenom);
                float roughMod = mad(cbMain512.z, rough3 - 1.0f, 1.0f);
                conf = (reprojConf * ao4) * roughRamp * roughMod;
            }

            float2 cbMain400 = asfloat(cbMain.Load2(min(cbMainBase + 400u, RAW_MAX_OFFSET)));
            float roughMod4 = select(isMat1Or2 & (cbMain400.x > 0.0f), mad(cbMain400.y, 1.0f - rough4, rough4), rough4);

            specHistFactor = specHistScale * roughMod4;
            effHistCount = min((int)max(1.0f, 16.0f * conf * specHistFactor), histCount);
            int clampedHist = min(select(isMat1Or2, maxHistB, maxHistA), effHistCount);
            blendFactor = 1.0f - (1.0f / (float)clampedHist);

            // Perceptually compressed HDR temporal blend for diffuse GI. A young history's is made again
            // in 5b from this frame's light averaged over the same surface.
            young = histCount <= 5;
            prevComp = select(prevDiff > 1.0f, sqrt(prevDiff), prevDiff);
            float3 curComp  = select(curDiff > 1.0f, sqrt(curDiff), curDiff);
            float3 blended  = lerp(curComp, prevComp, blendFactor);
            diffOut = select(blended > 1.0f, blended * blended, blended);
        }
    }

    // 5b. A young history, or none of its own: what is close by, from one site of look_nearby's (one copy
    // of its loop in the program, and its tap count not a constant there).
    float fillBlend = 0.0f;
    float3 fillSpec = 0.0f;
    bool haveFillSpec = false;
    float3 fillHalf = 0.0f;
    float halfBlend = 0.0f;
    const bool fill = (enableReproj != 0u) & noHistory;
    if (young | fill)
    {
        if (fill)
        {
            uint cbPrevVPBase;
            ByteAddressBuffer cbPrevVP = open_cbv_word(tab1_768.w, cbPrevVPBase);
            nv.r0 = asfloat(cbPrevVP.Load4(min(cbPrevVPBase + 416u, RAW_MAX_OFFSET)));
            nv.r1 = asfloat(cbPrevVP.Load4(min(cbPrevVPBase + 432u, RAW_MAX_OFFSET)));
            nv.r2 = asfloat(cbPrevVP.Load4(min(cbPrevVPBase + 448u, RAW_MAX_OFFSET)));
            nv.r3 = asfloat(cbPrevVP.Load4(min(cbPrevVPBase + 464u, RAW_MAX_OFFSET)));
        }
        Nearby by = look_nearby(pix, screenParams, pos, N, linearZ, surfaceClass, cam8, cam24, cam40, mvScale, expCur.x, fill, rrProbe, nv);
        if (young)
        {
            // Young history: this frame's light averaged over the same surface, for fewer specks and no lag.
            if (by.freshWeight > 1.0f)
            {
                float3 now = lerp(curDiff, by.fresh, 0.85f);
                float3 curComp  = select(now > 1.0f, sqrt(now), now);
                float3 blended  = lerp(curComp, prevComp, blendFactor);
                diffOut = select(blended > 1.0f, blended * blended, blended);
            }
        }
        else
        {
            if (by.freshWeight > 1.0f) diffOut = lerp(curDiff, by.fresh, 0.85f);
            if (by.still & (by.weight > 4.0f))
            {
                // The converged light close by, as if nine frames had been seen here.
                uint prevExpBase;
                ByteAddressBuffer prevExpBuf = open_raw_word(table_word_at(t0Base, 1216u), prevExpBase);
                prevExp = asfloat(prevExpBuf.Load(raw_off(prevExpBase, 0u)));
                fillBlend = 0.9f;
                float3 from = by.diff * prevExp;
                float3 fromComp = select(from > 1.0f, sqrt(from), from);
                float3 curComp  = select(diffOut > 1.0f, sqrt(diffOut), diffOut);
                float3 blended  = lerp(curComp, fromComp, fillBlend);
                diffOut = select(blended > 1.0f, blended * blended, blended);
                haveFillSpec = by.specWeight > 0.0f;
                fillSpec = by.spec * prevExp;
                fillHalf = by.half655;
                // If no packed tap matched, keep this frame's 6-5-5 sample.
                halfBlend = by.halfWeight > 0.0f ? fillBlend : 0.0f;
                effHistCount = 9;
            }
        }
    }

    // 6. Store diffuse GI, signed linear depth, octahedral normal, and packed history metadata.
    float3 diffFinal = diffOut * expCur.y;
    Texture2D<uint4> giFlagsTex = ResourceDescriptorHeap[min(tab1_256.x, NULL_VIEW_SLOT)];
    uint giFlags = giFlagsTex.Load(int3(pix, 0)).y;
    bool hasSpec  = ((giFlags >> 2u) & 1u) != 0u;
    bool hasTrans = (giFlags & 8u) != 0u;

    if (packFlag != 0u)
    {
        RWTexture2D<float4> outDiffP = ResourceDescriptorHeap[min(tab1_640.w, NULL_VIEW_SLOT)];
        outDiffP[pix] = asfloat(pack_rgb9e5(diffFinal)).xxxx;
    }
    else
    {
        RWTexture2D<float4> outDiffU = ResourceDescriptorHeap[min(tab1_640.z, NULL_VIEW_SLOT)];
        outDiffU[pix] = float4(diffFinal, 0.0f);
    }

    RWTexture2D<float4> outLinearDepth = ResourceDescriptorHeap[min(tab1_512.x, NULL_VIEW_SLOT)];
    RWTexture2D<float4> outMeta        = ResourceDescriptorHeap[min(tab1_512.y, NULL_VIEW_SLOT)];
    RWTexture2D<float4> outNormalOct   = ResourceDescriptorHeap[min(tab1_512.z, NULL_VIEW_SLOT)];

    outLinearDepth[pix] = select(hasSpec, -linearZ, linearZ).xxxx;
    outNormalOct[pix]   = float4(encode_oct_unorm(N), 0.0f, 0.0f);

    uint rough2Packed = (uint)(0.428571463f * (float)roughBits3);
    uint metaWord = (surfaceClass << 6u) | (rough2Packed << 4u) | (uint)min(15, effHistCount);
    outMeta[pix] = asfloat(metaWord).xxxx;

    // Lazily compute shared tonemap parameters and view-ray alignment only when needed.
    float tonemapScale = 0.0f;
    float viewAlign = 0.0f;
    if (hasSpec | (hasTrans & (blendFactor > 0.0f)))
    {
        Texture2D<float4> expLutTex = ResourceDescriptorHeap[min(table_word_at(t0Base, 2560u), NULL_VIEW_SLOT)];
        tonemapScale = asfloat(cbTonemap.Load(min(cbTonemapBase + 144u, RAW_MAX_OFFSET))) * expLutTex.Load(int3(0, 0, 0)).x;

        if (blendFactor > 0.0f)
        {
            float3 pr0 = asfloat(cbMain.Load3(min(cbMainBase + 336u, RAW_MAX_OFFSET)));
            float3 pr1 = asfloat(cbMain.Load3(min(cbMainBase + 352u, RAW_MAX_OFFSET)));
            float3 pr2 = asfloat(cbMain.Load3(min(cbMainBase + 368u, RAW_MAX_OFFSET)));
            float2 prevNdc = float2(mad(prevUV.x, 2.0f, -1.0f), mad(prevUV.y, -2.0f, 1.0f));
            float3 prevRay = float3(
                mad(pr0.x, prevNdc.x, mad(pr0.y, prevNdc.y, pr0.z)),
                mad(pr1.x, prevNdc.x, mad(pr1.y, prevNdc.y, pr1.z)),
                mad(pr2.x, prevNdc.x, mad(pr2.y, prevNdc.y, pr2.z)));
            float3 prevDir = normalize(prevRay * negMaxPrevDepth);
            float3 curDir  = normalize(pos);
            viewAlign = saturate((-dot(curDir, prevDir) - 0.995000005f) * 200.000198f);
        }
    }

    // 7. Specular GI temporal accumulation.
    if (hasSpec)
    {
        Texture2D<float4> curSpecTex = ResourceDescriptorHeap[min(tab1_256.w, NULL_VIEW_SLOT)];
        float3 curSpec = curSpecTex.Load(int3(pix, 0)).xyz * expCur.x;
        float3 tmSpec  = tonemap_fwd(curSpec, tonemapScale);

        if (blendFactor > 0.0f)
        {
            Texture2D<float4> prevSpecTex = ResourceDescriptorHeap[min(tab1_128.y, NULL_VIEW_SLOT)];
            float4 gSpecR = prevSpecTex.GatherRed(s1, gatherUV);
            float4 gSpecG = prevSpecTex.GatherGreen(s1, gatherUV);
            float4 gSpecB = prevSpecTex.GatherBlue(s1, gatherUV);
            float4 specW = reprojW;
            if (rrProbe)
            {
                // Match the RGB sampler and footprint, including its edge behavior.
                Texture2D<float4> prevDepthTex = ResourceDescriptorHeap[min(tab1_032.x, NULL_VIEW_SLOT)];
                specW = probe_weights(reprojW, prevDepthTex.GatherRed(s1, gatherUV));
            }
            // With no compatible history leave the current probe intact.
            if (any(specW > 0.0f))
            {
                float3 prevSpec = weighted_gather_rgb(specW, gSpecR, gSpecG, gSpecB) * prevExp;
                float3 tmPrevSpec = tonemap_fwd(prevSpec, tonemapScale);
                tmSpec = lerp(tmSpec, tmPrevSpec, (blendFactor * specHistFactor) * viewAlign);
            }
        }
        else if (haveFillSpec && fillBlend > 0.0f)
        {
            tmSpec = lerp(tmSpec, tonemap_fwd(fillSpec, tonemapScale), fillBlend);
        }

        float3 specFinal = tonemap_inv(tmSpec, tonemapScale) * expCur.y;

        if (packSpecFlag != 0u)
        {
            RWTexture2D<float4> outSpec2P = ResourceDescriptorHeap[min(tab1_512.w, NULL_VIEW_SLOT)];
            outSpec2P[pix] = asfloat(pack_rgb9e5(specFinal)).xxxx;
        }
        else
        {
            RWTexture2D<float4> outSpec2U = ResourceDescriptorHeap[min(tab1_768.y, NULL_VIEW_SLOT)];
            outSpec2U[pix] = float4(specFinal, 0.0f);
        }

        RWTexture2D<float4> outSpecAlways = ResourceDescriptorHeap[min(tab1_768.x, NULL_VIEW_SLOT)];
        outSpecAlways[pix] = float4(specFinal, 0.0f);
    }

    // 8. Secondary specular / translucent GI temporal accumulation.
    float3 transFinal = 0.0f;
    if (hasTrans)
    {
        Texture2D<float4> curTransTex = ResourceDescriptorHeap[min(tab1_032.z, NULL_VIEW_SLOT)];
        float3 transVal = curTransTex.Load(int3(pix, 0)).xyz * expCur.x;

        if (blendFactor > 0.0f)
        {
            Texture2D<float4> prevTransTex = ResourceDescriptorHeap[min(tab1_384.y, NULL_VIEW_SLOT)];
            float4 gTR = prevTransTex.GatherRed(s1, gatherUV);
            float4 gTG = prevTransTex.GatherGreen(s1, gatherUV);
            float4 gTB = prevTransTex.GatherBlue(s1, gatherUV);
            float4 tw = select((gTR + gTG + gTB) > 0.0f, reprojW, 0.0f);
            float twSum = tw.x + tw.y + tw.z + tw.w;
            if (twSum > 0.0f)
            {
                float3 prevTransRaw = weighted_gather_rgb(tw, gTR, gTG, gTB) / twSum;
                if (any(prevTransRaw > 0.0f))
                {
                    float3 tmTrans     = tonemap_fwd(transVal, tonemapScale);
                    float3 tmPrevTrans = tonemap_fwd(prevTransRaw * prevExp, tonemapScale);
                    tmTrans = lerp(tmTrans, tmPrevTrans, (blendFactor * specHistFactor) * viewAlign);
                    transVal = tonemap_inv(tmTrans, tonemapScale);
                }
            }
        }

        transFinal = transVal * expCur.y;
    }

    if (packSpecFlag != 0u)
    {
        RWTexture2D<float4> outSpecP = ResourceDescriptorHeap[min(tab1_640.x, NULL_VIEW_SLOT)];
        outSpecP[pix] = select(hasTrans, asfloat(pack_rgb9e5(transFinal)).xxxx, 0.0f);
    }
    else
    {
        RWTexture2D<float4> outSpecU = ResourceDescriptorHeap[min(tab1_640.y, NULL_VIEW_SLOT)];
        outSpecU[pix] = float4(transFinal, 0.0f);
    }

    // 9. Half-resolution 6-5-5 temporal accumulation (even pixels only).
    if (((pix.x | pix.y) & 1u) == 0u)
    {
        uint2 halfPix = pix >> 1u;
        Texture2D<uint4> curHalfTex = ResourceDescriptorHeap[min(tab1_384.x, NULL_VIEW_SLOT)];
        uint cur16 = curHalfTex.Load(int3(halfPix, 0)).x;
        float3 c = float3(
            saturate((float)(cur16 & 63u) * 0.0158730168f),
            saturate((float)((cur16 >> 6u) & 31u) * 0.0322580636f),
            saturate((float)((cur16 >> 11u) & 31u) * 0.0322580636f));

        if ((saturate(prevUV.x) == prevUV.x) & (saturate(prevUV.y) == prevUV.y))
        {
            uint2 prevHalfPix = uint2(round(prevPixF * 0.5f));
            Texture2D<uint4> prevHalfTex = ResourceDescriptorHeap[min(tab1_256.z, NULL_VIEW_SLOT)];
            uint prev16 = prevHalfTex.Load(int3(prevHalfPix, 0)).x;
            float3 p = float3(
                saturate((float)(prev16 & 63u) * 0.0158730168f),
                saturate((float)((prev16 >> 6u) & 31u) * 0.0322580636f),
                saturate((float)((prev16 >> 11u) & 31u) * 0.0322580636f));
            c = lerp(c, p, blendFactor);
        }
        c = lerp(c, fillHalf, halfBlend);

        uint p0 = (uint)(63.0f * saturate(c.x));
        uint p1 = (uint)(31.0f * saturate(c.y));
        uint p2 = (uint)(31.0f * saturate(c.z));
        uint packed16 = p0 | (p1 << 6u) | (p2 << 11u);

        RWTexture2D<float4> outHalfTex = ResourceDescriptorHeap[min(tab1_768.z, NULL_VIEW_SLOT)];
        outHalfTex[halfPix] = asfloat(packed16).xxxx;
    }
}
