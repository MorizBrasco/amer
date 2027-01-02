// SPDX-License-Identifier: GPL-3.0-or-later
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// What the window shows (src/render/screen.rs): the engine's picture, and its interface over it.
//
//   dxc -T vs_6_6 -E corner -Qstrip_reflect -Fo screen_corner.dxil screen.hlsl
//   dxc -T ps_6_6 -E texel -Qstrip_reflect -Fo screen_texel.dxil screen.hlsl
//   dxc -T ps_6_6 -E scaled -Qstrip_reflect -Fo screen_scaled.dxil screen.hlsl
//   dxc -T ps_6_6 -E pane -Qstrip_reflect -Fo screen_pane.dxil screen.hlsl

cbuffer C : register(b0) {
    uint under, over, what;
    float white;
    // Where in the window's buffer the picture lies: as large as this, from there on.
    float2 size, corner_at;
    // Optical grading & de-wash parameters (active only when `what & GRADE_ACTIVE`).
    uint filter_preset;
    float filter_strength;
    float black_level;
    float vibrance;
    float contrast;
    float sharpen;
    float exposure_mul;
    float grade_pad;
};
SamplerState stretch : register(s0);

static const uint COVERED = 1, UNDER_IS_PLAIN = 2, OVER_IS_PLAIN = 4, GRADE_ACTIVE = 8;

float4 corner(uint i : SV_VertexID) : SV_Position {
    return float4(float2(i & 1, i >> 1) * 4.0 - 1.0, 0.0, 1.0);
}

float3 pq(float3 nits) {
    float3 p = pow(saturate(nits / 10000.0), 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}

float3 pq_to_linear(float3 v) {
    float3 p = pow(max(v, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-6);
    return pow(num / den, 1.0 / 0.1593017578125) * 10000.0;
}

float4 brought(float4 c, float white) {
    float covers = saturate(c.a);
    float3 l = pow(saturate(c.rgb / max(covers, 1e-4)), 2.2);
    float3 wide = float3(
        dot(l, float3(0.6274039, 0.3292830, 0.0433131)),
        dot(l, float3(0.0690973, 0.9195404, 0.0113623)),
        dot(l, float3(0.0163914, 0.0880133, 0.8955953)));
    return float4(pq(wide * white) * covers, covers);
}

// ---------------------------------------------------------------------------
// Optical de-wash, tone curve, color presets, CAS-lite clarity & IGN dither
// Runs strictly on `under` (pure 3D scene) before `over` (HUD/UI) compositing.
// ---------------------------------------------------------------------------

float luma709(float3 c) {
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}

float3 filmic_scurve(float3 c, float amt) {
    float3 s = saturate(c);
    return c + amt * s * (1.0 - s) * (s - 0.5) * 3.6;
}

// Strictly monotonic C-infinity localized toe black-floor removal (zero crush, zero midtone darkening).
// Removes only the lifted gray haze near black (0..8%) and decays back to 0 before midtones (>15%).
// Guarantees d/dx > 0 everywhere when bp * 28.0 < 1.0 (bp <= 0.032).
float3 dewash_toe(float3 c, float bp) {
    if (bp <= 1e-5)
        return c;
    float b = min(bp, 0.032);
    float3 x = saturate(c);
    float3 fog = b * (1.0 - exp(-x * 28.0)) * exp(-x * 5.5);
    return saturate(x - fog);
}

float3 skin_safe_vibrance(float3 c, float amount) {
    float lum = luma709(c);
    float mx = max(c.r, max(c.g, c.b));
    float mn = min(c.r, min(c.g, c.b));
    float sat = saturate(mx - mn);
    float skin = smoothstep(0.02, 0.18, c.r - c.g) * smoothstep(0.01, 0.15, c.g - c.b);
    // Roll off vibrance in deep shadows so low-res RTGI/reflection denoiser chroma noise is never amplified.
    float shadow_guard = smoothstep(0.04, 0.22, lum);
    float amt = amount * shadow_guard * (1.0 - sat * 0.72) * lerp(1.0, 0.52, skin);
    return lum + (c - lum) * (1.0 + amt);
}

float3 apply_preset(float3 c, uint preset) {
    float lum = saturate(luma709(c));
    float sh = pow(1.0 - lum, 2.2);
    float hi = pow(lum, 1.8);
    float mid = saturate(1.0 - sh - hi);
    float mx = max(c.r, max(c.g, c.b));
    float mn = min(c.r, min(c.g, c.b));
    float sat = mx - mn;

    if (preset == 1u) {
        // Vice 35mm (Kodak 2383 Print): emerald-teal shadows, warm golden highlights, natural skin
        float3 print_c = float3(
            dot(c, float3(1.035, -0.020, -0.015)),
            dot(c, float3(-0.010, 1.015, -0.005)),
            dot(c, float3(-0.018, 0.012, 1.006)));
        print_c += float3(-0.022, 0.010, 0.020) * sh;
        print_c += float3(0.032, 0.014, -0.022) * hi;
        return filmic_scurve(print_c, 0.14);
    } else if (preset == 2u) {
        // Miami Vice '84 (Michael Mann Night): deep slate-indigo shadows, selective cyan-magenta neon
        float3 noir = c;
        noir += float3(-0.026, -0.004, 0.034) * sh;
        noir += float3(0.008, 0.006, 0.012) * hi;
        float neon = smoothstep(0.22, 0.65, sat);
        float nl = luma709(noir);
        noir = lerp(noir, nl + (noir - nl) * 1.22, neon);
        return filmic_scurve(noir, 0.20);
    } else if (preset == 3u) {
        // Golden Coast (Fuji Velvia Luxury): deep ocean aqua/blues + warm amber-peach sunlight
        float3 vel = c;
        float blue_w = smoothstep(0.05, 0.35, c.b - c.r);
        vel += float3(-0.018, 0.010, 0.028) * blue_w * (0.4 + 0.6 * mid);
        vel += float3(0.034, 0.013, -0.018) * hi;
        float vl = luma709(vel);
        vel = vl + (vel - vl) * (1.0 + 0.14 * (1.0 - sat));
        return filmic_scurve(vel, 0.12);
    } else if (preset == 4u) {
        // Silver Action (Bleach Bypass ENR): graphite silver contrast, selective red preservation
        float l = luma709(c);
        float red_keep = smoothstep(0.08, 0.32, c.r - max(c.g, c.b));
        float desat = lerp(0.66, 1.04, red_keep);
        float3 bb = lerp(l.xxx, c, desat);
        float3 overlay = (l < 0.5) ? (2.0 * bb * l) : (1.0 - 2.0 * (1.0 - bb) * (1.0 - l));
        bb = lerp(bb, overlay, 0.30);
        bb += float3(-0.012, -0.010, -0.004) * sh;
        return filmic_scurve(bb, 0.16);
    } else if (preset == 5u) {
        // Natural (True-Brightness Optical De-Wash): clears lifted green-gray black haze
        // while preserving full shadow readability and bright airy midtones (0% darkening).
        float3 nat = c + float3(0.001, -0.0035, 0.0025) * pow(1.0 - lum, 3.0);
        nat = dewash_toe(nat, 0.016);
        nat += 0.022 * smoothstep(0.14, 0.85, lum) * (1.0 - nat * 0.85);
        return skin_safe_vibrance(nat, 0.09);
    } else if (preset == 6u) {
        // Midnight 800T (CineStill Tungsten): cool tungsten shadows + warm amber-red highlight halation
        float3 cs = c;
        cs += float3(-0.020, 0.005, 0.028) * (sh + 0.45 * mid);
        float hal = smoothstep(0.74, 1.0, mx);
        cs += float3(0.065, 0.026, 0.010) * hal;
        return filmic_scurve(cs, 0.15);
    } else if (preset == 7u) {
        // Editorial 400 (Kodak Portra): soft lifted shadow toe, silky shoulder, flattering warm skin
        float3 pt = c;
        pt += float3(0.016, 0.012, 0.008) * sh;
        pt += float3(0.018, 0.007, -0.012) * mid;
        pt = lerp(pt, pt / (1.0 + 0.18 * max(pt - 0.72, 0.0)), hi);
        float pl = luma709(pt);
        pt = pl + (pt - pl) * 1.04;
        return filmic_scurve(pt, 0.06);
    } else if (preset == 8u) {
        // Next-Gen (Bright Daylight Optical Upgrade: gentle anti-crush black floor, clean shaded walls
        // without RTGI denoiser amplification, soft HDR-like sunlight lift & shadow-safe Vice vibrance).
        float3 ng = c + float3(0.0005, -0.0022, 0.0017) * pow(1.0 - lum, 3.0);
        ng = dewash_toe(ng, 0.019);
        // Lift midtones and highlights smoothly above shaded-wall luma (~0.18+) so RTGI noise stays calm.
        float mid_hi = smoothstep(0.18, 0.82, lum);
        ng += 0.042 * mid_hi * (1.0 - ng * 0.82);
        // Clean-white highlight recovery (offsets console's warm-muted white point)
        ng *= lerp(float3(1.0, 1.0, 1.0), float3(1.005, 1.010, 1.018), hi);
        // Vivid sky/ocean/foliage/neon with human skin and dark-shadow noise protection
        return skin_safe_vibrance(ng, 0.18);
    }
    return c;
}

float3 apply_user_adjustments(float3 c) {
    if (black_level > 0.001) {
        c = dewash_toe(c, black_level * 0.032);
    }
    if (abs(vibrance) > 0.001) {
        c = skin_safe_vibrance(c, vibrance);
    }
    if (abs(contrast) > 0.001) {
        c = filmic_scurve(c, contrast * 1.6);
    }
    return c;
}

float3 cas_lite(float3 c, float3 n, float3 s, float3 e, float3 w, float amount) {
    float3 mn = min(c, min(min(n, s), min(e, w)));
    float3 mx = max(c, max(max(n, s), max(e, w)));
    float3 amp = saturate(min(mn, 1.0 - mx) / max(mx, 1e-4));
    float3 wt = -sqrt(amp) * (0.20 * amount);
    float3 rcp = 1.0 / (1.0 + 4.0 * wt);
    return saturate((c + wt * (n + s + e + w)) * rcp);
}

// Interleaved Gradient Noise (Jimenez 2014) triangular 1-LSB dither to prevent 8-bit sky/shadow banding.
float ign_dither(float2 pos) {
    float n1 = frac(52.9829189 * frac(dot(pos, float2(0.06711056, 0.00583715))));
    float n2 = frac(52.9829189 * frac(dot(pos + float2(17.0, 31.0), float2(0.06711056, 0.00583715))));
    return (n1 - n2) / 255.0;
}

float effective_sharpen() {
    // Respect the user's explicit Sharpen setting: never inject hidden CAS on Next-Gen,
    // which otherwise sharpens low-res RTGI/reflection denoiser blotches on shaded walls.
    return min(sharpen, 0.55);
}

float3 grade_sdr(float3 rgb, float2 pos) {
    if (abs(exposure_mul - 1.0) > 1e-4) {
        float3 lin = pow(max(rgb, 0.0), 2.2) * exposure_mul;
        rgb = pow(saturate(lin), 1.0 / 2.2);
    }
    if (filter_preset != 0u && filter_strength > 0.001) {
        rgb = lerp(rgb, saturate(apply_preset(rgb, filter_preset)), filter_strength);
    }
    rgb = apply_user_adjustments(rgb);
    return saturate(rgb + ign_dither(pos));
}

float3 grade_hdr(float3 pq_rgb, float pw_nits) {
    float3 nits = pq_to_linear(pq_rgb) * exposure_mul;
    bool need_tone = (filter_preset != 0u && filter_strength > 0.001)
        || black_level > 0.001
        || abs(vibrance) > 0.001
        || abs(contrast) > 0.001;
    if (need_tone) {
        float pw = max(pw_nits, 80.0);
        float3 norm = nits / pw;
        float peak = max(1.0, max(norm.r, max(norm.g, norm.b)));
        float3 sdr = pow(saturate(norm / peak), 1.0 / 2.2);
        if (filter_preset != 0u && filter_strength > 0.001) {
            sdr = lerp(sdr, saturate(apply_preset(sdr, filter_preset)), filter_strength);
        }
        sdr = saturate(apply_user_adjustments(sdr));
        nits = pow(sdr, 2.2) * (peak * pw);
    }
    return pq(nits);
}

float4 texel(float4 at : SV_Position) : SV_Target {
    Texture2D<float4> picture = ResourceDescriptorHeap[under];
    int2 px = int2(at.xy);
    float4 c = float4(picture.Load(int3(px, 0)).rgb, 1.0);
    if (what & GRADE_ACTIVE) {
        float sharp = effective_sharpen();
        if (sharp > 0.001) {
            uint2 dim;
            picture.GetDimensions(dim.x, dim.y);
            int2 last = max(int2(dim) - 1, int2(0, 0));
            float3 n = picture.Load(int3(clamp(px + int2(0, -1), int2(0, 0), last), 0)).rgb;
            float3 s = picture.Load(int3(clamp(px + int2(0,  1), int2(0, 0), last), 0)).rgb;
            float3 e = picture.Load(int3(clamp(px + int2( 1, 0), int2(0, 0), last), 0)).rgb;
            float3 w = picture.Load(int3(clamp(px + int2(-1, 0), int2(0, 0), last), 0)).rgb;
            c.rgb = cas_lite(c.rgb, n, s, e, w, sharp);
        }
        if (white > 0.0 && !(what & UNDER_IS_PLAIN)) {
            c.rgb = grade_hdr(c.rgb, white);
        } else {
            c.rgb = grade_sdr(c.rgb, at.xy);
        }
    }
    if (what & UNDER_IS_PLAIN)
        c = brought(c, white);
    if (what & COVERED) {
        Texture2D<float4> laid = ResourceDescriptorHeap[over];
        float4 i = laid.SampleLevel(stretch, at.xy / size, 0.0);
        if (what & OVER_IS_PLAIN)
            i = brought(i, white);
        c.rgb = c.rgb * (1.0 - i.a) + i.rgb;
    }
    return float4(c.rgb, 1.0);
}

float4 mean(Texture2D<float4> t, float2 at, float2 step, int2 last) {
    float2 from = at - 0.5 * step, to = at + 0.5 * step;
    int2 first = int2(floor(from)), end = min(int2(ceil(to)), first + 16);
    float4 sum = 0.0;
    float all = 0.0;
    [loop] for (int y = first.y; y < end.y; ++y) {
        float high = min(to.y, y + 1.0) - max(from.y, float(y));
        [loop] for (int x = first.x; x < end.x; ++x) {
            float covers = high * (min(to.x, x + 1.0) - max(from.x, float(x)));
            sum += covers * t.Load(int3(clamp(int2(x, y), int2(0, 0), last), 0));
            all += covers;
        }
    }
    return sum / max(all, 1e-6);
}

float4 parts(float f) {
    float3 p = float3(f, f * f, f * f * f);
    return float4(
        dot(p, float3(-0.5, 1.0, -0.5)),
        dot(p, float3(0.0, -2.5, 1.5)) + 1.0,
        dot(p, float3(0.5, 2.0, -1.5)),
        dot(p, float3(0.0, -0.5, 0.5)));
}

float4 curve(Texture2D<float4> t, float2 at, int2 last) {
    float2 begin = floor(at - 0.5), f = at - 0.5 - begin;
    float4 across = parts(f.x), down = parts(f.y);
    float4 sum = 0.0, least = 1e9, most = -1e9;
    [unroll] for (int y = 0; y < 4; ++y) {
        [unroll] for (int x = 0; x < 4; ++x) {
            float4 c = t.Load(int3(clamp(int2(begin) + int2(x, y) - 1, int2(0, 0), last), 0));
            sum += across[x] * down[y] * c;
            if ((x == 1 || x == 2) && (y == 1 || y == 2)) {
                least = min(least, c);
                most = max(most, c);
            }
        }
    }
    return clamp(sum, least, most);
}

float4 resized(Texture2D<float4> t, float2 p) {
    uint2 has;
    t.GetDimensions(has.x, has.y);
    float2 step = has / size;
    int2 last = int2(has) - 1;
    if (all(has == uint2(size)))
        return t.Load(int3(p, 0));
    if (any(step > 1.0))
        return mean(t, p * step, max(step, 1.0), last);
    return curve(t, p * step, last);
}

float4 scaled(float4 at : SV_Position) : SV_Target {
    Texture2D<float4> picture = ResourceDescriptorHeap[under];
    float2 p = at.xy - corner_at;
    float4 c = float4(resized(picture, p).rgb, 1.0);
    if (what & GRADE_ACTIVE) {
        float sharp = effective_sharpen();
        if (sharp > 0.001) {
            float2 uv = p / size;
            float2 inv = 1.0 / size;
            float3 n = picture.SampleLevel(stretch, uv + float2(0.0, -inv.y), 0.0).rgb;
            float3 s = picture.SampleLevel(stretch, uv + float2(0.0,  inv.y), 0.0).rgb;
            float3 e = picture.SampleLevel(stretch, uv + float2( inv.x, 0.0), 0.0).rgb;
            float3 w = picture.SampleLevel(stretch, uv + float2(-inv.x, 0.0), 0.0).rgb;
            c.rgb = cas_lite(c.rgb, n, s, e, w, sharp);
        }
        if (white > 0.0 && !(what & UNDER_IS_PLAIN)) {
            c.rgb = grade_hdr(c.rgb, white);
        } else {
            c.rgb = grade_sdr(c.rgb, at.xy);
        }
    }
    if (what & UNDER_IS_PLAIN)
        c = brought(c, white);
    if (what & COVERED) {
        Texture2D<float4> laid = ResourceDescriptorHeap[over];
        float4 i = resized(laid, p);
        if (what & OVER_IS_PLAIN)
            i = brought(i, white);
        c.rgb = c.rgb * (1.0 - i.a) + i.rgb;
    }
    return float4(c.rgb, 1.0);
}

ByteAddressBuffer sheet : register(t0);

float4 pane(float4 at : SV_Position) : SV_Target {
    uint4 box = sheet.Load4(0);
    float nits = asfloat(sheet.Load(16));
    uint2 p = min(uint2(at.xy) - box.xy, box.zw - 1);
    uint c = sheet.Load(32 + 4 * (p.y * box.z + p.x));
    float4 t = float4(c >> 16 & 255, c >> 8 & 255, c & 255, c >> 24) / 255.0;
    return nits > 0.0 ? brought(t, nits) : t;
}
