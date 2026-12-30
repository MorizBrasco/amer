// The contact sheet of what the PC renderer draws into (src/render/sheet.rs): every texture small, in a tile of its own.
//
//   dxc -T cs_6_6 -E range -Fo sheet_range.dxil sheet.hlsl
//   dxc -T cs_6_6 -E tile -Fo sheet_tile.dxil sheet.hlsl
//
// `range` looks at 64 x 36 of a texture's texels: the least, the greatest, the mean, how many are no numbers. `tile` draws the texture with
// that: colours of a fixed range as they are, others brought into view. Not a number is magenta, infinite is yellow.
cbuffer C : register(b0) {
    uint view, kind, width, height;
    uint slice, channels, plain, first;
    uint row, number;
};
RWByteAddressBuffer pixels : register(u0);
RWByteAddressBuffer ranges : register(u1);

float4 load(uint2 p) {
    switch (kind) {
        case 0: { Texture2DArray<float4> t = ResourceDescriptorHeap[view]; return t.Load(int4(p, 0, 0)); }
        case 1: { Texture2DArray<uint4> t = ResourceDescriptorHeap[view]; return float4(t.Load(int4(p, 0, 0))); }
        case 2: { Texture2DArray<int4> t = ResourceDescriptorHeap[view]; return float4(t.Load(int4(p, 0, 0))); }
        case 3: { Texture3D<float4> t = ResourceDescriptorHeap[view]; return t.Load(int4(p, slice, 0)); }
        case 4: { Texture3D<uint4> t = ResourceDescriptorHeap[view]; return float4(t.Load(int4(p, slice, 0))); }
        default: { Texture2DMSArray<float4> t = ResourceDescriptorHeap[view]; return t.Load(int3(p, 0), 0); }
    }
}

// (By their bits: a compiler may take a comparison to be always true.)
bool3 odd(float3 v) { return (asuint(v) & 0x7fffffff) >= 0x7f800000; }
bool3 none(float3 v) { return (asuint(v) & 0x7fffffff) > 0x7f800000; }

float3 shown(float4 v) { return channels == 1 ? v.rrr : channels == 2 ? float3(v.rg, 0) : v.rgb; }

[numthreads(1, 1, 1)] void range() {
    float3 low = 3e38, high = -3e38, sum = 0;
    uint n = 0, bad = 0;
    for (uint y = 0; y < 36; y++) {
        for (uint x = 0; x < 64; x++) {
            float3 v = shown(load(uint2((float2(x, y) + 0.5) / float2(64, 36) * float2(width, height))));
            if (any(odd(v))) { bad++; continue; }
            low = min(low, v);
            high = max(high, v);
            sum += abs(v);
            n++;
        }
    }
    ranges.Store4(64 * number, uint4(asuint(low), n));
    ranges.Store4(64 * number + 16, uint4(asuint(high), bad));
    ranges.Store4(64 * number + 32, uint4(asuint(sum / max(n, 1)), 0));
}

[numthreads(8, 8, 1)] void tile(uint2 id : SV_DispatchThreadID) {
    if (id.x >= 320 || id.y >= 180) return;
    float2 p = (id + 0.5) * max(width / 320.0, height / 180.0);
    float3 c = 0.12;
    if (p.x < width && p.y < height) {
        c = shown(load(uint2(p)));
        if (any(none(c))) {
            c = float3(1, 0, 1);
        } else if (any(odd(c))) {
            c = float3(1, 1, 0);
        } else if (!plain) {
            float3 low = asfloat(ranges.Load3(64 * number)), high = asfloat(ranges.Load3(64 * number + 16));
            float3 mean = asfloat(ranges.Load3(64 * number + 32));
            if (channels == 1) {
                c = pow(saturate((c - low) / max(high - low, 1e-20)), 0.4);
            } else if (any(low < 0)) {
                c = saturate((c - low) / max(high - low, 1e-20));
            } else {
                c = pow(c / (c + 2 * max(max(mean.r, mean.g), max(mean.b, 1e-20))), 1 / 2.2);
            }
        }
    }
    uint3 b = uint3(saturate(c) * 255 + 0.5);
    pixels.Store(4 * (first + id.y * row + id.x), b.b | b.g << 8 | b.r << 16 | 0xff000000);
}
