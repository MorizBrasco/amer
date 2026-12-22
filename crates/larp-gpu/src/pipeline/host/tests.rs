// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::BOOL;

use super::{Fallback, GraphicsState, PsoDedupTable, with_rect_fallback};

/// A state with one input element per record: `[semantic_index, format,
/// input_slot, aligned_byte_offset, input_slot_class, instance_data_step_rate]`.
fn state_with(fields: &[[u32; 6]]) -> GraphicsState {
    let names: Vec<_> = fields
        .iter()
        .map(|f| std::ffi::CString::new(format!("SEM{}", f[0])).unwrap())
        .collect();
    let mut graphics = GraphicsState::default();
    graphics.set_input_layout(names, fields.iter().copied());
    graphics
}

const PER_VERTEX: u32 = 0;

#[test]
fn elements_keeps_the_offsets_of_valid_records() {
    // A 4-byte format at offset 16, then an appended 4-byte element: the
    // offsets the pre-fix code produced must be the ones it still produces.
    let graphics = state_with(&[
        [0, 41, 0, 16, PER_VERTEX, 0],
        [1, 41, 0, u32::MAX, PER_VERTEX, 0],
    ]);
    let elements = graphics.elements();
    assert_eq!(elements.len(), 2);
    assert_eq!(elements[0].offset, 16);
    assert_eq!(elements[1].offset, 20);
    assert_eq!(elements[0].slot, 0);
    assert_eq!(elements[1].slot, 0);
}

#[test]
fn elements_saturates_the_running_offset_near_u32_max() {
    // A record with AlignedByteOffset = u32::MAX - 1 and a 4-byte format,
    // then an appended element: pre-fix the running offset panicked in
    // debug and wrapped to 2 in release, so the appended element read
    // offset 2; it must now saturate at u32::MAX.
    let graphics = state_with(&[
        [0, 41, 0, u32::MAX - 1, PER_VERTEX, 0],
        [1, 41, 0, u32::MAX, PER_VERTEX, 0],
    ]);
    let elements = graphics.elements();
    assert_eq!(elements.len(), 2);
    assert_eq!(elements[0].offset, u32::MAX - 1);
    assert_eq!(elements[1].offset, u32::MAX);
}

/// What a creation does: made, refused by the host, or passed over
/// because its blob is on disk (`super::super::blobs::unless_on_disk`).
#[derive(Clone, Copy)]
enum Outcome {
    Made,
    Refused,
    PassedOver,
}

/// Runs [`with_rect_fallback`] with creations that end as `outcomes`, in
/// order; returns how it ended, the stages asked for, and the retries.
fn run(gs: bool, outcomes: &[Outcome]) -> (Fallback<u32>, Vec<bool>, u32) {
    // Like `super::super::blobs::passed_over`: about the last creation.
    let passed = Cell::new(false);
    let asked = RefCell::new(Vec::new());
    let retries = Cell::new(0);
    let made = with_rect_fallback(
        gs,
        |with_gs| {
            let mut asked = asked.borrow_mut();
            let outcome = outcomes[asked.len()];
            asked.push(with_gs);
            passed.set(matches!(outcome, Outcome::PassedOver));
            match outcome {
                Outcome::Made => Ok(7),
                Outcome::Refused => Err(E_INVALIDARG.into()),
                Outcome::PassedOver => Err(E_ABORT.into()),
            }
        },
        || passed.get(),
        || retries.set(retries.get() + 1),
    );
    (made, asked.into_inner(), retries.get())
}

#[test]
fn the_fallback_without_the_geometry_stage_passed_over_is_not_refused() {
    // The geometry stage refused, the pipeline without it on disk: a warm
    // start, nothing for the host to refuse.
    let (made, asked, retries) = run(true, &[Outcome::Refused, Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn a_pipeline_passed_over_with_the_geometry_stage_is_not_tried_without_it() {
    let (made, asked, retries) = run(true, &[Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn a_geometry_stage_the_host_refuses_falls_back_without_it() {
    let (made, asked, retries) = run(true, &[Outcome::Refused, Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, false)), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn refused_with_and_without_the_geometry_stage_is_refused() {
    let (made, asked, _) = run(true, &[Outcome::Refused, Outcome::Refused]);
    assert!(
        matches!(made, Fallback::Refused(ref e) if e.code() == E_INVALIDARG),
        "{made:?}"
    );
    assert_eq!(asked, [true, false]);
}

#[test]
fn a_pipeline_made_with_the_geometry_stage_keeps_it() {
    let (made, asked, retries) = run(true, &[Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, true)), "{made:?}");
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn without_a_geometry_stage_a_refusal_is_not_retried() {
    let (made, asked, retries) = run(false, &[Outcome::Refused]);
    assert!(matches!(made, Fallback::Refused(_)), "{made:?}");
    assert_eq!(asked, [false]);
    assert_eq!(retries, 0);
    let (made, ..) = run(false, &[Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
}

#[test]
fn canonical_describe_collapses_unused_rt_formats_and_blend_slots() {
    let mut a = GraphicsState::default();
    a.targets.NumRenderTargets = 1;
    a.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;

    let mut b = GraphicsState::default();
    b.targets.NumRenderTargets = 1;
    b.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    // Garbage in inactive RT format slots >= NumRenderTargets.
    b.targets.RTFormats[1] = DXGI_FORMAT_R16G16B16A16_FLOAT;
    b.targets.RTFormats[7] = DXGI_FORMAT_R32_UINT;
    // Garbage in inactive blend slots >= NumRenderTargets, plus redundant IndependentBlendEnable.
    b.blend.IndependentBlendEnable = true.into();
    b.blend.RenderTarget[1].BlendEnable = true.into();
    b.blend.RenderTarget[1].SrcBlend = D3D12_BLEND_SRC_ALPHA;
    b.blend.RenderTarget[1].RenderTargetWriteMask = 0x01;
    b.blend.RenderTarget[5].LogicOpEnable = true.into();
    b.blend.RenderTarget[5].LogicOp = D3D12_LOGIC_OP_XOR;

    assert_eq!(a.describe(), b.describe());

    // Changing an active RT format MUST NOT collide.
    let mut c = GraphicsState::default();
    c.targets.NumRenderTargets = 1;
    c.targets.RTFormats[0] = DXGI_FORMAT_R16G16B16A16_FLOAT;
    assert_ne!(a.describe(), c.describe());
}

#[test]
fn canonical_describe_collapses_disabled_blend_and_logic_op_but_preserves_write_mask() {
    let mut a = GraphicsState::default();
    a.targets.NumRenderTargets = 1;
    a.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    a.blend.RenderTarget[0].BlendEnable = false.into();
    a.blend.RenderTarget[0].LogicOpEnable = false.into();
    a.blend.RenderTarget[0].RenderTargetWriteMask = 0x05;

    let mut b = GraphicsState::default();
    b.targets.NumRenderTargets = 1;
    b.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    b.blend.RenderTarget[0].BlendEnable = false.into();
    b.blend.RenderTarget[0].LogicOpEnable = false.into();
    b.blend.RenderTarget[0].SrcBlend = D3D12_BLEND_SRC_ALPHA;
    b.blend.RenderTarget[0].DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
    b.blend.RenderTarget[0].BlendOp = D3D12_BLEND_OP_REV_SUBTRACT;
    b.blend.RenderTarget[0].SrcBlendAlpha = D3D12_BLEND_DEST_ALPHA;
    b.blend.RenderTarget[0].DestBlendAlpha = D3D12_BLEND_INV_DEST_ALPHA;
    b.blend.RenderTarget[0].BlendOpAlpha = D3D12_BLEND_OP_MAX;
    b.blend.RenderTarget[0].LogicOp = D3D12_LOGIC_OP_INVERT;
    b.blend.RenderTarget[0].RenderTargetWriteMask = 0x05;

    assert_eq!(a.describe(), b.describe());

    // RenderTargetWriteMask is ALWAYS active on bound RTs even when BlendEnable=FALSE!
    let mut c = GraphicsState::default();
    c.targets.NumRenderTargets = 1;
    c.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    c.blend.RenderTarget[0].BlendEnable = false.into();
    c.blend.RenderTarget[0].RenderTargetWriteMask = 0x0f;
    assert_ne!(a.describe(), c.describe());
}

#[test]
fn canonical_describe_collapses_identical_independent_blend_and_integer_rt_blend() {
    let mut a = GraphicsState::default();
    a.targets.NumRenderTargets = 2;
    a.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    a.targets.RTFormats[1] = DXGI_FORMAT_R8G8B8A8_UNORM;
    a.blend.IndependentBlendEnable = false.into();
    a.blend.RenderTarget[0].RenderTargetWriteMask = 0x07;

    let mut b = GraphicsState::default();
    b.targets.NumRenderTargets = 2;
    b.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    b.targets.RTFormats[1] = DXGI_FORMAT_R8G8B8A8_UNORM;
    b.blend.IndependentBlendEnable = true.into();
    b.blend.RenderTarget[0].RenderTargetWriteMask = 0x07;
    b.blend.RenderTarget[1].RenderTargetWriteMask = 0x07;
    b.blend.RenderTarget[1].SrcBlend = D3D12_BLEND_DEST_COLOR; // BlendEnable is false

    assert_eq!(a.describe(), b.describe());

    // Integer RT disables blending: BlendEnable=TRUE with garbage factors collapses to BlendEnable=FALSE.
    let mut int_off = GraphicsState::default();
    int_off.targets.NumRenderTargets = 1;
    int_off.targets.RTFormats[0] = DXGI_FORMAT_R8_UINT;
    int_off.blend.RenderTarget[0].BlendEnable = false.into();
    int_off.blend.RenderTarget[0].RenderTargetWriteMask = 0x01;

    let mut int_on = GraphicsState::default();
    int_on.targets.NumRenderTargets = 1;
    int_on.targets.RTFormats[0] = DXGI_FORMAT_R8_UINT;
    int_on.blend.RenderTarget[0].BlendEnable = true.into();
    int_on.blend.RenderTarget[0].SrcBlend = D3D12_BLEND_SRC_ALPHA;
    int_on.blend.RenderTarget[0].RenderTargetWriteMask = 0x01;

    assert_eq!(int_off.describe(), int_on.describe());
}

#[test]
fn canonical_describe_preserves_active_blend_alpha_to_coverage_and_sample_mask() {
    let mut base = GraphicsState::default();
    base.targets.NumRenderTargets = 1;
    base.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    base.blend.RenderTarget[0].BlendEnable = true.into();
    base.blend.RenderTarget[0].SrcBlend = D3D12_BLEND_SRC_ALPHA;
    base.blend.RenderTarget[0].DestBlend = D3D12_BLEND_INV_SRC_ALPHA;

    let mut diff_src = GraphicsState::default();
    diff_src.targets.NumRenderTargets = 1;
    diff_src.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    diff_src.blend.RenderTarget[0].BlendEnable = true.into();
    diff_src.blend.RenderTarget[0].SrcBlend = D3D12_BLEND_ONE;
    diff_src.blend.RenderTarget[0].DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
    assert_ne!(base.describe(), diff_src.describe());

    // AlphaToCoverageEnable MUST be preserved even when NumRenderTargets == 0!
    let a2c_off = GraphicsState::default();
    let mut a2c_on = GraphicsState::default();
    a2c_on.blend.AlphaToCoverageEnable = true.into();
    assert_ne!(a2c_off.describe(), a2c_on.describe());

    // sample_mask MUST NEVER be normalized!
    let mut masked = GraphicsState::default();
    masked.sample_mask = 0x0000_0001;
    assert_ne!(a2c_off.describe(), masked.describe());
}

#[test]
fn canonical_describe_collapses_disabled_depth_and_stencil_but_preserves_active_and_bounds() {
    let mut d_a = GraphicsState::default();
    d_a.depth.DepthEnable = false.into();
    d_a.depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
    d_a.depth.DepthFunc = D3D12_COMPARISON_FUNC_GREATER_EQUAL;
    d_a.depth.StencilEnable = false.into();
    d_a.depth.StencilReadMask = 0x01;
    d_a.depth.StencilWriteMask = 0x02;
    d_a.depth.FrontFace.StencilFailOp = D3D12_STENCIL_OP_REPLACE;
    d_a.depth.BackFace.StencilFunc = D3D12_COMPARISON_FUNC_EQUAL;

    let mut d_b = GraphicsState::default();
    d_b.depth.DepthEnable = false.into();
    d_b.depth.StencilEnable = false.into();

    assert_eq!(d_a.describe(), d_b.describe());

    // depth_bounds is evaluated independently of DepthEnable and MUST NOT collide.
    let mut d_bounds = GraphicsState::default();
    d_bounds.depth.DepthEnable = false.into();
    d_bounds.depth_bounds = true;
    assert_ne!(d_b.describe(), d_bounds.describe());

    // Active DepthEnable MUST preserve DepthWriteMask and DepthFunc.
    let mut d_on_a = GraphicsState::default();
    d_on_a.depth.DepthEnable = true.into();
    d_on_a.depth.DepthFunc = D3D12_COMPARISON_FUNC_GREATER;
    let mut d_on_b = GraphicsState::default();
    d_on_b.depth.DepthEnable = true.into();
    d_on_b.depth.DepthFunc = D3D12_COMPARISON_FUNC_LESS;
    assert_ne!(d_on_a.describe(), d_on_b.describe());

    // Active StencilEnable MUST preserve masks and face ops.
    let mut s_on_a = GraphicsState::default();
    s_on_a.depth.StencilEnable = true.into();
    s_on_a.depth.StencilReadMask = 0x0f;
    let mut s_on_b = GraphicsState::default();
    s_on_b.depth.StencilEnable = true.into();
    s_on_b.depth.StencilReadMask = 0xff;
    assert_ne!(s_on_a.describe(), s_on_b.describe());
}

#[test]
fn canonical_describe_collapses_rasterizer_dont_cares_and_point_patch_strip_cut_only() {
    let mut r_a = GraphicsState::default();
    r_a.rasterizer.DepthBias = 0;
    r_a.rasterizer.SlopeScaledDepthBias = -0.0;
    r_a.rasterizer.DepthBiasClamp = 1.5; // don't-care when DepthBias == 0 && SlopeScaledDepthBias == 0
    r_a.rasterizer.MultisampleEnable = BOOL(2); // non-1 truthy BOOL
    r_a.rasterizer.AntialiasedLineEnable = true.into(); // don't-care when MultisampleEnable == true
    r_a.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT;
    r_a.strip_cut = D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_0xFFFF;

    let mut r_b = GraphicsState::default();
    r_b.rasterizer.DepthBias = 0;
    r_b.rasterizer.SlopeScaledDepthBias = 0.0;
    r_b.rasterizer.DepthBiasClamp = 0.0;
    r_b.rasterizer.MultisampleEnable = true.into();
    r_b.rasterizer.AntialiasedLineEnable = false.into();
    r_b.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT;
    r_b.strip_cut = D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED;

    assert_eq!(r_a.describe(), r_b.describe());

    // strip_cut MUST be preserved for TRIANGLE and LINE topologies (strips are set dynamically).
    let mut tri_a = GraphicsState::default();
    tri_a.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    tri_a.strip_cut = D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_0xFFFF;
    let mut tri_b = GraphicsState::default();
    tri_b.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    tri_b.strip_cut = D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED;
    assert_ne!(tri_a.describe(), tri_b.describe());

    // FrontCounterClockwise MUST be preserved even when CullMode == NONE (SV_IsFrontFace / stencil).
    let mut ccw_a = GraphicsState::default();
    ccw_a.rasterizer.CullMode = D3D12_CULL_MODE_NONE;
    ccw_a.rasterizer.FrontCounterClockwise = false.into();
    let mut ccw_b = GraphicsState::default();
    ccw_b.rasterizer.CullMode = D3D12_CULL_MODE_NONE;
    ccw_b.rasterizer.FrontCounterClockwise = true.into();
    assert_ne!(ccw_a.describe(), ccw_b.describe());
}

struct DropSpy {
    id: usize,
    drops: Arc<AtomicUsize>,
}

impl Drop for DropSpy {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn pso_dedup_table_reuses_live_entry_drops_when_unreferenced_and_prunes_dead_weaks() {
    let table = PsoDedupTable::<DropSpy>::new();
    let drops = Arc::new(AtomicUsize::new(0));

    let a = table.insert_or_get(1, "key-a".into(), Arc::new(DropSpy { id: 1, drops: drops.clone() }));
    assert_eq!(a.id, 1);
    assert_eq!(table.hits(), 0);

    // Identical (device, key) hits live Weak entry and returns the exact same Arc.
    let hit = table.get(1, "key-a").expect("live entry must hit");
    assert!(Arc::ptr_eq(&a, &hit));
    assert_eq!(table.hits(), 1);

    // Concurrent race on insert_or_get returns the existing live Arc and drops the duplicate.
    let race = table.insert_or_get(1, "key-a".into(), Arc::new(DropSpy { id: 2, drops: drops.clone() }));
    assert!(Arc::ptr_eq(&a, &race));
    assert_eq!(drops.load(Ordering::Relaxed), 1, "duplicate raced PSO must drop immediately");
    assert_eq!(table.hits(), 2);

    // Different device_raw or different key MUST NOT collide.
    assert!(table.get(2, "key-a").is_none());
    assert!(table.get(1, "key-b").is_none());

    // Dropping all strong Arcs releases the underlying PSO and makes get() miss cleanly.
    drop(race);
    drop(hit);
    drop(a);
    assert_eq!(drops.load(Ordering::Relaxed), 2);
    assert!(table.get(1, "key-a").is_none());

    // Recreating after drop succeeds with a fresh object.
    let recreated = table.insert_or_get(1, "key-a".into(), Arc::new(DropSpy { id: 3, drops: drops.clone() }));
    assert_eq!(recreated.id, 3);

    // Inserting >= PRUNE_STRIDE transient entries sweeps dead Weak entries.
    for i in 0..PsoDedupTable::<DropSpy>::PRUNE_STRIDE {
        let tmp = table.insert_or_get(
            1,
            format!("transient-{i}"),
            Arc::new(DropSpy { id: 100 + i, drops: drops.clone() }),
        );
        drop(tmp);
    }
    assert!(
        table.len() < 10,
        "dead Weak entries should be pruned on PRUNE_STRIDE (256 inserts), got len={}",
        table.len()
    );
    assert!(table.get(1, "key-a").is_some(), "live entry must survive pruning");
}
