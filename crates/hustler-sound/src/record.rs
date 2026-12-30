//! Recordings of the first voices as sound files, for whoever wants to hear what the decoder gives without the engine's mixing.
//!
//! Off unless the host names a folder. Each file is what one voice decoded, wave after wave, so that a bad seam or a wrong loop can be heard and seen
//! in it. A few files of a second or two are enough for that, and more are not made.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::lock;

const FILES: usize = 32;
/// The samples of a file: with [`FILES`] of them that is four megabytes in all.
const LONGEST: usize = 64 * 1024;

struct Recording {
    file: usize,
    rate: u32,
    samples: Vec<i16>,
}

#[derive(Default)]
struct Recordings {
    /// By the number of the voice.
    now: BTreeMap<usize, Recording>,
    begun: usize,
}

pub struct Recorder {
    folder: PathBuf,
    /// The last file is not finished yet.
    on: AtomicBool,
    recordings: Mutex<Recordings>,
}

impl Recorder {
    pub fn new(folder: PathBuf) -> Recorder {
        Recorder { folder, on: AtomicBool::new(true), recordings: Mutex::default() }
    }

    pub fn begin(&self, voice: usize, rate: u32) {
        if self.on.load(Relaxed) {
            let mut recordings = lock(&self.recordings);
            if recordings.begun < FILES {
                recordings.begun += 1;
                let file = recordings.begun;
                recordings.now.insert(voice, Recording { file, rate, samples: Vec::with_capacity(LONGEST) });
            }
        }
    }

    pub fn add(&self, voice: usize, samples: &[i16]) {
        if self.on.load(Relaxed) {
            let mut recordings = lock(&self.recordings);
            if let Some(recording) = recordings.now.get_mut(&voice) {
                let room = LONGEST - recording.samples.len();
                recording.samples.extend_from_slice(&samples[..samples.len().min(room)]);
                if samples.len() >= room {
                    self.finish(recordings, voice);
                }
            }
        }
    }

    pub fn end(&self, voice: usize) {
        if self.on.load(Relaxed) {
            self.finish(lock(&self.recordings), voice);
        }
    }

    /// Writes the voice's file, on a thread for it: the one that is here has no time for files.
    fn finish(&self, mut recordings: std::sync::MutexGuard<Recordings>, voice: usize) {
        let Some(Recording { file, rate, samples }) = recordings.now.remove(&voice) else {
            return;
        };
        self.on.store(recordings.begun < FILES || !recordings.now.is_empty(), Relaxed);
        drop(recordings);
        let path = self.folder.join(format!("voice {file:02}.wav"));
        let write = move || {
            if let Err(e) = write(&path, rate, &samples) {
                tracing::warn!("sound: {}: {e}", path.display());
            }
        };
        if let Err(e) = std::thread::Builder::new().name("hustler sound file".into()).spawn(write) {
            tracing::warn!("sound: no thread for a recording: {e}");
        }
    }
}

fn write(path: &Path, rate: u32, samples: &[i16]) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(path, wav(rate, samples))
}

/// A sound file of one channel.
fn wav(rate: u32, samples: &[i16]) -> Vec<u8> {
    let bytes = size_of_val(samples) as u32;
    let mut file = Vec::with_capacity(44 + bytes as usize);
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(36 + bytes).to_le_bytes());
    file.extend_from_slice(b"WAVEfmt ");
    // Sixteen bytes of format: plain samples, one channel, samples and bytes a second, bytes and bits of a sample.
    for number in [16, 1 | 1 << 16, rate, rate * 2, 2 | 16 << 16] {
        file.extend_from_slice(&number.to_le_bytes());
    }
    file.extend_from_slice(b"data");
    file.extend_from_slice(&bytes.to_le_bytes());
    samples.iter().for_each(|sample| file.extend_from_slice(&sample.to_le_bytes()));
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_voices_are_written_and_no_more() {
        let folder = std::env::temp_dir().join(format!("hustler-sound-{}", std::process::id()));
        let recorder = Recorder::new(folder.clone());
        for voice in 0..FILES + 3 {
            recorder.begin(voice, 24_000);
            recorder.add(voice, &[voice as i16; 700]);
        }
        // One is longer than a file may be; the others end, one of them twice.
        recorder.add(0, &vec![9; 2 * LONGEST]);
        assert!(recorder.on.load(Relaxed));
        for voice in 0..FILES + 3 {
            recorder.end(voice);
        }
        recorder.end(5);
        assert!(!recorder.on.load(Relaxed));
        let of = |file: usize| folder.join(format!("voice {file:02}.wav"));
        let begun = std::time::Instant::now();
        let bytes = |file| std::fs::metadata(of(file)).map_or(0, |file| file.len() as usize);
        while !((1..=FILES).all(|file| bytes(file) >= 44 + 1400) && bytes(1) == 44 + 2 * LONGEST) {
            assert!(begun.elapsed().as_secs() < 20, "the files are not written");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let file = std::fs::read(of(3)).unwrap();
        assert_eq!((file.len(), &file[..4], &file[44..48]), (44 + 1400, &b"RIFF"[..], &[2, 0, 2, 0][..]));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), FILES);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
