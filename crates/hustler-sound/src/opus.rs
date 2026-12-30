//! The engine's Opus streams: music, radio, speech.
//!
//! The engine has a table of 256 streams: the state each is in, how many bytes its last packet gave, and which of 128 slots it has for the packet
//! on its way (a slot is room for a packet and for its samples; all of them are in one block of memory). It keeps back what its players ask for
//! by itself and gives a stream's next packet only after the samples of the last one were taken. So the packets of a stream are in order whichever
//! thread decodes them, and no stream waits for another.
//!
//! Ours are a decoder for each stream, the decoding ([`decode`] leaves an order for a thread), and the steps from one state to the next
//! ([`results`], which the engine asks for at the beginning of every step of its mixer).
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::time::Instant;

use larp_opus::Decoder;

use crate::counts::{add, time};
use crate::crew::{Haste, Job};
use crate::{Sound, guard, lock, memory, program, sound};

const STREAMS: usize = 256;
const SLOTS: usize = 128;
/// The bytes a slot has for a packet, and for its samples: 20 ms in stereo.
const PACKET: usize = 0x280;
const SAMPLES: usize = FRAMES * 2 * size_of::<f32>();
const FRAMES: usize = 960;
const RATE: u32 = 48_000;
/// What the engine has before each packet of its own.
const HEAD: usize = 2;

/// The states of a stream as the engine counts them. (0: nobody has it.)
const STARTING: u32 = 1;
const RESETTING: u32 = 2;
const ENDING: u32 = 3;
const READY: u32 = 4;
const DECODED: u32 = 5;

/// A stream in the engine's table.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Entry {
    state: u32,
    bytes: u32,
    slot: i32,
}

/// The engine's object for a stream, as much of it as is touched here.
#[repr(C)]
pub struct Object {
    _0: [u8; 0x5B58],
    stream: i32,
}

/// A packet to be decoded.
#[repr(C)]
pub struct Request {
    packet: *const u8,
    bytes: u64,
    _10: u32,
    stream: i32,
    _18: [u32; 2],
    /// How many frames at the beginning of its samples are not wanted.
    drop: u32,
    channels: u8,
}

/// The object's own beginning (object, format, channels, rate): 0 if it failed.
pub type BeginObject = unsafe extern "system" fn(*mut Object, u32, u32, u32) -> u8;
/// Takes a stream nobody has and makes it "starting": its number, or -1.
pub type Take = unsafe extern "system" fn() -> i32;
/// Puts a stream into a state; into "resetting" and "ending" it drops what is still asked for.
pub type Set = unsafe extern "system" fn(i32, u32);
/// Frees a stream's slot; or the stream with it.
pub type Free = unsafe extern "system" fn(i32);

/// The engine's table and the functions of its own that change it.
pub struct Table {
    pub entries: *mut Entry,
    /// Where it looks for the block of all slots, and for whether there is a decoder at all.
    pub memory: *mut *mut u8,
    pub connected: *mut usize,
    pub object: BeginObject,
    pub take: Take,
    pub set: Set,
    pub free_slot: Free,
    pub free: Free,
}

/// The packet on its way: where it is and where its samples go, both in the stream's slot, which it keeps until the samples were taken.
struct Packet {
    data: *const u8,
    bytes: usize,
    samples: *mut f32,
    drop: usize,
    channels: usize,
}

#[derive(Default)]
struct Decoding {
    decoder: Option<Decoder>,
    packet: Option<Packet>,
}

// SAFETY: the slot of a packet on its way is touched by nobody but the thread that has the stream's lock.
unsafe impl Send for Decoding {}

/// Where a stream's packet is.
const NONE: u32 = 0;
const ON_ITS_WAY: u32 = 1;
const DONE: u32 = 2;

#[derive(Default)]
struct Stream {
    way: AtomicU32,
    /// The bytes of samples of the packet that is done.
    bytes: AtomicU32,
    /// The next packet does not go on from the one before.
    anew: AtomicBool,
    decoding: Mutex<Decoding>,
}

pub struct Streams(Vec<Stream>);

impl Streams {
    pub fn new() -> Streams {
        Streams((0..STREAMS).map(|_| Stream::default()).collect())
    }
}

impl Sound {
    /// # Safety
    /// The engine's table, and an object of the engine's.
    unsafe fn begin_stream(&self, table: &Table, object: *mut Object, format: u32, channels: u32, rate: u32) -> bool {
        // SAFETY: by contract.
        unsafe {
            if (table.object)(object, format, channels, rate) == 0 {
                return false;
            }
            let stream = (table.take)();
            (*object).stream = stream;
            let Some(ours) = usize::try_from(stream).ok().and_then(|at| self.streams.0.get(at)) else {
                once!(warn, "sound: the engine has no stream left for Opus");
                return false;
            };
            ours.anew.store(true, Relaxed);
        }
        true
    }

    /// Leaves an order for a stream's next packet.
    ///
    /// # Safety
    /// The engine's table and a request for one of its streams that has a slot.
    unsafe fn give_packet(&self, table: &Table, request: &Request) {
        let Some((at, stream)) = usize::try_from(request.stream).ok().and_then(|at| Some((at, self.streams.0.get(at)?))) else {
            return;
        };
        // SAFETY: by contract; the slot's two parts are inside the block and the packet is as long as it says.
        unsafe {
            let slot = (*table.entries.add(at)).slot;
            let Some(slot) = usize::try_from(slot).ok().filter(|&slot| slot < SLOTS && stream.way.load(Acquire) == NONE) else {
                once!(error, "sound: a packet for stream {at} in slot {slot}, which cannot take one");
                return;
            };
            let block = table.memory.read();
            let data = block.add(slot * PACKET);
            // (One that is longer than its room, which none is, comes out as a bad one.)
            let bytes = (request.bytes as usize).saturating_sub(HEAD).min(PACKET);
            data.copy_from_nonoverlapping(request.packet.add(HEAD), bytes);
            let samples = block.add(SLOTS * PACKET + slot * SAMPLES).cast();
            let (drop, channels) = ((request.drop as usize).min(FRAMES), request.channels.clamp(1, 2) as usize);
            lock(&stream.decoding).packet = Some(Packet { data, bytes, samples, drop, channels });
        }
        stream.way.store(ON_ITS_WAY, Release);
        self.crew.send(Job::Packet(at), Haste::Soon);
    }

    /// A thread's turn: the packet on its way in stream `at`.
    pub fn decode_packet(&self, at: usize) {
        let stream = &self.streams.0[at];
        let mut decoding = lock(&stream.decoding);
        let Decoding { decoder, packet } = &mut *decoding;
        let Some(Packet { data, bytes, samples, drop, channels }) = *packet else {
            return;
        };
        let begun = Instant::now();
        // SAFETY: the slot is this packet's until it is done.
        let (data, samples) = unsafe { (std::slice::from_raw_parts(data, bytes), std::slice::from_raw_parts_mut(samples, FRAMES * channels)) };
        let anew = stream.anew.swap(false, Relaxed);
        if decoder.as_ref().is_none_or(|decoder| decoder.channels() != channels) {
            *decoder = Decoder::new(RATE, channels).ok();
        } else if anew && decoder.as_mut().is_some_and(|decoder| decoder.reset_state().is_err()) {
            *decoder = None;
        }
        // (An empty packet would be taken for a lost one and made up for; it is a bad one.)
        let decoded = decoder.as_mut().filter(|_| bytes > 0).and_then(|decoder| decoder.decode(data, FRAMES, samples).ok());
        let frames = match decoded {
            Some(frames) => {
                samples.copy_within(drop.min(frames) * channels..frames * channels, 0);
                frames.saturating_sub(drop)
            }
            None => {
                add(&self.counts.bad_packets, 1);
                once!(warn, "sound: an Opus packet of {bytes} bytes cannot be decoded: silence in its place");
                samples.fill(0.0);
                FRAMES - drop
            }
        };
        *packet = None;
        self.packet_done(stream, frames * channels);
        time(&self.counts.packets, &self.counts.packet_time, begun);
    }

    /// After an error of ours in the middle of a packet: silence, and a new decoder for the next.
    pub fn give_up_packet(&self, at: usize) {
        let stream = &self.streams.0[at];
        let mut decoding = lock(&stream.decoding);
        decoding.decoder = None;
        if let Some(Packet { samples, drop, channels, .. }) = decoding.packet.take() {
            let count = (FRAMES - drop) * channels;
            // SAFETY: the slot is this packet's until it is done.
            unsafe { samples.write_bytes(0, count) };
            self.packet_done(stream, count);
        }
    }

    /// The last thing done to a packet: from here on the slot is the engine's.
    fn packet_done(&self, stream: &Stream, samples: usize) {
        stream.bytes.store((samples * size_of::<f32>()) as u32, Relaxed);
        stream.way.store(DONE, Release);
    }

    /// Tells the engine what became of its streams.
    ///
    /// # Safety
    /// The engine's table, on the thread that has it.
    unsafe fn results(&self, table: &Table) {
        for (at, stream) in self.streams.0.iter().enumerate() {
            // SAFETY: by contract; there are as many entries.
            let (entry, state) = unsafe { (table.entries.add(at), (*table.entries.add(at)).state) };
            let way = stream.way.load(Acquire);
            // Also a stream that ends or begins anew has its slot until no thread is at it.
            if state == 0 || way == ON_ITS_WAY || (state == READY && way == NONE) {
                continue;
            }
            stream.way.store(NONE, Relaxed);
            let at = at as i32;
            // SAFETY: the engine's own functions, with a stream of its table.
            unsafe {
                match state {
                    STARTING => (table.set)(at, READY),
                    READY => {
                        (*entry).bytes = stream.bytes.load(Relaxed);
                        (table.set)(at, DECODED);
                    }
                    RESETTING => {
                        stream.anew.store(true, Relaxed);
                        (table.free_slot)(at);
                        (table.set)(at, READY);
                    }
                    ENDING => (table.free)(at),
                    _ => {}
                }
            }
        }
    }
}

/// There is no other processor to be reached: the block for the slots, and a sign that there is a decoder.
pub extern "system" fn begin() -> bool {
    guard(false, || {
        let table = program::streams();
        // SAFETY: the engine's places for the two.
        unsafe {
            if table.memory.read().is_null() {
                table.memory.write(memory::zeroed(SLOTS * (PACKET + SAMPLES)));
            }
            let there = !table.memory.read().is_null();
            table.connected.write(there as usize);
            there
        }
    })
}

/// (The block stays: a thread may be at a packet still.)
pub extern "system" fn end() {
    // SAFETY: the engine's place for it.
    guard((), || unsafe { program::streams().connected.write(0) });
}

/// # Safety
/// An object of the engine's for a stream.
pub unsafe extern "system" fn begin_stream(object: *mut Object, format: u32, channels: u32, rate: u32) -> bool {
    // SAFETY: by contract.
    guard(false, || unsafe { sound().begin_stream(&program::streams(), object, format, channels, rate) })
}

/// # Safety
/// As [`begin_stream`].
pub unsafe extern "system" fn reset_stream(object: *mut Object) {
    // SAFETY: by contract.
    guard((), || unsafe { put((*object).stream, RESETTING) });
}

/// # Safety
/// As [`begin_stream`].
pub unsafe extern "system" fn end_stream(object: *mut Object) {
    // SAFETY: by contract.
    guard((), || unsafe { put((*object).stream, ENDING) });
}

/// Into a state that [`results`] will answer. (An object whose beginning failed has no stream.)
fn put(stream: i32, state: u32) {
    if stream >= 0 {
        // SAFETY: the engine's own function, with a stream of its table.
        unsafe { (program::streams().set)(stream, state) };
    }
}

/// # Safety
/// A request of the engine's.
pub unsafe extern "system" fn decode(request: *const Request) {
    // SAFETY: by contract.
    guard((), || unsafe { sound().give_packet(&program::streams(), &*request) });
}

pub extern "system" fn results() {
    // SAFETY: the engine calls it on its mixer's thread.
    guard((), || unsafe { sound().results(&program::streams()) });
}

const _: () = {
    use std::mem::offset_of;
    assert!(size_of::<Entry>() == 12 && offset_of!(Object, stream) == 0x5B58 && PACKET * SLOTS == 0x14000 && SAMPLES == 0x1E00);
    assert!(offset_of!(Request, stream) == 0x14 && offset_of!(Request, drop) == 0x20 && offset_of!(Request, channels) == 0x24);
};

#[cfg(test)]
pub mod testing {
    //! Packets made by the encoder that comes with the library's decoder.
    use std::ffi::{c_int, c_void};

    unsafe extern "C" {
        fn opus_encoder_create(rate: i32, channels: c_int, application: c_int, error: *mut c_int) -> *mut c_void;
        fn opus_encode_float(encoder: *mut c_void, samples: *const f32, frames: c_int, data: *mut u8, room: i32) -> i32;
        fn opus_encoder_destroy(encoder: *mut c_void);
    }

    /// Packets of 20 ms each, every one with the engine's two bytes before it: tones that go up from packet to packet.
    pub fn packets(count: usize, channels: usize, seed: usize) -> Vec<Vec<u8>> {
        const MUSIC: c_int = 2049;
        // SAFETY: the library's interface: the encoder is made, used on this thread and destroyed.
        unsafe {
            let mut error = 0;
            let encoder = opus_encoder_create(48_000, channels as c_int, MUSIC, &mut error);
            assert!(!encoder.is_null() && error == 0);
            let packets = (0..count).map(|n| {
                let wave = |i: usize| {
                    let (at, tone) = ((n * 960 + i / channels) as f32 / 48_000.0, 200.0 + (seed * 90 + n * 7 + i % channels * 300) as f32);
                    0.3 * (at * tone * std::f32::consts::TAU).sin() + 0.1 * (at * tone * 3.0 * std::f32::consts::TAU).sin()
                };
                let samples: Vec<f32> = (0..960 * channels).map(wave).collect();
                let mut packet = vec![0u8; 0x280 + 2];
                let bytes = opus_encode_float(encoder, samples.as_ptr(), 960, packet[2..].as_mut_ptr(), 0x280);
                assert!(bytes > 2, "{bytes}");
                packet.truncate(bytes as usize + 2);
                packet
            });
            let packets = packets.collect();
            opus_encoder_destroy(encoder);
            packets
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::testing::packets;
    use super::*;

    /// The engine's table and its functions as far as the tests need them; one for each thread, for each test has its own.
    struct Engine {
        entries: Vec<Entry>,
        memory: Vec<f32>,
        block: *mut u8,
        slots: Vec<i32>,
        connected: usize,
    }
    thread_local!(static ENGINE: RefCell<Engine> = RefCell::new(Engine {
        entries: vec![Entry { state: 0, bytes: 0, slot: -1 }; STREAMS],
        memory: vec![0.0; SLOTS * (PACKET + SAMPLES) / 4],
        block: std::ptr::null_mut(),
        slots: (0..SLOTS as i32).rev().collect(),
        connected: 1,
    }));
    fn engine<T>(f: impl FnOnce(&mut Engine) -> T) -> T {
        ENGINE.with_borrow_mut(f)
    }
    unsafe extern "system" fn object(_: *mut Object, format: u32, channels: u32, rate: u32) -> u8 {
        ((format, rate) == (0xB, 48_000) && channels > 0) as u8
    }
    unsafe extern "system" fn take() -> i32 {
        engine(|e| {
            let at = e.entries.iter().position(|entry| entry.state == 0)?;
            e.entries[at].state = STARTING;
            Some(at as i32)
        })
        .unwrap_or(-1)
    }
    unsafe extern "system" fn set(stream: i32, state: u32) {
        engine(|e| e.entries[stream as usize].state = state);
    }
    unsafe extern "system" fn free_slot(stream: i32) {
        engine(|e| {
            let slot = std::mem::replace(&mut e.entries[stream as usize].slot, -1);
            if slot >= 0 {
                e.slots.push(slot);
            }
        });
    }
    unsafe extern "system" fn free(stream: i32) {
        // SAFETY: the tests' own.
        unsafe {
            free_slot(stream);
            set(stream, 0);
        }
    }
    fn table() -> Table {
        engine(|e| {
            e.block = e.memory.as_mut_ptr().cast();
            let (entries, memory, connected) = (e.entries.as_mut_ptr(), &raw mut e.block, &raw mut e.connected);
            Table { entries, memory, connected, object, take, set, free_slot, free }
        })
    }

    fn begin(sound: &Sound, table: &Table) -> i32 {
        // SAFETY: numbers.
        let mut object: Box<Object> = unsafe { Box::new(std::mem::zeroed()) };
        // SAFETY: the test's table and object.
        assert!(unsafe { sound.begin_stream(table, &mut *object, 0xB, 2, 48_000) });
        object.stream
    }
    /// As the engine gives a packet: with a slot, and only to a stream that is ready.
    fn give(sound: &Sound, table: &Table, stream: i32, packet: &[u8], drop: u32, channels: u8) {
        engine(|e| {
            assert_eq!(e.entries[stream as usize].state, READY);
            e.entries[stream as usize].slot = e.slots.pop().unwrap();
        });
        let request = Request { packet: packet.as_ptr(), bytes: packet.len() as u64, _10: 0, stream, _18: [0; 2], drop, channels };
        // SAFETY: the test's table, and a packet as long as it says.
        unsafe { sound.give_packet(table, &request) };
    }
    /// The samples of a stream that has some, taken as the engine does: the slot is free then and the stream ready.
    fn samples(stream: i32) -> Option<Vec<f32>> {
        let samples = engine(|e| {
            let Entry { state, bytes, slot } = e.entries[stream as usize];
            (state == DECODED).then(|| e.memory[(SLOTS * PACKET + slot as usize * SAMPLES) / 4..][..bytes as usize / 4].to_vec())
        })?;
        // SAFETY: the tests' own.
        unsafe {
            free_slot(stream);
            set(stream, READY);
        }
        Some(samples)
    }
    fn state(stream: i32) -> u32 {
        engine(|e| e.entries[stream as usize].state)
    }
    fn results(sound: &Sound, table: &Table) {
        // SAFETY: the test's table, on its thread.
        unsafe { sound.results(table) };
    }
    fn work(sound: &Sound) {
        while let Some(job) = sound.crew.take() {
            sound.work(job);
        }
    }
    /// What one decoder makes of the packets.
    fn linear(packets: &[Vec<u8>], channels: usize) -> Vec<Vec<f32>> {
        let mut decoder = Decoder::new(RATE, channels).unwrap();
        let one = |packet: &Vec<u8>| {
            let mut samples = vec![0.0; FRAMES * channels];
            assert_eq!(decoder.decode(&packet[HEAD..], FRAMES, &mut samples).unwrap(), FRAMES);
            samples
        };
        packets.iter().map(one).collect()
    }

    #[test]
    fn streams_go_on_side_by_side_whatever_order_the_threads_take_them_in() {
        let (sound, table) = (Sound::new(None), table());
        let all: Vec<_> = (0..5).map(|n| (n % 2 + 1, packets(12, n % 2 + 1, n))).collect();
        let whole: Vec<_> = all.iter().map(|(channels, packets)| linear(packets, *channels)).collect();
        let streams: Vec<i32> = all.iter().map(|_| begin(&sound, &table)).collect();
        assert!(streams.iter().all(|&stream| state(stream) == STARTING));
        results(&sound, &table);
        for n in 0..12 {
            for (&stream, (channels, packets)) in streams.iter().zip(&all) {
                give(&sound, &table, stream, &packets[n], 0, *channels as u8);
            }
            // Nothing is there before a thread was; then the last one first, and one of them twice.
            results(&sound, &table);
            assert!(streams.iter().all(|&stream| samples(stream).is_none()));
            let mut jobs: Vec<_> = std::iter::from_fn(|| sound.crew.take()).collect();
            jobs.push(jobs[n % 5]);
            jobs.into_iter().rev().for_each(|job| sound.work(job));
            results(&sound, &table);
            for (&stream, whole) in streams.iter().zip(&whole) {
                assert!(samples(stream).unwrap() == whole[n], "packet {n} of stream {stream}");
            }
        }
    }

    #[test]
    fn a_lone_packet_is_decoded_though_no_other_order_wakes_a_thread() {
        let (sound, table): (&'static Sound, _) = (Box::leak(Box::new(Sound::new(None))), table());
        sound.begin();
        let packets = packets(3, 2, 2);
        let stream = begin(sound, &table);
        results(sound, &table);
        for (packet, whole) in packets.iter().zip(linear(&packets, 2)) {
            give(sound, &table, stream, packet, 0, 2);
            assert!(crate::crew::soon(|| {
                results(sound, &table);
                state(stream) == DECODED
            }));
            assert!(samples(stream).unwrap() == whole);
        }
    }

    #[test]
    fn a_stream_begun_anew_forgets_what_was_and_the_packet_on_its_way() {
        let (sound, table) = (Sound::new(None), table());
        let packets = packets(8, 2, 3);
        let whole = linear(&packets, 2);
        let stream = begin(&sound, &table);
        results(&sound, &table);
        for packet in &packets[..3] {
            give(&sound, &table, stream, packet, 0, 2);
            work(&sound);
            results(&sound, &table);
            samples(stream).unwrap();
        }
        // Begun anew with a packet on its way: it stays "resetting", with its slot, until the thread is through with it.
        give(&sound, &table, stream, &packets[3], 0, 2);
        // SAFETY: the tests' own.
        unsafe { set(stream, RESETTING) };
        results(&sound, &table);
        assert_eq!((state(stream), engine(|e| e.slots.len())), (RESETTING, SLOTS - 1));
        work(&sound);
        results(&sound, &table);
        assert_eq!((state(stream), engine(|e| e.slots.len())), (READY, SLOTS));
        // From the beginning, then, as if nothing had been.
        for (packet, whole) in packets.iter().zip(&whole).take(3) {
            give(&sound, &table, stream, packet, 0, 2);
            work(&sound);
            results(&sound, &table);
            assert!(samples(stream).unwrap() == *whole);
        }
        // Ended with a packet on its way, and the same stream once more for another.
        give(&sound, &table, stream, &packets[3], 0, 2);
        // SAFETY: the tests' own.
        unsafe { set(stream, ENDING) };
        results(&sound, &table);
        assert_eq!(state(stream), ENDING);
        work(&sound);
        results(&sound, &table);
        assert_eq!((state(stream), engine(|e| e.slots.len())), (0, SLOTS));
        assert_eq!(begin(&sound, &table), stream);
        results(&sound, &table);
        give(&sound, &table, stream, &packets[0], 0, 2);
        work(&sound);
        results(&sound, &table);
        assert!(samples(stream).unwrap() == whole[0]);
    }

    #[test]
    fn the_first_frames_are_dropped_and_a_bad_packet_is_silence_for_its_length() {
        let (sound, table) = (Sound::new(None), table());
        let packets = packets(4, 2, 1);
        let whole = linear(&packets, 2);
        let stream = begin(&sound, &table);
        results(&sound, &table);
        let decode = |packet: &[u8], drop| {
            give(&sound, &table, stream, packet, drop, 2);
            work(&sound);
            results(&sound, &table);
            samples(stream).unwrap()
        };
        assert!(decode(&packets[0], 312) == whole[0][312 * 2..]);
        assert!(decode(&packets[1], 960).is_empty());
        // 0xFF announces more frames than there are; nothing at all is no packet either.
        for (bad, drop, frames) in [(&[1, 2, 0xFF][..], 0, 960), (&[1, 2], 100, 860)] {
            let silence = decode(bad, drop);
            assert!(silence.len() == frames * 2 && silence.iter().all(|&sample| sample == 0.0));
        }
        // And on with the next.
        assert!(decode(&packets[2], 0) == whole[2]);
        assert_eq!((sound.counts.bad_packets.load(Relaxed), sound.counts.packets.load(Relaxed)), (2, 5));
        // Given up in the middle, it is silence as well, and the stream goes on.
        give(&sound, &table, stream, &packets[3], 60, 2);
        sound.give_up_packet(stream as usize);
        results(&sound, &table);
        assert!(samples(stream).unwrap() == vec![0.0; 900 * 2]);
        work(&sound);
        assert_eq!(state(stream), READY);
    }

    #[test]
    fn when_no_stream_is_left_the_engine_is_told() {
        let (sound, table) = (Sound::new(None), table());
        for _ in 0..STREAMS {
            begin(&sound, &table);
        }
        // SAFETY: numbers.
        let mut object: Box<Object> = unsafe { Box::new(std::mem::zeroed()) };
        // SAFETY: the test's table and object.
        assert!(!unsafe { sound.begin_stream(&table, &mut *object, 0xB, 2, 48_000) });
        assert_eq!(object.stream, -1);
        // Nor does one begin whose own beginning fails.
        // SAFETY: the test's table and object.
        assert!(!unsafe { sound.begin_stream(&table, &mut *object, 5, 2, 48_000) });
        // Such an object is reset and ended all the same.
        put(-1, ENDING);
    }
}
