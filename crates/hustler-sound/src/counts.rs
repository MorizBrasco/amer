//! What happened since the last line in the log.
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// A mixer's step: 256 samples at 48 kHz. A reverb block is asked for one step after it was given.
pub const STEP: Duration = Duration::from_nanos(5_333_333);

#[derive(Default)]
pub struct Counts {
    /// Voices begun, and how many there are now.
    pub voices: AtomicU64,
    pub running: AtomicU64,
    pub waves: AtomicU64,
    pub frames: AtomicU64,
    pub frame_time: AtomicU64,
    /// Frames the engine's own thread decoded because none of ours had come by yet.
    pub in_place: AtomicU64,
    /// Updates that left the engine without a sample although its wave was not over.
    pub dry: AtomicU64,
    pub bad_frames: AtomicU64,
    pub packets: AtomicU64,
    pub packet_time: AtomicU64,
    pub bad_packets: AtomicU64,
    pub blocks: AtomicU64,
    pub block_time: AtomicU64,
    /// Blocks that were done later than a step after they were given or not taken at all, and the longest any took from there to its end.
    pub late: AtomicU64,
    pub longest: AtomicU64,
}

pub fn add(count: &AtomicU64, more: u64) {
    count.fetch_add(more, Relaxed);
}

/// Counts one more and the time since `begun`.
pub fn time(count: &AtomicU64, time: &AtomicU64, begun: Instant) {
    add(count, 1);
    add(time, begun.elapsed().as_nanos() as u64);
}

impl Counts {
    pub fn line(&self) -> String {
        let of = |count: &AtomicU64| count.swap(0, Relaxed);
        let ms = |time: &AtomicU64| of(time) as f64 / 1e6;
        let mut line = String::new();
        let _ = write!(
            line,
            "sound: {} voices begun, {} now; {} waves, {} frames in {:.0} ms, {} of them in the mixer, {} rings dry, {} frames bad; ",
            of(&self.voices),
            self.running.load(Relaxed),
            of(&self.waves),
            of(&self.frames),
            ms(&self.frame_time),
            of(&self.in_place),
            of(&self.dry),
            of(&self.bad_frames),
        );
        let _ = write!(
            line,
            "Opus {} packets in {:.0} ms, {} bad; reverb {} blocks in {:.0} ms, {} late, the longest {:.1} ms",
            of(&self.packets),
            ms(&self.packet_time),
            of(&self.bad_packets),
            of(&self.blocks),
            ms(&self.block_time),
            of(&self.late),
            ms(&self.longest),
        );
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_tells_what_happened_since_the_last_one() {
        let counts = Counts::default();
        add(&counts.voices, 3);
        add(&counts.running, 2);
        add(&counts.late, 1);
        let line = counts.line();
        assert!(line.contains("3 voices begun, 2 now") && line.contains("1 late"), "{line}");
        let line = counts.line();
        assert!(line.contains("0 voices begun, 2 now") && line.contains("0 late"), "{line}");
    }
}
