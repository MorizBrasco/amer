// The full-rate sun kernels trace an 8x4 slice per wave, but their flags and
// penumbra width cover 8x8. One wave now owns both vertical slices, so neither
// can read the other's new flags. Keep the visibility UAV per pixel. Fold the
// metadata in lane-local registers, then reduce once after both slices return.
// No extra bindings, inter-group barriers or shared memory.
#ifndef LARP_SUN_BLOCK_INCLUDED
#define LARP_SUN_BLOCK_INCLUDED

struct SunBlock
{
    uint2 xy;
    uint anyBits;
    uint allBits;
    float lo;
    float hi;
    float width;
};

SunBlock sun_block_start()
{
    SunBlock b = (SunBlock)0;
    b.allBits = 32u | 128u | 16u;
    b.lo = 1.0f;
    return b;
}

// The old sky-only path cleared flags but did not write a width. An out-of-
// bounds lane calls neither helper and contributes nothing to either output.
void sun_block_clear(inout SunBlock b, uint2 xy)
{
    b.xy = xy;
    b.anyBits |= 1u;
    b.allBits = 0u;
}

void sun_block_add(inout SunBlock b, uint2 xy, uint flags, float visibility, float width)
{
    b.xy = xy;
    b.anyBits |= 4u | (flags & 2u);
    b.allBits &= flags;
    b.lo = min(b.lo, visibility);
    b.hi = max(b.hi, visibility);
    b.width = max(b.width, width);
}

// Table byte offsets are unchanged: widths at +320 tiled, +288 untiled,
// and flags in the next entry. The title reads the same flags on entry.
uint sun_block_slot(uint address)
{
    uint offset = min((address >> 5u) << 2u, 2147483584u);
    return min(table_lists.Load<uint>(offset), NULL_SLOT);
}

void sun_block_store(SunBlock b, uint widthAddress)
{
    uint anyBits = WaveActiveBitOr(b.anyBits);
    uint flags = WaveActiveBitAnd(b.allBits) | (anyBits & 2u);
    // All contributing lanes name the same block. Others have xy = (0, 0).
    uint2 xy = WaveActiveMax(b.xy);
    float lo = WaveActiveMin(b.lo);
    float hi = WaveActiveMax(b.hi);
    float width = WaveActiveMax(b.width);
    if (WaveIsFirstLane() && anyBits != 0u)
    {
        heap_RWTexture2D_float4(sun_block_slot(widthAddress + 32u))[xy] = asfloat(flags).xxxx;
        if ((anyBits & 4u) != 0u)
        {
            // Two flat slices can still differ. Suppress the width only
            // after checking the whole block. RR already supplied zero.
            float w = lo == hi ? 0.0f : width;
            heap_RWTexture2D_float4(sun_block_slot(widthAddress))[xy] = float4(w, lo == hi ? 0.0f : 1.0f, w, w);
        }
    }
}

#endif
