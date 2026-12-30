// Coverage of a sun-shadow edge on a directly visible surface under RR.
// The primary hit stays at the pixel centre. Only the three extra visibility
// queries move. Their existing sun directions, origin bias and limits survive.
#ifndef LARP_SUN_RECEIVER_INCLUDED
#define LARP_SUN_RECEIVER_INCLUDED

struct SunReceiver
{
    float3 dx;
    float3 dy;
};

// viewRay is the pixel-centre camera ray at unit view depth, not normalized.
// basisX/Y multiply NDC x/y in the same reconstruction. depthTable is the
// byte address of the current main depth entry in table_lists.
SunReceiver sun_receiver(uint word, uint2 pixel, float2 invSize, uint depthTable,
                         float raw, float depthOffset, float depth, float3 viewRay,
                         float3 normal, float3 basisX, float3 basisY)
{
    SunReceiver zero = (SunReceiver)0;
    [branch] if (!sun_rr(word))
        return zero;

    float denom = dot(normal, viewRay);
    float depthDenom = depthOffset - raw;
    if (any(pixel == 0u) || any(invSize <= 0.0f) ||
        any((float2(pixel) + 1.5f) * invSize >= 1.0f) ||
        !(depth > 0.0f && raw > 0.0f && abs(depthDenom) > 1e-10f) ||
        !(abs(denom) > 0.025f) || !isfinite(depth))
        return zero;

    float3 vx = (2.0f * invSize.x) * basisX;
    float3 vy = (-2.0f * invSize.y) * basisY;
    float pitch2 = max(dot(vx, vx), dot(vy, vy));
    if (!(pitch2 > 1e-14f && pitch2 < 1.0f))
        return zero;

    // A plane through d*V with normal N has depth d/(1+s) one pixel
    // away, where s = dot(N,dV)/dot(N,V). The view depth denominator
    // (depthOffset - raw) is proportional to inverse depth. Compare its
    // measured slope on both sides with that plane, including on sloped roads.
    float2 slope = float2(dot(normal, vx), dot(normal, vy)) / denom;
    uint slot = min(table_lists.Load<uint>(depthTable), NULL_SLOT);
    Texture2D<float4> z = heap_Texture2D_float4(slot);
    int2 p = int2(pixel);
    float4 taps = float4(z.Load(int3(p + int2(-1, 0), 0)).x,
                         z.Load(int3(p + int2( 1, 0), 0)).x,
                         z.Load(int3(p + int2(0, -1), 0)).x,
                         z.Load(int3(p + int2(0,  1), 0)).x);
    float4 measured = (raw - taps) / depthDenom;
    float4 residual = abs(measured - float4(-slope.x, slope.x, -slope.y, slope.y));
    float error = max(max(residual.x, residual.y), max(residual.z, residual.w));
    float offPlane = error * abs(denom) * rsqrt(pitch2);
    if (!all(taps > 0.0f) || !all(abs(measured) < 0.04f) ||
        !all(isfinite(residual)) || !(offPlane < 0.35f))
        return zero;

    // Differentiate depth * viewRay on the plane. Fade to the original
    // pattern across discontinuities. Limit stretching at grazing incidence
    // with one scale so the three offsets still sum to zero.
    float3 tx = vx - viewRay * slope.x;
    float3 ty = vy - viewRay * slope.y;
    float stretch2 = max(dot(tx, tx), dot(ty, ty));
    float scale = min(1.0f, 6.0f * sqrt(pitch2 / max(stretch2, pitch2)));
    float weight = (1.0f - smoothstep(0.10f, 0.35f, offPlane))
                 * smoothstep(0.025f, 0.075f, abs(denom));
    SunReceiver result;
    result.dx = tx * (depth * scale * weight);
    result.dy = ty * (depth * scale * weight);
    return result;
}

float3 sun_receiver_origin(SunReceiver surface, float3 origin, uint k)
{
    // Radius 0.4 input pixels at 15, 135 and 255 degrees. Fixed in the
    // already-jittered raster grid. No extra frame-dependent position jitter.
    float2 offset = k == 0u ? float2( 0.38637033f,  0.10352762f)
                  : k == 1u ? float2(-0.28284271f,  0.28284271f)
                            : float2(-0.10352762f, -0.38637033f);
    return origin + (surface.dx * offset.x + surface.dy * offset.y);
}

#endif
