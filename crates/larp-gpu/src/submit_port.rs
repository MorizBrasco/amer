//! The submit port (M-A stage (b) part 2, `docs/PC_QUEUES.md`): with
//! `LARP_PC_SUBMIT=1` (needs `LARP_PC_QUEUES=1`, late submission), the title
//! submissions and the queue `Signal` / `Wait` / present calls that
//! `crate::submitahead` queues are handed to a worker the PC renderer owns
//! ([`SubmitPort`]) instead of the emulation's `larp-submit-ahead` thread.
//!
//! What crosses is a [`Job`]: an opaque, ready-to-run unit (a detached title
//! submission `crate::queue::Ahead`, or one queue call) with its kind, its
//! list count and the instant it was taken. The port must run jobs one at a
//! time, in the order it was given them (the order is the order of the
//! title's calls across all queues), and must call [`enter_worker`] on its
//! thread once. It must never block the thread that calls [`SubmitPort::submit`]
//! (a title thread, or the engine's submit thread, holding the line's lock).
//!
//! What stays with the emulation: the preparation (`Host::submit` and what it
//! does), the drain points (present, final queue release, a fence wait with no
//! event, a null-queue execute), the synchronous path (`Host::execute`, never
//! queued), and the fence and label publishing (the relay lands flights and
//! only then moves a title word).

use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// What a [`Job`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A detached title submission (`ExecuteCommandLists`), with its lists.
    Lists,
    /// A queue `Signal`.
    Signal,
    /// A queue `Wait`.
    Wait,
    /// A present queued behind the frame's submissions (`LARP_PRESENT_AHEAD`).
    Present,
    /// A PC pass placed in the stream (`crate::instream`, `LARP_PC_INSTREAM=1`): a closed PC list run
    /// on the host queue at its position between the title's lists.
    Pass,
}

/// One unit of work for the submit worker.
pub struct Job {
    kind: Kind,
    lists: usize,
    taken: Instant,
    run: Box<dyn FnOnce() + Send>,
}

impl Job {
    /// A job; `lists` is the number of title lists in a [`Kind::Lists`] job (0 otherwise).
    pub fn new(kind: Kind, lists: usize, taken: Instant, run: Box<dyn FnOnce() + Send>) -> Self {
        Self { kind, lists, taken, run }
    }
    pub fn kind(&self) -> Kind {
        self.kind
    }
    pub fn lists(&self) -> usize {
        self.lists
    }
    /// How long ago the job was taken from the title.
    pub fn age(&self) -> std::time::Duration {
        self.taken.elapsed()
    }
    /// Runs it, on the worker thread, and completes it for the drain points.
    pub fn run(self) {
        (self.run)();
    }
}

/// The PC renderer's submit worker.
pub trait SubmitPort: Send + Sync {
    /// Takes a job; runs jobs one at a time in this order. Never blocks.
    fn submit(&self, job: Job);
    /// For the log.
    fn name(&self) -> &'static str;
}

static PORT: OnceLock<Arc<dyn SubmitPort>> = OnceLock::new();

/// `LARP_PC_SUBMIT=1`.
pub fn switch_on() -> bool {
    std::env::var("LARP_PC_SUBMIT").is_ok_and(|v| v.trim() == "1")
}

/// Registers the worker (`hustler-pc`, before the first submission). `false` if one is registered.
pub fn set_port(port: Arc<dyn SubmitPort>) -> bool {
    PORT.set(port).is_ok()
}

/// The worker in use: registered, the switch on, the PC owns the host queues
/// (`LARP_PC_QUEUES=1` took effect) and late submission is on (as submit ahead).
pub(crate) fn active() -> Option<&'static Arc<dyn SubmitPort>> {
    static OK: OnceLock<bool> = OnceLock::new();
    let port = PORT.get()?;
    if !switch_on() || !crate::queue_port::installed() {
        return None;
    }
    let ok = *OK.get_or_init(|| {
        if !crate::host::late() {
            tracing::warn!("pc submit (LARP_PC_SUBMIT): requires late submission, and LARP_GPU_TIMING is set; off");
            return false;
        }
        tracing::info!(port = port.name(), "pc submit (LARP_PC_SUBMIT=1): title submissions run in order on the PC renderer's submit worker");
        true
    });
    ok.then_some(port)
}

/// The worker calls this once on its thread: marks it as the submit worker
/// (a drain on it is a no-op, as on `larp-submit-ahead`) and gives it the
/// layer's frame-thread setup.
pub fn enter_worker() {
    crate::submitahead::mark_worker();
    crate::host::frame_thread();
}
