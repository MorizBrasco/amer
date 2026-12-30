//! A pipeline as the engine describes it: its programs by hash and the fixed-function state, in D3D12's own terms.
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// A program's place in the pipeline. `Quad` is a pixel program that leaves out the pixels the quad mask leaves out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Stage {
    Quad,
    Vertex,
    Pixel,
    Compute,
    Mesh,
}

/// The topology types D3D12 on a PC does not have, as the engine writes them in a pipeline's topology type.
pub const TOPOLOGY_RECTANGLES: i32 = 19;
pub const TOPOLOGY_QUADS: i32 = 32;

/// One element of a vertex layout (the name owned: the title's string may be gone when the pipeline is made).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    /// The semantic's name with its closing zero.
    pub name: Vec<u8>,
    pub index: u32,
    pub format: DXGI_FORMAT,
    pub slot: u32,
    pub offset: u32,
    pub per_instance: bool,
    pub step: u32,
}

/// The fixed-function state of a graphics or mesh pipeline.
#[derive(Clone)]
pub struct Graphics {
    pub blend: D3D12_BLEND_DESC,
    pub sample_mask: u32,
    pub rasterizer: D3D12_RASTERIZER_DESC,
    /// With the depth bounds test's switch.
    pub depth: D3D12_DEPTH_STENCIL_DESC1,
    pub inputs: Vec<Input>,
    pub strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE,
    /// As the title gives it: D3D12's values, [`TOPOLOGY_RECTANGLES`] or [`TOPOLOGY_QUADS`].
    pub topology: i32,
    pub targets: D3D12_RT_FORMAT_ARRAY,
    pub depth_format: DXGI_FORMAT,
    pub samples: DXGI_SAMPLE_DESC,
}

/// A whole pipeline.
#[derive(Clone)]
pub struct Pipeline {
    /// The programs' hashes: compute alone, or mesh or vertex with at most one pixel program.
    pub compute: Option<u64>,
    pub mesh: Option<u64>,
    pub vertex: Option<u64>,
    pub pixel: Option<u64>,
    /// `None` for a compute pipeline.
    pub graphics: Option<Graphics>,
}
