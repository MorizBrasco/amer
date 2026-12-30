//! Fences: a 64-bit value and the events waiting for it. Nothing runs on a
//! GPU yet, so only signals (the title's, later our queues') move one.
//!
//! 12-20, `LARP_NATIVE_FENCE=1` (milestone N2): a title fence also has a
//! real `ID3D12Fence`, which its queues signal and wait on through the host
//! queues, and the value and the word in memory follow it ([`publish`]).
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, ID3D12CommandQueue, ID3D12Fence};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::object::{self, FENCE, HRESULT, Iid, Object, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

#[cfg(feature = "diagnostics")]
pub mod waits;

pub(crate) const FENCE_IIDS: [Iid; 4] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// Per-thread 64-byte-aligned slot recording the `Fence` address currently in
/// an unlocked Win32 `SetEvent` section (`0` when idle). Each thread writes
/// only its own slot, avoiding cross-core cache-line contention on the fast
/// path while letting rare rewinds (`set(new < prev)`) drain in-flight signals
/// targeting the same fence.
#[repr(align(64))]
struct ThreadSlot {
    active_fence: AtomicUsize,
}

/// Global registry of live thread slots. Strict leaf lock (`waiters -> SIGNAL_SLOTS`).
static SIGNAL_SLOTS: Mutex<Vec<Arc<ThreadSlot>>> = Mutex::new(Vec::new());

struct ThreadSlotHandle(Arc<ThreadSlot>);

impl ThreadSlotHandle {
    fn new() -> Self {
        let slot = Arc::new(ThreadSlot {
            active_fence: AtomicUsize::new(0),
        });
        SIGNAL_SLOTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::clone(&slot));
        Self(slot)
    }
}

impl Drop for ThreadSlotHandle {
    fn drop(&mut self) {
        self.0.active_fence.store(0, Ordering::Release);
        let mut slots = SIGNAL_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        slots.retain(|s| !Arc::ptr_eq(s, &self.0));
    }
}

thread_local! {
    static SIGNAL_SLOT: ThreadSlotHandle = ThreadSlotHandle::new();
}

/// Runs `f` while this thread's private `ThreadSlot` pins `fence`.
/// Returns `None` if thread-local storage is already tearing down, in which
/// case callers fall back to signaling under `Fence::waiters`.
#[inline]
fn with_signal_guard<R>(fence: &Fence, f: impl FnOnce() -> R) -> Option<R> {
    struct Reset<'a> {
        slot: &'a ThreadSlot,
        prev: usize,
    }
    impl Drop for Reset<'_> {
        #[inline]
        fn drop(&mut self) {
            self.slot.active_fence.store(self.prev, Ordering::Release);
        }
    }

    let fence_addr = std::ptr::from_ref(fence) as usize;
    SIGNAL_SLOT
        .try_with(|handle| {
            let slot: &ThreadSlot = &handle.0;
            let prev = slot.active_fence.swap(fence_addr, Ordering::SeqCst);
            let _reset = Reset { slot, prev };
            f()
        })
        .ok()
}

/// Panic-safe guard advancing `Fence::rewind_seq` from odd back to even before
/// `Fence::waiters` is unlocked.
struct RewindClearGuard<'a>(&'a AtomicU64);

impl Drop for RewindClearGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Release);
    }
}

/// Waits for every thread currently executing an unlocked `SetEvent` section
/// for `fence` to finish before a rewind lowers `Fence::value`.
#[cold]
#[inline(never)]
fn drain_active_signals(fence: &Fence) {
    let fence_addr = std::ptr::from_ref(fence) as usize;
    let slots: Vec<Arc<ThreadSlot>> = {
        let guard = SIGNAL_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        guard.clone()
    };
    for slot in &slots {
        let mut spins = 0u32;
        while slot.active_fence.load(Ordering::SeqCst) == fence_addr {
            #[cfg(test)]
            test_hooks::on_rewind_drain_wait();
            if spins < 64 {
                std::hint::spin_loop();
                spins += 1;
            } else {
                std::thread::yield_now();
            }
        }
    }
}

#[repr(C)]
struct Fence {
    object: Object,
    /// Titles also read it straight from memory, at the fence's GPU
    /// address.
    value: AtomicU64,
    flags: u32,
    /// Even during normal monotonic operation; odd while a rare D3D12 fence
    /// rewind (`set(new < prev)`) is draining in-flight signals under
    /// `waiters`. Monotonic `set()` calls never write to this field.
    rewind_seq: AtomicU64,
    /// Events to set once the value reaches theirs (handles as integers).
    /// Also serializes value publication with waiter selection so D3D12
    /// fence rewinds cannot wake a waiter registered after a rewind.
    /// Strict leaf lock with respect to Win32 `SetEvent` (which runs unlocked
    /// unless TLS is already tearing down).
    waiters: Mutex<Vec<(u64, usize)>>,
    /// Signalled whenever [`set`] publishes a new fence value so null-event
    /// blocking callers of `SetEventOnCompletion` wake without lost signals.
    changed: Condvar,
    /// `LARP_NATIVE_FENCE=1` (12-20): the real D3D12 fence behind this one;
    /// `None` is the console emulation, as before.
    native: Option<Native>,
}

/// The real fence of a title fence, and what lets the word the title reads
/// in memory follow it.
struct Native {
    real: ID3D12Fence,
    /// The highest value the title may be told so far. A queue's signal
    /// raises it when what the card ran before it has been landed in the
    /// title's memory (`crate::host`'s relay), a signal from the CPU at
    /// once. The word shows the lower of this and what the real fence has
    /// completed: never early, and never ahead of the title's memory.
    gate: AtomicU64,
    /// One publisher of the word at a time, so it follows the real fence
    /// in order.
    publish: Mutex<()>,
    /// (12-20) The highest value a signal was already put out for (a host
    /// queue's Signal or a CPU Signal). A host queue waits on the card only
    /// for a value at or below it ([`native_wait_on`]): its wait then always
    /// stands behind its signal in submission order and cannot close a loop.
    /// Four title compute queues share one host compute queue, so a card wait
    /// for a signal still to come would also block the queues that share it,
    /// and a title queue whose signal is behind them would never run (the same
    /// kind of loop as the 12-20 hang102 dump). Such a wait is held as before.
    issued: AtomicU64,
}

impl Drop for Fence {
    fn drop(&mut self) {
        if self.native.is_some() {
            let mut words = native_words();
            words.remove(&((&raw const self.value) as usize));
            NATIVE_WORDS.store(words.len(), Ordering::Release);
        }
    }
}

fn fence<'a>(this: This) -> &'a Fence {
    // SAFETY: called from fence methods only.
    unsafe { &*this.cast::<Fence>() }
}

/// Read-only, for `pc_interop` (`docs/PC_SUBMISSION.md`): if `this` is one of
/// our fences, the address of the word the title polls (what vtable slot 0x60
/// returns), the word's value now, and whether the fence has a real one
/// beside it. One table compare and one load; no state is touched.
///
/// # Safety
/// `this` is null or readable for 8 bytes (the table pointer).
pub(crate) unsafe fn peek_word(this: This) -> Option<(usize, u64, bool)> {
    if this.is_null() {
        return None;
    }
    // SAFETY: by the caller.
    if unsafe { (*this).table() } != FUNCTIONS.0.as_ptr() {
        return None;
    }
    let f = fence(this);
    Some(((&raw const f.value) as usize, f.value.load(Ordering::Relaxed), f.native.is_some()))
}

/// Read-only, for `pc_interop`: the counts of list waits asked since the
/// emulation's last per-frame fence line (`LARP_NATIVE_FENCE` only): all, and
/// the ones that named a real fence's word. Plain loads: nothing is reset.
pub(crate) fn peek_label_stats() -> (bool, u64, u64) {
    (native_on(), STATS[LABELS].load(Ordering::Relaxed), STATS[LABELS_ON_WORDS].load(Ordering::Relaxed))
}

/// `LARP_NATIVE_FENCE=1` (12-20, milestone N2): the title's fences are real
/// `ID3D12Fence`s. A queue's signal and wait of one are a signal and a wait
/// of the host queue that carries the queue's work, made in the order the
/// title made them, and nothing is held on the CPU for them; the fence's
/// value and `SetEventOnCompletion` come from the real fence, and the word
/// the title reads in memory is published from its completion. Off, the
/// emulation below runs byte for byte as before.
pub(crate) fn native_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_NATIVE_FENCE").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("title fences are real D3D12 fences (LARP_NATIVE_FENCE=1)");
        }
        on
    })
}

/// Whether the title fence is a real one.
pub(crate) fn is_native(this: This) -> bool {
    fence(this).native.is_some()
}

/// The fence words of the real fences (address of the word, fence), for
/// the writes and waits of lists that name one ([`landed_write`],
/// [`word_wait`]).
static NATIVE_WORDS_MAP: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());
/// Lock-free mirror of how many words there are.
static NATIVE_WORDS: AtomicUsize = AtomicUsize::new(0);

fn native_words() -> std::sync::MutexGuard<'static, BTreeMap<usize, usize>> {
    NATIVE_WORDS_MAP.lock().unwrap_or_else(|e| e.into_inner())
}

/// Counts since the last line (`native_line`): queue waits made native,
/// list waits for a fence word made native, queue signals made native,
/// signals from the CPU, list writes of a fence word turned into a signal,
/// and the list waits for memory values that stay (all, and of those the
/// ones that name a real fence's word).
const WAITS: usize = 0;
const WORD_WAITS: usize = 1;
const SIGNALS: usize = 2;
const CPU_SIGNALS: usize = 3;
const WORD_WRITES: usize = 4;
const LABELS: usize = 5;
const LABELS_ON_WORDS: usize = 6;
/// (12-20) Card waits refused: their signal was not put out yet (held as before).
const NOT_ISSUED: usize = 7;
static STATS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// (12-20) Whether `address` is the word of a real fence (not a label,
/// [`crate::labels`]).
pub(crate) fn is_word(address: usize) -> bool {
    NATIVE_WORDS.load(Ordering::Acquire) != 0 && native_words().contains_key(&address)
}

/// The title's list waits for the memory value at `address` ([`list`]'s
/// `wait_for`): counted, and told apart by whether it names a real fence's
/// word.
pub(crate) fn note_label_wait(address: u64) {
    if !native_on() {
        return;
    }
    STATS[LABELS].fetch_add(1, Ordering::Relaxed);
    if NATIVE_WORDS.load(Ordering::Acquire) != 0 && native_words().contains_key(&(address as usize)) {
        STATS[LABELS_ON_WORDS].fetch_add(1, Ordering::Relaxed);
    }
}

/// The per-frame line of what is native and what is left to the emulation.
pub(crate) fn native_line(frames: f64) {
    if !native_on() {
        return;
    }
    let [w, ww, s, cs, wr, l, lw, ni] = STATS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::info!(
        "native fences (LARP_NATIVE_FENCE), per frame over {frames:.0} frames: queue waits on the host queue {w:.1}, \
         list waits for a fence word made host queue waits {ww:.1}, queue signals on the host queue {s:.1}, signals \
         from the CPU {cs:.1}, list writes of a fence word made signals {wr:.1}; list waits for memory values left \
         to the emulation {:.1} (of the {l:.1} asked, {lw:.1} named a fence word); card waits held because their signal was not out yet {ni:.1}",
        l - ww,
    );
}

/// A new title fence at `initial`: a real one beside it with the switch on
/// and a host device, else the emulation alone.
pub(crate) extern "system" fn create(
    _: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let real = native_on()
        .then(crate::host::host)
        .flatten()
        // SAFETY: a plain call on the host device.
        .and_then(|host| unsafe { host.device.CreateFence::<ID3D12Fence>(initial, D3D12_FENCE_FLAG_NONE) }.ok());
    build(initial, flags, real, iid, out)
}

fn build(initial: u64, flags: u32, real: Option<ID3D12Fence>, iid: *const Iid, out: *mut This) -> HRESULT {
    tracing::debug!(initial, flags, native = real.is_some(), "fence: made");
    let native = real.map(|real| Native {
        real,
        gate: AtomicU64::new(initial),
        issued: AtomicU64::new(initial),
        publish: Mutex::new(()),
    });
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        rewind_seq: AtomicU64::new(0),
        waiters: Mutex::new(Vec::new()),
        changed: Condvar::new(),
        native,
    });
    if fence.native.is_some() {
        let mut words = native_words();
        words.insert((&raw const fence.value) as usize, std::ptr::from_ref(&*fence) as usize);
        NATIVE_WORDS.store(words.len(), Ordering::Release);
    }
    object::hand_out(FENCE, fence, iid, &FENCE_IIDS, out)
}

/// Sets the word the title reads to what it may be told now: the lower of
/// the real fence's completed value and the gate. Returns it. The title
/// never sees a value the card has not reached, nor one before the
/// memory it stands for has landed.
fn publish(this: This) -> u64 {
    let f = fence(this);
    let Some(n) = &f.native else {
        return f.value.load(Ordering::Acquire);
    };
    let _one = n.publish.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: a plain query.
    let shown = unsafe { n.real.GetCompletedValue() }.min(n.gate.load(Ordering::Acquire));
    if shown != f.value.load(Ordering::Acquire) {
        raw_set(this, shown);
    }
    shown
}

/// The publisher: the real fences' signals made on queues, which it
/// publishes as the card completes them (the word the title reads, the
/// events it asked for).
struct Watch {
    event: Event,
    pending: Mutex<Vec<(FenceRef, u64)>>,
}

/// A Win32 event, used from the publisher and from the threads that ask it
/// to wake.
struct Event(HANDLE);
// SAFETY: an event handle can be used from any thread.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

/// The publisher, started with the first real signal.
fn watcher() -> Option<&'static Watch> {
    static WATCH: OnceLock<Option<Watch>> = OnceLock::new();
    static START: std::sync::Once = std::sync::Once::new();
    let watch = WATCH
        .get_or_init(|| {
            // SAFETY: an unnamed auto-reset event.
            let event = unsafe { CreateEventW(None, false, false, None) }.ok()?;
            Some(Watch { event: Event(event), pending: Mutex::new(Vec::new()) })
        })
        .as_ref()?;
    START.call_once(|| {
        let _ = std::thread::Builder::new().name("native fences: publish".into()).spawn(move || publisher(watch));
    });
    Some(watch)
}

fn publisher(watch: &'static Watch) {
    loop {
        // A second's wait is only a safety net: the real fences wake it.
        // SAFETY: the event lives for the process.
        unsafe { WaitForSingleObject(watch.event.0, 1000) };
        let mut list = std::mem::take(&mut *watch.pending.lock().unwrap_or_else(|e| e.into_inner()));
        list.retain(|(f, value)| {
            publish(f.as_this());
            let n = fence(f.as_this()).native.as_ref().expect("a watched fence is real");
            // SAFETY: a plain query.
            (unsafe { n.real.GetCompletedValue() }) < *value
        });
        let mut pending = watch.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.extend(list);
        // A fence that is never signalled to a value does not pile up.
        let excess = pending.len().saturating_sub(4096);
        pending.drain(..excess).for_each(drop);
    }
}

/// A signal of the real fence at `value` is on a queue: the publisher is
/// woken when the card completes it.
fn watch(this: This, value: u64) {
    let Some(n) = &fence(this).native else { return };
    if let Some(w) = watcher() {
        w.pending.lock().unwrap_or_else(|e| e.into_inner()).push((FenceRef::retain(this), value));
        // SAFETY: our fence and an event that lives for the process.
        let _ = unsafe { n.real.SetEventOnCompletion(value, w.event.0) };
    }
}

/// Puts a signal of the real fence at `value` on `queue`, behind what was
/// sent to it, and has the publisher follow it. The caller says when the
/// title may be told ([`set`]).
pub(crate) fn native_signal_on(this: This, queue: &ID3D12CommandQueue, value: u64) -> bool {
    let Some(n) = &fence(this).native else { return false };
    // SAFETY: a host queue and a fence made on the same device.
    if let Err(e) = unsafe { crate::queue_port::signal(queue, &n.real, value) } {
        tracing::error!("native fences: a queue could not signal a fence ({e})");
        return false;
    }
    STATS[SIGNALS].fetch_add(1, Ordering::Relaxed);
    n.issued.fetch_max(value, Ordering::AcqRel);
    watch(this, value);
    true
}

/// (12-20) Whether `this` is a real fence and a signal for `value` (or more)
/// was already put out, so a host queue's card wait for it cannot close a loop.
pub(crate) fn native_issued(this: This, value: u64) -> bool {
    fence(this).native.as_ref().is_some_and(|n| n.issued.load(Ordering::Acquire) >= value)
}

/// Puts a wait of `queue` for the real fence to reach `value`: what is sent
/// to the queue after it runs once the fence is there.
pub(crate) fn native_wait_on(this: This, queue: &ID3D12CommandQueue, value: u64) -> bool {
    let Some(n) = &fence(this).native else { return false };
    // (12-20) No card wait for a signal not yet put out ([`Native::issued`]).
    if n.issued.load(Ordering::Acquire) < value {
        STATS[NOT_ISSUED].fetch_add(1, Ordering::Relaxed);
        return false;
    }
    // SAFETY: a host queue and a fence made on the same device.
    if let Err(e) = unsafe { crate::queue_port::wait(queue, &n.real, value) } {
        tracing::error!("native fences: a queue could not wait for a fence ({e})");
        return false;
    }
    STATS[WAITS].fetch_add(1, Ordering::Relaxed);
    true
}

/// A list wait for the memory value `value` or more at `address`, where
/// `address` is a real fence's word: `wait` puts the host queue wait for
/// the fence (see `crate::host::Host::title_wait`). Whether it did; if not
/// the wait stays a memory wait. The fence is kept alive by the lock.
pub(crate) fn word_wait(address: usize, wait: impl FnOnce(This) -> bool) -> bool {
    if NATIVE_WORDS.load(Ordering::Acquire) == 0 {
        return false;
    }
    let words = native_words();
    let Some(&this) = words.get(&address) else { return false };
    let done = wait(this as This);
    if done {
        STATS[WORD_WAITS].fetch_add(1, Ordering::Relaxed);
    }
    done
}

/// A list's bottom-of-pipe write that has run, landing in the title's
/// memory: if it is of a value into a real fence's word, the fence is
/// signalled to it from the CPU instead (the card has run it) and the word
/// follows the fence. Whether it was; if not the caller stores it.
pub(crate) fn landed_write(at: usize, what: crate::queue::Written, bytes: usize) -> bool {
    if NATIVE_WORDS.load(Ordering::Acquire) == 0 || bytes != 8 {
        return false;
    }
    let crate::queue::Written::Value(value) = what else { return false };
    let words = native_words();
    let Some(&this) = words.get(&at) else { return false };
    let this = this as This;
    let Some(n) = &fence(this).native else { return false };
    // SAFETY: a plain CPU signal of the real fence.
    if unsafe { n.real.Signal(value) }.is_err() {
        return false;
    }
    STATS[WORD_WRITES].fetch_add(1, Ordering::Relaxed);
    n.issued.fetch_max(value, Ordering::AcqRel);
    n.gate.store(value, Ordering::Release);
    publish(this);
    true
}

fn set_event(event: usize) {
    // SAFETY: the title passed an event handle.
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void) };
}

type WakeAddress = unsafe extern "system" fn(*const c_void);
type WaitAddress = unsafe extern "system" fn(*const c_void, *const c_void, usize, u32) -> i32;

struct AddressWait {
    wake: Option<WakeAddress>,
    wait: Option<WaitAddress>,
}

fn address_wait() -> &'static AddressWait {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

    static API: std::sync::OnceLock<AddressWait> = std::sync::OnceLock::new();
    API.get_or_init(|| {
        let name = windows::core::w!("api-ms-win-core-synch-l1-2-0.dll");
        // SAFETY: NUL-terminated library and procedure names. A loaded
        // API set remains available for the life of the process.
        unsafe {
            let mut module = GetModuleHandleW(name.as_ptr());
            if module.is_null() {
                module = LoadLibraryW(name.as_ptr());
            }
            if module.is_null() {
                return AddressWait { wake: None, wait: None };
            }
            type Procedure = unsafe extern "system" fn() -> isize;
            AddressWait {
                wake: GetProcAddress(module, c"WakeByAddressAll".as_ptr().cast())
                    .map(|proc| std::mem::transmute::<Procedure, WakeAddress>(proc)),
                wait: GetProcAddress(module, c"WaitOnAddress".as_ptr().cast())
                    .map(|proc| std::mem::transmute::<Procedure, WaitAddress>(proc)),
            }
        }
    })
}

pub(crate) fn wake_address(addr: *const c_void) {
    if let Some(wake) = address_wait().wake {
        // SAFETY: the live address is a key for waking blocked threads.
        unsafe { wake(addr) };
    }
}

/// Wait for a value change, or the timeout if address waits are unavailable.
///
/// # Safety
///
/// `addr` and `cmp` must be valid, readable, and properly aligned for `size`
/// bytes for the full duration of the call, and `size` must be one of the
/// widths accepted by `WaitOnAddress` (1, 2, 4, or 8 bytes).
pub unsafe fn wait_on_address(addr: *const c_void, cmp: *const c_void, size: usize, timeout_ms: u32) -> bool {
    if let Some(wait) = address_wait().wait {
        // SAFETY: the caller passes live equally sized values.
        unsafe { wait(addr, cmp, size, timeout_ms) != 0 }
    } else {
        std::thread::sleep(std::time::Duration::from_millis(u64::from(timeout_ms)));
        false
    }
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        FENCE,
        iid,
        object::is(iid, &FENCE_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Fence>(this)
}

/// Owned COM reference to a [`Fence`], preventing use-after-free when a queue
/// holds a `Wait` or `Signal` after the title releases its own reference (#3033).
pub(crate) struct FenceRef(usize);

impl FenceRef {
    pub(crate) fn retain(this: This) -> Self {
        object::add_ref(this);
        Self(this as usize)
    }

    pub(crate) fn as_this(&self) -> This {
        self.0 as This
    }

    pub(crate) fn addr(&self) -> usize {
        self.0
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        release(self.as_this());
    }
}
/// The title's call: the value (of a real fence, what it has completed that
/// the title may be told, [`publish`]).
extern "system" fn completed(this: This) -> u64 {
    let _zone = larp_tracy::zone_fine!("fence: completed value");
    if fence(this).native.is_some() {
        return publish(this);
    }
    fence(this).value.load(Ordering::Acquire)
}
/// The value, for the layer's own looks.
pub(crate) fn value(this: This) -> u64 {
    fence(this).value.load(Ordering::Acquire)
}
impl Fence {
    /// Blocks until `self.value` reaches at least `value` (`SetEventOnCompletion`
    /// with a null event handle). Uses the lock-free `rewind_seq` + `value` fast
    /// path when already reached and quiescent; otherwise invokes `settle` once
    /// without holding `self.waiters`, then waits on `self.changed` under
    /// `self.waiters` so signals from [`set`] cannot be lost.
    fn wait_null_event_with(&self, value: u64, settle: impl FnOnce()) -> HRESULT {
        let seq0 = self.rewind_seq.load(Ordering::Acquire);
        if (seq0 & 1) == 0 && self.value.load(Ordering::Acquire) >= value {
            #[cfg(test)]
            test_hooks::after_fast_load();
            if self.rewind_seq.load(Ordering::Acquire) == seq0
                && self.value.load(Ordering::Acquire) >= value
            {
                return S_OK;
            }
        }
        // If a rewind was observed (odd `seq0` or `rewind_seq` changed across
        // the fast-path check), re-check under `waiters` before calling
        // `settle` so a rewind that still leaves `value` reached (e.g. `9 -> 3`
        // while waiting for `2`) returns `S_OK` without needlessly settling.
        if (seq0 & 1) != 0 || self.rewind_seq.load(Ordering::Acquire) != seq0 {
            let waiters = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
            if self.value.load(Ordering::Acquire) >= value {
                return S_OK;
            }
            drop(waiters);
        }
        settle();
        #[cfg(feature = "diagnostics")]
        let mut timer = waits::NullEvent::new();
        let waiters = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
        let waiters = self
            .changed
            .wait_while(waiters, |_| {
                let pending = self.value.load(Ordering::Acquire) < value;
                #[cfg(feature = "diagnostics")]
                timer.observe(pending);
                pending
            })
            .unwrap_or_else(|e| e.into_inner());
        drop(waiters);
        #[cfg(feature = "diagnostics")]
        timer.finish();
        S_OK
    }
}

extern "system" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    let _zone = larp_tracy::zone!("fence: SetEventOnCompletion");
    let fence = fence(this);
    if let Some(n) = &fence.native {
        // The word is brought up to the real fence first, so that an event
        // is set and a wait ends only where the title would read the value.
        if publish(this) < value {
            if event.is_null() {
                // With submissions sent to the card and not waited for, the
                // signal may be behind them (see below): settle them first,
                // then block on the real fence itself, then on the word,
                // which follows once what the card ran has landed.
                if crate::host::late() {
                    crate::submitahead::drain(crate::submitahead::Drain::Fence);
                    crate::host::settle_for_fence();
                }
                // SAFETY: a null event blocks until the real fence is there.
                let _ = unsafe { n.real.SetEventOnCompletion(value, HANDLE::default()) };
                publish(this);
                return fence.wait_null_event_with(value, || {});
            }
        } else if event.is_null() {
            return S_OK;
        }
    }
    if event.is_null() {
        return fence.wait_null_event_with(value, || {
            // With submissions sent to the card and not waited for
            // (`crate::host::late`) the signal may be behind them: settle
            // them without holding `fence.waiters` before blocking.
            if crate::host::late() {
                crate::submitahead::drain(crate::submitahead::Drain::Fence);
                crate::host::settle_for_fence();
            }
        });
    }
    // Lock-free fast path when no rewind is in progress and `fence.value` has
    // already reached `value`. Read-only pre-screen avoids touching TLS when
    // unreached; non-null events pin this thread's private `ThreadSlot` and
    // re-validate `rewind_seq` (`SeqCst`) + `value` (`Acquire`) before calling
    // `SetEvent`, so a concurrent rewind either drains our in-flight `SetEvent`
    // before lowering `value` or forces us onto the mutex slow path.
    let seq0 = fence.rewind_seq.load(Ordering::Acquire);
    if (seq0 & 1) == 0 && fence.value.load(Ordering::Acquire) >= value {
        #[cfg(test)]
        test_hooks::after_fast_load();
        let signaled = with_signal_guard(fence, || {
            let seq1 = fence.rewind_seq.load(Ordering::SeqCst);
            if (seq1 & 1) == 0 && fence.value.load(Ordering::Acquire) >= value {
                #[cfg(test)]
                test_hooks::before_fast_set_event();
                set_event(event as usize);
                true
            } else {
                false
            }
        });
        if signaled == Some(true) {
            return S_OK;
        }
    }
    let mut waiters = Some(fence.waiters.lock().unwrap_or_else(|e| e.into_inner()));
    if fence.value.load(Ordering::Acquire) >= value {
        let signaled_unlocked = with_signal_guard(fence, || {
            drop(waiters.take());
            set_event(event as usize);
        })
        .is_some();
        if !signaled_unlocked {
            // Thread-local storage is tearing down; `waiters` is still held.
            set_event(event as usize);
        }
        return S_OK;
    }
    waiters.as_mut().unwrap().push((value, event as usize));
    #[cfg(feature = "diagnostics")]
    crate::copystat::fence_asked(event as usize);
    S_OK
}
/// The fence is at `value` as far as the title may be told (its signal's
/// flights have landed, or there were none). A real fence's word follows
/// its completion up to that value ([`publish`]); an emulated one is moved
/// to it.
pub(crate) fn set(this: This, value: u64) {
    match &fence(this).native {
        Some(n) => {
            n.gate.store(value, Ordering::Release);
            publish(this);
        }
        None => raw_set(this, value),
    }
}

/// Moves the fence to `value` and sets the events that waited for it.
fn raw_set(this: This, value: u64) {
    let fence = fence(this);
    let mut inline = [0usize; 8];
    let mut inline_len = 0usize;
    let mut overflow: Vec<usize> = Vec::new();
    {
        let mut waiters = Some(fence.waiters.lock().unwrap_or_else(|e| e.into_inner()));
        let prev = fence.value.load(Ordering::Relaxed);
        let clear_rewind = if value < prev {
            // Rewind (`new < prev`): bump `rewind_seq` to odd and drain every
            // in-flight unlocked `SetEvent` targeting this fence before
            // lowering `value`.
            fence.rewind_seq.fetch_add(1, Ordering::SeqCst);
            let guard = RewindClearGuard(&fence.rewind_seq);
            drain_active_signals(fence);
            Some(guard)
        } else {
            None
        };
        // Publish `value` and select reached waiters under the same lock so a
        // concurrent D3D12 fence rewind can never let an older signal wake a
        // waiter registered after the rewind.
        fence.value.store(value, Ordering::Release);
        wake_address((&raw const fence.value).cast());
        {
            let list = waiters.as_mut().unwrap();
            if !list.is_empty() {
                list.retain(|&(wanted, event)| {
                    let reached = wanted <= value;
                    if reached {
                        if inline_len < inline.len() {
                            inline[inline_len] = event;
                            inline_len += 1;
                        } else {
                            overflow.push(event);
                        }
                    }
                    !reached
                });
            }
        }
        // Advance `rewind_seq` back to even while `waiters` is still held.
        drop(clear_rewind);
        if inline_len > 0 {
            let signaled_unlocked = with_signal_guard(fence, || {
                drop(waiters.take());
                #[cfg(test)]
                test_hooks::before_unlocked_set_signal();
                for &event in inline[..inline_len].iter().chain(overflow.iter()) {
                    set_event(event);
                }
            })
            .is_some();
            if !signaled_unlocked {
                // Thread-local storage is tearing down; `waiters` is still held.
                for &event in inline[..inline_len].iter().chain(overflow.iter()) {
                    set_event(event);
                }
            }
        }
        drop(waiters);
    }
    // Wake blocking null-event waiters and run post-signal hooks strictly after
    // `with_signal_guard` and `waiters` have both been released so no lock is
    // acquired while pinned.
    fence.changed.notify_all();
    crate::framewaits::reached(this as usize, value);
    #[cfg(feature = "diagnostics")]
    for &event in inline[..inline_len].iter().chain(overflow.iter()) {
        crate::copystat::fence_set(event);
    }
}
pub(crate) extern "system" fn signal(this: This, value: u64) -> HRESULT {
    if let Some(n) = &fence(this).native {
        // SAFETY: the title's own CPU signal, on the real fence.
        if let Err(e) = unsafe { n.real.Signal(value) } {
            tracing::error!("native fences: a CPU signal failed ({e})");
        } else {
            STATS[CPU_SIGNALS].fetch_add(1, Ordering::Relaxed);
            n.issued.fetch_max(value, Ordering::AcqRel);
            n.gate.store(value, Ordering::Release);
            publish(this);
        }
        crate::queue::release_held(false, crate::queue::Releaser::Fence);
        return S_OK;
    }
    set(this, value);
    // A queue may have waited for it: what it held runs now.
    crate::queue::release_held(false, crate::queue::Releaser::Fence);
    S_OK
}

extern "system" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}
/// Where the value lives (GPU addresses are CPU addresses).
extern "system" fn gpu_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

/// IUnknown 3, object 4, device child 1, fence 3, fence 1 (2, a console
/// one among them).
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = completed as *const (); // 0x40
    f[9] = set_event_on_completion as *const (); // 0x48
    f[10] = signal as *const (); // 0x50
    f[11] = creation_flags as *const (); // 0x58
    f[12] = gpu_address as *const (); // 0x60
    Table(f)
};

#[cfg(test)]
mod test_hooks {
    use std::cell::RefCell;
    use std::thread::LocalKey;

    type Hook = Box<dyn FnMut()>;

    thread_local! {
        static AFTER_FAST_LOAD: RefCell<Option<Hook>> = const { RefCell::new(None) };
        static BEFORE_FAST_SET_EVENT: RefCell<Option<Hook>> = const { RefCell::new(None) };
        static ON_REWIND_DRAIN_WAIT: RefCell<Option<Hook>> = const { RefCell::new(None) };
        static BEFORE_UNLOCKED_SET_SIGNAL: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(super) struct ScopedHook(&'static LocalKey<RefCell<Option<Hook>>>);

    impl Drop for ScopedHook {
        fn drop(&mut self) {
            let _ = self.0.try_with(|cell| {
                *cell.borrow_mut() = None;
            });
        }
    }

    fn install(key: &'static LocalKey<RefCell<Option<Hook>>>, f: impl FnMut() + 'static) -> ScopedHook {
        key.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(f));
        });
        ScopedHook(key)
    }

    fn fire(key: &'static LocalKey<RefCell<Option<Hook>>>) {
        let _ = key.try_with(|cell| {
            let hook = cell.borrow_mut().take();
            if let Some(mut f) = hook {
                f();
                let mut slot = cell.borrow_mut();
                if slot.is_none() {
                    *slot = Some(f);
                }
            }
        });
    }

    pub(super) fn on_after_fast_load(f: impl FnMut() + 'static) -> ScopedHook {
        install(&AFTER_FAST_LOAD, f)
    }
    pub(super) fn on_before_fast_set_event(f: impl FnMut() + 'static) -> ScopedHook {
        install(&BEFORE_FAST_SET_EVENT, f)
    }
    pub(super) fn on_drain_wait(f: impl FnMut() + 'static) -> ScopedHook {
        install(&ON_REWIND_DRAIN_WAIT, f)
    }
    pub(super) fn on_before_unlocked_set_signal(f: impl FnMut() + 'static) -> ScopedHook {
        install(&BEFORE_UNLOCKED_SET_SIGNAL, f)
    }

    pub(super) fn after_fast_load() {
        fire(&AFTER_FAST_LOAD);
    }
    pub(super) fn before_fast_set_event() {
        fire(&BEFORE_FAST_SET_EVENT);
    }
    pub(super) fn on_rewind_drain_wait() {
        fire(&ON_REWIND_DRAIN_WAIT);
    }
    pub(super) fn before_unlocked_set_signal() {
        fire(&BEFORE_UNLOCKED_SET_SIGNAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct TestFence(This);
    // SAFETY: `Fence` synchronizes all mutable fields via atomics, `Mutex`, and `Condvar`.
    unsafe impl Send for TestFence {}
    unsafe impl Sync for TestFence {}

    impl TestFence {
        fn new(initial: u64) -> Self {
            let mut out: This = std::ptr::null();
            let hr = create(std::ptr::null(), initial, 0, &FENCE_IIDS[0], &mut out);
            assert_eq!(hr, S_OK);
            assert!(!out.is_null());
            Self(out)
        }

        fn ptr(&self) -> This {
            self.0
        }
    }

    impl Drop for TestFence {
        fn drop(&mut self) {
            release(self.0);
        }
    }

    #[derive(Clone, Copy)]
    struct SendEvent(usize);
    impl SendEvent {
        fn as_ptr(self) -> *mut c_void {
            self.0 as *mut c_void
        }
    }

    fn wait_until_true(flag: &AtomicBool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !flag.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    #[test]
    fn null_event_returns_immediately_when_value_already_reached() {
        let f = TestFence::new(5);
        // The normal fast path exits before settlement and Condvar timing.
        assert_eq!(fence(f.ptr()).wait_null_event_with(5, || panic!("settled a fast hit")), S_OK);
        assert_eq!(set_event_on_completion(f.ptr(), 5, std::ptr::null_mut()), S_OK);
        assert_eq!(set_event_on_completion(f.ptr(), 3, std::ptr::null_mut()), S_OK);
    }

    #[test]
    fn null_event_blocks_until_set_reaches_target_value() {
        let f = Arc::new(TestFence::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let f_w = Arc::clone(&f);
        let done_w = Arc::clone(&done);

        let waiter = std::thread::spawn(move || {
            let hr = set_event_on_completion(f_w.ptr(), 5, std::ptr::null_mut());
            done_w.store(true, Ordering::Release);
            hr
        });

        // Intermediate value below target must not unblock the waiter.
        set(f.ptr(), 3);
        std::thread::sleep(Duration::from_millis(20));
        assert!(!done.load(Ordering::Acquire));

        set(f.ptr(), 5);
        assert!(wait_until_true(&done, Duration::from_secs(2)));
        assert_eq!(waiter.join().unwrap(), S_OK);
    }

    #[test]
    fn null_event_wakes_multiple_waiters_at_their_respective_thresholds() {
        let f = Arc::new(TestFence::new(0));
        let done_3 = Arc::new(AtomicBool::new(false));
        let done_5_a = Arc::new(AtomicBool::new(false));
        let done_5_b = Arc::new(AtomicBool::new(false));

        let spawn_waiter = |target: u64, flag: &Arc<AtomicBool>| {
            let f = Arc::clone(&f);
            let flag = Arc::clone(flag);
            std::thread::spawn(move || {
                let hr = set_event_on_completion(f.ptr(), target, std::ptr::null_mut());
                flag.store(true, Ordering::Release);
                hr
            })
        };

        let w3 = spawn_waiter(3, &done_3);
        let w5a = spawn_waiter(5, &done_5_a);
        let w5b = spawn_waiter(5, &done_5_b);

        set(f.ptr(), 3);
        assert!(wait_until_true(&done_3, Duration::from_secs(2)));
        std::thread::sleep(Duration::from_millis(20));
        assert!(!done_5_a.load(Ordering::Acquire));
        assert!(!done_5_b.load(Ordering::Acquire));

        set(f.ptr(), 5);
        assert!(wait_until_true(&done_5_a, Duration::from_secs(2)));
        assert!(wait_until_true(&done_5_b, Duration::from_secs(2)));
        assert_eq!(w3.join().unwrap(), S_OK);
        assert_eq!(w5a.join().unwrap(), S_OK);
        assert_eq!(w5b.join().unwrap(), S_OK);
    }

    #[test]
    fn null_event_does_not_lose_signal_between_initial_check_and_wait() {
        // Exercises the window between the initial unlocked check and entering
        // `Condvar::wait` (including confirming `settle` runs without holding
        // `waiters`, so calling `set` inside or concurrently with `settle`
        // cannot deadlock or lose the wakeup).
        let f = Arc::new(TestFence::new(0));
        let settle_calls = AtomicUsize::new(0);
        let ptr = f.ptr();
        let hr = fence(ptr).wait_null_event_with(7, || {
            settle_calls.fetch_add(1, Ordering::Relaxed);
            set(ptr, 7);
        });
        assert_eq!(hr, S_OK);
        assert_eq!(settle_calls.load(Ordering::Relaxed), 1);

        // Repeated concurrent check-to-wait stress rounds: signaller races
        // directly against the waiter entering `wait_null_event_with`.
        for round in 1..=64u64 {
            let target = 10 + round;
            let f_s = Arc::clone(&f);
            let signaller = std::thread::spawn(move || {
                set(f_s.ptr(), target);
            });
            let hr = fence(f.ptr()).wait_null_event_with(target, || {
                std::thread::yield_now();
            });
            assert_eq!(hr, S_OK);
            signaller.join().unwrap();
        }
    }

    #[test]
    fn non_null_event_registration_and_signal_behavior_unchanged() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let f = TestFence::new(1);
        // SAFETY: creating an unnamed manual-reset Win32 event.
        let ev_already = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let ev_later = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!ev_already.is_null() && !ev_later.is_null());

        assert_eq!(set_event_on_completion(f.ptr(), 1, ev_already), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_already, 0) }, WAIT_OBJECT_0);

        assert_eq!(set_event_on_completion(f.ptr(), 4, ev_later), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 0) }, WAIT_TIMEOUT);

        set(f.ptr(), 4);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 1000) }, WAIT_OBJECT_0);

        unsafe {
            CloseHandle(ev_already);
            CloseHandle(ev_later);
        }
    }

    #[test]
    fn fast_path_signals_immediately_without_queuing_waiters() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let f = TestFence::new(10);
        // SAFETY: manual-reset Win32 event.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!event.is_null());

        assert_eq!(set_event_on_completion(f.ptr(), 10, event), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        assert_eq!(set_event_on_completion(f.ptr(), 5, std::ptr::null_mut()), S_OK);
        assert!(fence(f.ptr()).waiters.lock().unwrap().is_empty());
        assert_eq!(fence(f.ptr()).rewind_seq.load(Ordering::Acquire), 0);

        unsafe { CloseHandle(event) };
    }

    #[test]
    fn set_and_set_event_on_completion_race_never_loses_wakeup() {
        use std::sync::Barrier;
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

        const ITERS: u64 = 5_000;
        let f = Arc::new(TestFence::new(0));
        // SAFETY: creating a manual-reset Win32 event.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!event.is_null());

        let ready = Arc::new(Barrier::new(2));
        let done_step = Arc::new(Barrier::new(2));

        let f_sig = Arc::clone(&f);
        let r_sig = Arc::clone(&ready);
        let d_sig = Arc::clone(&done_step);
        let signaler = std::thread::spawn(move || {
            for target in 1..=ITERS {
                r_sig.wait();
                set(f_sig.ptr(), target);
                d_sig.wait();
            }
        });

        for target in 1..=ITERS {
            // SAFETY: valid event handle.
            unsafe { ResetEvent(event) };
            ready.wait();
            assert_eq!(set_event_on_completion(f.ptr(), target, event), S_OK);
            // SAFETY: valid event handle; must become signaled promptly with zero lost wakeups.
            let waited = unsafe { WaitForSingleObject(event, 5_000) };
            assert_eq!(waited, WAIT_OBJECT_0, "lost fence wakeup at target {target}");
            done_step.wait();
        }

        signaler.join().unwrap();
        // SAFETY: valid event handle.
        unsafe { CloseHandle(event) };
        assert!(fence(f.ptr()).waiters.lock().unwrap().is_empty());
        assert_eq!(fence(f.ptr()).rewind_seq.load(Ordering::Acquire), 0);
    }

    #[test]
    fn rewind_never_wakes_waiter_registered_after_rewind() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let f = TestFence::new(0);
        // SAFETY: manual-reset Win32 event.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!event.is_null());

        set(f.ptr(), 9);
        set(f.ptr(), 3);
        assert_eq!(set_event_on_completion(f.ptr(), 8, event), S_OK);
        // Must remain unsignaled after rewind to 3.
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_TIMEOUT);

        set(f.ptr(), 8);
        assert_eq!(unsafe { WaitForSingleObject(event, 1_000) }, WAIT_OBJECT_0);
        assert_eq!(fence(f.ptr()).rewind_seq.load(Ordering::Acquire) & 1, 0);
        unsafe { CloseHandle(event) };
    }

    #[test]
    fn concurrent_rewind_after_fast_path_load_never_signals_stale_event() {
        use std::sync::Barrier;
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let f = Arc::new(TestFence::new(9));
        // SAFETY: manual-reset Win32 event.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!event.is_null());
        let ev = SendEvent(event as usize);

        let fast_loaded = Arc::new(Barrier::new(2));
        let rewind_finished = Arc::new(Barrier::new(2));

        let f_w = Arc::clone(&f);
        let b_loaded = Arc::clone(&fast_loaded);
        let b_rewound = Arc::clone(&rewind_finished);
        let waiter = std::thread::spawn(move || {
            let _hook = test_hooks::on_after_fast_load(move || {
                // Fast path observed stale pre-rewind value `9 >= 8`; pause
                // while main thread rewinds to `3` and returns.
                b_loaded.wait();
                b_rewound.wait();
            });
            assert_eq!(set_event_on_completion(f_w.ptr(), 8, ev.as_ptr()), S_OK);
        });

        fast_loaded.wait();
        set(f.ptr(), 3);
        assert_eq!(value(f.ptr()), 3);
        rewind_finished.wait();
        waiter.join().unwrap();

        // Waiter must have re-checked after the rewind, left `event` unsignaled,
        // and registered `(8, event)` under `waiters`.
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_TIMEOUT);
        assert_eq!(fence(f.ptr()).waiters.lock().unwrap().len(), 1);

        set(f.ptr(), 8);
        assert_eq!(unsafe { WaitForSingleObject(event, 1_000) }, WAIT_OBJECT_0);
        assert!(fence(f.ptr()).waiters.lock().unwrap().is_empty());
        assert_eq!(fence(f.ptr()).rewind_seq.load(Ordering::Acquire) & 1, 0);
        unsafe { CloseHandle(event) };
    }

    #[test]
    fn concurrent_rewind_drains_in_flight_fast_path_signal_before_returning() {
        use std::sync::Barrier;
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

        let f = Arc::new(TestFence::new(9));
        // SAFETY: manual-reset Win32 event.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!event.is_null());
        let ev = SendEvent(event as usize);

        let before_signal = Arc::new(Barrier::new(2));
        let release_signal = Arc::new(Barrier::new(2));
        let drain_entered = Arc::new(Barrier::new(2));
        let rewind_done = Arc::new(AtomicBool::new(false));

        let f_fast = Arc::clone(&f);
        let b_sig = Arc::clone(&before_signal);
        let b_rel = Arc::clone(&release_signal);
        let fast_thread = std::thread::spawn(move || {
            let _hook = test_hooks::on_before_fast_set_event(move || {
                // Fast path pinned its `ThreadSlot` and re-validated `9 >= 8`;
                // pause right before calling `SetEvent`.
                b_sig.wait();
                b_rel.wait();
            });
            assert_eq!(set_event_on_completion(f_fast.ptr(), 8, ev.as_ptr()), S_OK);
        });

        before_signal.wait();

        let f_rew = Arc::clone(&f);
        let b_drain = Arc::clone(&drain_entered);
        let done_rew = Arc::clone(&rewind_done);
        let rewinder = std::thread::spawn(move || {
            let notified = AtomicBool::new(false);
            let _hook = test_hooks::on_drain_wait(move || {
                if !notified.swap(true, Ordering::AcqRel) {
                    b_drain.wait();
                }
            });
            set(f_rew.ptr(), 3);
            done_rew.store(true, Ordering::Release);
        });

        // Deterministically observe that `set(3)` is blocked draining the
        // in-flight fast-path signal and has neither lowered `value` nor returned.
        drain_entered.wait();
        assert!(!rewind_done.load(Ordering::Acquire));
        assert_eq!(value(f.ptr()), 9);

        // Release `fast_thread` to complete `SetEvent` and exit its slot.
        release_signal.wait();
        rewinder.join().unwrap();

        // Once `set(3)` returns, the pre-rewind `SetEvent` has already completed;
        // resetting `event` immediately after `set(3)` observes no late signal.
        assert_eq!(value(f.ptr()), 3);
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        unsafe { ResetEvent(event) };

        fast_thread.join().unwrap();
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_TIMEOUT);
        assert!(fence(f.ptr()).waiters.lock().unwrap().is_empty());
        assert_eq!(fence(f.ptr()).rewind_seq.load(Ordering::Acquire) & 1, 0);
        unsafe { CloseHandle(event) };
    }

    #[test]
    fn concurrent_rewind_after_fast_path_load_null_event_rechecks_under_lock() {
        use std::sync::Barrier;

        // Case 1: rewind 9 -> 3 while null-event caller waits for 8 => must not
        // return stale `S_OK`; must block until `set(8)` reaches target.
        {
            let f = Arc::new(TestFence::new(9));
            let loaded = Arc::new(Barrier::new(2));
            let rewound = Arc::new(Barrier::new(2));
            let done = Arc::new(AtomicBool::new(false));
            let (settling, blocked) = mpsc::channel();

            let (f_w, b_l, b_r, done_w) = (
                Arc::clone(&f),
                Arc::clone(&loaded),
                Arc::clone(&rewound),
                Arc::clone(&done),
            );
            let caller = std::thread::spawn(move || {
                let _hook = test_hooks::on_after_fast_load(move || {
                    b_l.wait();
                    b_r.wait();
                });
                let hr = fence(f_w.ptr()).wait_null_event_with(8, || settling.send(()).unwrap());
                done_w.store(true, Ordering::Release);
                hr
            });

            loaded.wait();
            set(f.ptr(), 3);
            rewound.wait();
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();

            // Intermediate value below 8 must keep the caller blocked.
            set(f.ptr(), 7);
            std::thread::sleep(Duration::from_millis(20));
            assert!(!done.load(Ordering::Acquire));

            set(f.ptr(), 8);
            assert!(wait_until_true(&done, Duration::from_secs(2)));
            assert_eq!(caller.join().unwrap(), S_OK);
            assert_eq!(fence(f.ptr()).rewind_seq.load(Ordering::Acquire) & 1, 0);
        }

        // Case 2: rewind 9 -> 3 while null-event caller waits for 2 => still
        // returns `S_OK` after locked re-check without calling `settle`.
        {
            let f = Arc::new(TestFence::new(9));
            let loaded = Arc::new(Barrier::new(2));
            let rewound = Arc::new(Barrier::new(2));
            let settle_calls = Arc::new(AtomicUsize::new(0));

            let (f_w, b_l, b_r, sc) = (
                Arc::clone(&f),
                Arc::clone(&loaded),
                Arc::clone(&rewound),
                Arc::clone(&settle_calls),
            );
            let caller = std::thread::spawn(move || {
                let _hook = test_hooks::on_after_fast_load(move || {
                    b_l.wait();
                    b_r.wait();
                });
                fence(f_w.ptr()).wait_null_event_with(2, || {
                    sc.fetch_add(1, Ordering::Relaxed);
                })
            });

            loaded.wait();
            set(f.ptr(), 3);
            rewound.wait();
            assert_eq!(caller.join().unwrap(), S_OK);
            assert_eq!(settle_calls.load(Ordering::Relaxed), 0);
            assert_eq!(fence(f.ptr()).rewind_seq.load(Ordering::Acquire) & 1, 0);
        }
    }

    #[test]
    fn concurrent_rewind_drains_in_flight_unlocked_set_wakeup() {
        use std::sync::Barrier;
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

        let f = Arc::new(TestFence::new(0));
        // SAFETY: manual-reset Win32 event.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!event.is_null());

        assert_eq!(set_event_on_completion(f.ptr(), 8, event), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_TIMEOUT);

        let before_signal = Arc::new(Barrier::new(2));
        let release_signal = Arc::new(Barrier::new(2));
        let drain_entered = Arc::new(Barrier::new(2));
        let rewind_done = Arc::new(AtomicBool::new(false));

        let f_sig = Arc::clone(&f);
        let b_sig = Arc::clone(&before_signal);
        let b_rel = Arc::clone(&release_signal);
        let signaler = std::thread::spawn(move || {
            let _hook = test_hooks::on_before_unlocked_set_signal(move || {
                b_sig.wait();
                b_rel.wait();
            });
            set(f_sig.ptr(), 9);
        });

        before_signal.wait();

        let f_rew = Arc::clone(&f);
        let b_drain = Arc::clone(&drain_entered);
        let done_rew = Arc::clone(&rewind_done);
        let rewinder = std::thread::spawn(move || {
            let notified = AtomicBool::new(false);
            let _hook = test_hooks::on_drain_wait(move || {
                if !notified.swap(true, Ordering::AcqRel) {
                    b_drain.wait();
                }
            });
            set(f_rew.ptr(), 3);
            done_rew.store(true, Ordering::Release);
        });

        drain_entered.wait();
        assert!(!rewind_done.load(Ordering::Acquire));
        assert_eq!(value(f.ptr()), 9);

        release_signal.wait();
        rewinder.join().unwrap();

        assert_eq!(value(f.ptr()), 3);
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        unsafe { ResetEvent(event) };

        signaler.join().unwrap();
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_TIMEOUT);
        assert_eq!(fence(f.ptr()).rewind_seq.load(Ordering::Acquire) & 1, 0);
        unsafe { CloseHandle(event) };
    }

    #[test]
    fn a_fence_made_without_the_switch_is_the_emulation() {
        let f = TestFence::new(3);
        assert!(!is_native(f.ptr()));
        assert_eq!(completed(f.ptr()), 3);
        // No real fence, no word to find, nothing to land into.
        assert!(!word_wait(gpu_address(f.ptr()) as usize, |_| panic!("a word of an emulated fence")));
        assert!(!landed_write(gpu_address(f.ptr()) as usize, crate::queue::Written::Value(9), 8));
        set(f.ptr(), 4);
        assert_eq!(completed(f.ptr()), 4);
    }

    fn wait_until(what: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !what() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    /// 12-20, N2: a real fence on two real queues. One queue waits for the
    /// title fence and the other signals it; the word the title reads
    /// follows the real fence only as far as it is told (never early), the
    /// publisher moves it when the card completes a later signal, and a
    /// list's write into the word, a wait for the word and a CPU signal
    /// all land on the real fence.
    #[test]
    #[ignore = "requires a D3D12 device"]
    fn a_title_fence_on_real_queues_is_waited_for_and_signalled_and_its_word_follows() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        // SAFETY: a device made here, its queues and fences used from this thread and the publisher.
        unsafe {
            let mut device = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("D3D12 device");
            let device: ID3D12Device = device.expect("D3D12 device");
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
            let waiting: ID3D12CommandQueue = device.CreateCommandQueue(&desc).expect("queue");
            let signalling: ID3D12CommandQueue = device.CreateCommandQueue(&desc).expect("queue");
            let real: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let behind: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");

            let mut out: This = std::ptr::null();
            assert_eq!(build(0, 0, Some(real), &FENCE_IIDS[0], &mut out), S_OK);
            let f = TestFence(out);
            assert!(is_native(f.ptr()));

            // (12-20) No card wait for a signal not yet put out: it would be
            // a loop waiting to happen on a shared host queue.
            assert!(!native_wait_on(f.ptr(), &waiting, 2), "a wait for a signal not yet out went to the card");

            // Another queue's signal is put out, but that queue is itself held
            // (behind `gate`), so the card has not run it yet.
            let gate: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            signalling.Wait(&gate, 1).expect("wait");
            assert!(native_signal_on(f.ptr(), &signalling, 2));

            // The title's queue waits for the fence at 2, then signals `behind`.
            assert!(native_wait_on(f.ptr(), &waiting, 2));
            waiting.Signal(&behind, 1).expect("signal");
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(behind.GetCompletedValue(), 0, "the wait did not hold the queue");

            // The signalling queue goes on: the card goes on, the title is not told yet.
            gate.Signal(1).expect("signal");
            assert!(wait_until(|| behind.GetCompletedValue() == 1), "the signal did not release the wait");
            assert!(wait_until(|| fence(f.ptr()).native.as_ref().unwrap().real.GetCompletedValue() == 2));
            assert_eq!(completed(f.ptr()), 0, "the title was told before what it stands for landed");
            assert_eq!(value(f.ptr()), 0);

            // Landed: the title is told, by the call and in memory.
            set(f.ptr(), 2);
            assert_eq!(completed(f.ptr()), 2);
            assert_eq!(value(f.ptr()), 2);
            assert_eq!(set_event_on_completion(f.ptr(), 2, std::ptr::null_mut()), S_OK);

            // Told ahead of the card: the word waits for it, and the publisher moves it.
            assert!(native_signal_on(f.ptr(), &signalling, 5));
            set(f.ptr(), 5);
            assert!(wait_until(|| value(f.ptr()) == 5), "the publisher did not move the word");

            // An event asked for is set from the word.
            use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
            use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
            let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
            assert_eq!(set_event_on_completion(f.ptr(), 6, event), S_OK);
            assert_eq!(signal(f.ptr(), 6), S_OK);
            assert_eq!(WaitForSingleObject(event, 5_000), WAIT_OBJECT_0);
            CloseHandle(event);
            assert_eq!(completed(f.ptr()), 6);

            // A list's write of a value into the word signals the fence; a wait for the word is a queue wait.
            let word = gpu_address(f.ptr()) as usize;
            assert!(landed_write(word, crate::queue::Written::Value(9), 8));
            assert_eq!(completed(f.ptr()), 9);
            assert!(!landed_write(word, crate::queue::Written::Value(10), 4), "a narrow write is a plain store");
            assert!(!landed_write(word + 8, crate::queue::Written::Value(10), 8), "not a word of a fence");
            let mut waited = 0;
            assert!(word_wait(word, |this| {
                waited += 1;
                native_wait_on(this, &waiting, 9)
            }));
            assert_eq!(waited, 1);
            assert!(!word_wait(word + 8, |_| panic!("not a word of a fence")));
            // The publisher lets go of its reference once the card has completed what it watched.
            drop(f);
            assert!(wait_until(|| !native_words().contains_key(&word)), "a freed fence's word stayed on the list");
        }
    }
}
