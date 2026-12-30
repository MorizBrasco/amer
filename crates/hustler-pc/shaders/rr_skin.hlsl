// Where the light under skin changed the picture, for DLSS Ray Reconstruction (src/render/rr/skin.rs): NVIDIA wants the picture's brightness behind it less
// the brightness in front of it, and nought where there is no skin. The same program does both halves.
//
//   dxc -T cs_6_0 -E main -O3 -HV 2021 -Fo rr_skin.dxil rr_skin.hlsl
//
// From Fidelity (larp-gpu's rr/skin.rs, GPL-3.0-or-later), which has it from beer 0.13.0.

cbuffer Constants : register(b0) {
    uint width;
    uint height;
    // 0: the picture's brightness is written down. 1: what was written down is taken from the picture's brightness now.
    uint after;
    // A change no larger than this is none.
    float least;
};
Texture2D<float4> picture : register(t0);
RWTexture2D<float> guide : register(u0);

// (Asked of the bits: a compiler may take isfinite for true.)
bool finite_bits(float x) {
    return (asuint(x) & 0x7f800000u) != 0x7f800000u;
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    float3 c = picture[id.xy].rgb;
    // As NVIDIA has it for this guide.
    float brightness = (c.r + 2.0 * c.g + c.b) * 0.25;
    brightness = finite_bits(brightness) ? clamp(brightness, -65504.0, 65504.0) : 0.0;
    if (after == 0u) {
        guide[id.xy] = brightness;
        return;
    }
    // A half is all that was kept, so the number now is made one too: what the light left alone has to come out as nought. One step of a half is
    // nothing either, for a card that rounds the other way when it writes.
    float before = guide[id.xy];
    float change = f16tof32(f32tof16(brightness)) - before;
    float nothing = max(least, abs(before) * (1.0 / 1024.0));
    guide[id.xy] = finite_bits(change) && abs(change) > nothing ? change : 0.0;
}
