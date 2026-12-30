//! What the translator has to know of the card before it translates anything, as Fidelity's own renderer tells it; and whether the card takes what it makes.
use std::sync::OnceLock;

use larp_shader::emit::{self, fp16_probe};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};

use super::super::desc::Stage;
use super::super::{rootsig, views};
use super::Ours;

const NVIDIA: u32 = 0x10de;
const MICROSOFT: u32 = 0x1414;
/// The bit of `emit::host_float_bits` for conversions to halves by the card itself.
const HALVES: u32 = 32;

/// The card programs are made for.
static CARD: OnceLock<ID3D12Device> = OnceLock::new();

/// Asks the card, once in a process and before the first translation. `queue` has no other work.
pub(in super::super) fn tell(device: &ID3D12Device, queue: &ID3D12CommandQueue) {
    CARD.get_or_init(|| {
        ask(device, queue);
        device.clone()
    });
}

/// Has the driver make a pipeline of a compute program, before anything relies on it: one that it refuses would do nothing in the game, where the pack's
/// does its work. (The driver keeps what it made, so whoever wants the pipeline has it sooner. A pixel program alone is no pipeline.)
pub(super) fn takes(stage: Stage, ours: &Ours) -> Result<(), String> {
    match CARD.get() {
        Some(device) if stage == Stage::Compute => makes(device, ours).map(drop),
        _ => Ok(()),
    }
}

pub(super) fn makes(device: &ID3D12Device, ours: &Ours) -> Result<ID3D12PipelineState, String> {
    let signature = rootsig::build(&[(Stage::Compute, &ours.bindings)], false)?.bytes;
    // SAFETY: a signature D3D12 wrote itself, and a description that is whole while this is asked.
    unsafe {
        let signature: ID3D12RootSignature = device.CreateRootSignature(0, &signature).map_err(|e| format!("the card refuses its root signature: {e}"))?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&signature),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: ours.code.as_ptr().cast(), BytecodeLength: ours.code.len() },
            ..Default::default()
        };
        device.CreateComputePipelineState(&desc).map_err(|e| format!("the card refuses it: {e}"))
    }
}

fn ask(device: &ID3D12Device, queue: &ID3D12CommandQueue) {
    // Every word of a program's own constants is a root constant here, and the numbers in the heap of views are the title's.
    emit::set_host_own_words(true);
    emit::set_view_heap_limit(views::SLOTS - 1);
    emit::set_view_title_limit(views::NULL);
    // SAFETY: plain questions, each with the structure it writes.
    unsafe {
        let mut waves = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        if device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut waves).cast(), size_of_val(&waves) as u32).is_ok() {
            emit::set_host_max_wave(waves.WaveLaneCountMax);
        }
        let mut short = D3D12_FEATURE_DATA_D3D12_OPTIONS4::default();
        let halves = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS4, (&raw mut short).cast(), size_of_val(&short) as u32).is_ok() && short.Native16BitShaderOpsSupported.as_bool();
        let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid()));
        let card = adapter.and_then(|a| a.GetDesc1()).map(|d| (d.VendorId, d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0)).unwrap_or_default();
        let software = card.0 == MICROSOFT || card.1;
        emit::set_host_nvidia(card.0 == NVIDIA);
        emit::set_host_native_fp16(halves && !software);
        let (mut nearest, mut toward_zero) = (false, false);
        if emit::host_float_bits() & HALVES != 0 {
            nearest = halves && !software && fp16_probe::check_nearest(device, queue).is_ok();
            toward_zero = fp16_probe::check_toward_zero(device, queue).is_ok();
            emit::set_host_half_nearest(nearest);
            emit::set_host_half_toward_zero(toward_zero);
        }
        tracing::info!(
            waves = waves.WaveLaneCountMax,
            halves = halves && !software,
            nearest,
            toward_zero,
            "PC renderer: Fidelity's translator knows the card"
        );
    }
}
