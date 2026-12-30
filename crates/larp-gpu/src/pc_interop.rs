//! What the native PC renderer (`hustler-pc`) and this layer have of each other.
//!
//! **The renderer of the whole frame** (`LARP_PC_RENDER=1`, `docs/PC_RENDER.md`, "What we still ask the old layer for") makes the device
//! ([`before_device`], [`card_is`]) and uses helpers of a PC program that happen to stand here: the window ([`window`] and what follows it), panels,
//! meters, pictures for tests, the folder for pipelines, the line for a card that is lost. The rest of this file is not for it.
//!
//! **Its single passes inside this layer's frame** (milestone M-B, `docs/PC_WATER.md`):
//!
//! The native module owns its own resources, queue, fence, root signature
//! and command list. It needs four things that only the emulation layer
//! knows, and this file is the whole of what it may ask:
//!
//! 1. the host `ID3D12Device` ([`host_device`]);
//! 2. the host resource the emulation made for a title view-heap record
//!    ([`title_view_texture`]): the water sets A and B are still written by
//!    emulated passes;
//! 3. the host description of a title texture ([`title_texture_desc`]):
//!    the format the emulation gave a water query target;
//! 4. the one non-native input, the converted program ([`compute_program`]):
//!    the translation of a console compute program as the emulation made
//!    it, with its binding contract, to be replaced by a hand-written PC
//!    shader later.
//!
//! plus the address of the readback buffer the title's CPU reads a water
//! query target from ([`query_target_buffer`]).
//!
//! M-A stage (a), the submission shadow (`docs/PC_SUBMISSION.md`), adds four
//! read-only lookups at the end of the file: [`list_syncs`], [`label_census`],
//! [`queue_kind`], [`fence_word`].
//!
//! Nothing here records, binds, submits or changes state of the emulation.
//! Every function is a lookup in tables the emulation keeps anyway.

use larp_shader::emit::HostShader;
use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, ID3D12CommandQueue, ID3D12Device, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;

/// The card this process draws with, made by the renderer of the whole frame: its device, and its queue for graphics.
pub struct Card {
    pub device: ID3D12Device,
    pub adapter: IDXGIAdapter1,
    pub graphics: ID3D12CommandQueue,
}

static CARD: std::sync::OnceLock<Card> = std::sync::OnceLock::new();

/// What others want done before any device is made on a card of this vendor's: the options of a Direct3D over Vulkan, PIX's capture library, and
/// for NVIDIA the driver's profile and what goes in front of its frame generation.
pub fn before_device(vendor: u32) {
    crate::host::before_device(vendor);
}

/// From here on the device here is this one, instead of one of its own. `false`: there was one already.
pub fn card_is(card: Card) -> bool {
    CARD.set(card).is_ok() && crate::host::with_the_card()
}

pub(crate) fn card() -> Option<&'static Card> {
    CARD.get()
}

/// The host device (the one the emulation runs on), if it exists yet.
pub fn host_device() -> Option<ID3D12Device> {
    crate::host::host().map(|host| host.device.clone())
}

/// A console compute program as the emulation translated it.
pub struct ComputeProgram {
    /// The first 8 bytes of the container's BLAKE3, as the emulation logs it.
    pub hash: String,
    /// What the host binds for it. Its `dxil` is empty: the code is in
    /// [`ComputeProgram::dxil`].
    pub host: HostShader,
    /// The DXIL of exactly this translation (the form without promoted
    /// bindings).
    pub dxil: Vec<u8>,
}

/// The converted program of the emulation's compute pipeline object
/// `pipeline` (the object the title's compute program record holds at
/// +0x120: the object `CreateComputePipelineX` returned).
///
/// `Ok(None)`: the emulation is still making the pipeline (asking starts
/// it); ask again later. `Err`: it is not a pipeline this can use.
///
/// # Safety
/// `pipeline` is a pipeline object of the emulation (the title's program
/// record holds one at that place), alive for the call.
pub unsafe fn compute_program(pipeline: usize) -> Result<Option<ComputeProgram>, String> {
    if pipeline == 0 || pipeline % 8 != 0 {
        return Err(format!("{pipeline:#x} is not a pipeline object"));
    }
    let Some(host) = crate::pipeline::host_pipeline(pipeline as crate::object::This) else {
        return Ok(None);
    };
    if !host.compute {
        return Err("the pipeline is not a compute pipeline".into());
    }
    let stage = host.stages.first().ok_or("the pipeline has no stage")?;
    let shader = &stage.shader;
    let translated = shader
        .unpromoted_translated(false)
        .ok_or("the program has no translation without promoted bindings")?;
    let dxil = shader
        .dxil_bytes_for(false, false, true)
        .ok_or("the translation's DXIL is not available")?;
    let mut host_shader = translated.host.clone();
    host_shader.dxil = Vec::new();
    Ok(Some(ComputeProgram { hash: shader.hash.clone(), host: host_shader, dxil: dxil.to_vec() }))
}

/// The host texture a shader view record of the title's view heap shows
/// (`handle`: the record's address in the title's heap), if the emulation
/// made a host texture for it. Only plain shader views of title textures.
pub fn title_view_texture(handle: u64) -> Option<ID3D12Resource> {
    match crate::descriptor::view(handle)? {
        crate::descriptor::View::Shader(resource, _) => {
            crate::resource::host_copy_made(resource as crate::object::This).map(|copy| copy.texture.clone())
        }
        _ => None,
    }
}

/// The host description of the title texture whose resource object is
/// `resource` (the host texture is made if it was not).
pub fn title_texture_desc(resource: usize) -> Option<D3D12_RESOURCE_DESC> {
    let this = resource as crate::object::This;
    let copy = crate::resource::host_copy_made(this).or_else(|| crate::resource::host_copy(this))?;
    // SAFETY: a live host texture.
    Some(unsafe { copy.texture.GetDesc() })
}

/// The address of the readback buffer the title's CPU reads the water query
/// target `resource` from (`copyback::buffers`, the case the query step's
/// state 3 asks for). Rows are at the pitch of the host texture's copy.
pub fn query_target_buffer(resource: usize) -> Result<usize, &'static str> {
    crate::copyback::buffers::texture_buffer(resource, crate::copyback::buffers::Case::QueryTarget)
}

/// The layer's name of the program of compute pipeline object `pipeline` (the
/// first 8 bytes of its container's BLAKE3, as logged), without translating
/// anything. `Ok(None)`: the emulation is still making the pipeline.
///
/// # Safety
/// As [`compute_program`].
pub unsafe fn program_hash(pipeline: usize) -> Result<Option<String>, String> {
    if pipeline == 0 || pipeline % 8 != 0 {
        return Err(format!("{pipeline:#x} is not a pipeline object"));
    }
    let Some(host) = crate::pipeline::host_pipeline(pipeline as crate::object::This) else {
        return Ok(None);
    };
    if !host.compute {
        return Err("the pipeline is not a compute pipeline".into());
    }
    Ok(host.stages.first().map(|s| s.shader.hash.clone()))
}

/// The layer's names of the stages of pipeline object `pipeline`, graphics or
/// compute: (stage, the first 8 bytes of its container's BLAKE3), without
/// translating anything. `Ok(None)`: the emulation is still making the
/// pipeline. For the one-time chain dump (`docs/PC_SKYLUT.md`, M-B3): it names
/// the engine's program by hash, nothing else.
///
/// # Safety
/// As [`compute_program`].
pub unsafe fn pipeline_stage_hashes(pipeline: usize) -> Result<Option<Vec<(&'static str, String)>>, String> {
    if pipeline == 0 || pipeline % 8 != 0 {
        return Err(format!("{pipeline:#x} is not a pipeline object"));
    }
    let Some(host) = crate::pipeline::peek_host_pipeline(pipeline as crate::object::This) else {
        return Ok(None);
    };
    Ok(Some(host.stages.iter().map(|s| (s.shader.stage, s.shader.hash.clone())).collect()))
}

/// The CPU memory the title's `Map` of the object `object` gives, if `object`
/// is one of the layer's own resource objects and a buffer (`None`
/// otherwise): what the title's lock functions (`tex_lock` `+0x145121690`
/// calls the API object at buffer object +0x20 with vtable slot 0x40, Map)
/// write constants through. Read-only: no call is made on the object, no state
/// changes; it is the same lookup `title_record_view` makes for a buffer view.
/// For the one-time chain dump and the choice of the constants' source
/// (`docs/PC_SKYLUT.md`, M-B3).
///
/// # Safety
/// `object` is readable for 8 bytes (its table pointer is compared).
pub unsafe fn resource_map_address(object: usize) -> Option<(usize, u64)> {
    let this = object as crate::object::This;
    if !crate::resource::is_resource(this) {
        return None;
    }
    crate::resource::buffer_bytes(this).map(|(data, bytes)| (data as usize, bytes))
}
/// What a 32-byte view record of the title (in its heap, in a table, or in a
/// scratch copy of one) names.
pub enum TitleView {
    /// A constant buffer view: the bytes at a title address.
    Constant { address: u64, size: u32 },
    /// A view of a buffer resource: its memory (host copy of the title's
    /// memory, readable) and size.
    Buffer { address: usize, bytes: u64 },
    /// A shader view of a texture: the host texture.
    Texture(ID3D12Resource),
    /// An unordered view of a texture: the host texture.
    UnorderedTexture(ID3D12Resource),
    /// A kind this interop does not resolve (said by name).
    Other(&'static str),
}

/// The view the 32-byte record at `record` names; `None` if it names none
/// (a null record, or one whose view ended).
///
/// # Safety
/// `record` is 16-byte aligned and readable for 32 bytes.
pub unsafe fn title_record_view(record: u64) -> Option<TitleView> {
    use crate::descriptor::View;
    Some(match crate::descriptor::view(record)? {
        View::Constant(address, size) => TitleView::Constant { address, size },
        View::Shader(resource, desc) | View::Unordered(resource, _, desc) => {
            let this = resource as crate::object::This;
            let unordered = matches!(crate::descriptor::view(record), Some(View::Unordered(..)));
            if let Some((address, bytes)) = crate::resource::buffer_bytes(this) {
                let (first, len) = buffer_view_range(desc.as_ref(), unordered, bytes);
                TitleView::Buffer { address: address as usize + first as usize, bytes: len }
            } else {
                // The emulation makes a texture's host copy when a pass first
                // uses it; a pass of ours that skips the engine's may be the
                // first to ask, so it is made here (the emulation finds the
                // same one later).
                match crate::resource::host_copy_made(this).or_else(|| crate::resource::host_copy(this)) {
                    Some(copy) if unordered => TitleView::UnorderedTexture(copy.texture.clone()),
                    Some(copy) => TitleView::Texture(copy.texture.clone()),
                    None => TitleView::Other("a texture with no host copy (and none could be made)"),
                }
            }
        }
        // A buffer view of plain title memory (no resource object): its
        // address is in the view's description, its range is the view's.
        View::Placed(unordered, resource, desc) if resource[0] == 1 => {
            let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let width = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let words: [u32; 10] = desc[..10].try_into().expect("ten words");
            let (first, len) = buffer_view_range(Some(&words), unordered, if width == 0 { 1 << 40 } else { width });
            TitleView::Buffer { address: (base + first) as usize, bytes: len }
        }
        View::Placed(..) => TitleView::Other("a placed texture view (memory with no resource)"),
        View::Sampler(_) | View::ConsoleSampler(_) => TitleView::Other("a sampler"),
    })
}

/// A constant view's address and size decoded from a record's four words with no lookup (constant views are written whole into
/// their record; `None`: the words name no constant view). The hot paths of the PC passes read their constants through this: a
/// per-draw constant has a new record every time, and the lookup of any other view takes a global lock.
pub fn title_record_constant(words: [u64; 4]) -> Option<(u64, u32)> {
    match crate::descriptor::record_from_words(words)? {
        crate::descriptor::DecodedRecord::Constant(address, size) => Some((address, size)),
        crate::descriptor::DecodedRecord::Staged(_) => None,
    }
}

/// A texture the title placed in its own memory (a "placed texture view": memory with no resource object), decoded from its record's
/// words and nothing else: the address, the shape and format of the description, and the console's layout of its bytes, so that a
/// reader can take the bytes from title memory and detile them. No host copy, no lookup in the emulation's texture caches, nothing
/// of the emulation's texels: only `descriptor::view`'s answer for the record (the shape the record names, as for any other view) and
/// the layout arithmetic (`larp-formats`' texture layouts, a file-format library).
#[derive(Clone)]
pub struct PlacedTexture {
    /// Where the texture's bytes are (title memory).
    pub address: u64,
    /// The memory's DXGI format (the resource description's; the console adds a few numbers of its own).
    pub format: u32,
    /// The view's format word (0: the description's).
    pub view_format: u32,
    pub width: u32,
    pub height: u32,
    pub mips: u32,
    /// Array slices (depth of a 3D texture).
    pub slices: u32,
    /// The description's layout word (`0x100 | swizzle mode`, 1 linear, 0 the library's pick) and flags (target 1, depth 2, unordered 4).
    pub layout_word: u32,
    pub flags: u32,
    /// Bytes per element, texels per element side (4 for block compression).
    pub element_bytes: u32,
    pub block: u32,
    /// Bytes the texture takes in title memory (all its mips and slices), and the swizzle mode the layout settled on.
    pub bytes: u64,
    pub swizzle: u32,
    /// The first mip the view shows.
    pub first_mip: u32,
    layout: larp_formats::texture::Layout,
}

impl PlacedTexture {
    /// Whether [`PlacedTexture::address`] is no address but the handle of a texture the title streamed from its files (there is no
    /// title memory to read then: the bytes went from the file to the card). The handle carries a generation, so a handle's texture
    /// is always the same one.
    pub fn streamed(&self) -> bool {
        crate::mips::is_handle(self.address)
    }

    /// Mip 0 of a streamed texture ([`PlacedTexture::streamed`]) as linear rows of [`PlacedTexture::row_bytes`]: the file's bytes, from
    /// the upload they went through or read back from the card. It may wait for either: never on a title or submit thread.
    pub fn streamed_mip0(&self) -> Result<Vec<u8>, String> {
        if !self.streamed() {
            return Err("it is in title memory, not streamed".into());
        }
        let image = crate::mips::level_image(self.address, 0).ok_or("the streamed texture's mip 0 cannot be read now (the streaming's own line says why)")?;
        let rows = self.height.div_ceil(self.block);
        if (image.width, image.height, image.row_bytes as usize, image.rows) != (self.width, self.height, self.row_bytes(), rows) {
            return Err(format!(
                "the streamed image is {}x{} with {} rows of {} bytes, the view's description makes {}x{} with {rows} rows of {}",
                image.width, image.height, image.rows, image.row_bytes, self.width, self.height, self.row_bytes()
            ));
        }
        let want = self.row_bytes() * rows as usize;
        image.bytes.get(..want).map(<[u8]>::to_vec).ok_or_else(|| format!("the streamed image holds {} bytes, {want} are needed", image.bytes.len()))
    }

    /// Bytes of one row of the linear mip 0 [`PlacedTexture::detile`] makes.
    pub fn row_bytes(&self) -> usize {
        (self.width as usize).div_ceil(self.block as usize) * self.element_bytes as usize
    }

    /// The reverse of [`PlacedTexture::detile`] (linear rows of mip 0 into the console's tiled layout): for tests that stand in for the
    /// title's memory.
    pub fn tile(&self, linear: &[u8]) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; self.bytes as usize];
        self.layout.tile(&mut out, 0, 0, linear, self.row_bytes(), 0).map_err(|e| format!("the console layout does not tile it: {e:?}"))?;
        Ok(out)
    }

    /// Mip 0, slice 0 of `memory` (the texture's `bytes` as the title keeps them, tiled) as linear rows of [`PlacedTexture::row_bytes`].
    pub fn detile(&self, memory: &[u8]) -> Result<Vec<u8>, String> {
        let rows = (self.height as usize).div_ceil(self.block as usize);
        let pitch = self.row_bytes();
        let mut out = vec![0u8; pitch * rows];
        self.layout.detile(memory, 0, 0, &mut out, pitch, 0).map_err(|e| format!("the console layout does not detile it: {e:?}"))?;
        Ok(out)
    }
}

impl PlacedTexture {
    /// The texture a placed view's descriptions (`View::Placed`'s resource and view words) make; `None` for a buffer or a description the
    /// console's layouts do not know.
    pub fn from_descriptions(resource: &[u32; 14], desc: &[u32; 16]) -> Option<PlacedTexture> {
        const BUFFER: u32 = 1;
        if resource[0] == BUFFER {
            return None;
        }
        let layout = crate::resource::placed_layout(resource)?;
        let format = resource[8];
        let (element_bytes, block) = crate::resource::element(format)?;
        Some(PlacedTexture {
            address: u64::from(desc[10]) | u64::from(desc[11]) << 32,
            format,
            view_format: desc[0],
            width: u32::try_from(u64::from(resource[4]) | u64::from(resource[5]) << 32).ok()?,
            height: resource[6],
            mips: resource[7] >> 16,
            slices: resource[7] & 0xffff,
            layout_word: resource[11],
            flags: resource[12],
            element_bytes: element_bytes as u32,
            block: block as u32,
            bytes: layout.size,
            swizzle: layout.desc.swizzle.0,
            first_mip: crate::resource::first_mip(desc),
            layout,
        })
    }
}

/// The placed texture the 32-byte record at `record` names; `None` if it names none, names a buffer, or the description makes no layout.
///
/// # Safety
/// `record` is 16-byte aligned and readable for 32 bytes.
pub unsafe fn title_record_placed(record: u64) -> Option<PlacedTexture> {
    use crate::descriptor::View;
    let View::Placed(false, resource, desc) = crate::descriptor::view(record)? else { return None };
    PlacedTexture::from_descriptions(&resource, &desc)
}

/// A title texture's host copy, kept by the in-stream passes (`crate::instream`) to bracket their use of it
/// by the layout it has *when the pass runs* (the layouts the lists submitted so far left it in): read-only,
/// nothing is called on the emulation's objects.
#[derive(Clone)]
pub struct TitleTexture(std::sync::Arc<crate::resource::HostTexture>);

impl TitleTexture {
    /// The host texture.
    pub fn resource(&self) -> &ID3D12Resource {
        &self.0.texture
    }
    /// The layout of each subresource range after the lists submitted so far: a barrier range (an index
    /// with no mip count, all of them for `u32::MAX`; or first mip, mips, first slice, slices, first plane,
    /// planes) and the `D3D12_BARRIER_LAYOUT` value (`u32::MAX`: the title's last barrier left it undefined).
    pub fn layouts(&self) -> Vec<([u32; 6], u32)> {
        self.0.layouts()
    }
}

/// Who is told of streamed memory that goes back.
static STREAMED_OUT: std::sync::OnceLock<fn(usize, usize)> = std::sync::OnceLock::new();

/// `told` hears of every stretch of streamed memory (its address and bytes) before the title's allocator has it back. `false`: somebody is told
/// already.
pub fn on_streamed_out(told: fn(usize, usize)) -> bool {
    STREAMED_OUT.set(told).is_ok()
}

pub(crate) fn streamed_out(address: usize, bytes: usize) {
    if let Some(told) = STREAMED_OUT.get() {
        told(address, bytes);
    }
}

/// The host texture a shader or unordered view record names (made if it was not, as for
/// [`title_record_view`]), with its layouts; `None` if the record names no texture.
///
/// # Safety
/// `record` is 16-byte aligned and readable for 32 bytes.
pub unsafe fn title_record_texture(record: u64) -> Option<TitleTexture> {
    use crate::descriptor::View;
    match crate::descriptor::view(record)? {
        View::Shader(resource, _) | View::Unordered(resource, _, _) => {
            let this = resource as crate::object::This;
            if crate::resource::buffer_bytes(this).is_some() {
                return None;
            }
            crate::resource::host_copy_made(this).or_else(|| crate::resource::host_copy(this)).map(TitleTexture)
        }
        _ => None,
    }
}

/// What the survey (`LARP_PC_SURVEY`) learns of a texture a view names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurveyTexture {
    /// The resource object (the key two views of one texture share).
    pub resource: usize,
    pub width: u64,
    pub height: u32,
    pub depth: u32,
    pub mips: u32,
    pub format: u32,
    /// Bind flags: target 0x1, depth 0x2, unordered access 0x4.
    pub flags: u32,
    /// The emulation already has a host copy (none is made by asking).
    pub host_made: bool,
    /// The host wrote the texture by a copy or resolve.
    pub host_written: bool,
}

/// What a 32-byte view record names, for the survey: like [`TitleView`] but
/// nothing is made (no host texture) and a texture is described, not held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurveyView {
    Constant { address: u64, size: u32 },
    /// A view of a buffer resource: its memory and the bytes the view shows.
    Buffer { address: usize, bytes: u64, unordered: bool },
    /// A buffer view of plain title memory.
    PlacedBuffer { address: usize, bytes: u64, unordered: bool },
    Texture { unordered: bool, texture: SurveyTexture },
    /// A texture view of an object that is not one of our resources.
    ForeignTexture { unordered: bool, resource: usize },
    Sampler,
    Other(&'static str),
}

/// The view the 32-byte record at `record` names, read-only (no host texture
/// is made, nothing is called on the emulation's objects).
///
/// # Safety
/// `record` is 16-byte aligned and readable for 32 bytes.
pub unsafe fn title_record_survey(record: u64) -> Option<SurveyView> {
    use crate::descriptor::View;
    Some(match crate::descriptor::view(record)? {
        View::Constant(address, size) => SurveyView::Constant { address, size },
        View::Shader(resource, desc) | View::Unordered(resource, _, desc) => {
            let unordered = matches!(crate::descriptor::view(record), Some(View::Unordered(..)));
            let this = resource as crate::object::This;
            if !crate::resource::is_resource(this) {
                return Some(SurveyView::ForeignTexture { unordered, resource });
            }
            if let Some((address, bytes)) = crate::resource::buffer_bytes(this) {
                let (first, len) = buffer_view_range(desc.as_ref(), unordered, bytes);
                SurveyView::Buffer { address: address as usize + first as usize, bytes: len, unordered }
            } else if let Some((_, width, height, depth, mips, format, flags)) = crate::resource::survey_desc(this) {
                SurveyView::Texture {
                    unordered,
                    texture: SurveyTexture {
                        resource,
                        width,
                        height,
                        depth,
                        mips,
                        format,
                        flags,
                        host_made: crate::resource::host_existing(this).is_some(),
                        host_written: crate::resource::host_wrote(this),
                    },
                }
            } else {
                SurveyView::Other("a resource with no description")
            }
        }
        View::Placed(unordered, resource, desc) if resource[0] == 1 => {
            let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let width = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let words: [u32; 10] = desc[..10].try_into().expect("ten words");
            let (first, len) = buffer_view_range(Some(&words), unordered, if width == 0 { 1 << 40 } else { width });
            SurveyView::PlacedBuffer { address: (base + first) as usize, bytes: len, unordered }
        }
        View::Placed(..) => SurveyView::Other("a placed texture view (memory with no resource)"),
        View::Sampler(_) | View::ConsoleSampler(_) => SurveyView::Sampler,
    })
}

/// For the dump: the description words of a placed view record
/// (resource description and view description), or `None` if the record
/// is not one.
///
/// # Safety
/// As [`title_record_view`].
pub unsafe fn describe_placed(record: u64) -> Option<String> {
    match crate::descriptor::view(record)? {
        crate::descriptor::View::Placed(unordered, resource, desc) => {
            let hex = |w: &[u32]| w.iter().map(|x| format!("{x:08x}")).collect::<Vec<_>>().join(" ");
            Some(format!("placed unordered {unordered} resource [{}] view [{}]", hex(&resource), hex(&desc)))
        }
        _ => None,
    }
}

/// The bytes a buffer view shows of a buffer of `bytes`: (first byte, length).
/// The view's description is D3D12's as the console words hold it (a shader
/// view: the buffer union at word 3, `FirstElement` at words 4 and 5,
/// `NumElements` 6, `StructureByteStride` 7, `Flags` 8, raw = 1; an unordered
/// view: `FirstElement` at words 2 and 3, `NumElements` 4, stride 5, flags 6);
/// raw views count 4-byte elements. No description, or one that is not a
/// buffer view, shows the whole buffer.
pub fn buffer_view_range(desc: Option<&[u32; 10]>, unordered: bool, bytes: u64) -> (u64, u64) {
    let Some(d) = desc.filter(|d| d[1] == 1) else { return (0, bytes) };
    let (at, raw_flag) = if unordered { (2, 6) } else { (4, 8) };
    let first = u64::from(d[at]) | u64::from(d[at + 1]) << 32;
    let (num, stride, flags) = (u64::from(d[at + 2]), u64::from(d[at + 3]), d[raw_flag]);
    // Raw views count 4-byte elements, structured ones their stride; a typed
    // view's format is not decoded here: 4 bytes are assumed (the dump shows
    // the description, `describe_placed`).
    let element = if flags & 1 != 0 || stride == 0 { 4 } else { stride };
    if num == 0 {
        return (0, bytes);
    }
    let start = first.saturating_mul(element).min(bytes);
    (start, (num.saturating_mul(element)).min(bytes - start))
}

// ---------------------------------------------------------------------------
// The PC renderer (`hustler-pc` `render/`, `docs/PC_RENDER.md`): what the title described, whole, and the finished textures of its files.
// Read-only: nothing is recorded, bound, or made here but a file texture's copy on the card where the loader had not made it yet.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The screen, for a renderer that shows its own pictures (`hustler-pc`, `render/screen.rs`).
//
// The window is the title's. Its mode (a frame, or the whole screen), the panels over the picture, the count of the frames, and pictures of
// them for whoever asked for one are kept here for both. None of that is the console's.
// ---------------------------------------------------------------------------

/// A frame is about to be shown: its number.
pub fn next_frame() -> u64 {
    crate::queue::next_frame()
}

/// The frame was shown in `window`: it counts in the log's lines, the window's caption and the panel of figures, and whoever waits for a present
/// is told.
pub fn frame_shown(window: usize) {
    crate::host::shown::frame(window);
    crate::queue::frame_shown();
}

/// The window for pictures of `size`: the title's, or one made for them if it has none.
pub fn window(size: [u32; 2]) -> Option<usize> {
    crate::host::shown::window_for(size)
}

pub fn is_window(window: usize) -> bool {
    crate::host::shown::lives(window)
}

/// The window is gone, and the run ends with it.
pub fn window_gone(window: usize) {
    crate::host::shown::lost(window);
}

/// `window` shows pictures of `size` from here on. It takes the mode the player wants as it begins to, and fits later pictures of another shape.
pub fn window_shows(window: usize, size: [u32; 2]) {
    crate::host::shown::begins(window, size);
}

/// Whether every present waits for the screen's refresh (`LARP_VSYNC=1`).
pub fn vsync() -> bool {
    crate::host::vsync_requested()
}

/// Whether presents to `window` are left to the desktop, which shows them with the screen's refresh: `LARP_NO_TEARING=1`, or pictures of `size` are
/// larger than its screen.
pub fn held_by_refresh(window: usize, size: [u32; 2]) -> bool {
    let asked = std::env::var("LARP_NO_TEARING").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"));
    asked || crate::host::shown::oversized(window, size)
}

/// The system is told what colours the buffers of `chain` hold. How bright white is on a screen in HDR the player wants used, in nits; 0: the
/// screen is an ordinary one, or taken for one.
pub fn colours(chain: &windows::Win32::Graphics::Dxgi::IDXGISwapChain3, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> f32 {
    crate::hdr::apply_swap_chain(chain, format);
    if crate::hdr::hdr_active() { crate::hdr::paper_white() } else { 0.0 }
}

/// Whether a panel lies over the picture.
pub fn panels_shown() -> bool {
    crate::overlay::shown()
}

/// Records the panels into `buffer`, which is to be copied into. What this gives lives until the list has run.
pub fn panels(
    list: &windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList,
    buffer: &ID3D12Resource,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    size: [u32; 2],
) -> Vec<ID3D12Resource> {
    crate::host::host().and_then(|host| crate::overlay::record(host, list, buffer, format, size[0], size[1])).unwrap_or_default()
}

/// Whether somebody wants a picture of frame `frame`.
pub fn picture_wanted(frame: u64) -> bool {
    crate::capture::wanted(frame)
}

/// The picture of a frame: rows of four bytes a texel (red first, or blue with `bgra`), `pitch` apart.
pub fn save_picture(frame: u64, size: [u32; 2], pitch: usize, bgra: bool, rows: &[u8]) {
    crate::capture::save(frame, size[0], size[1], pitch, bgra, rows);
}

/// There is none, and why.
pub fn no_picture(frame: u64, why: &str) {
    crate::capture::shot_failed(frame, why);
}

/// The card's device is gone. The run ends with what is known of that.
pub fn device_failed(what: &str) -> ! {
    crate::host::fail(format_args!("{what}"))
}

static ON_REMOVED: std::sync::OnceLock<Box<dyn Fn() -> String + Send + Sync>> = std::sync::OnceLock::new();

/// When the card stopped answering, `says` is asked what more there is to tell, for the end of the report. (The first who asks for it.)
pub fn on_removed(says: Box<dyn Fn() -> String + Send + Sync>) {
    let _ = ON_REMOVED.set(says);
}

pub(crate) fn removed() -> String {
    ON_REMOVED.get().map(|says| says()).unwrap_or_default()
}

/// From here on `views` writes the records of the views that the title's streaming makes without its device ([`Placed`]). `false`: somebody does
/// already. Before any code of the title runs.
pub fn own_views(views: Placed) -> bool {
    crate::descriptor::own::hand_over(views)
}

pub use crate::descriptor::own::Placed;

/// No pipeline is made here from here on, not even those that earlier runs drew with: whoever asks for this draws with pipelines of its own.
pub fn no_pipelines() {
    crate::pipeline::make_none();
}

/// The folder of this PC for pipelines, with the list of all the title ever created (`created-pipelines.bin`, `pipeline/created.rs`).
pub fn pipeline_folder() -> Option<std::path::PathBuf> {
    crate::pipeline::folder()
}

// ---------------------------------------------------------------------------
// M-A stage (a): the submission shadow (`docs/PC_SUBMISSION.md`). Strictly
// read-only: copies of what the emulation recorded, plain loads of its
// counters, a table-pointer compare to name an object. No call into the
// emulation's methods, no lock waited for, no state made or changed.
// ---------------------------------------------------------------------------

/// A GPU wait a title list recorded (`wait_value` 32-bit with a mask,
/// `wait_value64` without).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListWait {
    pub address: u64,
    /// The console's comparison code: 1 never, 2 <, 3 ==, 4 <=, 5 >, 6 !=, 7 >=, 8 always.
    pub comparison: u32,
    pub reference: u64,
    /// `Some` for the 32-bit form.
    pub mask: Option<u32>,
}

/// What a bottom-of-pipe write stores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteWhat {
    Value(u64),
    GpuTimestamp,
    SystemTimestamp,
    /// A host query's answer or a copy of host memory: not a title-chosen value.
    Other,
}

/// A bottom-of-pipe write a title list recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListWrite {
    pub address: usize,
    pub what: WriteWhat,
    pub bytes: usize,
}

/// One part of a title list (the emulation cuts a list at its waits and at a
/// write a queue may wait for): the waits before it, the writes it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListPart {
    pub waits: Vec<ListWait>,
    /// `None`: the emulation's lock was busy at the look (never waited for).
    pub writes: Option<Vec<ListWrite>>,
    /// Whether the part's host list records on a compute allocator (`None`:
    /// no host list). The host queue itself is chosen at the engine's
    /// ExecuteX, after the publish.
    pub compute: Option<bool>,
}

/// What [`list_syncs`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListSyncs {
    /// The pointer is not one of the emulation's lists.
    NotOurs,
    /// A list whose calls are written down (`LARP_DEFER_LISTS`): not read.
    Thin,
    Plain(Vec<ListPart>),
}

/// The waits and bottom-of-pipe writes a title list recorded, in recorded
/// order by part. For a list the title closed and the engine has published
/// but not yet executed.
///
/// # Safety
/// `title_list` is null or the title's list object, closed, not yet executed
/// (call it from the engine's publish of the batch that holds the list).
pub unsafe fn list_syncs(title_list: usize) -> ListSyncs {
    use crate::list::PeekedList;
    use crate::queue::Written;
    // SAFETY: by the caller.
    match unsafe { crate::list::peek_syncs(title_list as crate::object::This) } {
        PeekedList::Foreign => ListSyncs::NotOurs,
        PeekedList::Thin => ListSyncs::Thin,
        PeekedList::Plain(parts) => ListSyncs::Plain(
            parts
                .into_iter()
                .map(|p| ListPart {
                    waits: p
                        .waits
                        .into_iter()
                        .map(|(address, comparison, reference, mask)| ListWait { address, comparison, reference, mask })
                        .collect(),
                    writes: p.writes.map(|w| {
                        w.into_iter()
                            .map(|(address, what, bytes)| ListWrite {
                                address,
                                what: match what {
                                    Written::Value(v) => WriteWhat::Value(v),
                                    Written::GpuTimestamp => WriteWhat::GpuTimestamp,
                                    Written::SystemTimestamp => WriteWhat::SystemTimestamp,
                                    _ => WriteWhat::Other,
                                },
                                bytes,
                            })
                            .collect()
                    }),
                    compute: p.compute,
                })
                .collect(),
        ),
    }
}

/// The emulation's label census counters as they stand (plain loads; the
/// emulation resets them itself at its own per-frame line, so a reader keeps
/// deltas). All zero unless the emulation runs with `LARP_NATIVE_LABELS=1`
/// (`on_labels`); `fence_*` are counted with `LARP_NATIVE_FENCE=1` (`on_fence`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LabelCensus {
    pub on_labels: bool,
    pub on_fence: bool,
    /// List waits for memory values asked, and the ones that named a real fence's word.
    pub fence_label_waits: u64,
    pub fence_label_waits_on_words: u64,
    pub made_native: u64,
    pub made_native_after_hold: u64,
    pub held: u64,
    /// Left to the emulation: compare not a counter's, masked, 32-bit wrap,
    /// not monotonic, written by the CPU, other width, no list writes it,
    /// queue call failed.
    pub left: [u64; 8],
    pub signals: u64,
    pub signals_same: u64,
    pub writes_left: u64,
    /// Compares asked: 32-bit eq/ge/gt/other, then 64-bit eq/ge/gt/other.
    pub compares: [u64; 8],
    pub compares_masked: u64,
}

/// See [`LabelCensus`].
pub fn label_census() -> LabelCensus {
    let (on_fence, waits, on_words) = crate::fence::peek_label_stats();
    // The environment is read directly: the emulation's own `on()` logs and
    // caches on first call, which is a change of its state.
    let on_labels = on_fence && std::env::var("LARP_NATIVE_LABELS").is_ok_and(|v| v.trim() == "1");
    let c = crate::labels::peek_census();
    LabelCensus {
        on_labels,
        on_fence,
        fence_label_waits: waits,
        fence_label_waits_on_words: on_words,
        made_native: c.native,
        made_native_after_hold: c.after_hold,
        held: c.held,
        left: c.left,
        signals: c.signals,
        signals_same: c.same,
        writes_left: c.writes_left,
        compares: c.compares,
        compares_masked: c.masked,
    }
}

/// What the emulation knows of a queue object the title holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueInfo {
    /// The D3D12 list type of its description: 0 direct, 2 compute, 3 copy.
    pub kind: u32,
    pub flags: u32,
    /// Things it holds back for a fence (`None`: the lock was busy).
    pub held: Option<usize>,
}

/// The kind of the queue object `queue`, or `None` if it is not one of the
/// emulation's queues.
///
/// # Safety
/// `queue` is null or readable for 8 bytes.
pub unsafe fn queue_kind(queue: usize) -> Option<QueueInfo> {
    // SAFETY: by the caller.
    unsafe { crate::queue::peek_kind(queue as crate::object::This) }
        .map(|(kind, flags, held)| QueueInfo { kind, flags, held })
}

/// A title fence: the word the title's CPU polls (what vtable slot 0x60
/// returns) and its value now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FenceWord {
    pub address: usize,
    pub value: u64,
    /// A real `ID3D12Fence` stands beside it (`LARP_NATIVE_FENCE`).
    pub real: bool,
}

/// The word of the fence object `fence`, or `None` if it is not one of the
/// emulation's fences.
///
/// # Safety
/// `fence` is null or readable for 8 bytes.
pub unsafe fn fence_word(fence: usize) -> Option<FenceWord> {
    // SAFETY: by the caller.
    unsafe { crate::fence::peek_word(fence as crate::object::This) }
        .map(|(address, value, real)| FenceWord { address, value, real })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffer_view_shows_its_range() {
        let mut d = [0u32; 10];
        d[1] = 1;
        // shader view, raw: first element 4, 100 elements of 4 bytes
        d[4] = 4;
        d[6] = 100;
        d[8] = 1;
        assert_eq!(buffer_view_range(Some(&d), false, 4096), (16, 400));
        // clamped to the buffer
        assert_eq!(buffer_view_range(Some(&d), false, 100), (16.min(100), 84));
        // structured, stride 16
        d[7] = 16;
        d[8] = 0;
        assert_eq!(buffer_view_range(Some(&d), false, 4096), (64, 1600));
        // typed (no raw flag, no stride): 4-byte elements are assumed
        d[7] = 0;
        d[8] = 0;
        assert_eq!(buffer_view_range(Some(&d), false, 4096), (16, 400));
        d[7] = 16;
        // no description or another dimension: the whole buffer
        assert_eq!(buffer_view_range(None, false, 4096), (0, 4096));
        d[1] = 4;
        assert_eq!(buffer_view_range(Some(&d), false, 4096), (0, 4096));
    }
}

#[cfg(test)]
mod placed_tests {
    use super::*;

    /// A 256x256 R32_FLOAT texture as a placed view describes it (resource words, then the view's).
    fn words(format: u32, layout: u32) -> ([u32; 14], [u32; 16]) {
        let mut r = [0u32; 14];
        r[0] = 3; // texture 2D
        r[4] = 256; // width (low word)
        r[6] = 256; // height
        r[7] = 1 | 1 << 16; // one slice, one mip
        r[8] = format;
        r[9] = 1; // samples
        r[11] = layout;
        let mut d = [0u32; 16];
        d[10] = 0x1234_0000;
        d[11] = 0x2;
        (r, d)
    }

    #[test]
    fn a_placed_record_decodes_to_address_shape_and_layout() {
        let (r, d) = words(41, 0);
        let p = PlacedTexture::from_descriptions(&r, &d).expect("a texture");
        assert_eq!((p.address, p.format, p.width, p.height, p.mips, p.slices), (0x2_1234_0000, 41, 256, 256, 1, 1));
        assert_eq!((p.element_bytes, p.block, p.row_bytes()), (4, 1, 1024));
        assert!(p.bytes >= 256 * 256 * 4, "{}", p.bytes);
        // A buffer and an unknown format make no texture.
        let mut b = r;
        b[0] = 1;
        assert!(PlacedTexture::from_descriptions(&b, &d).is_none());
        assert!(PlacedTexture::from_descriptions(&words(0xfff, 0).0, &d).is_none());
    }

    /// The bytes of a texture tiled the console's way come back as linear rows through `detile`, for the layout modes a title picks.
    #[test]
    fn tiled_memory_detiles_to_the_rows_that_were_tiled() {
        for layout in [0u32, 1, 0x100 | 9, 0x100 | 5] {
            let (r, d) = words(41, layout);
            let Some(p) = PlacedTexture::from_descriptions(&r, &d) else { continue };
            let linear: Vec<u8> = (0..256usize * 256 * 4).map(|i| (i.wrapping_mul(2654435761) >> 7) as u8).collect();
            let mut tiled = vec![0u8; p.bytes as usize];
            p.layout.tile(&mut tiled, 0, 0, &linear, p.row_bytes(), 0).expect("tiles");
            assert!(tiled != linear || layout == 1, "layout {layout:#x} tiles the bytes");
            assert_eq!(p.detile(&tiled).expect("detiles"), linear, "layout {layout:#x}");
        }
    }
}