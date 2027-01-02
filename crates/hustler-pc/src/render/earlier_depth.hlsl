// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Darner / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//
// A frame's depth as the camera of the frame before saw it, for AMD FSR 3.1/4 frame generation.
// AMD's frame generation assumes a static world point had the same depth in the previous frame
// as in the current frame; newly exposed road behind a driving vehicle has moved nearer than
// the car, so FSR treats the road as being in front of the car and smears the rear bumper
// onto the asphalt. Reprojecting static pixels to `was_depth` fixes disocclusion without
// altering road motion vectors (zero Optical Flow halo).
//
// For the car's underbody contact shadow (drawn on the road with fast road MV yet moving
// with the car), only pixels where the previous frame disagrees along the road MV (>= 0.05)
// and agrees (< 0.4x) with the vehicle's MV above adopt the vehicle's depth and velocity.

cbuffer Frame : register(b0)
{
    row_major float4x4 to_earlier;
    // Active render size, active motion vector region, and MV-to-render-pixel scale.
    uint2 size;
    uint2 vectors_size;
    float2 scale;
    // Displayed picture size; (0, 0) when there is no previous picture yet.
    uint2 shown;
};

Texture2D<float> depth_in : register(t0);
Texture2D<float2> vectors : register(t1);
Texture2D<float4> picture : register(t2);
Texture2D<float4> before : register(t3);
RWTexture2D<float> depth_out : register(u0);
RWTexture2D<float2> vectors_out : register(u1);

float2 raw(float2 uv)
{
    return vectors.Load(int3(uv * float2(vectors_size), 0));
}

// Motion vector in pixels of `size`.
float2 moves(float2 v)
{
    return v * scale / float2(vectors_size) * float2(size);
}

bool stands_still(float2 uv, float depth, out float was_depth)
{
    float4 was = mul(float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0), to_earlier);
    float2 stands = (was.xy / was.w * float2(0.5, -0.5) + 0.5 - uv) * float2(size);
    was_depth = saturate(was.z / was.w);
    // Allow small subpixel jitter / half-float quantization tolerance.
    return was.w > 0.0 && distance(stands, moves(raw(uv))) <= 1.0 + 0.06 * length(stands);
}

float light(Texture2D<float4> from, float2 uv)
{
    float3 c = max(from.Load(int3(clamp(uv, 0.0, 0.99999) * float2(shown), 0)).rgb, 0.0);
    float l = dot(c, float3(0.25, 0.5, 0.25));
    // Compress HDR values > 1 smoothly into [0, 2).
    return l > 1.0 ? 2.0 - 1.0 / l : l;
}

// Average 3x3 luma difference between `picture` around `uv` and `before` shifted by `moved` render pixels.
float differs(float2 uv, float2 moved)
{
    float all = 0.0;
    [unroll] for (int y = -1; y <= 1; y++)
    {
        [unroll] for (int x = -1; x <= 1; x++)
        {
            float2 at = uv + float2(x, y) * 2.0 / float2(size);
            all += abs(light(picture, at) - light(before, at + moved / float2(size)));
        }
    }
    return all / 9.0;
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= size))
        return;

    float depth = depth_in.Load(int3(id.xy, 0));
    float2 uv = (float2(id.xy) + 0.5) / float2(size);
    float was_depth;
    bool still = stands_still(uv, depth, was_depth);
    float2 vector_here = raw(uv);

    depth_out[id.xy] = still ? was_depth : depth;
    vectors_out[id.xy] = vector_here;

    float2 moved = moves(vector_here);
    if (!still || shown.x == 0u || length(moved) < 2.0)
        return;

    float road = differs(uv, moved);
    if (road < 0.05)
        return;

    // A moving vehicle casting a contact shadow lies directly above it (up to 20% of frame height).
    for (int i = 1; i <= 20; i++)
    {
        float2 up = uv - float2(0.0, i * 0.01);
        if (up.y < 0.0)
            return;
        float there = depth_in.Load(int3(up * float2(size), 0));
        float unused;
        if (stands_still(up, there, unused))
            continue;
        float2 its = raw(up);
        if (differs(uv, moves(its)) < 0.4 * road)
        {
            depth_out[id.xy] = depth;
            vectors_out[id.xy] = its;
        }
        return;
    }
}
