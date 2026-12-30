//! Small XMA2 waves for the tests: real packets and frames, written bit by bit, with another sound in every frame.
use larp_formats::xma;

pub const RATE: u32 = 48_000;
const PACKET_BITS: usize = xma::PACKET_BYTES * 8;
/// The bounds of the codec's bands in hertz, as far as 24 kHz.
const BANDS: [usize; 25] =
    [100, 200, 300, 400, 510, 630, 770, 920, 1080, 1270, 1480, 1720, 2000, 2320, 2700, 3150, 3700, 4400, 5300, 6400, 7700, 9500, 12000, 15500, 20675];
/// Codes of the second table of coefficients: a one after 0 to 6 zeros (code, bits), and the end.
const ONES: [(u32, usize); 7] = [(0, 2), (2, 3), (8, 4), (14, 4), (25, 5), (47, 6), (55, 6)];
const END: (u32, usize) = (127, 7);

/// Numbers that look random and are the same every time.
pub struct Dice(pub u64);

impl Dice {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() >> 11) as usize % n
    }
}

/// Data where the engine keeps waves: at a multiple of 2 KiB.
#[repr(align(2048))]
#[derive(Clone, Copy)]
struct Packet([u8; xma::PACKET_BYTES]);
pub struct Aligned(Vec<Packet>);

impl std::ops::Deref for Aligned {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: the packets are bytes, one after the other.
        unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast(), self.0.len() * xma::PACKET_BYTES) }
    }
}
impl std::ops::DerefMut for Aligned {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above.
        unsafe { std::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast(), self.0.len() * xma::PACKET_BYTES) }
    }
}

fn put(bits: &mut Vec<bool>, value: u32, count: usize) {
    bits.extend((0..count).rev().map(|bit| value >> bit & 1 != 0));
}

/// How many bands a frame at [`RATE`] has.
fn bands() -> usize {
    let mut last = 0;
    let mut count = 0;
    for hertz in BANDS {
        let bound = (512 * 2 * hertz / RATE as usize + 2) & !3;
        if last < 512 && bound > last {
            (last, count) = (bound, count + 1);
        }
    }
    // The last band ends where the frame does.
    if last < 512 { count + 1 } else { count }
}

/// A frame of one channel with `ones` coefficients that are not zero, `least` bits long or longer.
fn frame(dice: &mut Dice, ones: usize, least: usize) -> Vec<bool> {
    let mut bits = Vec::new();
    put(&mut bits, 0, 15);
    // One subframe, no gain, no trimming, no filling, the reserved bit; the channel has coefficients, none of them in groups.
    put(&mut bits, 0b10, 2);
    put(&mut bits, 0, 8 + 1 + 2);
    put(&mut bits, 1, 1);
    put(&mut bits, 1 << 8, 9);
    put(&mut bits, dice.below(12) as u32, 6);
    // Scale factors in steps of one, the same in every band.
    put(&mut bits, 0, 2);
    put(&mut bits, u32::MAX, bands());
    put(&mut bits, 1, 1);
    for _ in 0..ones {
        let (code, length) = ONES[dice.below(ONES.len())];
        put(&mut bits, code, length);
        put(&mut bits, dice.below(2) as u32, 1);
    }
    put(&mut bits, END.0, END.1);
    // "No more frames", and nothing until the frame is long enough.
    put(&mut bits, 0, 1);
    bits.resize(bits.len().max(least), false);
    let length = bits.len();
    for bit in 0..15 {
        bits[bit] = length >> (14 - bit) & 1 != 0;
    }
    bits
}

/// A wave of `frames` frames, some of which go from one packet into the next.
pub fn stream(frames: usize, seed: u64) -> Aligned {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    packed((0..frames).map(|_| {
        let (ones, least) = (20 + dice.below(80), 600 + dice.below(2400));
        frame(&mut dice, ones, least)
    }))
}

/// One as heavy as the engine's at its best quality, for measuring.
pub fn heavy(frames: usize) -> Aligned {
    let mut dice = Dice(99);
    packed((0..frames).map(|_| frame(&mut dice, 160, 0)))
}

fn packed(frames: impl Iterator<Item = Vec<bool>>) -> Aligned {
    let mut packets: Vec<Packet> = Vec::new();
    let mut heads: Vec<(u32, usize)> = Vec::new();
    let mut at = PACKET_BITS;
    let mut dice = Dice(7);
    for bits in frames {
        // Now and then the rest of a packet stays empty and the next one begins with a frame, as where a long sound is cut into pieces.
        if at == PACKET_BITS || heads.last().is_some_and(|head| head.0 == 63) || dice.below(12) == 0 {
            packets.push(Packet([0; xma::PACKET_BYTES]));
            heads.push((0, 0));
            at = 32;
        }
        heads.last_mut().unwrap().0 += 1;
        for (n, bit) in bits.iter().enumerate() {
            if at == PACKET_BITS {
                packets.push(Packet([0; xma::PACKET_BYTES]));
                heads.push((0, bits.len() - n));
                at = 32;
            }
            packets.last_mut().unwrap().0[at / 8] |= (*bit as u8) << (7 - at % 8);
            at += 1;
        }
    }
    for (packet, (frames, first)) in packets.iter_mut().zip(heads) {
        packet.0[..4].copy_from_slice(&(frames << 26 | (first as u32) << 11 | 1 << 8).to_be_bytes());
    }
    Aligned(packets)
}

/// The same wave with foreign packets between its own, one after the second, two after the third and so on, as where several channels take turns.
pub fn spread(wave: &Aligned) -> Aligned {
    let foreign = |n: usize| n % 3;
    let packets = wave.0.iter().enumerate().flat_map(|(n, packet)| {
        let mut own = *packet;
        own.0[3] = foreign(n) as u8;
        std::iter::once(own).chain((0..foreign(n)).map(|_| Packet([0xFF; xma::PACKET_BYTES])))
    });
    Aligned(packets.collect())
}

/// The whole wave, decoded from its beginning by the decoder alone.
pub fn linear(data: &[u8]) -> Vec<i16> {
    let mut decoder = xma::Decoder::new(1, RATE);
    let (mut samples, mut bits) = (Vec::new(), Vec::new());
    let mut at = Some(32);
    while let Some(start) = at {
        let frame = xma::read_frame_into(data, start, &mut bits).expect("a frame");
        decoder.decode(&bits, frame.bits, &mut samples).expect("a frame that decodes");
        at = frame.next;
    }
    samples
}
