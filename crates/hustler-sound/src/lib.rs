//! The game's sound on a PC.
//!
//! The engine mixes on the processor and plays through Windows by itself; that stays as it is. Three things it had left to sound hardware of the
//! console: decoding the waves of its sounds (XMA2, [`xma`]), decoding its streams of music and speech (Opus, [`opus`]), and its reverb
//! ([`reverb`]). The engine's own functions that asked the hardware for them are replaced by ours, which do the work on two or three threads
//! ([`crew`]). Two small changes make the engine's way out to Windows safe on a PC: [`endpoint`], and a lock that was not given back.
//!
//! The rule for all of it: the engine's threads never wait for a decoder. They leave an order and take what is there; only when a voice is about to
//! fall silent does the mixer decode a frame itself.
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

/// Says something in the log, the first time only. (The modules below see it because it stands before them.)
macro_rules! once {
    ($level:ident, $($text:tt)+) => {{
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::$level!($($text)+);
        }
    }};
}

mod counts;
mod crew;
mod endpoint;
mod imports;
mod memory;
mod opus;
mod program;
mod record;
mod reverb;
mod xma;

pub use imports::imports;

/// What the library needs from the program around it.
#[derive(Default)]
pub struct Host {
    /// Where recordings of the first voices go, for listening to what the decoder gives; `None` for none.
    pub record: Option<PathBuf>,
}

impl Host {
    /// As the environment says: `LARP_PC_SOUND_RECORD=<folder>`.
    pub fn from_env() -> Host {
        Host { record: std::env::var_os("LARP_PC_SOUND_RECORD").filter(|folder| !folder.is_empty()).map(PathBuf::from) }
    }
}

/// Everything there is one of.
struct Sound {
    crew: crew::Crew,
    voices: xma::Voices,
    streams: opus::Streams,
    rooms: reverb::Rooms,
    counts: counts::Counts,
    record: Option<record::Recorder>,
}

impl Sound {
    fn new(record: Option<PathBuf>) -> Sound {
        Sound {
            crew: crew::Crew::new(),
            voices: xma::Voices::new(),
            streams: opus::Streams::new(),
            rooms: reverb::Rooms::new(),
            counts: counts::Counts::default(),
            record: record.map(record::Recorder::new),
        }
    }
}

static SOUND: OnceLock<Sound> = OnceLock::new();

fn sound() -> &'static Sound {
    SOUND.get_or_init(|| Sound::new(None))
}

/// Puts ours in the place of the engine's functions. The program is compared with the table first, all of it, and not touched if anything in it is
/// different; an error after that (Windows refused the memory) must stop the start, for then a part is ours and a part not.
///
/// # Safety
/// `base` is where the program of this build is mapped, and nothing of it runs yet.
pub unsafe fn install(base: usize, host: Host) -> Result<(), String> {
    if !(is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")) {
        return Err("the sound needs a processor with AVX2 and FMA, as the game itself does".into());
    }
    if let Some(folder) = &host.record {
        tracing::info!("sound: the first voices are recorded in {}", folder.display());
    }
    SOUND.set(Sound::new(host.record)).map_err(|_| "the sound is installed already")?;
    // SAFETY: by contract.
    let count = unsafe { program::install(base) }?;
    tracing::info!("sound: {count} places of the game's program are ours");
    Ok(())
}

/// What happened since it was asked last, for the log, every ten seconds or so.
pub fn line() -> String {
    SOUND.get().map_or_else(|| "sound: not installed".into(), |sound| sound.counts.line())
}

/// Runs ours where the engine called: nothing may unwind into it.
fn guard<T>(otherwise: T, ours: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(ours)).unwrap_or_else(|_| {
        once!(error, "sound: something the engine asked for was left undone after an error of ours");
        otherwise
    })
}

/// (An error of ours in the middle of something is said where it is caught; what the lock guards is still good enough to go on with.)
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn a_folder_for_recordings_is_there_only_if_it_is_named() {
        assert_eq!(Host::default().record, None);
        assert!(Sound::new(None).record.is_none() && Sound::new(Some("folder".into())).record.is_some());
        assert!(line().starts_with("sound: "));
    }

    /// Runs `one` for half a second and longer: how long each took.
    fn each(mut one: impl FnMut()) -> Duration {
        let (begun, mut count) = (Instant::now(), 0);
        while begun.elapsed() < Duration::from_millis(500) {
            one();
            count += 1;
        }
        begun.elapsed() / count
    }

    /// What the three cost, with as many of each a second as were counted in a busy street with the program's older sound.
    /// `cargo test --release -p hustler-sound -- --ignored --nocapture what_the_three_cost`
    #[test]
    #[ignore = "measures; in a release build, with nothing else going on"]
    fn what_the_three_cost() {
        use crate::reverb::convolver::{BLOCK, Convolver, testing::spectra};
        use crate::xma::testing::{Dice, RATE, heavy};
        use crate::xma::wave::Wave;
        let data = heavy(400);
        let mut sum = 0.0;
        let mut say = |what: &str, one: Duration, a_second: f64| {
            let share = one.as_secs_f64() * a_second * 100.0;
            sum += share;
            println!("{what}: {:.1} us each, {a_second} a second: {share:.1} % of a processor", one.as_secs_f64() * 1e6);
        };
        let sound = Sound::new(None);
        let (mut heard, mut number) = (0, -1);
        let frame = each(|| {
            if number < 0 {
                let wave = Wave::new(0, 400 * 512, None);
                // SAFETY: the data stay.
                number = unsafe { sound.queue_in_voice(None, 0, wave, &*data, RATE, RATE) }.unwrap();
            }
            while let Some(job) = sound.crew.take() {
                sound.work(job);
            }
            heard += sound.take_from_voice(number, 512, |_| {});
            if heard == 400 * 512 {
                sound.wave_over(number);
                (heard, number) = (0, -1);
            }
        });
        say("a frame of a wave", frame, 6000.0);
        let mut beginnings = 0;
        let begin = each(|| {
            beginnings += 1;
            let wave = Wave::new(512 * (beginnings % 300), 400 * 512, None);
            // SAFETY: the data stay.
            let number = unsafe { sound.queue_in_voice(None, 0, wave, &*data, RATE, RATE) }.unwrap();
            sound.work(sound.crew.take().unwrap());
            sound.stop_voice(number);
            while let Some(job) = sound.crew.take() {
                sound.work(job);
            }
        });
        say("a wave begun in its middle, with its first frame", begin, 375.0);
        let packets = opus::testing::packets(200, 2, 1);
        let mut decoder = larp_opus::Decoder::new(48_000, 2).unwrap();
        let (mut samples, mut at) = (vec![0.0; 1920], 0);
        let packet = each(|| {
            decoder.decode(&packets[at % packets.len()][2..], 960, &mut samples).unwrap();
            at += 1;
        });
        say("an Opus packet in stereo", packet, 7000.0);
        println!("(packets of {} bytes)", packets.iter().map(|packet| packet.len()).sum::<usize>() / packets.len());
        let mut dice = Dice(5);
        let response = spectra(&(0..233 * BLOCK).map(|_| dice.below(1000) as f32 * 1e-6).collect::<Vec<_>>());
        let mut block = [0.25; BLOCK];
        let mut convolver = Convolver::new();
        convolver.begin(response.len());
        let one = each(|| {
            // SAFETY: a processor as the game needs it.
            let echo = unsafe { convolver.block(&response, &block, [1.0; 2]) };
            block[0] = echo[5].clamp(-1.0, 1.0);
        });
        say("a block of a reverb of five seconds", one, 467.0);
        println!("in all: {sum:.0} % of one processor");
    }

    /// What the engine's own thread pays for a hundred voices in each step of its mixer, with our threads at work.
    /// `cargo test --release -p hustler-sound -- --ignored --nocapture what_the_mixer_pays`
    #[test]
    #[ignore = "measures; in a release build, with nothing else going on"]
    fn what_the_mixer_pays() {
        use crate::xma::testing::{RATE, heavy};
        use crate::xma::wave::Wave;
        let sound: &'static Sound = Box::leak(Box::new(Sound::new(None)));
        sound.begin();
        let data = heavy(400);
        // SAFETY: the data stay as long as the program.
        let begin = |_| unsafe { sound.queue_in_voice(None, 0, Wave::new(0, 400 * 512, Some(512)), &*data, RATE, RATE) }.unwrap();
        let voices: Vec<i32> = (0..100).map(begin).collect();
        std::thread::sleep(Duration::from_millis(50));
        // Once with nothing between one voice and the next, and once with ten microseconds, for the mixer has something to do with each.
        for between in [0, 10].map(Duration::from_micros) {
            let (mut spent, mut longest, mut missing) = (Duration::ZERO, Duration::ZERO, 0);
            const STEPS: u32 = 600;
            for _ in 0..STEPS {
                let step = Instant::now();
                for &voice in &voices {
                    let begun = Instant::now();
                    missing += (sound.take_from_voice(voice, 256, |_| {}) < 256) as u32;
                    let took = begun.elapsed();
                    (spent, longest) = (spent + took, longest.max(took));
                    while begun.elapsed() < between {}
                }
                std::thread::sleep(counts::STEP.saturating_sub(step.elapsed()));
            }
            let (step, longest) = (spent.as_secs_f64() * 1e6 / STEPS as f64, longest.as_secs_f64() * 1e6);
            println!("{between:?} between: a step with 100 voices {step:.0} us, the longest voice {longest:.0} us, {missing} times too few samples");
            println!("{}", sound.counts.line());
        }
        voices.iter().for_each(|&voice| sound.stop_voice(voice));
    }
}
