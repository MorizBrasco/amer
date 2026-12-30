//! The host port (M-A stage (b), `docs/PC_QUEUES.md`): every call the layer
//! makes on a host D3D12 queue (ExecuteCommandLists, Signal, Wait, the tile
//! mappings) and its reads of a host fence (completed value, event
//! notification) goes through [`HostPort`].
//!
//! The default is [`EmulationPort`], which makes exactly the calls the layer
//! made before the port existed, on the queues and fences `Host::new` made.
//! With `LARP_PC_QUEUES=1` and a [`QueueProvider`] registered (by `hustler-pc`,
//! before the host device is made), the provider creates and owns the host
//! queues and the timeline fences and supplies its own port, which sees the
//! same calls in the same order (the submission lock's order, as before).
//!
//! The layer keeps choosing the fence values and keeps the submission lock; a
//! port must not renumber, reorder or wait on the CPU.

use std::sync::{Arc, OnceLock};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;

/// Calls on a host queue and reads of a host fence, in the order the layer
/// makes them. All are the plain D3D12 calls in the default implementation.
pub trait HostPort: Send + Sync {
    /// ExecuteCommandLists.
    ///
    /// # Safety
    /// As `ID3D12CommandQueue::ExecuteCommandLists`.
    unsafe fn execute(&self, queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]);
    /// Signal `fence` to `value` behind what is on `queue`.
    ///
    /// # Safety
    /// A queue and a fence of the same device.
    unsafe fn signal(&self, queue: &ID3D12CommandQueue, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()>;
    /// `queue` runs nothing sent after this before `fence` reaches `value`.
    ///
    /// # Safety
    /// A queue and a fence of the same device; the signal of `value` is on a queue.
    unsafe fn wait(&self, queue: &ID3D12CommandQueue, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()>;
    /// UpdateTileMappings.
    ///
    /// # Safety
    /// As `ID3D12CommandQueue::UpdateTileMappings`.
    unsafe fn update_tile_mappings(&self, queue: &ID3D12CommandQueue, update: &TileUpdate<'_>);
    /// CopyTileMappings.
    ///
    /// # Safety
    /// As `ID3D12CommandQueue::CopyTileMappings`.
    unsafe fn copy_tile_mappings(&self, queue: &ID3D12CommandQueue, copy: &TileCopy<'_>);
    /// The fence's completed value: lock-free, never blocks.
    fn completed(&self, fence: &ID3D12Fence) -> u64 {
        // SAFETY: a plain query.
        unsafe { fence.GetCompletedValue() }
    }
    /// Sets `event` once `fence` reaches `value` (at once if it has).
    fn notify(&self, fence: &ID3D12Fence, value: u64, event: HANDLE) -> windows::core::Result<()> {
        // SAFETY: a fence and an event handle of the caller's.
        unsafe { fence.SetEventOnCompletion(value, event) }
    }
    /// A frame was presented (the host's present, with the title's frame number).
    fn frame(&self, _frame: u64) {}
    /// The relay is about to land a flight: the lists of submission `number`
    /// ran on host queue `queue` (`crate::queues`) behind the signal of
    /// `value`. Called on the landing thread before anything of the flight is
    /// copied back. A port may check that the card passed `value`.
    fn landing(&self, _queue: usize, _value: u64, _number: u64) {}
    /// The relay is about to move a word the title can see (a label store or a
    /// fence set), in line order, after the flights before it landed.
    fn publishing(&self) {}
    /// For the log.
    fn name(&self) -> &'static str;
}

/// What `UpdateTileMappings` takes, as the layer builds it.
pub struct TileUpdate<'a> {
    pub resource: &'a ID3D12Resource,
    pub region_count: u32,
    pub coords: Option<&'a [D3D12_TILED_RESOURCE_COORDINATE]>,
    pub sizes: Option<&'a [D3D12_TILE_REGION_SIZE]>,
    pub heap: Option<&'a ID3D12Heap>,
    pub range_count: u32,
    pub flags: Option<&'a [D3D12_TILE_RANGE_FLAGS]>,
    pub offsets: Option<&'a [u32]>,
    pub counts: Option<&'a [u32]>,
}

/// What `CopyTileMappings` takes.
pub struct TileCopy<'a> {
    pub dst: &'a ID3D12Resource,
    pub dst_start: D3D12_TILED_RESOURCE_COORDINATE,
    pub src: &'a ID3D12Resource,
    pub src_start: D3D12_TILED_RESOURCE_COORDINATE,
    pub size: D3D12_TILE_REGION_SIZE,
}

/// The calls the layer made before the port: nothing else.
pub struct EmulationPort;

impl HostPort for EmulationPort {
    unsafe fn execute(&self, queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
        // SAFETY: the caller meets ExecuteCommandLists' requirements.
        unsafe { queue.ExecuteCommandLists(lists) }
    }
    unsafe fn signal(&self, queue: &ID3D12CommandQueue, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        // SAFETY: the caller's.
        unsafe { queue.Signal(fence, value) }
    }
    unsafe fn wait(&self, queue: &ID3D12CommandQueue, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        // SAFETY: the caller's.
        unsafe { queue.Wait(fence, value) }
    }
    unsafe fn update_tile_mappings(&self, queue: &ID3D12CommandQueue, u: &TileUpdate<'_>) {
        // SAFETY: the caller's; the arrays are the ones its counts name.
        unsafe {
            queue.UpdateTileMappings(
                u.resource,
                u.region_count,
                u.coords.map(<[_]>::as_ptr),
                u.sizes.map(<[_]>::as_ptr),
                u.heap,
                u.range_count,
                u.flags.map(<[_]>::as_ptr),
                u.offsets.map(<[_]>::as_ptr),
                u.counts.map(<[_]>::as_ptr),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
    unsafe fn copy_tile_mappings(&self, queue: &ID3D12CommandQueue, c: &TileCopy<'_>) {
        // SAFETY: the caller's.
        unsafe {
            queue.CopyTileMappings(c.dst, &raw const c.dst_start, c.src, &raw const c.src_start, &raw const c.size, D3D12_TILE_MAPPING_FLAG_NONE);
        }
    }
    fn name(&self) -> &'static str {
        "emulation"
    }
}

static EMULATION: EmulationPort = EmulationPort;
static PORT: OnceLock<Arc<dyn HostPort>> = OnceLock::new();

/// The port in use: the provider's once `Host::new` has installed it, else the
/// emulation's.
pub(crate) fn port() -> &'static dyn HostPort {
    match PORT.get() {
        Some(p) => &**p,
        None => &EMULATION,
    }
}

/// `unsafe` as the D3D12 calls are, so call sites keep their `unsafe` blocks.
/// # Safety
/// As [`HostPort::execute`].
pub(crate) unsafe fn execute(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    // SAFETY: the caller's.
    unsafe { port().execute(queue, lists) }
}
/// # Safety
/// As [`HostPort::signal`].
pub(crate) unsafe fn signal(queue: &ID3D12CommandQueue, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
    // SAFETY: the caller's.
    unsafe { port().signal(queue, fence, value) }
}
/// # Safety
/// As [`HostPort::wait`].
pub(crate) unsafe fn wait(queue: &ID3D12CommandQueue, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
    // SAFETY: the caller's.
    unsafe { port().wait(queue, fence, value) }
}
/// # Safety
/// As [`HostPort::update_tile_mappings`].
pub(crate) unsafe fn update_tile_mappings(queue: &ID3D12CommandQueue, update: &TileUpdate<'_>) {
    // SAFETY: the caller's.
    unsafe { port().update_tile_mappings(queue, update) }
}
/// The completed value of a host fence, through the port.
pub(crate) fn completed(fence: &ID3D12Fence) -> u64 {
    port().completed(fence)
}
/// Event notification of a host fence, through the port.
pub(crate) fn notify(fence: &ID3D12Fence, value: u64, event: HANDLE) -> windows::core::Result<()> {
    port().notify(fence, value, event)
}
/// The relay lands a flight ([`HostPort::landing`]).
pub(crate) fn landing(queue: usize, value: u64, number: u64) {
    port().landing(queue, value, number);
}
/// The relay publishes a word the title sees ([`HostPort::publishing`]).
pub(crate) fn publishing() {
    port().publishing();
}
/// Whether a provider's port is installed (`LARP_PC_QUEUES=1` took effect).
pub fn installed() -> bool {
    PORT.get().is_some()
}
/// A frame was presented.
pub(crate) fn frame(frame: u64) {
    port().frame(frame);
}

/// The host's queues and fences, as `Host::new` holds them.
pub struct ProvidedQueues {
    /// Graphics, then compute (`crate::queues::GRAPHICS`, `COMPUTE`).
    pub queues: [ID3D12CommandQueue; 2],
    /// Each queue's timeline fence (`+1` per signal).
    pub fences: [ID3D12Fence; 2],
    pub copy_queue: ID3D12CommandQueue,
    pub copy_fence: ID3D12Fence,
    pub tiles_fence: ID3D12Fence,
    /// The port that sees every call on them.
    pub port: Arc<dyn HostPort>,
}

/// Creates the host queues and fences instead of `Host::new` (`LARP_PC_QUEUES=1`).
pub trait QueueProvider: Send + Sync {
    /// `compute_type` is the type of the host compute queue (`crate::queues`).
    fn create(&self, device: &ID3D12Device, compute_type: D3D12_COMMAND_LIST_TYPE) -> windows::core::Result<ProvidedQueues>;
}

static PROVIDER: OnceLock<Box<dyn QueueProvider>> = OnceLock::new();

/// Registers the provider; call before the host device is made. `false` if one is registered.
pub fn set_provider(provider: Box<dyn QueueProvider>) -> bool {
    PROVIDER.set(provider).is_ok()
}

/// `LARP_PC_QUEUES=1`.
pub fn switch_on() -> bool {
    std::env::var("LARP_PC_QUEUES").is_ok_and(|v| v.trim() == "1")
}

/// What `Host::new` asks: the provider's queues if the switch is on and a
/// provider is registered (its port installed), else `None` (nothing changes).
pub(crate) fn provide(device: &ID3D12Device, compute_type: D3D12_COMMAND_LIST_TYPE) -> Option<ProvidedQueues> {
    if !switch_on() {
        return None;
    }
    let Some(provider) = PROVIDER.get() else {
        tracing::warn!("LARP_PC_QUEUES=1 but no queue provider is registered: the emulation keeps its queues");
        return None;
    };
    match provider.create(device, compute_type) {
        Ok(q) => {
            if PORT.set(q.port.clone()).is_err() {
                tracing::warn!("queue port: already installed; the emulation keeps its queues");
                return None;
            }
            tracing::info!(port = q.port.name(), "host queues and fences supplied by the PC renderer (LARP_PC_QUEUES=1)");
            Some(q)
        }
        Err(e) => {
            tracing::warn!(error = %e, "the PC renderer could not make the host queues; the emulation keeps its queues");
            None
        }
    }
}
