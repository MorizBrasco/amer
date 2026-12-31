// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! How the engine lays its pictures and buffers over one another (`+0x2473E20`): in which steps of a frame each of them is needed,
//! and which pages of its pool it gets for them.
//!
//! Adapted from LarpSandwich Native `engine/pool.rs` (GPL-3.0-or-later). Read-only observation of RAGE9's render-graph pool layout:
//! nothing in the engine's layout algorithm is changed.
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use crate::render::resources::{self, What};

/// The function, and where it is called (`call`), once for each pool the engine has.
const LAY_OUT: usize = 0x247_3E20;
const CALLED: (usize, [u8; 5]) = (0x247_38FE, [0xE8, 0x1D, 0x05, 0x00, 0x00]);
const PAGE: u64 = 64 << 10;

/// What the engine has of one: when it is needed, its bytes (which the function finds out), and where it lies then.
#[repr(C)]
struct Entry {
    needed: *const Needed,
    bytes: u32,
    _rest: u32,
    address: u64,
}

#[repr(C)]
struct Needed {
    object: usize,
    _words: u64,
    first: u32,
    last: u32,
}

/// Something in the pool.
pub(crate) struct Laid {
    /// The object it has from its device.
    pub(crate) object: usize,
    pub(crate) address: u64,
    pub(crate) bytes: u64,
    /// The first and the last step of a frame it is needed in.
    pub(crate) steps: [u32; 2],
    /// Where its pages begin among the pool's [`Pool::numbers`], and how many it has.
    pages: [u32; 2],
}

pub(crate) struct Pool {
    which: u32,
    /// The pages that are in use at the step that uses the most.
    pub(crate) pages: u64,
    /// By address.
    pub(crate) all: Vec<Laid>,
    numbers: Vec<u16>,
}

impl Pool {
    pub(crate) fn pages_of(&self, it: &Laid) -> &[u16] {
        &self.numbers[it.pages[0] as usize..][..it.pages[1] as usize]
    }

    pub(crate) fn at(&self, address: u64) -> Option<&Laid> {
        self.all.binary_search_by_key(&address, |it| it.address).ok().map(|n| &self.all[n])
    }

    /// Puts together what the engine said of each `(object, address, bytes, steps)`, and the pages as they were dealt out.
    fn new(which: u32, bytes: u64, mut all: Vec<(usize, u64, u64, [u32; 2])>, mut dealt: Vec<(u64, u16)>) -> Pool {
        all.sort_unstable_by_key(|it| it.1);
        dealt.sort_unstable();
        let of = |(object, address, bytes, steps): (usize, u64, u64, [u32; 2])| {
            let place = |at: u64| dealt.partition_point(|&(page, _)| page < at) as u32;
            let from = place(address);
            Laid { object, address, bytes, steps, pages: [from, place(address + bytes) - from] }
        };
        Pool { which, pages: bytes / PAGE, all: all.into_iter().map(of).collect(), numbers: dealt.iter().map(|&(_, number)| number).collect() }
    }

    /// The first and the last step in which any of it is needed.
    pub(crate) fn steps(&self) -> [u32; 2] {
        self.all.iter().fold([u32::MAX, 0], |[a, b], it| [a.min(it.steps[0]), b.max(it.steps[1])])
    }

    fn line(&self) -> String {
        let bytes = |of: &dyn Fn(&Laid) -> bool| self.all.iter().filter(|it| of(it)).map(|it| it.bytes).sum::<u64>() >> 20;
        let picture = |it: &Laid| matches!(resources::what(it.object), Some(What::Texture { .. }));
        let pictures = self.all.iter().filter(|it| picture(it)).count();
        let steps = self.steps();
        format!(
            "{pictures} pictures with {} MiB and {} buffers with {} MiB lie on {} pages, which are {} MiB, in steps {} to {} of a frame",
            bytes(&picture),
            self.all.len() - pictures,
            bytes(&|it| !picture(it)),
            self.pages,
            self.pages * PAGE >> 20,
            steps[0],
            steps[1]
        )
    }

    /// One CSV line per entry (only written when `LARP_POOL_LIST=1`).
    fn list(&self) -> String {
        let mut text = String::from("number,address,bytes,first,last,width,height,depth,mips,format,samples,flags,laid,pages\n");
        for (n, it) in self.all.iter().enumerate() {
            let desc = match resources::what(it.object) {
                Some(What::Texture { desc, .. }) => [desc[4], desc[6], desc[7] & 0xffff, desc[7] >> 16, desc[8], desc[9], desc[12], desc[11]],
                _ => [0; 8],
            };
            let _ = write!(text, "{n},{:#x},{},{},{}", it.address, it.bytes, it.steps[0], it.steps[1]);
            desc.iter().for_each(|v| write!(text, ",{v}").unwrap_or(()));
            text.push(',');
            for run in self.pages_of(it).chunk_by(|a, b| a + 1 == *b) {
                let _ = write!(text, "{}+{} ", run[0], run.len());
            }
            text.push('\n');
        }
        text
    }
}

/// The pools as they are now.
static POOLS: RwLock<Vec<Arc<Pool>>> = RwLock::new(Vec::new());
/// The pages that are dealt out now `(address, number)`, while `lay_out` runs.
static DEALT: Mutex<Vec<(u64, u16)>> = Mutex::new(Vec::new());
static LAYING: AtomicBool = AtomicBool::new(false);
/// The engine's list while `lay_out` runs `(ptr, count)` and the upcoming pool layout `(entries, round)`.
static THESE: Mutex<(usize, usize)> = Mutex::new((0, 0));
static COMES: RwLock<(Vec<(u64, u64, [u32; 2])>, u32)> = RwLock::new((Vec::new(), 0));
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn all() -> Vec<Arc<Pool>> {
    POOLS.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Serializes tests that mutate global pool state.
#[cfg(test)]
pub(crate) static ONE: Mutex<()> = Mutex::new(());

/// Sets buffer turn entries for unit tests.
#[cfg(test)]
pub(crate) fn comes(all: Vec<(u64, u64, [u32; 2])>, round: u32) {
    *COMES.write().unwrap_or_else(PoisonError::into_inner) = (all, round);
}

/// Sets a synthetic render-graph pool for unit tests.
#[cfg(test)]
pub(crate) fn put(which: u32, all: Vec<(usize, u64, u64, [u32; 2])>) {
    let mut pools = POOLS.write().unwrap_or_else(PoisonError::into_inner);
    pools.retain(|p| p.which != which);
    if !all.is_empty() {
        pools.push(Arc::new(Pool::new(which, PAGE, all, Vec::new())));
    }
}

/// The engine puts page `number` behind `at`.
pub(crate) fn page(at: usize, number: u64) {
    if LAYING.load(Relaxed) {
        DEALT.lock().unwrap_or_else(PoisonError::into_inner).push((at as u64, number as u16));
    }
}

/// True while the engine is inside `lay_out`.
pub(crate) fn is_laid() -> bool {
    LAYING.load(Relaxed)
}

/// The addresses of the pool that is laid out begin at `at`: entries sit sequentially in the engine's list order.
pub(crate) fn begins(at: usize) {
    let (these, count) = *THESE.lock().unwrap_or_else(PoisonError::into_inner);
    if !LAYING.load(Relaxed) || these == 0 || at == 0 {
        return;
    }
    // SAFETY: the engine's list, while its function runs, on its thread: the sizes are filled in by now.
    let all = unsafe { std::slice::from_raw_parts(these as *const Entry, count) };
    let mut next = at as u64;
    let place = |it: &Entry| {
        let from = next;
        next += u64::from(it.bytes);
        // SAFETY: valid engine `Needed` record for this entry.
        let needed = unsafe { &*it.needed };
        (from, u64::from(it.bytes), [needed.first, needed.last])
    };
    COMES.write().unwrap_or_else(PoisonError::into_inner).0 = all.iter().map(place).collect();
}

/// When a buffer at `address` of the pool is needed, and in which round the pool was laid out:
/// returns `None` if not in the pool or if it spans the entire frame.
pub(crate) fn turn_of(address: u64) -> Option<([u32; 2], u32)> {
    let comes = COMES.read().unwrap_or_else(PoisonError::into_inner);
    let n = comes.0.partition_point(|it| it.0 <= address).checked_sub(1)?;
    let (from, bytes, steps) = comes.0[n];
    if address >= from + bytes || steps[0] > steps[1] {
        return None;
    }
    let all = comes.0.iter().fold([u32::MAX, 0], |[a, b], it| [a.min(it.2[0]), b.max(it.2[1])]);
    (steps[0] > all[0] || steps[1] < all[1]).then_some((steps, comes.1))
}

/// In place of the call at `+0x24738FE`: pool `which` with these entries is laid out.
extern "system" fn lay_out(which: u32, these: *const Entry, count: usize) -> u64 {
    DEALT.lock().unwrap_or_else(PoisonError::into_inner).clear();
    // Only pool 0's buffers take turns (no secondary pool shares the same buffer timeline).
    *THESE.lock().unwrap_or_else(PoisonError::into_inner) = if which == 0 { (these as usize, count) } else { (0, 0) };
    if which == 0 {
        let mut comes = COMES.write().unwrap_or_else(PoisonError::into_inner);
        comes.0.clear();
        comes.1 = comes.1.wrapping_add(1);
    }
    LAYING.store(true, Relaxed);
    // SAFETY: the engine's own function, called with its exact original arguments.
    let bytes = unsafe { std::mem::transmute::<usize, extern "system" fn(u32, *const Entry, usize) -> u64>(ORIGINAL.load(Relaxed))(which, these, count) };
    LAYING.store(false, Relaxed);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let dealt = std::mem::take(&mut *DEALT.lock().unwrap_or_else(PoisonError::into_inner));
        // SAFETY: the engine's list, just populated by `lay_out`; the device object pointer lies at `+0x20`.
        let all = unsafe { std::slice::from_raw_parts(these, count) }.iter().map(|it| unsafe {
            let needed = &*it.needed;
            (((needed.object + 0x20) as *const usize).read(), it.address, u64::from(it.bytes), [needed.first, needed.last])
        });
        laid(Pool::new(which, bytes, all.collect(), dealt));
    }));
    bytes
}

fn laid(pool: Pool) {
    tracing::info!("the engine's pool {}: {}", pool.which, pool.line());
    if std::env::var("LARP_POOL_LIST").is_ok_and(|v| v.trim() == "1") {
        static WRITTEN: AtomicU32 = AtomicU32::new(0);
        let file = std::env::temp_dir().join(format!("amer-pool-{}-{}.csv", WRITTEN.fetch_add(1, Relaxed), pool.which));
        match std::fs::write(&file, pool.list()) {
            Ok(()) => tracing::info!("the engine's pool {}: {}", pool.which, file.display()),
            Err(e) => tracing::warn!("the engine's pool {}: {}: {e}", pool.which, file.display()),
        }
    }
    let mut pools = POOLS.write().unwrap_or_else(PoisonError::into_inner);
    pools.retain(|p| p.which != pool.which);
    pools.push(Arc::new(pool));
}

/// Installs the read-only render-graph pool call-site hook.
///
/// # Safety
/// The program of this build is mapped at `base`, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) {
    ORIGINAL.store(base + LAY_OUT, Relaxed);
    // SAFETY: by contract; call-site bytes are verified before patching.
    if let Err(e) = unsafe { larp_loader::call_site(base + CALLED.0, &CALLED.1, lay_out as *const () as usize) } {
        tracing::warn!("the engine: how it lays out its pool is not known: the call at +{:#x}: {e}", CALLED.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> usize {
        Box::leak(Box::new([0u64; 32])).as_ptr() as usize
    }

    #[test]
    fn a_pool_knows_the_pages_of_each() {
        let dealt = vec![(0x30_0000, 1), (0x31_0000, 2), (0x10_0000, 3), (0x20_0000, 2), (0x21_0000, 1), (0x22_0000, 3)];
        let [a, b, c] = [none(), none(), none()];
        let all = vec![(a, 0x30_0000, 0x2_0000, [0, 4]), (b, 0x10_0000, 0x1_0000, [3, 5]), (c, 0x20_0000, 0x3_0000, [6, 9])];
        let pool = Pool::new(0, 3 * PAGE, all, dealt);
        let pages = |address| pool.at(address).map(|it| (it.object, it.steps, pool.pages_of(it).to_vec()));
        assert_eq!(pages(0x30_0000), Some((a, [0, 4], vec![1, 2])));
        assert_eq!(pages(0x10_0000), Some((b, [3, 5], vec![3])));
        assert_eq!(pages(0x20_0000), Some((c, [6, 9], vec![2, 1, 3])));
        assert!(pool.at(0x31_0000).is_none() && pool.pages == 3);
        assert_eq!(pool.line(), "0 pictures with 0 MiB and 3 buffers with 0 MiB lie on 3 pages, which are 0 MiB, in steps 0 to 9 of a frame");
        let list = pool.list();
        assert!(list.lines().nth(2).is_some_and(|l| l.starts_with("1,0x200000,196608,6,9,0,") && l.ends_with(",2+1 1+1 3+1 ")), "{list}");
    }

    #[test]
    fn turn_of_excludes_full_frame_buffers_and_out_of_bounds() {
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        comes(
            vec![
                (0x100_0000, 0x2_0000, [0, 100]),
                (0x102_0000, 0x2_0000, [10, 20]),
                (0x104_0000, 0x2_0000, [21, 90]),
                (0x106_0000, 0x2_0000, [95, 5]),
            ],
            7,
        );
        assert_eq!(turn_of(0x100_0000), None, "full-frame entry is never aliased");
        assert_eq!(turn_of(0x102_0000), Some(([10, 20], 7)));
        assert_eq!(turn_of(0x103_ffff), Some(([10, 20], 7)));
        assert_eq!(turn_of(0x104_0000), Some(([21, 90], 7)));
        assert_eq!(turn_of(0x106_0000), None, "wrap-around step range is never aliased");
        assert_eq!(turn_of(0x108_0000), None);
        comes(Vec::new(), 0);
    }
}
