//! Reads from the game's files, done by threads of ours (docs/PC_SYSTEM.md, "Files").
//!
//! The console had a piece of hardware that read, unpacked and put in place what the engine asked for. Here a few threads do: each takes the next
//! read, has it from Windows, unpacks it into its place and says that it has landed. What is urgent goes first, but not at the cost of everything
//! else ([`Lanes`]).

use std::collections::{BTreeMap, VecDeque};
use std::io::ErrorKind;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use larp_formats::bcpack::{self, Tables};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, INFINITE, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL,
    THREAD_PRIORITY_NORMAL, WaitOnAddress, WakeByAddressAll,
};

use super::files::File;
use super::store::{Key, Store};
use crate::render::{Landing, landed, landing};

/// What was done to a file's bytes, and has to be undone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Packing {
    None,
    /// zlib.
    Stream,
    /// A texture of the format BC1…BC7, by that number, packed the console's own way.
    Blocks(u8),
}

/// Where a read has its bytes from.
#[derive(Clone, Copy)]
pub(super) enum Source {
    /// This file, from this byte on.
    File(&'static File, u64),
    /// Memory of the engine's.
    Memory(usize),
}

/// One read: so many bytes, unpacked to so many, to an address.
#[derive(Clone, Copy)]
pub(super) struct Read {
    pub(super) from: Source,
    pub(super) stored: u32,
    pub(super) packing: Packing,
    pub(super) to: usize,
    pub(super) bytes: u32,
}

impl Read {
    /// Which bytes of which file it is, if one read of the drive may have them and others beside them. (Not a texture the console's way: that may be
    /// kept unpacked, and is large by itself.)
    fn piece(&self) -> Option<(&'static File, u64, u64)> {
        let Source::File(file, at) = self.from else { return None };
        let fits = !matches!(self.packing, Packing::Blocks(_)) && self.stored > 0 && self.bytes > 0 && self.to != 0;
        fits.then(|| (file, at, at + u64::from(self.stored)))
    }
}

/// How many reads somebody waits for are still on their way.
#[derive(Default)]
pub(super) struct Left {
    reads: AtomicU32,
    /// How many of them did not work.
    failed: AtomicU32,
}

impl Left {
    pub(super) fn none(&self) -> bool {
        self.reads.load(SeqCst) == 0
    }

    pub(super) fn add(&self, reads: usize) {
        self.reads.fetch_add(reads as u32, SeqCst);
    }

    fn one_less(&self, ok: bool) {
        if !ok {
            self.failed.fetch_add(1, SeqCst);
        }
        if self.reads.fetch_sub(1, SeqCst) == 1 {
            // SAFETY: an address nobody writes through here.
            unsafe { WakeByAddressAll(self.reads.as_ptr().cast()) };
        }
    }

    /// Until there are none.
    pub(super) fn wait(&self) {
        loop {
            let left = self.reads.load(SeqCst);
            if left == 0 {
                return;
            }
            // SAFETY: both hold four bytes; it returns when they differ, or somebody says that they do.
            unsafe { WaitOnAddress(self.reads.as_ptr().cast(), (&raw const left).cast(), 4, INFINITE) };
        }
    }
}

/// A read on its way.
pub(super) struct Underway {
    read: Read,
    landing: Landing,
    left: Arc<Left>,
    since: Instant,
    number: u64,
}

impl Underway {
    /// (The renderer is asked at once where it goes: what a texture is read into is known by its address only until all of it is there.)
    pub(super) fn new(read: Read, left: Arc<Left>) -> Underway {
        Underway { landing: landing(read.to, read.bytes as usize), read, left, since: Instant::now(), number: 0 }
    }

    /// What it takes of the threads' time, more or less.
    fn cost(&self) -> u64 {
        (16 << 10) + u64::from(self.read.stored.max(self.read.bytes))
    }
}

/// How urgent a read is: what plays next, what the player is about to see, the rest.
pub(super) const URGENT: usize = 0;
pub(super) const SOON: usize = 1;
pub(super) const SOMETIME: usize = 2;

/// The reads nobody has begun yet, by how urgent they are. Each kind pays for what it takes, the more urgent ones less, and the one that has paid
/// least is next.
#[derive(Default)]
struct Lanes {
    waiting: [VecDeque<Underway>; 3],
    paid: [u64; 3],
}

impl Lanes {
    const PRICE: [u64; 3] = [1, 4, 16];

    fn add(&mut self, lane: usize, reads: impl Iterator<Item = Underway>) {
        // (One that had nothing to do cannot save up for later.)
        if self.waiting[lane].is_empty()
            && let Some(least) = (0..3).filter(|&other| !self.waiting[other].is_empty()).map(|other| self.paid[other]).min()
        {
            self.paid[lane] = self.paid[lane].max(least);
        }
        self.waiting[lane].extend(reads);
    }

    #[cfg(test)]
    fn next(&mut self) -> Option<Underway> {
        self.take().map(|(_, next)| next)
    }

    /// The next one for a helper and how urgent it is, if so many wait that it is wanted.
    fn next_for_help(&mut self, from: usize) -> Option<(usize, Underway)> {
        (self.waiting() >= from).then(|| self.take()).flatten()
    }

    fn waiting(&self) -> usize {
        self.waiting.iter().map(VecDeque::len).sum()
    }

    /// Those that go with `first`, whose turn it is: the next ones in its line for as long as they lie right behind each other in its file.
    ///
    /// The engine asks for most things in pieces of 64 KB unpacked, one behind the other. A drive that is behind gives so many answers a second,
    /// and hardly fewer if each has more: a player's gave 4,000 reads of 35 KB and no more, however many stood in line. On a fast one 8 threads got
    /// 412 MB/s piece by piece, and 580 with three in each read.
    fn behind(&mut self, lane: usize, first: &Read) -> Vec<Underway> {
        /// Unpacking is done by one thread for all of them, so they are not too many.
        const TOGETHER: u64 = 256 << 10;
        /// What lies between two of them is read, too.
        const GAP: u64 = 4 << 10;
        let mut all = Vec::new();
        let Some((file, from, mut end)) = first.piece() else { return all };
        while let Some((_, _, its_end)) = self.waiting[lane].front().and_then(|next| next.read.piece()).filter(|&(other, at, its_end)| {
            std::ptr::eq(file, other) && (end..=end + GAP).contains(&at) && its_end - from <= TOGETHER
        }) {
            let Some(next) = self.waiting[lane].pop_front() else { break };
            self.paid[lane] += next.cost() * Self::PRICE[lane];
            end = its_end;
            all.push(next);
        }
        all
    }

    fn take(&mut self) -> Option<(usize, Underway)> {
        let lane = (0..3).filter(|&lane| !self.waiting[lane].is_empty()).min_by_key(|&lane| self.paid[lane])?;
        let next = self.waiting[lane].pop_front()?;
        self.paid[lane] += next.cost() * Self::PRICE[lane];
        Some((lane, next))
    }
}

/// The bytes something is being read into, for whoever wants to give that memory to somebody else.
#[derive(Default)]
struct Places {
    /// By where they begin (and by the read's number: there may be two), up to [`Places::SHORT`] bytes of them.
    short: BTreeMap<(usize, u64), usize>,
    long: Vec<(usize, u64, usize)>,
}

impl Places {
    const SHORT: usize = 1 << 20;

    fn add(&mut self, at: usize, number: u64, bytes: usize) {
        if bytes <= Self::SHORT {
            self.short.insert((at, number), bytes);
        } else {
            self.long.push((at, number, bytes));
        }
    }

    fn remove(&mut self, at: usize, number: u64) {
        if self.short.remove(&(at, number)).is_none() {
            self.long.retain(|&(_, other, _)| other != number);
        }
    }

    fn any_in(&self, at: usize, bytes: usize) -> bool {
        let end = at.saturating_add(bytes);
        let meets = |from: usize, bytes: usize| from < end && from.saturating_add(bytes) > at;
        let first = at.saturating_sub(Self::SHORT);
        self.short.range((first, 0)..(end, 0)).any(|(&(from, _), &bytes)| meets(from, bytes)) || self.long.iter().any(|&(from, _, bytes)| meets(from, bytes))
    }
}

/// What has been done since the last time somebody asked.
#[derive(Default)]
struct Counts {
    reads: AtomicU64,
    stored: AtomicU64,
    bytes: AtomicU64,
    kept: AtomicU64,
    /// By the helpers.
    helped: AtomicU64,
    /// With the same read of the drive as the one before.
    together: AtomicU64,
    reading: AtomicU64,
    unpacking: AtomicU64,
    /// The longest a read has waited for its turn, in microseconds.
    waited: AtomicU64,
    failed: AtomicU64,
}

/// The threads and what they have to do.
struct Reads {
    lanes: Mutex<Lanes>,
    more: Condvar,
    /// Tells the helpers that at least `help_from` reads wait.
    help: Condvar,
    help_from: usize,
    /// When more wait than this, all the threads have something to do.
    enough: usize,
    places: Mutex<Places>,
    numbers: AtomicU64,
    store: Option<Store>,
    tables: Option<Tables>,
    counts: Counts,
}

static READS: OnceLock<Reads> = OnceLock::new();

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a thread keeps for its reads.
#[derive(Default)]
struct Room {
    packed: Vec<u8>,
    other: Vec<u8>,
    /// What one read of the drive had for several.
    together: Vec<u8>,
    unpacker: Option<larp_deflate::Decompressor>,
    /// How high its thread stands while it unpacks; `None`: it is not one of ours, and stays as it is.
    unpacks_at: Option<THREAD_PRIORITY>,
}

/// How high our threads stand but while they unpack. Where the processor is full the game's threads have all of it that they want, and one that
/// waited for the drive does not get back to work: a read took 1 to 1.7 ms instead of 0.1 in a player's log. So ours stand beside them for reading,
/// which is mostly waiting, and for what others wait for. Unpacking is work, and is done behind them, the helpers' behind everybody's unless urgent.
const READS_AT: THREAD_PRIORITY = THREAD_PRIORITY_ABOVE_NORMAL;

fn stand(at: THREAD_PRIORITY) {
    // SAFETY: this thread's own priority.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), at) };
}

impl Room {
    /// What only one read in many has needed goes again.
    fn tidy(&mut self) {
        const KEPT: usize = 16 << 20;
        for buffer in [&mut self.packed, &mut self.other] {
            if buffer.capacity() > KEPT {
                *buffer = Vec::new();
            }
        }
    }
}

/// What is wrong with a read.
enum Wrong {
    /// Its bytes are not to be had.
    Gone(String),
    /// They make no sense.
    Damaged(String),
}

impl<T: Into<String>> From<T> for Wrong {
    fn from(why: T) -> Wrong {
        Wrong::Damaged(why.into())
    }
}

/// The first so many bytes of a buffer, which grows for them.
fn part(buffer: &mut Vec<u8>, bytes: usize) -> &mut [u8] {
    if buffer.len() < bytes {
        buffer.resize(bytes, 0);
    }
    &mut buffer[..bytes]
}

impl Reads {
    /// With `threads` threads and as many helpers.
    fn new(threads: usize, store: Option<Store>) -> Reads {
        let tables = Tables::builtin().inspect_err(|why| tracing::error!("files: no packed texture can be read: {why:?}")).ok();
        Reads {
            lanes: Mutex::default(),
            more: Condvar::new(),
            help: Condvar::new(),
            help_from: threads * 4,
            enough: threads,
            places: Mutex::default(),
            numbers: AtomicU64::new(1),
            store,
            tables,
            counts: Counts::default(),
        }
    }

    /// Begins with these, when their turn comes.
    fn start(&self, lane: usize, mut reads: Vec<Underway>) {
        let first = self.numbers.fetch_add(reads.len() as u64, Relaxed);
        {
            let mut places = lock(&self.places);
            for (underway, number) in reads.iter_mut().zip(first..) {
                underway.number = number;
                if matches!(underway.landing, Landing::There) {
                    places.add(underway.read.to, number, underway.read.bytes as usize);
                }
            }
        }
        let n = reads.len();
        let waiting = {
            let mut lanes = lock(&self.lanes);
            lanes.add(lane, reads.into_iter());
            lanes.waiting()
        };
        if n == 1 { self.more.notify_one() } else { self.more.notify_all() }
        if waiting >= self.help_from {
            self.help.notify_all();
        }
    }

    /// What each thread does. `helps`: only when many reads wait.
    fn work(&self, helps: bool) {
        stand(READS_AT);
        let mut room = Room { unpacks_at: Some(THREAD_PRIORITY_NORMAL), ..Room::default() };
        loop {
            let (lane, next, behind) = {
                let mut lanes = lock(&self.lanes);
                let (lane, next) = loop {
                    let next = if helps { lanes.next_for_help(self.help_from) } else { lanes.take() };
                    if let Some(next) = next {
                        break next;
                    }
                    let wakes = if helps { &self.help } else { &self.more };
                    lanes = wakes.wait(lanes).unwrap_or_else(|e| e.into_inner());
                };
                let behind = if lanes.waiting() > self.enough { lanes.behind(lane, &next.read) } else { Vec::new() };
                (lane, next, behind)
            };
            self.counts.waited.fetch_max(next.since.elapsed().as_micros() as u64, Relaxed);
            self.counts.helped.fetch_add(if helps { 1 + behind.len() as u64 } else { 0 }, Relaxed);
            // (What plays next does not stand behind the game's threads, whoever does it.)
            room.unpacks_at = Some(if helps && lane != URGENT { THREAD_PRIORITY_BELOW_NORMAL } else { THREAD_PRIORITY_NORMAL });
            if behind.is_empty() {
                self.finish(next, None, &mut room);
            } else {
                self.finish_all(next, behind, &mut room);
            }
        }
    }

    /// Does reads that lie one behind the other ([`Lanes::behind`]), with one read of the drive.
    fn finish_all(&self, first: Underway, behind: Vec<Underway>, room: &mut Room) {
        let ends = behind.last().and_then(|last| last.read.piece());
        let (Some((file, from, _)), Some((_, _, end))) = (first.read.piece(), ends) else {
            return std::iter::once(first).chain(behind).for_each(|one| self.finish(one, None, room));
        };
        let mut together = std::mem::take(&mut room.together);
        let bytes = part(&mut together, (end - from) as usize);
        let began = Instant::now();
        let read = file.read(from, bytes).is_ok();
        self.counts.reading.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        self.counts.together.fetch_add(behind.len() as u64, Relaxed);
        for one in std::iter::once(first).chain(behind) {
            // (If it could not be read, each is by itself: perhaps some can.)
            let had = one.read.piece().filter(|_| read).map(|(_, at, end)| &bytes[(at - from) as usize..(end - from) as usize]);
            self.finish(one, had, room);
        }
        room.together = together;
    }

    /// Does a read, and says so. `had`: its bytes as they are stored, if somebody has read them already.
    fn finish(&self, underway: Underway, had: Option<&[u8]>, room: &mut Room) {
        let Underway { read, landing, left, number, .. } = underway;
        let there = matches!(landing, Landing::There);
        let ok = !matches!(landing, Landing::Across) && self.do_it(&read, had, room);
        self.counts.reads.fetch_add(1, Relaxed);
        if !ok {
            self.counts.failed.fetch_add(1, Relaxed);
        }
        landed(landing, read.bytes as usize, ok);
        if there {
            lock(&self.places).remove(read.to, number);
        }
        left.one_less(ok);
    }

    /// Whether the bytes are in their place. If not, there are noughts.
    fn do_it(&self, read: &Read, had: Option<&[u8]>, room: &mut Room) -> bool {
        if read.bytes == 0 {
            return true;
        }
        if read.to == 0 {
            said(read, "there is no place for it");
            return false;
        }
        // SAFETY: the place is the engine's for this read, or the renderer's, which has as many bytes; nobody else touches it until it has landed.
        let out = unsafe { std::slice::from_raw_parts_mut(read.to as *mut u8, read.bytes as usize) };
        let mut why = String::new();
        // (Damaged bytes are read once more.)
        for from in [had.map(|had| Source::Memory(had.as_ptr() as usize)).unwrap_or(read.from), read.from] {
            let done = self.unpacked(&Read { from, ..*read }, out, room);
            room.tidy();
            match done {
                Ok(n) => {
                    out[n..].fill(0);
                    self.counts.stored.fetch_add(u64::from(read.stored), Relaxed);
                    self.counts.bytes.fetch_add(n as u64, Relaxed);
                    return true;
                }
                Err(Wrong::Damaged(wrong)) => why = wrong,
                Err(Wrong::Gone(wrong)) => {
                    why = wrong;
                    break;
                }
            }
        }
        said(read, &why);
        out.fill(0);
        false
    }

    /// Fills `out` from its beginning on, and says how far.
    fn unpacked(&self, read: &Read, out: &mut [u8], room: &mut Room) -> Result<usize, Wrong> {
        let stored = read.stored as usize;
        if read.packing == Packing::None {
            let out = out.get_mut(..stored).ok_or("it is longer than its place")?;
            self.have(read, out)?;
            return Ok(stored);
        }
        let Room { packed, other, unpacker, unpacks_at, .. } = room;
        let key = match (read.packing, read.from, &self.store) {
            (Packing::Blocks(format), Source::File(file, at), Some(store)) => {
                let key = Key::new(file, at, read.stored, read.bytes, format);
                let began = Instant::now();
                let n = store.get(&key, &file.name, out, other);
                self.counts.reading.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
                if let Some(n) = n {
                    self.counts.kept.fetch_add(1, Relaxed);
                    return Ok(n);
                }
                Some((store, key, file))
            }
            _ => None,
        };
        let packed = match read.from {
            // SAFETY: the engine's memory, which has as many bytes until the read has landed, or what `do_it` was given.
            Source::Memory(at) => unsafe { std::slice::from_raw_parts(at as *const u8, stored) },
            Source::File(..) => {
                let packed = part(packed, stored);
                self.have(read, packed)?;
                &*packed
            }
        };
        let began = Instant::now();
        if let Some(at) = *unpacks_at {
            stand(at);
        }
        let n = match read.packing {
            Packing::Blocks(format) => {
                let tables = self.tables.as_ref().ok_or("there are no tables for it")?;
                bcpack::decode(format, packed, out, tables).map(|()| out.len()).map_err(|e| format!("a packed texture: {e:?}"))
            }
            _ => {
                if unpacker.is_none() {
                    *unpacker = larp_deflate::Decompressor::new();
                }
                let n = unpacker.as_mut().ok_or("no memory to unpack it")?.zlib(packed, out).map_err(|e| format!("a packed stream: {e:?}"));
                n.inspect(|&n| super::exit_game::unpacked(&mut out[..n]))
            }
        };
        if unpacks_at.is_some() {
            stand(READS_AT);
        }
        let n = n?;
        self.counts.unpacking.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        if let Some((store, key, file)) = key {
            store.keep(key, &file.name, &out[..n]);
        }
        Ok(n)
    }

    /// The bytes as they are stored.
    fn have(&self, read: &Read, out: &mut [u8]) -> Result<(), Wrong> {
        match read.from {
            Source::File(file, at) => {
                let began = Instant::now();
                file.read(at, out).map_err(|e| match e.kind() {
                    ErrorKind::UnexpectedEof => Wrong::Damaged(format!("the file ends before that: {e}")),
                    _ => Wrong::Gone(e.to_string()),
                })?;
                self.counts.reading.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
            }
            // SAFETY: the engine's memory, which has as many bytes until the read has landed, or what `do_it` was given.
            Source::Memory(at) => out.copy_from_slice(unsafe { std::slice::from_raw_parts(at as *const u8, out.len()) }),
        }
        Ok(())
    }
}

/// A read went wrong.
fn said(read: &Read, why: &str) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 32 {
        let from = match read.from {
            Source::File(file, at) => format!("{} at {at:#x}", file.name),
            Source::Memory(at) => format!("memory at {at:#x}"),
        };
        tracing::error!("files: {} bytes of {from} ({:?}, {} unpacked) cannot be read: {why}", read.stored, read.packing, read.bytes);
    }
}

fn reads() -> &'static Reads {
    READS.get().expect("the threads are there before the game")
}

/// Begins with these, when their turn comes.
pub(super) fn start(lane: usize, all: Vec<Underway>) {
    reads().start(lane, all);
}

/// Does these, comes back when all of them are done, and says whether all of them worked.
pub(super) fn now(all: Vec<Read>) -> bool {
    thread_local! {
        static ROOM: std::cell::RefCell<Room> = std::cell::RefCell::default();
    }
    /// So many whoever asks does alone: the threads would not have woken up sooner.
    const ALONE: usize = 2;
    let left = Arc::new(Left::default());
    left.add(all.len());
    let mut all: Vec<Underway> = all.into_iter().map(|read| Underway::new(read, left.clone())).collect();
    let mine = if all.len() <= ALONE { all.split_off(0) } else { Vec::new() };
    if !all.is_empty() {
        start(URGENT, all);
    }
    for read in mine {
        ROOM.with_borrow_mut(|room| reads().finish(read, None, room));
    }
    left.wait();
    left.failed.load(SeqCst) == 0
}

/// Whether something is being read into these bytes.
pub(super) fn into(at: usize, bytes: usize) -> bool {
    READS.get().is_some_and(|reads| lock(&reads.places).any_in(at, bytes))
}

/// How it goes, for the log.
pub(super) fn line() -> String {
    let Some(reads) = READS.get() else { return "files: none yet".into() };
    let take = |count: &AtomicU64| count.swap(0, Relaxed);
    let (counts, mb) = (&reads.counts, |bytes: u64| bytes as f64 / (1 << 20) as f64);
    let waiting = lock(&reads.lanes).waiting();
    format!(
        "files: {} reads, {:.1} MiB to {:.1} MiB, {} textures as they were kept, {} by helpers; {} ms reading, {} ms unpacking, {} ms the longest wait, {waiting} waiting, {} tried again, {} failed, {} together with the one before; {}",
        take(&counts.reads),
        mb(take(&counts.stored)),
        mb(take(&counts.bytes)),
        take(&counts.kept),
        take(&counts.helped),
        take(&counts.reading) / 1000,
        take(&counts.unpacking) / 1000,
        take(&counts.waited) / 1000,
        super::files::AGAIN.load(Relaxed),
        take(&counts.failed),
        take(&counts.together),
        reads.store.as_ref().map_or_else(|| "nothing is kept".into(), Store::line),
    )
}

/// Starts the threads, and as many helpers. Most of a read's time goes by waiting for the drive, so on a processor with few threads all of ours can
/// wait at once while hundreds of reads do.
pub(super) fn install(threads: usize, store: Option<Store>) -> Result<(), String> {
    let threads = threads.max(1);
    if READS.set(Reads::new(threads, store)).is_err() {
        return Err("the threads that read are there already".into());
    }
    for i in 0..threads * 2 {
        std::thread::Builder::new()
            .name(format!("pc-reads-{i}"))
            .spawn(move || reads().work(i >= threads))
            .map_err(|e| format!("a thread that reads files: {e}"))?;
    }
    if reads().store.is_some() {
        std::thread::Builder::new()
            .name("pc-kept".into())
            .spawn(|| reads().store.as_ref().map(Store::work))
            .map_err(|e| format!("the thread that keeps textures: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "reads_tests.rs"]
mod tests;
