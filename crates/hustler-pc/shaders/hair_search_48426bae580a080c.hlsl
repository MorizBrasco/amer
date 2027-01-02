// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) SavageCore/EngineHook contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
// Adapted from SavageCore/EngineHook `enginehook-shader-tuning` (`hair-search`, GPL-3.0-or-later)
// and exact binding/arithmetic layout of console shader `48426bae580a080c` in `amer-hustler`.
//
// Replaces the O(N) linear scan (up to 1024..4096 ascending hair records) with an O(log2 N)
// per-lane binary search while preserving 100% bit-exact range verification and output encoding.
// Bindings match `render.pack` VSH5 for `48426bae580a080c` identically:
//   - cb0, space0: 16 dwords UserData (`cb0[1].z = first`, `cb0[1].w = count`,
//                  `cb0[2].w = first_group_x`, `cb0[3].x = raw_shift_bits`)
//   - t0, space2:  ByteAddressBuffer (24-byte hair records)
//   - u0, space2:  RWBuffer<float4>  (output hair index buffer)

cbuffer UserData : register(b0, space0)
{
    uint4 ud[4];
};

ByteAddressBuffer HairRecords : register(t0, space2);
RWBuffer<float4> HairIndices : register(u0, space2);

static const uint kCodeTable[43] = {
    0u, 1u, 2u, 1u, 3u, 2u,
    0xBF810000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u,
    0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u,
    0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u,
    0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u,
    0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u,
    0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u, 0xBF9F0000u,
    0xBF9F0000u
};

uint read_record_word(uint byte_off, uint shift)
{
    uint max_off = 2147483584u - shift;
    uint clamped = min(byte_off, max_off) + shift;
    return HairRecords.Load(clamped);
}

uint2 read_record_pair(uint byte_off, uint shift)
{
    uint max_off = 2147483584u - shift;
    uint clamped = min(byte_off, max_off) + shift;
    return HairRecords.Load2(clamped);
}

[numthreads(64, 1, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID)
{
    uint group = gid.x + ud[2].w;
    uint tid = (group << 6) + gtid.x;
    uint count = ud[1].w;
    if (count == 0u)
    {
        return;
    }

    uint first = ud[1].z;
    uint shift = (ud[3].x >> 28) & 12u;
    // Match original loop cap (4096 iterations in larp-shader).
    uint eff_count = min(count, 4096u);

    // Binary search for the last record in [0, eff_count) whose start <= tid.
    // Records are appended by the engine with a running total so starts ascend.
    uint lo = 0u;
    uint rem = eff_count;
    [loop]
    while (rem > 1u)
    {
        uint half_rem = rem >> 1;
        uint mid = lo + half_rem;
        uint rec = first + mid;
        uint start_w = read_record_word(rec * 24u + 8u, shift) & 0x0FFFFFFFu;
        if (start_w <= tid)
        {
            lo = mid;
        }
        rem -= half_rem;
    }

    // Exact range verification (identical to original linear loop check).
    uint cand = first + lo;
    uint2 pair = read_record_pair(cand * 24u + 8u, shift);
    uint r_start = pair.x & 0x0FFFFFFFu;
    uint r_len = pair.y & 0x01FFFFFFu;
    if (!(r_start <= tid && (r_start + r_len) > tid))
    {
        return;
    }

    // Exact epilog copied bit-for-bit from translated 48426bae580a080c.
    uint base_off = cand * 24u;
    uint w8 = read_record_word(base_off + 8u, shift);
    uint w20 = read_record_word(base_off + 20u, shift);
    uint rel = tid - w8;
    uint n = w20 & 255u;
    uint six_n = 6u * n;
    uint denom = n * 6u - 6u;
    uint neg_denom = 6u - six_n;

    float fdenom = (float)denom;
    float rcp_f = 1.0f / fdenom;
    // 0x41EFFFFFC0000000 in f64 = 0x4F7FFFFF in f32 = 4294967040.0f
    float scaled = asfloat(0x4F7FFFFFu) * rcp_f;
    uint m0 = (uint)scaled;
    uint prod_lo = neg_denom * m0;
    uint umul_hi1 = (uint)(((uint64_t)m0 * (uint64_t)prod_lo) >> 32);
    uint m1 = m0 + umul_hi1;
    uint q = (uint)(((uint64_t)rel * (uint64_t)m1) >> 32);
    uint r0 = rel - q * denom;

    bool c1 = r0 >= denom;
    uint r1 = c1 ? (r0 - denom) : r0;
    bool c2 = r1 >= denom;
    uint r2 = c2 ? (r1 - denom) : r1;

    uint q6 = (uint)(((uint64_t)0xAAAAAAABu * (uint64_t)r2) >> 32);
    uint div6 = q6 >> 2;
    uint rem6 = r2 - ((div6 << 2) + (div6 << 1));
    uint tbl_idx = min(rem6, 42u);
    uint tbl_val = kCodeTable[tbl_idx];

    uint q_adj1 = c1 ? (q + 1u) : q;
    uint q_adj2 = c2 ? (q_adj1 + 1u) : q_adj1;
    uint out_u32 = (((n * q_adj2) + div6) << 1) + tbl_val;
    float out_f = asfloat(out_u32);

    uint dst = min(tid, 134217727u);
    HairIndices[dst] = float4(out_f, out_f, out_f, out_f);
}
