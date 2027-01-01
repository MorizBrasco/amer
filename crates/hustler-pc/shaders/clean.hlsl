// SPDX-License-Identifier: GPL-3.0-or-later
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// The picture, or how it moved, without what is no number: an upscaler spreads one such texel over its block and keeps it (src/render/dlss_inputs.rs).
// From Tequila's crates/larp-gpu/src/dlss/sanitize.rs (GPL-3.0-or-later).
//
//   dxc -T cs_6_0 -E main -Fo clean.dxil clean.hlsl
#include "clean.hlsli"

cbuffer Constants : register(b0) {
    uint width;
    uint height;
    // 1: nothing below nought; 2: a broken colour takes those around it.
    uint flags;
};
Texture2D<float4> source_in : register(t0);
RWTexture2D<float4> clean_out : register(u0);

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height)
        return;
    float4 v = larp_texel(source_in, int2(id.xy), int2(width, height), (flags & 2u) != 0u);
    clean_out[id.xy] = larp_clean(v, (flags & 1u) != 0u);
}
