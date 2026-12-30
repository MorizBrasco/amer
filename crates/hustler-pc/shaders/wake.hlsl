// Made once at every start and never run (src/render/driver.rs): the driver loads its compiler and opens its files for it.
//
// Compile (Windows SDK 10.0.26100, with dxil.dll beside dxc.exe so the result is signed):
//   dxc -T cs_6_0 -E main -Fo wake.dxil wake.hlsl
Texture2D<float4> from : register(t0);
SamplerState how : register(s0);
RWTexture2D<float4> to : register(u0);

[numthreads(8, 8, 1)]
void main(uint3 at : SV_DispatchThreadID) {
    to[at.xy] = from.SampleLevel(how, at.xy, 0);
}
