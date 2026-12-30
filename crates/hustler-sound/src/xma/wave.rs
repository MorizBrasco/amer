//! A wave of the engine's on its way through the decoder: which frame comes next, and which of its samples are to be heard.
//!
//! A wave is XMA2 of one channel: packets of 2 KiB, and in them frames of 512 samples each, a frame often from the end of one packet into the next.
//! The engine counts in the decoder's samples from the beginning of the wave's data, so sample `n` is in frame `n / 512`.
//!
//! All 512 samples of a frame mix its own sound with that of the frame before it. A start or a jump into the middle of the data therefore
//! decodes the frame before first and throws it away: what follows is then, to the bit, what a run from the beginning gives. Frame 0 has none
//! before it. It takes what the decoder holds: the end of the wave before, if this one was queued behind it (a long sound comes in pieces, one
//! wave each), or the end of the loop.
use std::ops::Range;

use larp_formats::xma;

pub const FRAME: usize = xma::FRAME_SAMPLES;
const SAMPLES: u32 = FRAME as u32;
const HEADER_BITS: usize = 32;
/// The bits of a frame's length, which is its beginning.
const LENGTH_BITS: usize = 15;
/// The length that says that there is no frame.
const NO_FRAME: usize = 0x7FFF;
/// What a packet's header says of the packet's kind when it is XMA2.
const XMA2: u8 = 1;

/// The packets of the wave (a packet may tell how many of others' follow it): where each begins and how many frames begin in it, or `None`
/// for one that is not XMA2.
fn packets(data: &[u8]) -> impl Iterator<Item = Option<(usize, u32)>> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let start = at;
        let head = data.get(start..start + 4)?;
        at += (1 + head[3] as usize) * xma::PACKET_BYTES;
        Some((head[2] & 7 == XMA2).then_some((start, head[0] as u32 >> 2)))
    })
}

/// How many samples the wave has, `None` if a packet of it is not XMA2.
pub fn samples(data: &[u8]) -> Option<u32> {
    let mut frames = 0;
    for packet in packets(data) {
        frames += packet?.1;
    }
    Some(frames * SAMPLES)
}

/// The bit at which frame `frame` begins.
fn find(data: &[u8], frame: u32) -> Option<usize> {
    let mut first = 0;
    for packet in packets(data) {
        let (start, frames) = packet?;
        if frame < first + frames {
            let head = &data[start..start + 4];
            let past_the_last_ones = (head[0] as usize & 3) << 13 | (head[1] as usize) << 5 | head[2] as usize >> 3;
            let mut bit = start * 8 + HEADER_BITS + past_the_last_ones;
            for _ in first..frame {
                bit += length(data, bit)?;
            }
            return Some(bit);
        }
        first += frames;
    }
    None
}

/// The length in bits of the frame that begins at `bit`.
fn length(data: &[u8], bit: usize) -> Option<usize> {
    let bytes = data.get(bit / 8..bit / 8 + 3)?;
    let bits = (bytes[0] as usize) << 16 | (bytes[1] as usize) << 8 | bytes[2] as usize;
    let length = bits >> (24 - LENGTH_BITS - bit % 8) & 0x7FFF;
    (LENGTH_BITS + 1..NO_FRAME).contains(&length).then_some(length)
}

/// What the decoding of a frame needs besides the decoder; kept, so that it is not made anew for each.
#[derive(Default)]
pub struct Work {
    bits: Vec<u8>,
    /// The samples of the last frame.
    pub samples: Vec<i16>,
}

/// How the wave comes to its next frame.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// It has not begun.
    Begins,
    /// From the end of the loop.
    Jumps,
    /// From the frame before.
    GoesOn,
}

pub struct Wave {
    /// The next sample to be heard, and one past the last before the wave is over or begins again.
    next: u32,
    end: u32,
    /// Where it goes on from `end`, if it does not end there.
    again: Option<u32>,
    way: Way,
    /// The bit at which the next frame begins.
    at: Option<usize>,
    cursor: xma::PacketCursor,
    /// The last frame looked for and the bit it begins at: a loop looks for the same one each time.
    found: Option<(u32, usize)>,
}

impl Wave {
    /// The samples from `begin` to `end`; with `again`, from there to `end` over and over after that.
    pub fn new(begin: u32, end: u32, again: Option<u32>) -> Wave {
        // A loop without a sample would never get anywhere.
        let again = again.filter(|&again| again < end);
        let next = if begin < end { begin } else { again.unwrap_or(begin) };
        Wave { next, end, again, way: Way::Begins, at: None, cursor: Default::default(), found: None }
    }

    /// Nothing of it is left to decode.
    pub fn over(&self) -> bool {
        self.next >= self.end && self.again.is_none()
    }

    /// Decodes the next frame of the wave (which is not over), whose data are `data`: which of [`Work::samples`] are to be heard, and whether the
    /// frame was whole. A broken or missing one gives silence for its length. `follows`: the decoder comes from the end of the wave before.
    pub fn decode(&mut self, data: &[u8], decoder: &mut xma::Decoder, follows: bool, work: &mut Work) -> (Range<usize>, bool) {
        let frame = self.next / SAMPLES;
        if self.way != Way::GoesOn {
            self.cursor = Default::default();
            if frame > 0 {
                decoder.reset();
                self.at = self.look_for(data, frame - 1);
                self.frame(data, decoder, work);
            } else {
                if self.way == Way::Begins && !follows {
                    decoder.reset();
                }
                self.at = self.look_for(data, 0);
            }
            self.way = Way::GoesOn;
        }
        if self.at.is_none() {
            // The frame before was broken, and with it the way to this one.
            self.at = find(data, frame);
        }
        let good = self.frame(data, decoder, work);
        let from = self.next % SAMPLES;
        let to = SAMPLES.min(self.end - frame * SAMPLES);
        self.next += to - from;
        if self.next == self.end
            && let Some(again) = self.again
        {
            (self.next, self.way) = (again, Way::Jumps);
        }
        (from as usize..to as usize, good)
    }

    fn look_for(&mut self, data: &[u8], frame: u32) -> Option<usize> {
        if let Some((known, bit)) = self.found
            && known == frame
        {
            return Some(bit);
        }
        let bit = find(data, frame)?;
        self.found = Some((frame, bit));
        Some(bit)
    }

    /// Decodes the frame at `at` and goes on to the one after it.
    fn frame(&mut self, data: &[u8], decoder: &mut xma::Decoder, work: &mut Work) -> bool {
        work.samples.clear();
        let read = self.at.and_then(|at| xma::read_frame_into_with_cursor(data, at, &mut work.bits, &mut self.cursor));
        self.at = read.and_then(|frame| frame.next);
        match read {
            Some(frame) => decoder.decode(&work.bits, frame.bits, &mut work.samples).is_ok(),
            None => {
                decoder.reset();
                work.samples.resize(FRAME, 0);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{RATE, linear, stream};
    use super::*;

    /// All that is heard of `wave`, `most` samples at the most.
    fn play(wave: &mut Wave, data: &[u8], decoder: &mut xma::Decoder, follows: bool, most: usize) -> Vec<i16> {
        let mut work = Work::default();
        let mut heard = Vec::new();
        let mut follows = follows;
        while !wave.over() && heard.len() < most {
            let (range, good) = wave.decode(data, decoder, follows, &mut work);
            assert!(good, "a broken frame after {} samples", heard.len());
            follows = false;
            heard.extend_from_slice(&work.samples[range]);
        }
        heard
    }

    fn alone(data: &[u8], begin: u32, end: u32) -> Vec<i16> {
        play(&mut Wave::new(begin, end, None), data, &mut xma::Decoder::new(1, RATE), false, usize::MAX)
    }

    #[test]
    fn every_frame_is_found_where_a_run_from_the_beginning_meets_it() {
        let data = stream(100, 1);
        let mut at = find(&data, 0);
        let mut bits = Vec::new();
        for frame in 0..100 {
            assert_eq!(find(&data, frame), at, "frame {frame}");
            at = xma::read_frame_into(&data, at.unwrap(), &mut bits).unwrap().next;
        }
        assert_eq!((find(&data, 100), at), (None, None));
        assert_eq!(samples(&data), Some(100 * 512));
    }

    #[test]
    fn a_wave_gives_the_very_samples_it_was_asked_for() {
        let data = stream(40, 2);
        let whole = linear(&data);
        assert_eq!(whole.len(), 40 * 512);
        // From the beginning, from the middle of a frame early and late, from a frame's first and last sample, a few samples only.
        for (begin, end) in [(0, 20480), (0x100, 0x380), (512, 20480), (5000, 20001), (7 * 512, 9 * 512), (8 * 512 - 1, 8 * 512 + 1), (700, 701)] {
            assert!(alone(&data, begin, end) == whole[begin as usize..end as usize], "{begin}..{end}");
        }
        assert!(alone(&data, 900, 900).is_empty() && alone(&data, 900, 800).is_empty());
    }

    #[test]
    fn packets_of_others_in_between_are_passed_over() {
        let data = stream(40, 7);
        let (whole, spread) = (linear(&data), super::super::testing::spread(&data));
        assert!(spread.len() > data.len());
        assert_eq!(samples(&spread), Some(40 * 512));
        for (begin, end) in [(0, 40 * 512), (33 * 512 + 100, 40 * 512)] {
            assert!(alone(&spread, begin, end) == whole[begin as usize..end as usize], "{begin}..{end}");
        }
    }

    #[test]
    fn a_loop_plays_its_last_sample_and_goes_on_with_its_first() {
        let data = stream(30, 3);
        let whole = linear(&data);
        for (begin, first, end) in [(0, 6 * 512 + 384, 21 * 512), (0x180, 5 * 512, 5 * 512 + 128), (9000, 1000, 9100), (640, 640, 1664)] {
            let heard = play(&mut Wave::new(begin, end, Some(first)), &data, &mut xma::Decoder::new(1, RATE), false, 30_000);
            let mut at = begin;
            for (n, &sample) in heard.iter().enumerate() {
                assert_eq!(sample, whole[at as usize], "sample {n} of the loop {first}..{end} from {begin}, which is {at} of the wave");
                at = if at + 1 == end { first } else { at + 1 };
            }
        }
    }

    #[test]
    fn a_loop_to_the_first_frame_goes_on_from_the_loops_end() {
        let data = stream(12, 4);
        let (first, end) = (128u32, 12 * 512);
        let heard = play(&mut Wave::new(0, end, Some(first)), &data, &mut xma::Decoder::new(1, RATE), false, 12 * 512 + 512);
        // The same by hand: all twelve frames, then the first once more with what the decoder holds.
        let mut decoder = xma::Decoder::new(1, RATE);
        let (mut by_hand, mut bits) = (Vec::new(), Vec::new());
        for frame in (0..12).chain([0]) {
            let read = xma::read_frame_into(&data, find(&data, frame).unwrap(), &mut bits).unwrap();
            decoder.decode(&bits, read.bits, &mut by_hand).unwrap();
        }
        by_hand.drain(12 * 512..12 * 512 + first as usize);
        assert!(heard[..by_hand.len()] == by_hand[..]);
    }

    #[test]
    fn a_sound_in_two_waves_is_the_sound_in_one() {
        let data = stream(48, 5);
        let whole = linear(&data);
        // Cut where a packet begins with a frame of its own, as the engine's pieces are.
        let cut = (1..data.len() / 2048).find(|p| data[p * 2048] & 3 == 0 && data[p * 2048 + 1] == 0 && data[p * 2048 + 2] >> 3 == 0);
        let (one, two) = data.split_at(cut.expect("a packet that begins with a frame") * 2048);
        let mut decoder = xma::Decoder::new(1, RATE);
        let mut heard = play(&mut Wave::new(0, samples(one).unwrap(), None), one, &mut decoder, false, usize::MAX);
        let seam = heard.len();
        heard.extend(play(&mut Wave::new(0, samples(two).unwrap(), None), two, &mut decoder, true, usize::MAX));
        assert!(heard == whole);
        // Without what the decoder holds from the first, the second begins with another sound.
        let cold = alone(two, 0, 512);
        assert!(cold[..] != whole[seam..seam + 512]);
    }

    #[test]
    fn a_broken_wave_gives_silence_for_its_length() {
        let mut data = stream(40, 6);
        let whole = linear(&data);
        // One frame's length becomes nonsense: that one is silent, and with it the one after it is another; the rest is as it was.
        let bit = find(&data, 9).unwrap();
        for bit in bit..bit + LENGTH_BITS {
            data[bit / 8] &= !(0x80 >> (bit % 8));
        }
        let mut wave = Wave::new(0, 40 * 512, None);
        let (mut heard, mut bad, mut work, mut decoder) = (Vec::new(), 0, Work::default(), xma::Decoder::new(1, RATE));
        while !wave.over() {
            let (range, good) = wave.decode(&data, &mut decoder, false, &mut work);
            bad += !good as usize;
            heard.extend_from_slice(&work.samples[range]);
        }
        assert_eq!(heard.len(), whole.len());
        assert!(heard[..9 * 512] == whole[..9 * 512] && heard[9 * 512..10 * 512].iter().all(|&s| s == 0));
        // (The frames that begin in the same packet after the broken one cannot be found any more.)
        assert!((1..16).contains(&bad), "{bad} frames were lost");
        let good_again = (9 + bad + 1) * 512;
        assert!(heard[good_again..] == whole[good_again..]);
        // No packet at all.
        assert_eq!(samples(&[0xFF; 4096]), None);
        assert_eq!(samples(&[]), Some(0));
        let mut nothing = Wave::new(100, 1500, None);
        let mut heard = 0;
        while !nothing.over() {
            let (range, good) = nothing.decode(&[0xFF; 4096], &mut decoder, false, &mut work);
            assert!(!good && work.samples[range.clone()].iter().all(|&s| s == 0));
            heard += range.len();
        }
        assert_eq!(heard, 1400);
    }
}
