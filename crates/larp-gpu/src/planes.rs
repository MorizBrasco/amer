// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The display planes of a present, drawn into the window's back buffer.
//!
//! The title hands the display one or two planes with each present
//! (`frame_end`): its back buffer, and, where its video settings ask for a
//! user interface of its own size (its Series S preset does), a second
//! back buffer that its HUD phase draws the whole interface into: start
//! screen, menus, map, HUD (`pass_rphase_hud_postfx_q`; with one plane it
//! draws the interface into a target of its own and lays that over its
//! back buffer itself). Each plane covers the whole screen (the placement
//! it passes is the constant 0, 0, 1, 1) whatever its size, and the
//! console's display lays them over each other.
//!
//! Here the window's back buffer is the screen: every plane is drawn over
//! all of it, stretched if it is of another size, the base plane as it is
//! and each other one, in the order the title gives them, blended over what
//! is there by its alpha. The blend takes the plane's colours as already
//! weighted by its alpha (one, one minus alpha): that is what blending
//! interface elements into a cleared target leaves in it.
//!
//! The base is the first plane, except under an HDR output mode with two
//! planes: there `frame_end` gives the interface first (sRGB, 8 bits) and
//! the scene second (HDR10 colour space, 10 bits), and the scene is the
//! base, the interface blended over it (`queue::base_plane`).
//!
//! Not read in the title: the blend its own one-plane path uses for the
//! same picture.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const SOURCE: &str = r#"
Texture2D<float4> plane : register(t0);
SamplerState stretch : register(s0);
cbuffer Params : register(b0) {
    float exposure_mul;
    float paper_white_nits;
    uint flags;
    uint filter_preset;
    float filter_strength;
    float vibrance;
    float contrast;
    float sharpen;
    float inv_w;
    float inv_h;
    float soft;
};
struct Corner {
    float4 at : SV_Position;
    float2 uv : TEXCOORD0;
};
Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    c.at = float4(c.uv.x * 2.0 - 1.0, 1.0 - c.uv.y * 2.0, 0.0, 1.0);
    return c;
}
float3 pq_to_linear(float3 pq) {
    float3 p = pow(max(pq, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-6);
    return pow(num / den, 1.0 / 0.1593017578125) * 10000.0;
}
float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}
float luma709(float3 c) {
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}
float3 filmic_scurve(float3 c, float amt) {
    float3 s = saturate(c);
    return c + amt * s * (1.0 - s) * (s - 0.5) * 3.6;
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
            dot(c, float3(-0.018, 0.012, 1.006))
        );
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
        // Natural Optics (ARRI Neutral): removes mild green-warm haze, crisp true blacks & balance
        float3 clean = c - 0.014 * smoothstep(0.0, 0.18, lum) * (1.0 - lum);
        clean += float3(-0.008, -0.005, 0.011) * sh;
        clean += float3(0.004, 0.002, 0.004) * hi;
        float cl = luma709(clean);
        clean = cl + (clean - cl) * 1.05;
        return filmic_scurve(clean, 0.10);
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
    }
    return c;
}
float3 apply_vibrance_and_contrast(float3 c) {
    if (abs(vibrance) > 0.001) {
        float lum = luma709(c);
        float mx = max(c.r, max(c.g, c.b));
        float mn = min(c.r, min(c.g, c.b));
        float sat = saturate(mx - mn);
        float skin = smoothstep(0.02, 0.18, c.r - c.g) * smoothstep(0.01, 0.15, c.g - c.b);
        float amt = vibrance * (1.0 - sat * 0.75) * lerp(1.0, 0.55, skin);
        c = lum + (c - lum) * (1.0 + amt);
    }
    if (abs(contrast) > 0.001) {
        c = filmic_scurve(c, contrast * 1.6);
    }
    return c;
}
float4 texel(Corner c) : SV_Target {
    float4 col = plane.Sample(stretch, c.uv);
    // flags & 2: SDR UI plane over HDR10 PQ back buffer (never filtered)
    if ((flags & 2u) != 0u) {
        float3 lin709 = pow(saturate(col.rgb), 2.2);
        float3 lin2020 = float3(
            0.6274039 * lin709.r + 0.3292830 * lin709.g + 0.0433131 * lin709.b,
            0.0690973 * lin709.r + 0.9195404 * lin709.g + 0.0113623 * lin709.b,
            0.0163914 * lin709.r + 0.0880133 * lin709.g + 0.8955953 * lin709.b
        );
        col.rgb = linear_to_pq(lin2020 * paper_white_nits);
        return col;
    }
    // Edge-aware CAS-lite 5-tap sharpening (base plane only, zero extra fetches when off)
    if (sharpen > 0.001 && inv_w > 0.0 && inv_h > 0.0) {
        float3 n = plane.Sample(stretch, c.uv + float2(0.0, -inv_h)).rgb;
        float3 s = plane.Sample(stretch, c.uv + float2(0.0,  inv_h)).rgb;
        float3 e = plane.Sample(stretch, c.uv + float2( inv_w, 0.0)).rgb;
        float3 w = plane.Sample(stretch, c.uv + float2(-inv_w, 0.0)).rgb;
        float3 mn = min(col.rgb, min(min(n, s), min(e, w)));
        float3 mx = max(col.rgb, max(max(n, s), max(e, w)));
        float3 amp = saturate(min(mn, 1.0 - mx) / max(mx, 1e-4));
        float3 wt = -sqrt(amp) * (0.20 * sharpen);
        float3 rcp = 1.0 / (1.0 + 4.0 * wt);
        col.rgb = saturate((col.rgb + wt * (n + s + e + w)) * rcp);
    }
    bool need_grade = (filter_preset != 0u && filter_strength > 0.001)
        || abs(vibrance) > 0.001
        || abs(contrast) > 0.001;
    if ((flags & 1u) != 0u) {
        if (exposure_mul != 1.0 || need_grade) {
            float3 nits = pq_to_linear(col.rgb) * exposure_mul;
            if (need_grade) {
                float pw = max(paper_white_nits, 80.0);
                float3 norm = nits / pw;
                float peak = max(1.0, max(norm.r, max(norm.g, norm.b)));
                float3 sdr = pow(saturate(norm / peak), 1.0 / 2.2);
                if (filter_preset != 0u && filter_strength > 0.001) {
                    sdr = lerp(sdr, saturate(apply_preset(sdr, filter_preset)), filter_strength);
                }
                sdr = saturate(apply_vibrance_and_contrast(sdr));
                nits = pow(sdr, 2.2) * (peak * pw);
            }
            col.rgb = linear_to_pq(nits);
        }
    } else {
        if (exposure_mul != 1.0) {
            float3 lin = pow(max(col.rgb, 0.0), 2.2);
            float k = exposure_mul > 1.0 ? saturate(soft) * (exposure_mul - 1.0) : 0.0;
            lin = lin * exposure_mul / (1.0 + k * lin);
            col.rgb = pow(saturate(lin), 1.0 / 2.2);
        }
        if (need_grade) {
            float3 rgb = col.rgb;
            if (filter_preset != 0u && filter_strength > 0.001) {
                rgb = lerp(rgb, saturate(apply_preset(rgb, filter_preset)), filter_strength);
            }
            col.rgb = saturate(apply_vibrance_and_contrast(rgb));
        }
    }
    return col;
}
"#;

/// Live exposure offset in EV (`LARP_EXPOSURE`, -2.0 to +2.0, 0.0 = off), stored as f32 bits.
static EXPOSURE_EV: AtomicU32 = AtomicU32::new(0);
/// Built-in Game Filter preset (`0` = off, `1..=7` = curated cinematic film presets).
static FILTER_PRESET: AtomicU32 = AtomicU32::new(0);
/// Built-in Game Filter strength (`0.0..=1.0`, default `1.0`), stored as f32 bits.
static FILTER_STRENGTH: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
/// Built-in Game Filter vibrance (`-0.20..=0.40`, default `0.0`), stored as f32 bits.
static FILTER_VIBRANCE: AtomicU32 = AtomicU32::new(0);
/// Built-in Game Filter filmic contrast (`-0.15..=0.25`, default `0.0`), stored as f32 bits.
static FILTER_CONTRAST: AtomicU32 = AtomicU32::new(0);
/// Built-in Game Filter CAS-lite sharpening (`0.0..=0.50`, default `0.0`), stored as f32 bits.
static FILTER_SHARPEN: AtomicU32 = AtomicU32::new(0);

/// Sets the live exposure offset in EV (clamped to `-2.0..=2.0`, 0.0 = off).
pub fn ask_exposure(ev: f64) {
    let clamped = if ev.is_finite() { (ev as f32).clamp(-2.0, 2.0) } else { 0.0 };
    EXPOSURE_EV.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Sets the built-in cinematic color filter preset (`0` = off, `1..=7`).
pub fn ask_color_filter(preset: u32) {
    FILTER_PRESET.store(preset.min(7), Ordering::Relaxed);
}

/// Sets the built-in cinematic color filter blend strength (`0.0..=1.0`).
pub fn ask_filter_strength(strength: f64) {
    let clamped = if strength.is_finite() { (strength as f32).clamp(0.0, 1.0) } else { 1.0 };
    FILTER_STRENGTH.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Sets luminance-preserving vibrance (`-0.20..=0.40`).
pub fn ask_filter_vibrance(v: f64) {
    let clamped = if v.is_finite() { (v as f32).clamp(-0.20, 0.40) } else { 0.0 };
    FILTER_VIBRANCE.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Sets filmic S-curve contrast (`-0.15..=0.25`).
pub fn ask_filter_contrast(c: f64) {
    let clamped = if c.is_finite() { (c as f32).clamp(-0.15, 0.25) } else { 0.0 };
    FILTER_CONTRAST.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Sets lightweight CAS-lite edge-aware sharpening (`0.0..=0.50`).
pub fn ask_filter_sharpen(s: f64) {
    let clamped = if s.is_finite() { (s as f32).clamp(0.0, 0.50) } else { 0.0 };
    FILTER_SHARPEN.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Current exposure offset in EV.
pub fn exposure_ev() -> f32 {
    f32::from_bits(EXPOSURE_EV.load(Ordering::Relaxed))
}

/// How much of a raised exposure rolls off into white instead of clipping
/// (`LARP_EXPOSURE_SOFT`, 0 = plain gain, 1 = white stays white; default 1).
fn exposure_soft_cell() -> &'static AtomicU32 {
    static SET: std::sync::OnceLock<AtomicU32> = std::sync::OnceLock::new();
    SET.get_or_init(|| {
        let v = std::env::var("LARP_EXPOSURE_SOFT")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .unwrap_or(1.0);
        AtomicU32::new(if v.is_finite() { v.clamp(0.0, 1.0) } else { 1.0 }.to_bits())
    })
}

pub(crate) fn exposure_soft() -> f32 {
    f32::from_bits(exposure_soft_cell().load(Ordering::Relaxed))
}

/// Sets the shoulder of a raised exposure (clamped to `0.0..=1.0`).
pub(crate) fn set_exposure_soft_live(spec: &str) {
    let Ok(v) = spec.trim().parse::<f32>() else {
        return;
    };
    if !v.is_finite() {
        return;
    }
    let v = v.clamp(0.0, 1.0);
    exposure_soft_cell().store(v.to_bits(), Ordering::Relaxed);
    tracing::info!(soft = v, "raised exposure's shoulder: updated live");
}

/// Whether any built-in color filter, vibrance, contrast, or CAS-lite sharpening is active.
pub fn filter_active() -> bool {
    let preset = FILTER_PRESET.load(Ordering::Relaxed);
    let strength = f32::from_bits(FILTER_STRENGTH.load(Ordering::Relaxed));
    let vib = f32::from_bits(FILTER_VIBRANCE.load(Ordering::Relaxed));
    let con = f32::from_bits(FILTER_CONTRAST.load(Ordering::Relaxed));
    let sh = f32::from_bits(FILTER_SHARPEN.load(Ordering::Relaxed));
    (preset != 0 && strength > 1e-4) || vib.abs() > 1e-4 || con.abs() > 1e-4 || sh > 1e-4
}

/// Whether a non-zero exposure offset or any built-in game filter is currently active
/// (when false, single-plane same-size presents stay on the 0.00 ms CopyResource fast path).
pub(crate) fn exposure_active() -> bool {
    exposure_ev().abs() > 1e-4 || filter_active()
}

/// Status string for the F10 settings menu.
pub fn exposure_status() -> String {
    let ev = exposure_ev();
    if ev.abs() <= 1e-4 {
        String::new()
    } else {
        let sign_ev = format!("{ev:+.2}");
        let mul = format!("{:.2}", ev.exp2());
        larp_core::i18n::format("status.exposure_active", &[&sign_ev, &mul])
    }
}

/// Views of planes, in a heap of ours used as a ring: a view lasts until
/// its list has run, and a present records one for each plane it draws.
const VIEWS: u32 = 64;

/// What the planes are drawn with: the heap of their views, the root
/// signature, and a pipeline for each back buffer format, blending or not
/// (`None`: the host refused).
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    made: Mutex<Vec<(i32, bool, Option<ID3D12PipelineState>)>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match Pass::new(device) {
        Ok(pass) => Some(pass),
        Err(e) => {
            tracing::warn!(error = %e, "present planes: nothing to draw them with, only the first is shown, if it has the window's size");
            None
        }
    })
    .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 11,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameter, range and
        // sampler; the blob's bytes are used before it is dropped; plain
        // heap creation and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                made: Mutex::default(),
            })
        }
    }

    /// The pipeline that draws into a target of `format`, blending over it
    /// (`blend`) or not.
    fn pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool) -> Option<ID3D12PipelineState> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, pipeline)) = made.iter().find(|m| (m.0, m.1) == (format.0, blend)) {
            return pipeline.clone();
        }
        let pipeline = match self.make(device, format, blend) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(error = %e, format = format.0, blend, "present planes: no pipeline to draw one, it is not shown");
                None
            }
        };
        made.push((format.0, blend, pipeline.clone()));
        pipeline
    }

    fn make(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1"))?;
        let ps = crate::host::compile(SOURCE, s!("texel"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        let mut blending = D3D12_BLEND_DESC::default();
        blending.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: blend.into(),
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        // SAFETY: the description points at live data through the call.
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                BlendState: blending,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: targets,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            device.CreateGraphicsPipelineState(&desc)
        }
    }
}

/// Records into `list`, a list of the layer's own, the draw of `plane`
/// over all of `back`: `back` a render target of `size` and `format`,
/// `plane` readable by pixel shaders and viewed as `viewed`; blended over
/// what `back` holds (`blend`) or in place of it. The draw sets the list's
/// descriptor heap, root signature, pipeline, target, viewport, scissor
/// and topology and puts none of them back. False if nothing was drawn.
/// Computes an aspect-preserving viewport inside `buf` (`[buf_w, buf_h]`) for a window
/// client size `win` (`[win_w, win_h]`) so DWM's stretch onto 16:10 (`1920x1200`),
/// 21:9 (`3440x1440`), or 32:9 (`5120x1440`) monitors produces unstretched square pixels
/// with black letterbox/pillarbox bars (Issue #22). Returns `None` when the aspect ratio
/// already matches within 1% (all 16:9 monitors) or when `LARP_STRETCH=1` is set.
fn aspect_viewport_for(buf: [u32; 2], win: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    if buf[0] == 0 || buf[1] == 0 || win[0] == 0 || win[1] == 0 {
        return None;
    }
    let buf_ar = buf[0] as f32 / buf[1] as f32;
    let win_ar = win[0] as f32 / win[1] as f32;
    if (win_ar - buf_ar).abs() / buf_ar < 0.01 {
        return None;
    }
    let (bw, bh) = (buf[0] as f32, buf[1] as f32);
    let (x, y, w, h) = if win_ar < buf_ar {
        // Taller monitor (e.g. 1920x1200 16:10): letterbox top & bottom.
        let h = bh * (win_ar / buf_ar);
        (0.0, (bh - h) * 0.5, bw, h)
    } else {
        // Wider monitor (e.g. 3440x1440 21:9, 5120x1440 32:9): pillarbox left & right.
        let w = bw * (buf_ar / win_ar);
        ((bw - w) * 0.5, 0.0, w, bh)
    };
    Some(D3D12_VIEWPORT {
        TopLeftX: x,
        TopLeftY: y,
        Width: w,
        Height: h,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    })
}

pub(crate) fn aspect_viewport(buf: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    static STRETCH: OnceLock<bool> = OnceLock::new();
    if *STRETCH.get_or_init(|| std::env::var("LARP_STRETCH").is_ok_and(|v| v.trim() == "1")) {
        return None;
    }
    let win = crate::host::shown_client_size()?;
    aspect_viewport_for(buf, win)
}

pub(crate) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
) -> bool {
    let Some(pass) = pass(&host.device) else { return false };
    let Some(pipeline) = pass.pipeline(&host.device, format, blend) else { return false };
    let slot = pass.next.fetch_add(1, Ordering::Relaxed) % VIEWS;
    let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: viewed,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let cpu = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + (slot * pass.step) as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) };
    let target = host.rtv(0, Some(back), None);
    // SAFETY: an open list; a slot of our heap; live resources and objects
    // (the pass's own live as long as the process).
    unsafe {
        host.device.CreateShaderResourceView(plane, Some(&view), cpu);
        crate::shows::wrote(cpu, Some(plane), "as a pass's view of a plane");
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootDescriptorTable(0, gpu);
        let hdr = crate::hdr::hdr_active();
        let exposure_mul = if blend { 1.0f32 } else { exposure_ev().exp2() };
        let paper_white = crate::hdr::paper_white();
        let flags: u32 = if hdr && blend {
            2
        } else if hdr {
            1
        } else {
            0
        };
        let (f_preset, f_strength, f_vib, f_con, f_sharp, inv_w, inv_h) = if blend {
            (0u32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32)
        } else {
            let pdesc = plane.GetDesc();
            let iw = if pdesc.Width > 0 { 1.0 / pdesc.Width as f32 } else { 0.0 };
            let ih = if pdesc.Height > 0 { 1.0 / pdesc.Height as f32 } else { 0.0 };
            (
                FILTER_PRESET.load(Ordering::Relaxed),
                f32::from_bits(FILTER_STRENGTH.load(Ordering::Relaxed)),
                f32::from_bits(FILTER_VIBRANCE.load(Ordering::Relaxed)),
                f32::from_bits(FILTER_CONTRAST.load(Ordering::Relaxed)),
                f32::from_bits(FILTER_SHARPEN.load(Ordering::Relaxed)),
                iw,
                ih,
            )
        };
        let soft = exposure_soft();
        let constants = [
            exposure_mul.to_bits(),
            paper_white.to_bits(),
            flags,
            f_preset,
            f_strength.to_bits(),
            f_vib.to_bits(),
            f_con.to_bits(),
            f_sharp.to_bits(),
            inv_w.to_bits(),
            inv_h.to_bits(),
            soft.to_bits(),
        ];
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        let window_viewport = aspect_viewport(size);
        let mut vp = window_viewport.unwrap_or(D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: size[0] as f32,
            Height: size[1] as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        });
        if blend && !crate::hud_layout::active()
            && larp_core::NATIVE_OUTPUT.get() == Some(&(size[0], size[1])) {
            let source = plane.GetDesc();
            if source.Height > 0 && source.Width * 9 == u64::from(source.Height) * 16 {
                let width = vp.Width * (size[1] as f32 * 16.0 / 9.0) / size[0] as f32;
                vp.TopLeftX += (vp.Width - width) * 0.5;
                vp.Width = width;
            }
        }
        if !blend && window_viewport.is_some() {
            list.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0], None);
        }
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[vp]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: size[0] as i32, bottom: size[1] as i32 }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_viewport_matches_16_9_and_letterboxes_16_10_and_21_9() {
        assert!(aspect_viewport_for([3840, 2160], [1920, 1080]).is_none());
        assert!(aspect_viewport_for([3840, 2160], [2560, 1440]).is_none());
        // 1920x1200 (16:10): letterboxed vertically so displayed image is 1920x1080
        let vp = aspect_viewport_for([3840, 2160], [1920, 1200]).unwrap();
        assert_eq!(vp.TopLeftX, 0.0);
        assert!((vp.Height - 1944.0).abs() < 0.5);
        assert!((vp.TopLeftY - 108.0).abs() < 0.5);
        // 3440x1440 (21:9): pillarboxed horizontally so displayed image is 2560x1440
        let uw = aspect_viewport_for([3840, 2160], [3440, 1440]).unwrap();
        assert_eq!(uw.TopLeftY, 0.0);
        assert!((uw.Width - 2857.67).abs() < 1.0);
    }

    #[test]
    fn planes_filter_hlsl_compiles_cleanly_for_vs_and_ps() {
        use windows::core::s;
        let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1")).expect("planes VS compile");
        let ps = crate::host::compile(SOURCE, s!("texel"), s!("ps_5_1")).expect("planes PS compile");
        assert!(!vs.is_empty() && !ps.is_empty());
    }
}
