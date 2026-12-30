// The things that move by themselves and that reflections show, for DLSS Ray Reconstruction (src/render/rr/objects.rs): where each of them was in the
// frame before. Five programs, one for each step.
//
//   dxc -T cs_6_0 -E take -O3 -HV 2021 -Fo rr_objects_take.dxil rr_objects.hlsl     (the same for ask, pair, reset and keep)
//
// From Fidelity (larp-gpu's rr/objects.rs, GPL-3.0-or-later), which has it from beer 0.13.0.
//
// A list of instances: how many and the number of its build, then 64 bytes an instance as the builder of structures has them (three rows of four floats
// from the eye, then the address of the bottom level at 56). `pairs`: how many, then for each instance its rows now and its rows before; behind them who
// takes each instance of the frame before, whom each of this one asks for, and the instances of the frame before by their bottom level.

cbuffer Constants : register(b0) {
    float3 eye_step;
    uint count_or_history;
};
ByteAddressBuffer built : register(t0);
RWStructuredBuffer<uint> now : register(u0);
RWStructuredBuffer<uint> before : register(u1);
RWStructuredBuffer<uint> pairs : register(u2);
// Dwords at byte addresses (multiples of 4).
#define LD(b, a) b[(a) >> 2]
#define LD2(b, a) uint2(b[(a) >> 2], b[((a) >> 2) + 1])
#define LD4(b, a) uint4(b[(a) >> 2], b[((a) >> 2) + 1], b[((a) >> 2) + 2], b[((a) >> 2) + 3])
#define ST(b, a, v) b[(a) >> 2] = (v)
#define ST2(b, a, v) { uint2 st_v = (v); uint st_a = (a) >> 2; b[st_a] = st_v.x; b[st_a + 1] = st_v.y; }
#define ST4(b, a, v) { uint4 st_v = (v); uint st_a = (a) >> 2; b[st_a] = st_v.x; b[st_a + 1] = st_v.y; b[st_a + 2] = st_v.z; b[st_a + 3] = st_v.w; }
static const uint MOST = 32767;
static const int NEAR = 4;
// An instance that moved farther between two upscalings is another one.
static const float REACH = 4.0;
static const uint HASH_BUCKETS = 65536;
static const uint HASH_MASK = HASH_BUCKETS - 1;
static const uint TAKERS = 16 + 96 * 32768;
static const uint ASKED = TAKERS + 4 * 32768;
static const uint NEXT = ASKED + 4 * 32768;
static const uint HEADS = NEXT + 4 * 32768;

uint blas_bucket(uint2 blas) {
    uint h = blas.x ^ (blas.y * 0x9e3779b9u);
    h ^= h >> 16;
    h *= 0x7feb352du;
    h ^= h >> 15;
    return h & HASH_MASK;
}

// A structure was built whose instances the rays of reflections meet: its count_or_history instances, as the builder has them.
[numthreads(64, 1, 1)]
void take(uint3 id : SV_DispatchThreadID) {
    uint count = min(count_or_history, MOST);
    if (id.x == 0) {
        ST2(now, 0, uint2(count, LD(now, 4) + 1));
    }
    if (id.x >= count) {
        return;
    }
    uint from = 64 * min(id.x, count - 1);
    for (uint part = 0; part < 64; part += 16) {
        ST4(now, 16 + 64 * id.x + part, built.Load4(from + part));
    }
}

// How far instance `other` of the upscaling before was from `at`, after
// the eye's step: REACH where it is of another bottom level.
float distance_to(uint2 blas, float3 at, uint other) {
    uint4 name = LD4(before, 16 + 64 * other + 48);
    float3 was = float3(asfloat(LD(before, 16 + 64 * other + 12)), asfloat(LD(before, 16 + 64 * other + 28)),
        asfloat(LD(before, 16 + 64 * other + 44)));
    return any(name.zw != blas) ? REACH : length(at - was - eye_step);
}

// Each instance asks for the instance of its bottom level that was nearest
// it at the upscaling before; an instance of the upscaling before goes to
// the nearest that asks for it. count_or_history: whether the one before is
// the upscaling just before.
[numthreads(64, 1, 1)]
void ask(uint3 id : SV_DispatchThreadID) {
    uint2 head = LD2(now, 0);
    uint2 old = LD2(before, 0);
    if (id.x >= min(head.x, MOST)) {
        return;
    }
    uint at = 16 + 64 * id.x;
    uint2 blas = LD4(now, at + 48).zw;
    float3 place = float3(asfloat(LD(now, at + 12)), asfloat(LD(now, at + 28)), asfloat(LD(now, at + 44)));
    float best = REACH;
    uint found = MOST;
    if (count_or_history != 0 && old.y != head.y && any(blas != 0)) {
        uint last = min(old.x, MOST);
        int first = max(0, int(id.x) - NEAR);
        int end = min(int(last), int(id.x) + NEAR + 1);
        for (int near = first; near < end; ++near) {
            float d = distance_to(blas, place, near);
            if (d < best) {
                best = d;
                found = near;
            }
        }
        // (One at rest is found beside its own index; one that moved or
        // shifted in the array, in the bucket of its bottom level.)
        if (best > 0.002) {
            uint entry = LD(pairs, HEADS + 4 * blas_bucket(blas));
            for (uint step = 0; step < 512 && entry != 0; ++step) {
                uint other = entry - 1;
                float d = distance_to(blas, place, other);
                if (d < best) {
                    best = d;
                    found = other;
                }
                entry = LD(pairs, NEXT + 4 * other);
            }
        }
    }
    uint millimetres = uint(best * 1000.0);
    ST(pairs, ASKED + 4 * id.x, (millimetres << 15) | found);
    if (found != MOST) {
        uint ignored;
        InterlockedMin(pairs[(TAKERS + 4 * found) >> 2], (millimetres << 15) | id.x, ignored);
    }
}

// Each instance with the transform of its partner; without one, as an
// instance at rest.
[numthreads(64, 1, 1)]
void pair(uint3 id : SV_DispatchThreadID) {
    uint count = min(LD(now, 0), MOST);
    if (id.x == 0) {
        ST(pairs, 0, count);
    }
    if (id.x >= count) {
        return;
    }
    uint at = 16 + 64 * id.x;
    float4 rows[3] = { asfloat(LD4(now, at)), asfloat(LD4(now, at + 16)), asfloat(LD4(now, at + 32)) };
    uint asked = LD(pairs, ASKED + 4 * id.x);
    uint found = asked & MOST;
    if (found != MOST && (LD(pairs, TAKERS + 4 * found) & MOST) != id.x) {
        found = MOST;
    }
    uint out_at = 16 + 96 * id.x;
    for (uint r = 0; r < 3; ++r) {
        ST4(pairs, out_at + 16 * r, asuint(rows[r]));
        float4 was = asfloat(LD4(before, 16 + 64 * (found != MOST ? found : id.x) + 16 * r));
        if (found == MOST) {
            was = float4(rows[r].xyz, rows[r].w - eye_step[r]);
        }
        ST4(pairs, out_at + 48 + 16 * r, asuint(was));
    }
}

// Clears the buckets and the partners' claims ahead of keep.
[numthreads(64, 1, 1)]
void reset(uint3 id : SV_DispatchThreadID) {
    if (id.x < HASH_BUCKETS / 4) {
        ST4(pairs, HEADS + 16 * id.x, uint4(0, 0, 0, 0));
    }
    if (id.x < (MOST + 1) / 4) {
        ST4(pairs, TAKERS + 16 * id.x, uint4(0xffffffff, 0xffffffff, 0xffffffff, 0xffffffff));
    }
}

// This upscaling's instances, for the next, in buckets by bottom level.
[numthreads(64, 1, 1)]
void keep(uint3 id : SV_DispatchThreadID) {
    uint2 head = LD2(now, 0);
    if (id.x == 0) {
        ST2(before, 0, head);
    }
    if (id.x >= min(head.x, MOST)) {
        return;
    }
    uint at = 16 + 64 * id.x;
    for (uint part = 0; part < 64; part += 16) {
        ST4(before, at + part, LD4(now, at + part));
    }
    uint2 blas = LD4(now, at + 48).zw;
    if (any(blas != 0)) {
        uint prev;
        InterlockedExchange(pairs[(HEADS + 4 * blas_bucket(blas)) >> 2], id.x + 1, prev);
        ST(pairs, NEXT + 4 * id.x, prev);
    }
}
