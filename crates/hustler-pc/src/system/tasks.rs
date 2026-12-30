//! Work the game has done behind its back and hears of later ("Tasks" in docs/PC_SYSTEM.md): its queues of callbacks, and the blocks in which
//! it waits for an answer. The threads are those of Windows' own pool.
use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering::Acquire, Ordering::Release};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use windows::Win32::Foundation::{E_ABORT, E_ILLEGAL_METHOD_CALL, E_INVALIDARG, S_OK};
use windows::Win32::System::Threading::{
    INFINITE, PTP_CALLBACK_INSTANCE, TrySubmitThreadpoolCallback, WaitOnAddress, WakeByAddressAll,
};
use windows::core::HRESULT;

const E_PENDING: HRESULT = HRESULT(0x8000_000A_u32 as i32);

pub(super) fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|e| e.into_inner())
}

/// How the callbacks of a queue's port are run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// By whoever asks for the next one.
    Asked,
    /// On the pool.
    Pool,
    /// On the pool, one after another.
    InOrder,
    /// At once, by whoever hands it in.
    AtOnce,
}

impl Mode {
    fn of(number: u32) -> Option<Mode> {
        [Mode::Asked, Mode::Pool, Mode::InOrder, Mode::AtOnce].get(number as usize).copied()
    }
}

/// A queue's port for the work itself, and the one for telling that it is done.
const WORK: usize = 0;
const DONE: usize = 1;

/// A callback with all it needs. It is told whether its queue had ended by then.
type Job = Box<dyn FnOnce(bool) + Send>;

struct Port {
    mode: Mode,
    waiting: Mutex<Waiting>,
    came: Condvar,
}

#[derive(Default)]
struct Waiting {
    jobs: VecDeque<Job>,
    /// Somebody runs them one after another ([`Mode::InOrder`]).
    at_work: bool,
}

pub struct Queue {
    ports: [Port; 2],
    life: Mutex<Life>,
    fewer: Condvar,
}

#[derive(Default)]
struct Life {
    ended: bool,
    /// Callbacks handed in that have not returned yet.
    open: usize,
}

thread_local! {
    /// The queues whose callbacks this thread is in, the innermost last.
    static INSIDE: RefCell<Vec<*const Queue>> = const { RefCell::new(Vec::new()) };
}

impl Queue {
    fn new(modes: [Mode; 2]) -> Arc<Queue> {
        let ports = modes.map(|mode| Port { mode, waiting: Mutex::default(), came: Condvar::new() });
        Arc::new(Queue { ports, life: Mutex::default(), fewer: Condvar::new() })
    }

    fn ended(&self) -> bool {
        lock(&self.life).ended
    }

    /// Every callback handed in is run, also by a queue that has ended: a block is only freed by the one that belongs to it.
    fn hand_in(self: &Arc<Self>, to: usize, job: Job) {
        let ended = {
            let mut life = lock(&self.life);
            life.open += 1;
            life.ended
        };
        let queue = self.clone();
        let port = &self.ports[to];
        match port.mode {
            Mode::Pool => on_the_pool(Box::new(move || queue.run(job))),
            Mode::AtOnce => self.run(job),
            // Nobody has to ask an ended queue any more.
            Mode::Asked if ended => self.run(job),
            Mode::Asked => {
                lock(&port.waiting).jobs.push_back(job);
                port.came.notify_one();
            }
            Mode::InOrder => {
                let mut waiting = lock(&port.waiting);
                waiting.jobs.push_back(job);
                if !std::mem::replace(&mut waiting.at_work, true) {
                    drop(waiting);
                    on_the_pool(Box::new(move || {
                        while let Some(job) = queue.next_in_order(to) {
                            queue.run(job);
                        }
                    }));
                }
            }
        }
    }

    fn next_in_order(&self, port: usize) -> Option<Job> {
        let mut waiting = lock(&self.ports[port].waiting);
        let job = waiting.jobs.pop_front();
        waiting.at_work = job.is_some();
        job
    }

    fn run(&self, job: Job) {
        INSIDE.with_borrow_mut(|inside| inside.push(self));
        job(self.ended());
        INSIDE.with_borrow_mut(|inside| inside.pop());
        lock(&self.life).open -= 1;
        self.fewer.notify_all();
    }
}

pub(super) fn on_the_pool(work: Box<dyn FnOnce() + Send>) {
    extern "system" fn begin(_: PTP_CALLBACK_INSTANCE, work: *mut c_void) {
        // SAFETY: the box given away below; Windows calls this once for it.
        let work = unsafe { Box::from_raw(work.cast::<Box<dyn FnOnce() + Send>>()) };
        work();
    }
    let work = Box::into_raw(Box::new(work));
    // SAFETY: a function of ours and what it takes over.
    if unsafe { TrySubmitThreadpoolCallback(Some(begin), Some(work.cast()), None) }.is_err() {
        // SAFETY: Windows has not taken it.
        let work = unsafe { Box::from_raw(work) };
        work();
    }
}

/// The queue the game means by none.
static PROCESS: LazyLock<Arc<Queue>> = LazyLock::new(|| Queue::new([Mode::Pool, Mode::Pool]));

fn named(queue: *const Queue) -> Arc<Queue> {
    if queue.is_null() {
        return PROCESS.clone();
    }
    // SAFETY: a handle of `create_queue`'s that has not been closed.
    unsafe {
        Arc::increment_strong_count(queue);
        Arc::from_raw(queue)
    }
}

pub(super) extern "system" fn create_queue(work: u32, done: u32, out: *mut *const Queue) -> HRESULT {
    let (Some(work), Some(done), false) = (Mode::of(work), Mode::of(done), out.is_null()) else { return E_INVALIDARG };
    // SAFETY: the caller's place for a handle.
    unsafe { out.write(Arc::into_raw(Queue::new([work, done]))) };
    S_OK
}

pub(super) extern "system" fn close_queue(queue: *const Queue) {
    if !queue.is_null() {
        // SAFETY: the handle's own count, given back once.
        drop(unsafe { Arc::from_raw(queue) });
    }
}

/// Runs the next callback of a port that is asked, waiting for one up to `timeout` milliseconds; says whether there was one.
pub(super) extern "system" fn next_of_queue(queue: *const Queue, port: u32, timeout: u32) -> bool {
    let queue = named(queue);
    let Some(port) = queue.ports.get(port as usize).filter(|port| port.mode == Mode::Asked) else { return false };
    let none = |waiting: &mut Waiting| waiting.jobs.is_empty() && !queue.ended();
    let waiting = lock(&port.waiting);
    let mut waiting = match timeout {
        0 => waiting,
        INFINITE => port.came.wait_while(waiting, none).unwrap_or_else(|e| e.into_inner()),
        _ => port.came.wait_timeout_while(waiting, Duration::from_millis(timeout.into()), none).unwrap_or_else(|e| e.into_inner()).0,
    };
    let Some(job) = waiting.jobs.pop_front() else { return false };
    drop(waiting);
    queue.run(job);
    true
}

/// The queue takes no more work: what waits in it hears that it was called off. With `wait` all its callbacks have returned when this does;
/// without, those of a port that is asked still have to be asked for.
pub(super) extern "system" fn end_queue(
    queue: *const Queue,
    wait: bool,
    context: *mut c_void,
    then: Option<extern "system" fn(*mut c_void)>,
) -> HRESULT {
    let queue = named(queue);
    lock(&queue.life).ended = true;
    for port in &queue.ports[..if wait { 2 } else { 1 }] {
        while port.mode == Mode::Asked {
            let Some(job) = lock(&port.waiting).jobs.pop_front() else { break };
            queue.run(job);
        }
        port.came.notify_all();
    }
    if wait {
        // (Those this thread is in cannot return before it does.)
        let mine = INSIDE.with_borrow(|inside| inside.iter().filter(|&&at| std::ptr::eq(at, &*queue)).count());
        let _quiet = queue.fewer.wait_while(lock(&queue.life), |life| life.open > mine).unwrap_or_else(|e| e.into_inner());
    }
    if let Some(then) = then {
        then(context);
    }
    S_OK
}

/// What the game hands in with work it does not wait for: 0x38 bytes of its own. It frees them in `done`, or as soon as the answer is no longer
/// "pending", so nothing here touches them after either.
#[repr(C)]
pub struct Block {
    queue: *const Queue,
    context: *mut c_void,
    done: Option<extern "system" fn(*mut Block)>,
    answer: AtomicI32,
    size: AtomicUsize,
    rest: [usize; 2],
}
const _: () = assert!(size_of::<Block>() == 0x38);

/// What came out, for whoever asks for it, and its size as the game is told.
pub(super) struct Outcome {
    kept: Option<Box<dyn Any + Send>>,
    size: usize,
}

impl Outcome {
    pub fn nothing() -> Outcome {
        Outcome { kept: None, size: 0 }
    }

    pub fn of<T: Send + 'static>(value: T) -> Outcome {
        Outcome::sized(value, size_of::<T>())
    }

    pub fn sized<T: Send + 'static>(value: T, size: usize) -> Outcome {
        Outcome { kept: Some(Box::new(value)), size }
    }
}

/// Work under way for a block, with what is needed of the block once it is gone.
pub(super) struct Call {
    block: usize,
    queue: Arc<Queue>,
    done: Option<extern "system" fn(*mut Block)>,
    state: Mutex<State>,
}

enum State {
    /// It can still be called off.
    Waiting,
    AtWork,
    Over(Option<Box<dyn Any + Send>>),
}

/// The calls by their blocks: those under way, and those whose outcome nobody has asked for yet.
static CALLS: LazyLock<Mutex<HashMap<usize, Arc<Call>>>> = LazyLock::new(Mutex::default);

/// The block says "pending" from here on.
pub(super) fn begin(block: *mut Block) -> Result<Arc<Call>, HRESULT> {
    // SAFETY: the caller's block, which it keeps until it has an answer.
    let Some(given) = (unsafe { block.as_ref() }) else { return Err(E_INVALIDARG) };
    let call = Arc::new(Call {
        block: block as usize,
        queue: named(given.queue),
        done: given.done,
        state: Mutex::new(State::Waiting),
    });
    let mut calls = lock(&CALLS);
    // (An outcome nobody asked for may still stand under the address of a block that was freed since.)
    if calls.get(&call.block).is_some_and(|before| !matches!(*lock(&before.state), State::Over(_))) {
        return Err(E_ILLEGAL_METHOD_CALL);
    }
    given.size.store(0, Release);
    given.answer.store(E_PENDING.0, Release);
    calls.insert(call.block, call.clone());
    Ok(call)
}

impl Call {
    /// For whoever does the work, before it: no when it was called off meanwhile.
    pub fn take(&self) -> bool {
        let mut state = lock(&self.state);
        let ours = matches!(*state, State::Waiting);
        if ours {
            *state = State::AtWork;
        }
        ours
    }

    /// The answer, once, by whoever took the work.
    pub fn finish(&self, outcome: Result<Outcome, HRESULT>) {
        let (answer, Outcome { kept, size }) = match outcome {
            Ok(outcome) => (S_OK, outcome),
            Err(answer) => (answer, Outcome::nothing()),
        };
        {
            let mut calls = lock(&CALLS);
            if kept.is_none() {
                calls.remove(&self.block);
            }
            *lock(&self.state) = State::Over(kept);
        }
        let block = self.block as *mut Block;
        // SAFETY: the block is the game's until it reads the answer, which is written last; Windows only compares the address it is woken by.
        unsafe {
            (*block).size.store(size, Release);
            let answer_at = &raw const (*block).answer;
            (*answer_at).store(answer.0, Release);
            WakeByAddressAll(answer_at.cast());
        }
        if let Some(done) = self.done {
            let block = self.block;
            self.queue.hand_in(DONE, Box::new(move |_| done(block as *mut Block)));
        }
    }
}

/// An answer that is there at once: the block has it when this returns, and its callback is on its way.
pub(super) fn answered(block: *mut Block, outcome: Result<Outcome, HRESULT>) -> HRESULT {
    match begin(block) {
        Ok(call) => {
            call.take();
            call.finish(outcome);
            S_OK
        }
        Err(e) => e,
    }
}

/// What came out for a block, for the one who asks first.
pub(super) fn outcome<T: 'static>(block: *mut Block) -> Result<T, HRESULT> {
    let answer = status(block, false);
    if answer.is_err() {
        return Err(answer);
    }
    let call = lock(&CALLS).remove(&(block as usize)).ok_or(E_ILLEGAL_METHOD_CALL)?;
    let State::Over(kept) = std::mem::replace(&mut *lock(&call.state), State::Over(None)) else { return Err(E_ILLEGAL_METHOD_CALL) };
    kept.and_then(|kept| kept.downcast().ok()).map(|kept| *kept).ok_or(E_INVALIDARG)
}

/// The answer in a block, or "pending"; with `wait` not before there is one.
pub(super) extern "system" fn status(block: *mut Block, wait: bool) -> HRESULT {
    // SAFETY: the caller's block, which it keeps while it asks.
    let Some(block) = (unsafe { block.as_ref() }) else { return E_INVALIDARG };
    let pending = E_PENDING.0;
    loop {
        let answer = HRESULT(block.answer.load(Acquire));
        if answer != E_PENDING || !wait {
            return answer;
        }
        // SAFETY: a word of the block's and one to compare it with. (An error means "look again" as well.)
        let _ = unsafe { WaitOnAddress((&raw const block.answer).cast(), (&raw const pending).cast(), 4, Some(INFINITE)) };
    }
}

pub(super) extern "system" fn size(block: *mut Block, out: *mut usize) -> HRESULT {
    let answer = status(block, false);
    if out.is_null() {
        return E_INVALIDARG;
    }
    if answer.is_ok() {
        // SAFETY: a block with an answer, and the caller's place.
        unsafe { out.write((*block).size.load(Acquire)) };
    }
    answer
}

/// Work that has not begun is called off at once. What is at work ends in its own time, and its answer stands.
pub(super) extern "system" fn cancel(block: *mut Block) {
    let call = lock(&CALLS).get(&(block as usize)).cloned();
    if let Some(call) = call.filter(|call| call.take()) {
        call.finish(Err(E_ABORT));
    }
}

/// Has the game's own function run where the block's queue runs its work; its answer is the block's.
pub(super) extern "system" fn run(block: *mut Block, work: Option<extern "system" fn(*mut Block) -> HRESULT>) -> HRESULT {
    let Some(work) = work else { return E_INVALIDARG };
    let call = match begin(block) {
        Ok(call) => call,
        Err(e) => return e,
    };
    let queue = call.queue.clone();
    queue.hand_in(
        WORK,
        Box::new(move |ended| {
            if call.take() {
                let answer = if ended { E_ABORT } else { work(call.block as *mut Block) };
                // ("Pending" would never change again.)
                call.finish(if answer.is_ok() { Ok(Outcome::nothing()) } else { Err(if answer == E_PENDING { E_ABORT } else { answer }) });
            }
        }),
    );
    S_OK
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::sync::atomic::Ordering::SeqCst;

    /// A block as the game makes one.
    pub fn block(queue: *const Queue, context: *mut c_void, done: Option<extern "system" fn(*mut Block)>) -> *mut Block {
        Box::into_raw(Box::new(Block { queue, context, done, answer: AtomicI32::new(0), size: AtomicUsize::new(0), rest: [0; 2] }))
    }

    /// As the game does it: the block goes in its own callback, after a word to whoever is named in it.
    pub extern "system" fn count_and_free(at: *mut Block) {
        // SAFETY: a block of `block`'s, freed here and nowhere else.
        let block = unsafe { Box::from_raw(at) };
        assert_ne!(block.answer.load(Acquire), E_PENDING.0);
        // SAFETY: the test's own counter, which outlives its blocks.
        unsafe { &*block.context.cast::<AtomicUsize>() }.fetch_add(1, SeqCst);
    }

    fn queue(work: u32, done: u32) -> *const Queue {
        let mut queue = std::ptr::null();
        assert_eq!(create_queue(work, done, &mut queue), S_OK);
        queue
    }

    fn until(what: impl Fn() -> bool) {
        for _ in 0..5000 {
            if what() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("it never came");
    }

    fn free(block: *mut Block) {
        // SAFETY: a block of `block`'s that has its answer and no callback.
        drop(unsafe { Box::from_raw(block) });
    }

    extern "system" fn seven(_: *mut Block) -> HRESULT {
        std::thread::sleep(Duration::from_millis(20));
        HRESULT(7)
    }
    extern "system" fn refused(_: *mut Block) -> HRESULT {
        HRESULT(-7)
    }
    extern "system" fn never(_: *mut Block) -> HRESULT {
        panic!("this work was called off")
    }

    #[test]
    fn work_is_done_on_the_pool_and_waited_for() {
        let one = block(std::ptr::null(), std::ptr::null_mut(), None);
        // A block nobody began anything for has nothing to wait for.
        assert_eq!(status(one, true), S_OK);
        assert_eq!(run(one, Some(seven)), S_OK);
        assert_eq!(status(one, false), E_PENDING);
        assert_eq!(run(one, Some(seven)), E_ILLEGAL_METHOD_CALL);
        assert_eq!(status(one, true), S_OK);
        // The same block again, and work that fails.
        assert_eq!(run(one, Some(refused)), S_OK);
        assert_eq!(status(one, true), HRESULT(-7));
        let mut bytes = 9;
        assert_eq!(size(one, &mut bytes), HRESULT(-7));
        assert_eq!(bytes, 9);
        free(one);
        assert_eq!(status(std::ptr::null_mut(), true), E_INVALIDARG);
    }

    #[test]
    fn a_queue_that_is_asked_runs_nothing_by_itself() {
        let queue = queue(0, 0);
        let told = AtomicUsize::new(0);
        let one = block(queue, (&raw const told).cast_mut().cast(), Some(count_and_free));
        assert_eq!(run(one, Some(refused)), S_OK);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(status(one, false), E_PENDING);
        assert!(!next_of_queue(queue, 1, 0));
        assert!(next_of_queue(queue, 0, 0));
        assert_eq!((status(one, false), told.load(SeqCst)), (HRESULT(-7), 0));
        assert!(next_of_queue(queue, 1, 10));
        assert_eq!(told.load(SeqCst), 1);
        assert!(!next_of_queue(queue, 1, 1));
        assert!(!next_of_queue(queue, 2, 0));
        assert_eq!(end_queue(queue, true, std::ptr::null_mut(), None), S_OK);
        close_queue(queue);
    }

    #[test]
    fn in_order_means_one_after_another() {
        static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        extern "system" fn note(at: *mut Block) {
            // SAFETY: a block of this test's, whose context is a number.
            SEEN.lock().unwrap().push(unsafe { Box::from_raw(at) }.context as usize);
        }
        let queue = queue(3, 2);
        for n in 0..200 {
            assert_eq!(answered(block(queue, n as *mut c_void, Some(note)), Ok(Outcome::nothing())), S_OK);
        }
        // The end waits for all of them.
        assert_eq!(end_queue(queue, true, std::ptr::null_mut(), None), S_OK);
        assert_eq!(*SEEN.lock().unwrap(), (0..200).collect::<Vec<_>>());
        close_queue(queue);
    }

    #[test]
    fn what_is_called_off_never_touches_its_block_again() {
        let queue = queue(0, 1);
        let one = block(queue, std::ptr::null_mut(), None);
        assert_eq!(run(one, Some(never)), S_OK);
        cancel(one);
        assert_eq!(status(one, true), E_ABORT);
        // SAFETY: the test's own block; other bytes stand where it was when its job is asked for.
        unsafe { one.cast::<u8>().write_bytes(0xAB, size_of::<Block>()) };
        assert!(next_of_queue(queue, 0, 0));
        // SAFETY: as above; read as bytes.
        assert!(unsafe { std::slice::from_raw_parts(one.cast::<u8>(), size_of::<Block>()) }.iter().all(|&b| b == 0xAB));
        cancel(one); // Nothing is known of it.
        // SAFETY: allocated as a block, and a block has nothing to drop.
        drop(unsafe { Box::from_raw(one.cast::<std::mem::MaybeUninit<Block>>()) });

        // Work that has begun ends in its own time.
        let two = block(std::ptr::null(), std::ptr::null_mut(), None);
        assert_eq!(run(two, Some(seven)), S_OK);
        until(|| lock(&CALLS).get(&(two as usize)).is_none_or(|call| !matches!(*lock(&call.state), State::Waiting)));
        cancel(two);
        assert_eq!(status(two, true), S_OK);
        free(two);
        close_queue(queue);
    }

    #[test]
    fn the_end_of_a_queue_calls_its_work_off_and_still_tells() {
        let told = AtomicUsize::new(0);
        let context = (&raw const told).cast_mut().cast();
        // As the game ends one whose callbacks it asks for: end it, ask until there is none, close it.
        let asked = queue(0, 0);
        assert_eq!(run(block(asked, context, Some(count_and_free)), Some(never)), S_OK);
        assert_eq!(end_queue(asked, false, std::ptr::null_mut(), None), S_OK);
        assert_eq!(told.load(SeqCst), 1, "an ended queue does not wait to be asked");
        while next_of_queue(asked, 1, 0) {}
        // Later still: work is refused through the block, whose callback comes.
        assert_eq!(run(block(asked, context, Some(count_and_free)), Some(never)), S_OK);
        assert_eq!(told.load(SeqCst), 2);
        close_queue(asked);
        // And one of the pool's: when the end returns, everybody has been told.
        let pool = queue(1, 1);
        for _ in 0..8 {
            assert_eq!(run(block(pool, context, Some(count_and_free)), Some(seven)), S_OK);
        }
        assert_eq!(end_queue(pool, true, std::ptr::null_mut(), None), S_OK);
        assert_eq!(told.load(SeqCst), 10);
        close_queue(pool);
    }

    #[test]
    fn an_outcome_is_there_once_and_only_as_what_it_is() {
        let one = block(std::ptr::null(), std::ptr::null_mut(), None);
        assert_eq!(answered(one, Ok(Outcome::of(0x55_u64))), S_OK);
        let mut bytes = 0;
        assert_eq!((size(one, &mut bytes), bytes), (S_OK, 8));
        assert_eq!(outcome::<u64>(one), Ok(0x55));
        assert_eq!(outcome::<u64>(one), Err(E_ILLEGAL_METHOD_CALL));
        assert_eq!(answered(one, Ok(Outcome::sized(String::from("text"), 5))), S_OK);
        assert_eq!((size(one, &mut bytes), bytes), (S_OK, 5));
        assert_eq!(outcome::<u64>(one), Err(E_INVALIDARG));
        // An outcome nobody asked for does not keep the block's address from being used again.
        assert_eq!(answered(one, Ok(Outcome::of(1_u32))), S_OK);
        assert_eq!(answered(one, Err(E_ABORT)), S_OK);
        assert_eq!(outcome::<u32>(one), Err(E_ABORT));
        free(one);
    }

    #[test]
    fn a_callback_may_end_its_own_queue() {
        static ENDED: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn end_it(at: *mut Block) {
            // SAFETY: a block of this test's.
            let block = unsafe { Box::from_raw(at) };
            assert_eq!(end_queue(block.queue, true, std::ptr::null_mut(), None), S_OK);
            ENDED.store(1, SeqCst);
        }
        let queue = queue(1, 1);
        assert_eq!(answered(block(queue, std::ptr::null_mut(), Some(end_it)), Ok(Outcome::nothing())), S_OK);
        until(|| ENDED.load(SeqCst) == 1);
        assert_eq!(end_queue(queue, true, std::ptr::null_mut(), None), S_OK);
        close_queue(queue);
    }
}
