// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Native HDR10 output support (`LARP_HDR=1`, set by Ducky Launcher when `hdr = on`).
//!
//! Ported from Fidelity-Hustler (`render/bright.rs`, GPL-3.0-or-later). Tells the engine about the HDR10
//! display luminance range (`high_range`) and configures the DXGI swapchain for 10-bit BT.2020 PQ
//! (`DXGI_FORMAT_R10G10B10A2_UNORM` + `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).

use std::sync::OnceLock;

use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

/// The format of a window's buffers in HDR10.
pub(super) const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R10G10B10A2_UNORM;
const COLOURS: DXGI_COLOR_SPACE_TYPE = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;

fn asked() -> bool {
    std::env::var("LARP_HDR")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
}

/// The darkest and brightest the HDR screen shows, and max full-frame luminance, in nits.
/// `None` if HDR is not requested or no Windows display is currently in HDR10 mode.
pub(crate) fn range() -> Option<[f32; 3]> {
    static RANGE: OnceLock<Option<[f32; 3]>> = OnceLock::new();
    *RANGE.get_or_init(|| {
        if !asked() {
            return None;
        }
        let Some(d) = screen() else {
            tracing::warn!("HDR: Windows has no screen in HDR (Settings -> Display -> HDR); falling back to SDR");
            return None;
        };
        let range = sensible([d.MinLuminance, d.MaxLuminance, d.MaxFullFrameLuminance]);
        tracing::info!(
            "HDR10 active: screen shows {:.4} to {:.0} nits ({:.0} full-frame); UI paper white at {:.0} nits",
            range[0],
            range[1],
            range[2],
            paper(),
        );
        Some(range)
    })
}

/// Paper white (nits) for SDR UI/HUD composited over the HDR10 scene. 0.0 when not in HDR10.
pub(super) fn white() -> f32 {
    if range().is_some() { paper() } else { 0.0 }
}

fn paper() -> f32 {
    if let Ok(v) = std::env::var("LARP_HDR_PAPER_WHITE")
        && let Ok(n) = v.trim().parse::<f32>()
    {
        return n.clamp(40.0, 1000.0);
    }
    203.0
}

fn screen() -> Option<DXGI_OUTPUT_DESC1> {
    // SAFETY: read-only DXGI output enumeration.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let cards = (0..).map_while(|i| factory.EnumAdapters1(i).ok());
        let mut screens = cards.flat_map(|card| (0..).map_while(move |i| card.EnumOutputs(i).ok()));
        screens.find_map(|s| s.cast::<IDXGIOutput6>().ok()?.GetDesc1().ok().filter(|d| d.ColorSpace == COLOURS))
    }
}

fn sensible([least, most, all_over]: [f32; 3]) -> [f32; 3] {
    let or = |v: f32, above: f32, instead: f32| if v.is_finite() && v > above { v } else { instead };
    let most = or(most, 100.0, 1000.0);
    [or(least, 0.0, 0.001), most, or(all_over, 100.0, most)]
}

/// Sets BT.2020 PQ color space and HDR10 metadata on the swapchain.
pub(super) fn tell(swap: &IDXGISwapChain3) -> Result<(), String> {
    let range = range().ok_or("no screen is in HDR")?;
    // SAFETY: valid swapchain and stack metadata.
    unsafe {
        let can = swap.CheckColorSpaceSupport(COLOURS).map_err(crate::d3d::err("HDR of a window"))?;
        if can & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 == 0 {
            return Err("the window's buffers take no colours for HDR".into());
        }
        swap.SetColorSpace1(COLOURS).map_err(crate::d3d::err("HDR of a window"))?;
        if let Ok(swap4) = swap.cast::<IDXGISwapChain4>() {
            let meta = about(range);
            let bytes = std::slice::from_raw_parts((&raw const meta).cast::<u8>(), size_of_val(&meta));
            let _ = swap4.SetHDRMetaData(DXGI_HDR_METADATA_TYPE_HDR10, Some(bytes));
        }
    }
    Ok(())
}

fn about([least, most, all_over]: [f32; 3]) -> DXGI_HDR_METADATA_HDR10 {
    let xy = |x: f64, y: f64| [(x * 50000.0).round() as u16, (y * 50000.0).round() as u16];
    let nits = |n: f32| n.clamp(0.0, 10000.0).round() as u16;
    DXGI_HDR_METADATA_HDR10 {
        RedPrimary: xy(0.708, 0.292),
        GreenPrimary: xy(0.170, 0.797),
        BluePrimary: xy(0.131, 0.046),
        WhitePoint: xy(0.3127, 0.3290),
        MaxMasteringLuminance: u32::from(nits(most)),
        MinMasteringLuminance: (least.clamp(0.0, 1.0) * 10000.0).round() as u32,
        MaxContentLightLevel: nits(most),
        MaxFrameAverageLightLevel: nits(all_over),
    }
}
