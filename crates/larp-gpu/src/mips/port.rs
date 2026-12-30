//! The textures of the game's files, handed over: with a renderer of our own in the engine's place it keeps them itself ([`Files`],
//! `docs/PC_RENDER.md`, "The files' textures"). Every function of the parent's that the replaced streaming functions, the storage queue and the
//! title's resource objects call asks whoever took over first; nothing of the emulation's is made for a handle then.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, OnceLock};

use super::{CpuImage, Loaded, Range};

/// Memory a request writes to: kept by the request until it has ended.
pub type Held = Arc<dyn Any + Send + Sync>;

/// Where the bytes go that a request wants at an address.
pub enum Goes {
    /// To the title's own memory.
    Elsewhere,
    /// Into a buffer [`Files::read_into`] gave, from this byte of it on.
    Into(Held, usize),
    /// Partly into one: nowhere.
    Across,
}

/// Keeps the textures behind the handles the title has where it kept their memory's address (the parent module says what each call means).
pub trait Files: Send + Sync {
    fn hand_out(&self, range: &Range) -> u64;
    fn set_levels(&self, handle: u64, first: u32);
    fn wants_reads(&self, handle: u64) -> bool;
    fn not_read(&self, bytes: u64);
    /// Never null.
    fn read_into(&self, handle: u64, offset: u64, bytes: u64) -> *mut u8;
    fn issued(&self, handle: u64);
    fn reads_pending(&self, handle: u64) -> bool;
    fn release(&self, handle: u64);
    fn destination(&self, at: usize, bytes: usize) -> Goes;
    fn landed(&self, memory: Held, from: usize, bytes: usize, ok: bool);
    fn cpu_image(&self, handle: u64) -> Option<CpuImage>;
    fn hand_out_loaded(&self, loaded: &Loaded) -> u64;
    fn is_loaded(&self, handle: u64) -> bool;
    fn field_names(&self, handle: u64, names: bool);
    fn level_image(&self, handle: u64, level: u32) -> Option<CpuImage>;
    fn memory_start(&self, handle: u64, bytes: usize) -> Result<Arc<[u8]>, String>;
    /// The title has written all it wanted into the textures whose memory begins at `address` (no handle: memory of its own).
    fn memory_written(&self, address: u64);
}

static THEIRS: OnceLock<Box<dyn Files>> = OnceLock::new();

/// From the title's first texture on, `files` keeps them. `false`: somebody does already. Before any code of the title runs.
pub fn hand_over(files: Box<dyn Files>) -> bool {
    THEIRS.set(files).is_ok()
}

#[cfg(test)]
thread_local! {
    /// A test's own, for its thread alone.
    static HERE: std::cell::Cell<Option<&'static dyn Files>> = const { std::cell::Cell::new(None) };
}

fn theirs() -> Option<&'static dyn Files> {
    #[cfg(test)]
    if let Some(here) = HERE.get() {
        return Some(here);
    }
    THEIRS.get().map(|f| &**f)
}

/// Whether somebody took the textures over.
pub(crate) fn taken() -> bool {
    theirs().is_some()
}

/// The title wrote the textures at `address` ([`Files::memory_written`]). `false`: they are the emulation's to bring.
pub(crate) fn memory_written(address: u64) -> bool {
    ask(|f| f.memory_written(address), || ()).is_some()
}

/// Asks whoever took over. `None`: nobody did. (A panic of theirs does not go on into the title: `instead` is the answer then.)
pub(super) fn ask<R>(what: impl FnOnce(&dyn Files) -> R, instead: impl FnOnce() -> R) -> Option<R> {
    let files = theirs()?;
    Some(catch_unwind(AssertUnwindSafe(|| what(files))).unwrap_or_else(|_| {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::error!("mips: whoever keeps the files' textures panicked (said once)"));
        instead()
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::super::{self as mips, Destination, HANDLE, Kind};
    use super::*;

    /// Says what it was asked. Its only buffer lies at `at`.
    struct Asks {
        said: Mutex<Vec<String>>,
        at: usize,
    }

    impl Asks {
        fn say(&self, what: String) {
            self.said.lock().unwrap_or_else(|e| e.into_inner()).push(what);
        }
    }

    impl Files for Asks {
        fn hand_out(&self, range: &Range) -> u64 {
            assert_ne!(range.first, 13, "asked for");
            self.say(format!("hand out from {}", range.first));
            HANDLE | 7
        }
        fn set_levels(&self, handle: u64, first: u32) {
            self.say(format!("levels of {} from {first}", handle ^ HANDLE));
        }
        fn wants_reads(&self, _: u64) -> bool {
            false
        }
        fn not_read(&self, bytes: u64) {
            self.say(format!("not read {bytes}"));
        }
        fn read_into(&self, _: u64, offset: u64, bytes: u64) -> *mut u8 {
            self.say(format!("read {bytes} at {offset}"));
            self.at as *mut u8
        }
        fn issued(&self, _: u64) {
            self.say("issued".into());
        }
        fn reads_pending(&self, _: u64) -> bool {
            true
        }
        fn release(&self, handle: u64) {
            self.say(format!("released {}", handle ^ HANDLE));
        }
        fn destination(&self, at: usize, bytes: usize) -> Goes {
            match at.checked_sub(self.at) {
                Some(from) if from + bytes <= 64 => Goes::Into(Arc::new(5u32), from),
                Some(from) if from < 64 => Goes::Across,
                _ => Goes::Elsewhere,
            }
        }
        fn landed(&self, memory: Held, from: usize, bytes: usize, ok: bool) {
            self.say(format!("landed {bytes} at {from} of {:?}: {ok}", memory.downcast_ref::<u32>()));
        }
        fn cpu_image(&self, _: u64) -> Option<CpuImage> {
            None
        }
        fn hand_out_loaded(&self, loaded: &Loaded) -> u64 {
            self.say(format!("loaded {}", loaded.size));
            HANDLE | 8
        }
        fn is_loaded(&self, handle: u64) -> bool {
            handle == HANDLE | 8
        }
        fn field_names(&self, _: u64, names: bool) {
            self.say(format!("the field names it: {names}"));
        }
        fn level_image(&self, _: u64, level: u32) -> Option<CpuImage> {
            self.say(format!("level {level}"));
            None
        }
        fn memory_start(&self, _: u64, bytes: usize) -> Result<Arc<[u8]>, String> {
            Ok(vec![3; bytes].into())
        }
        fn memory_written(&self, address: u64) {
            self.say(format!("written {address:#x}"));
        }
    }

    /// Whoever took the textures over is asked in the emulation's place, and answers for it if he panics.
    #[test]
    fn whoever_took_over_is_asked_first() {
        let memory = [0u64; 8];
        let asks: &'static Asks = Box::leak(Box::new(Asks { said: Mutex::default(), at: memory.as_ptr() as usize }));
        HERE.set(Some(asks));
        let range = |first| Range {
            kind: Kind::Whole,
            texinfo: 0,
            class: 0,
            desc: [0; 14],
            first,
            size: 64,
            cpu_read: false,
            shifted: false,
            content: None,
        };
        let handle = mips::hand_out(&range(2));
        assert_eq!((handle, mips::hand_out(&range(13))), (HANDLE | 7, HANDLE));
        mips::set_levels(handle, 1);
        assert!(!mips::wants_reads(handle) && mips::reads_pending(handle));
        mips::not_read(9);
        let at = mips::read_into(handle, 128, 64) as usize;
        mips::issued(handle);
        let part = mips::destination(at + 16, 48);
        assert!(matches!(part, Destination::Buffer(_)));
        mips::landed(part, true);
        assert!(matches!(mips::destination(at + 32, 48), Destination::Refused));
        assert!(matches!(mips::destination(0x1000, 48), Destination::Title));
        assert!(matches!(mips::destination(HANDLE as usize | 7, 48), Destination::Refused));
        mips::release(handle);
        let loaded = mips::hand_out_loaded(&Loaded { texture: 0, desc: [0; 14], memory: at, size: 64, row_prefix_len: 0 });
        assert!(mips::is_loaded(loaded) && !mips::is_loaded(handle));
        mips::field_names(loaded, true);
        assert!(mips::level_image(loaded, 2).is_none() && mips::cpu_image(handle).is_none());
        assert_eq!(mips::memory_start(loaded, 3).as_deref(), Ok(&[3u8, 3, 3][..]));
        // Planes of a video, by the address of their memory.
        crate::texevents::video_written(crate::streamed::Windows { cpu: 0, size: 0, gpu: 0 }, 1, 0, &[(0, 0x5000), (1, 0x7000)]);
        HERE.set(None);
        assert!(!memory_written(0x5000), "nobody took over");
        assert_eq!(*asks.said.lock().unwrap_or_else(|e| e.into_inner()), [
            "hand out from 2",
            "levels of 7 from 1",
            "not read 9",
            "read 64 at 128",
            "issued",
            "landed 48 at 16 of Some(5): true",
            "released 7",
            "loaded 64",
            "the field names it: true",
            "level 2",
            "written 0x5000",
            "written 0x7000",
        ]);
    }
}
