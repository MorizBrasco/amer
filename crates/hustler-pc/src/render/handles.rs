//! What the engine has where it kept the address of a texture's memory: a handle of ours.
//!
//! The functions in which the engine took such memory, grew it, gave it back and made views of it are replaced ([`crate::engine`], its `textures`).
//! In their place they ask here: for a handle to a set of levels, for memory a read may write to, and whether the reads are over. The books behind
//! the handles are [`super::files`]'s.
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, OnceLock};

use super::files::Files;
use super::views::Writer;

/// Every handle has this bit, and no address.
pub(crate) const HANDLE: u64 = 1 << 62;
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;

pub(crate) const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

pub(super) fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

/// The place in the books and its turn, if `value` can be a handle.
pub(super) fn parts(value: u64) -> Option<(u32, u16)> {
    let rest = value & !HANDLE;
    (is_handle(value) && rest >> (INDEX_BITS + GENERATION_BITS) == 0).then_some(((rest & ((1 << INDEX_BITS) - 1)) as u32, (rest >> INDEX_BITS) as u16))
}

/// How the engine lays out the levels it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A set of levels with memory of its own: those from the first on, one behind the other.
    Whole,
    /// Every level at its place in the whole texture, slice after slice; those from the first on are there.
    InPlace,
}

/// The levels of a texture the engine wants memory for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Range {
    pub(crate) kind: Kind,
    /// The whole texture, as the engine describes it to its device.
    pub(crate) desc: [u32; 14],
    /// The first level that will be there.
    pub(crate) first: u32,
    /// The engine's processor looks into the finest one ([`Files::cpu_image`]).
    pub(crate) cpu_read: bool,
    /// The bytes are laid out as a texture that begins with the first level, not as part of the whole one (the engine's cubes).
    pub(crate) shifted: bool,
    pub(crate) content: Option<Content>,
}

/// What is in a texture, whatever its levels: the file (by the hash of its path) and which one in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Content {
    pub(crate) path: u32,
    pub(crate) index: u32,
}

/// A texture that came whole with its resource.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Loaded {
    pub(crate) desc: [u32; 14],
    /// Where its bytes lie now, and how many.
    pub(crate) memory: usize,
    pub(crate) size: u64,
    /// So many of them, from the first on, the engine reads later as they are ([`Files::memory_start`]).
    pub(crate) row_prefix_len: usize,
}

/// One level as the engine's processor can read it: rows (of blocks) without gaps, slice after slice.
#[derive(Clone, Debug)]
pub(crate) struct CpuImage {
    pub(crate) bytes: Arc<[u8]>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Or its slices.
    pub(crate) depth: u32,
    pub(crate) row_bytes: u32,
    pub(crate) rows: u32,
}

static ANSWERS: OnceLock<(Arc<Files>, Writer)> = OnceLock::new();

/// From here on these are asked. `false`: others are already.
pub(super) fn answer(files: Arc<Files>, writer: Writer) -> bool {
    ANSWERS.set((files, writer)).is_ok()
}

pub(super) fn files() -> Option<&'static Arc<Files>> {
    ANSWERS.get().map(|(files, _)| files)
}

#[cfg(test)]
thread_local! {
    /// The books of a test, for its thread alone.
    pub(crate) static HERE: std::cell::RefCell<Option<Arc<Files>>> = const { std::cell::RefCell::new(None) };
}

/// A panic does not go on into the engine: `instead` is the answer then.
fn kept_here<R>(what: impl FnOnce() -> R, instead: impl FnOnce() -> R) -> R {
    catch_unwind(AssertUnwindSafe(what)).unwrap_or_else(|_| {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::error!("PC renderer: the books of the files' textures panicked (said once)"));
        instead()
    })
}

/// Asks the books.
fn ask<R>(what: impl FnOnce(&Files) -> R, instead: impl FnOnce() -> R) -> R {
    #[cfg(test)]
    let here = HERE.with_borrow(Option::clone);
    #[cfg(not(test))]
    let here: Option<Arc<Files>> = None;
    match here.as_ref().or_else(|| files()) {
        Some(files) => kept_here(|| what(files), instead),
        None => instead(),
    }
}

/// A handle for these levels. Their bytes are to come ([`read_into`]), unless they are on the card still ([`wants_reads`]).
pub(crate) fn hand_out(range: &Range) -> u64 {
    ask(|f| f.hand_out(range), || HANDLE)
}

/// From now on the levels from `first` on belong to `handle`.
pub(crate) fn set_levels(handle: u64, first: u32) {
    ask(|f| f.set_levels(handle, first), || ());
}

/// Whether what was asked for last has to be read.
pub(crate) fn wants_reads(handle: u64) -> bool {
    ask(|f| f.wants_reads(handle), || true)
}

/// So many bytes were not read because of that.
pub(crate) fn not_read(bytes: u64) {
    ask(|f| f.not_read(bytes), || ());
}

/// Memory for `bytes` of what was asked for last, from `offset` on. (Never null.)
pub(crate) fn read_into(handle: u64, offset: u64, bytes: u64) -> *mut u8 {
    ask(|f| f.read_into(handle, offset, bytes), || Box::leak(vec![0u8; bytes as usize].into_boxed_slice()).as_mut_ptr())
}

/// All the reads for what was asked for last are on their way.
pub(crate) fn issued(handle: u64) {
    ask(|f| f.issued(handle), || ());
}

pub(crate) fn reads_pending(handle: u64) -> bool {
    ask(|f| f.reads_pending(handle), || false)
}

/// The engine gives the handle up.
pub(crate) fn release(handle: u64) {
    ask(|f| f.release(handle), || ());
}

/// The finest level of a texture that was handed out for the engine's processor. `None`: it is not there yet.
pub(crate) fn cpu_image(handle: u64) -> Option<CpuImage> {
    ask(|f| f.cpu_image(handle), || None)
}

/// A handle for a texture whose bytes are all there. (They may go after this.)
pub(crate) fn hand_out_loaded(loaded: &Loaded) -> u64 {
    ask(|f| f.hand_out_loaded(loaded), || HANDLE)
}

pub(crate) fn is_loaded(handle: u64) -> bool {
    ask(|f| f.is_loaded(handle), || false)
}

/// Whether the engine's texture names the handle where it keeps its memory. (One that nothing names is given up.)
pub(crate) fn field_names(handle: u64, names: bool) {
    ask(|f| f.field_names(handle, names), || ());
}

/// One level of a loaded texture. It is waited for.
pub(crate) fn level_image(handle: u64, level: u32) -> Option<CpuImage> {
    ask(|f| f.level_image(handle, level), || None)
}

/// The first `bytes` of a loaded texture as they came.
pub(crate) fn memory_start(handle: u64, bytes: usize) -> Result<Arc<[u8]>, String> {
    ask(|f| f.memory_start(handle, bytes), || Err("its books panicked".into()))
}

/// A view of a texture with a handle, written into the engine's `record`: the texture and the view as its device is told them.
pub(crate) fn view(texture: &[u32; 14], view: &[u32; 16], record: u64) {
    if let Some((_, writer)) = ANSWERS.get() {
        kept_here(|| writer.placed(record, false, texture, view), || ());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handle_is_no_address_and_says_its_place_and_turn() {
        let h = handle_of(0xAB_CDEF, 0x1234);
        assert_eq!((is_handle(h), parts(h)), (true, Some((0xAB_CDEF, 0x1234))));
        assert_eq!((parts(HANDLE), parts(h | 1 << 41), parts(h & !HANDLE)), (Some((0, 0)), None, None));
        assert!(!is_handle(0x7FFF_FFFF_FFFF) && !is_handle(0));
    }
}
