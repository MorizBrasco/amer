//! The in-stream seam (M-A stage (c), `docs/PC_INSTREAM.md`): with `LARP_PC_INSTREAM=1` (needs
//! `LARP_PC_QUEUES=1` and `LARP_PC_SUBMIT=1`) a pass of the PC renderer runs **at the position of the
//! engine's dispatch in the title's submission order**, on the same host queue, with no fence and no CPU
//! wait: the title thread, at `ExecuteCommandLists`, asks [`InStream::find`] which of the submitted lists
//! hold a recorded PC pass; `queue::submit_in_stream` gives the submission to the PC worker in pieces (the
//! lists before the cut, a [`Kind::Pass`](crate::submit_port::Kind::Pass) job, the lists from the cut); the
//! worker runs the pass job where it stands, and [`InStream::run`] records and executes the PC list through
//! [`Slot`] (the host queue, behind everything sent so far).
//!
//! The cut is at a title **list** boundary: the list that holds the dispatch starts after the PC list. The
//! lists are the emulation's (`list/thin.rs` is not touched); a dispatch in the middle of a list cannot be
//! cut out of it without changing how the list is translated.
//!
//! What stays with the emulation: everything about the lists (preparation, the held lane, the flights). A
//! PC list is no flight: it is run under the submission lock like the layer's other own lists
//! (`Host::run_own`), and the next signal of the emulation on that queue goes behind it, so a queue that
//! waits for that signal sees its writes.

use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::object::This;

/// One cut: where in the submission's lists the PC pass goes, and which pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    /// The pass goes in front of the list at this index of the submission (the list that holds its dispatch).
    /// [`find`] hands it on as the number of lists in front of the pass (the count of the lists: behind the last one).
    pub index: usize,
    /// It goes behind that list instead: the title's list was ended at the dispatch.
    pub behind: bool,
    /// The PC's number of the pass (what [`InStream::run`] is given).
    pub ticket: u64,
    /// The pass wants a second job behind the submission's last list ([`InStream::end`]), as the check does.
    pub end: bool,
}

/// Where a pass ran, for the PC's counters and its log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    /// How many lists of the submission are in front of it, and the lists of the submission.
    pub index: usize,
    pub lists: usize,
    /// The host queue (`0` graphics, `1` compute).
    pub host_queue: usize,
    /// The title queue held parts of submissions in front of the pass (they waited for a fence or a memory
    /// value): the pass was held behind them and ran when they had gone to the host queue.
    pub behind_held: bool,
}

/// A host queue the pass job may put a list on, under the submission lock. The job never waits; the queue may ([`Slot::wait`]).
pub struct Slot<'a> {
    queue: &'a ID3D12CommandQueue,
    host_queue: usize,
    waited: std::time::Duration,
    behind_held: bool,
}

impl<'a> Slot<'a> {
    /// A slot for host queue `host_queue` (the layer makes them; the PC's tests make one on a queue of their own).
    pub fn new(queue: &'a ID3D12CommandQueue, host_queue: usize) -> Self {
        Self { queue, host_queue, waited: std::time::Duration::ZERO, behind_held: false }
    }
    /// Whether the job was held behind parts of the title queue and runs now that they are on the host queue.
    pub fn behind_held(&self) -> bool {
        self.behind_held
    }
    pub(crate) fn held(&self, behind_held: bool) -> Slot<'a> {
        Slot { queue: self.queue, host_queue: self.host_queue, waited: self.waited, behind_held }
    }
    /// The time the worker waited for the submission lock before it had this slot (for the PC's timing counters).
    pub fn lock_wait(&self) -> std::time::Duration {
        self.waited
    }
    pub(crate) fn waited(mut self, waited: std::time::Duration) -> Self {
        self.waited = waited;
        self
    }
    /// The host queue's index.
    pub fn host_queue(&self) -> usize {
        self.host_queue
    }
    /// Executes a closed list behind everything sent to the queue so far.
    pub fn execute(&self, list: &ID3D12CommandList) {
        // SAFETY: a closed list of this queue's type, kept alive by the caller until it has run.
        unsafe { crate::residency::execute(self.queue, &[Some(list.clone())]) }
    }
    /// What is executed behind this waits on the card for a fence of the caller's own. The signal for the value is on some queue already.
    pub fn wait(&self, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        // SAFETY: a fence of the same device.
        unsafe { crate::queue_port::wait(self.queue, fence, value) }
    }
    /// Signals a fence of the caller's own (not one of the host's) behind what was executed.
    pub fn signal(&self, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        // SAFETY: a fence of the same device.
        unsafe { crate::queue_port::signal(self.queue, fence, value) }
    }
}

/// The PC renderer's side of the seam.
pub trait InStream: Send + Sync {
    /// Whether any pass is recorded and waits for its list (one atomic load; asked on every submission).
    fn waiting(&self) -> bool;
    /// On the title's thread, at `ExecuteCommandLists` (the engine's moment: what the CPU wrote for the
    /// lists is final): which of the submitted lists hold a recorded pass. `lists` are the title's list
    /// pointers as submitted, `mapped` the lists of ours they became (equal unless lists are written
    /// down); a pass's list may be either. `host_queue` and `list_type` say where the pass will run.
    /// Returns the cuts as indexes into `lists`, with the CPU-written inputs of each pass copied (a pass
    /// that cannot be staged is not returned: it is lost, counted by the PC).
    fn find(&self, lists: &[usize], mapped: &[usize], host_queue: usize, list_type: D3D12_COMMAND_LIST_TYPE) -> Vec<Cut>;
    /// On the PC submit worker, at the cut: record and execute the pass's list through `at`.
    fn run(&self, ticket: u64, at: &Slot<'_>, position: &Position);
    /// On the worker, behind the submission's last list, for a cut with `end` set.
    fn end(&self, ticket: u64, at: &Slot<'_>);
    /// The pass will not run (the submission could not be given in pieces, no device).
    fn dropped(&self, ticket: u64, why: &'static str);
}

static PORT: OnceLock<Arc<dyn InStream>> = OnceLock::new();

/// Time the thread that gives the submission spent cutting it into pieces and giving them to the worker
/// (queue::submit_in_stream): count, microseconds in all, the longest. For the PC's timing line.
static SPLIT: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

pub(crate) fn note_split(took: std::time::Duration) {
    use std::sync::atomic::Ordering::Relaxed;
    let us = took.as_micros() as u64;
    SPLIT[0].fetch_add(1, Relaxed);
    SPLIT[1].fetch_add(us, Relaxed);
    SPLIT[2].fetch_max(us, Relaxed);
}

/// (cuts given, microseconds in all, the longest) since the start.
pub fn split_stats() -> (u64, u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (SPLIT[0].load(Relaxed), SPLIT[1].load(Relaxed), SPLIT[2].load(Relaxed))
}

/// `LARP_PC_INSTREAM=1`.
pub fn switch_on() -> bool {
    std::env::var("LARP_PC_INSTREAM").is_ok_and(|v| v.trim() == "1")
}

/// Registers the PC's side (`hustler-pc`, with the queues and the submit worker). `false` if one is registered.
pub fn set_port(port: Arc<dyn InStream>) -> bool {
    PORT.set(port).is_ok()
}

/// [`InStream::find`] for a submission to the title queue of `kind`. Empty unless a pass waits and the PC
/// submit worker takes the title's submissions (the pieces are given to it).
pub(crate) fn find(raw: &[This], lists: &[This], kind: u32) -> Vec<Cut> {
    let Some(port) = PORT.get() else { return Vec::new() };
    if !port.waiting() || crate::submit_port::active().is_none() {
        return Vec::new();
    }
    let Some(host) = crate::host::host() else { return Vec::new() };
    let to = crate::queues::for_kind(kind);
    let r: Vec<usize> = raw.iter().map(|&l| l as usize).collect();
    let m: Vec<usize> = raw.iter().map(|&l| crate::list::submitted_as(l) as usize).collect();
    let mut cuts = port.find(&r, &m, to, host.queue_list_type(to));
    for c in &mut cuts {
        // The index in the lists the submission goes on with (they are `mapped`, in the same order unless
        // a list was dropped or merged).
        let wanted = m.get(c.index).copied();
        c.index = wanted
            .and_then(|w| lists.iter().position(|&l| l as usize == w))
            .unwrap_or_else(|| c.index.min(lists.len().saturating_sub(1)));
    }
    place(&mut cuts);
    cuts
}

/// Turns the lists the cuts name into the number of lists in front of each pass, and puts the cuts in the order they run: what
/// stands behind a list before what stands in front of the next one, otherwise as they were recorded.
fn place(cuts: &mut [Cut]) {
    for c in cuts.iter_mut() {
        c.index += usize::from(c.behind);
    }
    cuts.sort_by_key(|c| (c.index, !c.behind));
}

/// The cuts will not run ([`InStream::dropped`]).
pub(crate) fn dropped(cuts: &[Cut], why: &'static str) {
    if let Some(port) = PORT.get() {
        for c in cuts {
            port.dropped(c.ticket, why);
        }
    }
}

/// The pass job on the PC worker (`queue::submit_in_stream`): `this` is the title queue, `to` its host queue,
/// `index` and `lists` the cut's place in the submission. It runs in the title queue's order
/// (`queue::pass_in_order`): behind the parts the queue holds, if it holds any.
pub(crate) fn run(this: This, ticket: u64, to: usize, index: usize, lists: usize) {
    in_order(this, ticket, to, move |port, slot| {
        port.run(ticket, slot, &Position { index, lists, host_queue: to, behind_held: slot.behind_held() });
    });
}

/// The end job on the PC worker, in the title queue's order too: behind the submission's last list, held or not.
pub(crate) fn end(this: This, ticket: u64, to: usize) {
    in_order(this, ticket, to, move |port, slot| port.end(ticket, slot));
}

fn in_order(this: This, ticket: u64, to: usize, work: impl FnOnce(&Arc<dyn InStream>, &Slot<'_>) + Send + 'static) {
    crate::queue::pass_in_order(this, move |behind_held| {
        let Some(port) = PORT.get() else { return };
        let Some(host) = crate::host::host() else {
            port.dropped(ticket, "no host device");
            return;
        };
        host.run_in_stream(to, |slot| work(port, &slot.held(behind_held)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_behind_a_list_comes_before_one_in_front_of_the_next_and_may_be_the_last_thing() {
        let cut = |index, ticket, behind| Cut { index, behind, ticket, end: false };
        // Three lists: in front of 1, behind 0, behind 2, two behind 1 in their order, in front of 0.
        let mut cuts = [cut(1, 1, false), cut(0, 2, true), cut(2, 3, true), cut(1, 4, true), cut(1, 5, true), cut(0, 6, false)];
        place(&mut cuts);
        assert_eq!(cuts.map(|c| (c.index, c.ticket)), [(0, 6), (1, 2), (1, 1), (2, 4), (2, 5), (3, 3)]);
    }
}
