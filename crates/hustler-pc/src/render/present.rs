//! The end of a frame: which of the engine's contexts ends it, and whether it is time to say something in the log. (What the window shows then:
//! [`super::screen`].)
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use crate::title::get;

/// The graphics context, in the engine's thread-local data.
const CONTEXT: usize = 0x12a8;

pub(super) struct FrameEnd {
    frames: AtomicU64,
    /// Lines in the log every so many frames.
    every: u64,
    began: Instant,
}

impl FrameEnd {
    pub(super) fn new() -> FrameEnd {
        let every = std::env::var("LARP_PC_RENDER_EVERY").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(300);
        FrameEnd { frames: AtomicU64::new(0), every: u64::max(every, 1), began: Instant::now() }
    }

    /// The graphics context of the calling thread.
    pub(super) fn context(&self) -> usize {
        match crate::engine::thread_block() {
            0 => 0,
            // SAFETY: the engine's data of a thread that draws.
            block => unsafe { get::<usize>(block + CONTEXT) },
        }
    }

    /// Whether this frame is one to say something after.
    pub(super) fn says(&self) -> bool {
        (self.frames.fetch_add(1, Relaxed) + 1).is_multiple_of(self.every)
    }

    pub(super) fn line(&self) -> String {
        let frames = self.frames.load(Relaxed);
        format!("{frames} frames, {:.0} s", self.began.elapsed().as_secs_f64())
    }
}
