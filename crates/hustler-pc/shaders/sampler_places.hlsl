// Shows which places the driver gave the samplers in programs (src/render/sampler_places.rs): it reads through each of them.
//
//   dxc -T cs_6_0 -E main -Fo sampler_places.dxil sampler_places.hlsl
Texture2D<float> from : register(t0);
RWStructuredBuffer<float> to : register(u0);

// (Those that compare are another kind.)
#define EACH(X) X(0) X(1) X(2) X(3) X(5) X(6) X(7) X(9) X(10) X(11) X(12) X(13) X(14) X(15) X(16) X(17) X(18) X(19) X(20) X(21) X(22) X(23) X(24) X(25) X(26)
#define THERE(n) SamplerState how##n : register(s##n);
#define READ(n) to[n] = from.SampleLevel(how##n, at, 0);

EACH(THERE)
SamplerComparisonState how4 : register(s4);
SamplerComparisonState how8 : register(s8);

[numthreads(1, 1, 1)]
void main() {
    // (Between two texels, on the texture's edge: each way to mix them and to go on past the edge gives something else.)
    float2 at = float2(0.5, 0);
    EACH(READ)
    to[4] = from.SampleCmpLevelZero(how4, at, 0.5);
    to[8] = from.SampleCmpLevelZero(how8, at, 0.5);
}
