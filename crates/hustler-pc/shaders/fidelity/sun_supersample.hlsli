// sun_supersample.hlsli: four rays for each pixel's sun shadow where the console traces one, an addition of
// ours and not the console's, used by the replacements of the twenty RTShadowTrace32HQ /
// RTShadowTrace32TemporalHQ programs (the sun's ray-traced shadows above the title's own setting).
//
// What the console does: a group of sites traces a pixel's one ray toward one point of the sun's disc (the
// point the pixel's blue noise picks this frame): the near walk (scene0, mask 0xE5), once more past a back
// face nearer than 0.4 where the hit's record R[r] has bit 13 (the continuation site), then, where those
// found nothing, the far walk (scene1, mask 0xA0, the lane's far flags); a far-only group traces the far
// walk alone. The code after the group's last site takes the ray as shadowed where it hit or its last walk
// stopped (count past 0xfffe), and the pixel's visibility, 0 or 1, goes to the denoiser: the program's
// own temporal mean of a few frames (TemporalHQ) and the blur that follows. So a pixel's shadow from an
// alpha-tested caster (a leaf, a fence's bars) is one coin toss a frame, and where a near caster narrows
// the blur (its penumbra is small) the tosses show as static.
//
// What this adds: three more rays of the same pixel, from its own origin, toward three other points of the
// sun's disc: the directions the next three active lanes of the wave drew for their own pixels (each a
// point of the same disc by the group's own construction, picked by that lane's blue noise); or, in the
// programs that take sun_rr.hlsli while Ray Reconstruction takes the frames, the pixel's own point turned a
// quarter, a half and three quarters round the disc's centre (sun_rr_turn there). Each is
// traced as the group traces the pixel's ray, with the group's own bodies, so the sun's alpha test
// (sun_leaf_alpha.hlsli) decides its candidates at level 0 as it does the pixel's: the near walk, the
// continuation, the far walk, or the far walk alone. The pixel's visibility at the group's decision is
// the mean of its four rays: (own + extra rays that reach the sun) / (1 + extra rays traced). Every lane
// of a group traces its three, whatever its own ray met (no test picks the lanes).
//
// Which groups: the 96 of the 128 whose decision is the pixel's visibility, 0 for shadowed and 1 for lit:
// the constants the code after the group's last site writes on its two branches (where its selector is
// all ones, and where it is not), which reach the visibility the program writes (8 bits of its square
// root) through copies and the temporal mean. The other 32 (in eight of the programs) decide no
// visibility: no 0 or 1 of their two branches reaches one the program writes (what they decide, from the
// record of what their ray hit, goes to other values). They keep their one ray.
//
// What stays the pixel's own ray's: the hit's distance and record, which the code after the group reads
// for the denoiser's penumbra estimate and flags; the rt_contribution / rt_geometry / rt_primitive the
// group's sites leave (the extra rays keep their committed fields in locals).
//
// Cost: for every pixel, three more of the group's traces (each a near walk, at most one continuation and
// at most one far walk): about four times the sun's shadow rays. Not measured.
//
// Not established:
// - that a neighbour's direction is a point of this pixel's disc: the disc's size is the pass's, eased per
//   pixel by the program (the lerp before the disc's construction), so a neighbour's may differ slightly;
// - the origin: it is the pixel's, which the group offsets by the side of the surface its own direction
//   leaves (a direction within the sun's disc of it leaves the same side except at grazing angles);
// - how near the lanes' pixels are: the next lanes are the wave's next pixels, as the program lays them
//   out (in 1250dc0656b3c091 a wave of 32 is a tile of 8 by 4, so mostly the next three of a row); a lane
//   among fewer than four active lanes of its 32 takes a direction more than once (its own, alone);
// - the continuation's origin is taken with mad, as some of the sites take it and others with a product
//   and a sum; nothing here was run on a card.
//
// Needs, from the file that includes it: view_heap_layout.hlsli (NULL_SLOT), `table_lists` (t252 space1)
// and `view_shifts` (t253 space1), and sun_leaf_alpha.hlsli before it (sun_leaf_raw). It binds nothing of
// its own.

#ifndef LARP_SUN_SUPERSAMPLE_INCLUDED
#define LARP_SUN_SUPERSAMPLE_INCLUDED

// The lane's extra rays in the group it traced last: how many were traced, and how many reached the sun.
// Set at the group's first site (sun_ss_reset, sun_ss_add), taken at its decision (sun_ss_mix).
static uint sun_ss_count = 0u;
static uint sun_ss_lit = 0u;

void sun_ss_reset()
{
    sun_ss_count = 0u;
    sun_ss_lit = 0u;
}

void sun_ss_add(bool lit)
{
    sun_ss_count = sun_ss_count + 1u;
    sun_ss_lit = sun_ss_lit + (lit ? 1u : 0u);
}

// The pixel's visibility from its own ray's (`own`: 0 shadowed, 1 lit) and the extra rays of its group: the
// mean of them all. The count is cleared, so a decision taken again without a group's rays is its own.
float sun_ss_mix(float own)
{
    float v = (own + float(sun_ss_lit)) / float(1u + sun_ss_count);
    sun_ss_reset();
    return v;
}

// The lane the k-th extra ray (k from 1) takes its direction from: the k-th active lane after this one in
// `lanes` (the site's ballot), counting round this lane's 32 and skipping this lane; this lane where it is
// the only one active there.
uint sun_ss_donor(uint4 lanes, uint k)
{
    uint lane = WaveGetLaneIndex();
    uint word = (lane < 32u) ? lanes.x : ((lane < 64u) ? lanes.y : ((lane < 96u) ? lanes.z : lanes.w));
    uint me = lane & 31u;
    uint after = (31u == me) ? 0u : (word >> (me + 1u));
    uint before = word & ((1u << me) - 1u);
    uint others = countbits(after) + countbits(before);
    if (0u == others)
    {
        return lane;
    }
    uint j = (k - 1u) % others;
    uint pick;
    if (j < countbits(after))
    {
        uint m = after;
        for (uint i = 0u; i < j; i++)
        {
            m = m & (m - 1u);
        }
        pick = me + 1u + firstbitlow(m);
    }
    else
    {
        uint m = before;
        for (uint i = countbits(after); i < j; i++)
        {
            m = m & (m - 1u);
        }
        pick = firstbitlow(m);
    }
    return (lane & ~31u) | pick;
}

// The direction of the k-th extra ray: the site's direction of the lane sun_ss_donor() names. Called by
// every active lane of the site together, before its walks.
float3 sun_ss_direction(float3 direction, uint4 lanes, uint k)
{
    return WaveReadLaneAt(direction, sun_ss_donor(lanes, k));
}

#ifdef LARP_SUN_RR_INCLUDED
// The same in the eight full-rate programs, which take sun_rr.hlsli (and the two half-rate ones that run
// their code): while Ray Reconstruction takes the frames, the pixel's own point of the disc turned round the
// disc's centre (sun_rr_turn), not a neighbour's, so that no two pixels share a ray. `word`: user-data dword
// 0, the same in every lane; `base`: the direction to the disc's centre as the program scales it for the
// pixel's point (the part of the ray's direction along the light's axis).
float3 sun_ss_direction(uint word, float3 base, float3 direction, uint4 lanes, uint k)
{
    [branch] if (sun_rr(word))
    {
        return sun_rr_turn(base, direction, k);
    }
    return sun_ss_direction(direction, lanes, k);
}
#endif

// Whether a near walk's hit on a back face nearer than 0.4 is walked past (the continuation site): bit 13 of
// the record R[r], r = the hit's geometry index (low 24 bits) + its contribution (low 14 bits), read as the
// group reads it. `list`: the address of R's slot in the table (the group's own, at its base +256).
bool sun_ss_continues(uint list, uint geometry, uint contribution)
{
    uint slot = table_lists.Load<uint>((list >> 2u) * 4);
    uint shift = view_shifts.Load<uint>((min((min(slot, 2097151u) << 2u), 2147483584u) >> 2u) * 4);
    uint at = (((geometry << 8u) >> 8u) + (16383u & contribution)) * 116u;
    uint sum = at + shift;
    uint word = sun_leaf_raw(min(slot, NULL_SLOT)).Load<uint>((min(((sum < shift) ? at : sum), 2147483584u) >> 2u) * 4);
    return 1u == (1u & (word >> 13u));
}

#endif
