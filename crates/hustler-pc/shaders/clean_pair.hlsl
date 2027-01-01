// SPDX-License-Identifier: GPL-3.0-or-later
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Same texels as clean.hlsl for equal colour and motion-vector areas.
//   dxc -T cs_6_0 -E main -Fo clean_pair.dxil clean_pair.hlsl
#include "clean.hlsli"

cbuffer Constants : register(b0) {
    uint width;
    uint height;
    uint flags;
};
Texture2D<float4> color_in : register(t0);
Texture2D<float4> vectors_in : register(t1);
RWTexture2D<float4> color_out : register(u0);
RWTexture2D<float4> vectors_out : register(u1);

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height)
        return;
    float4 color = larp_texel(color_in, int2(id.xy), int2(width, height), (flags & 2u) != 0u);
    color_out[id.xy] = larp_clean(color, true);
    vectors_out[id.xy] = larp_clean(vectors_in.Load(int3(id.xy, 0)), false);
}
