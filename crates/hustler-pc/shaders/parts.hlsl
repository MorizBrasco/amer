// Cuts the numbers of groups of a dispatch into parts of at most 65,535 (src/render/parts.rs): so many a PC promises to run at once in one direction.
//
//   dxc -T cs_6_0 -E main -Fo parts.dxil parts.hlsl
//
// The first part has the first 65,535 groups in x, the next those behind them, and so on; what is left over has none. More than all parts hold goes with
// the last one.
#define ROOT "RootConstants(num32BitConstants = 2, b0), SRV(t0), UAV(u0)"

ByteAddressBuffer record : register(t0);
RWByteAddressBuffer parts : register(u0);
cbuffer Words : register(b0) {
    // Bytes from the 16 the record begins in to it, and how many parts there are.
    uint at, count;
};

static const uint MOST = 65535;

[RootSignature(ROOT)]
[numthreads(1, 1, 1)]
void main() {
    uint3 groups = record.Load3(at);
    for (uint n = 0; n < count; n++) {
        uint before = n * MOST;
        uint left = groups.x > before ? groups.x - before : 0;
        parts.Store3(12 * n, uint3(n + 1 < count ? min(left, MOST) : left, groups.yz));
    }
}
