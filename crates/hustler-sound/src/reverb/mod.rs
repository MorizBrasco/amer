//! The engine's reverb.
//!
//! For each room whose echo it wants the engine begins a stream here with the room's response, and gives it the sound to be echoed in blocks of
//! 1,024 samples, the next one only after the last is done. It looks for a block's echo in the very next step of its mixer, five milliseconds
//! later, by comparing two numbers in a small record of ours ([`Status`]); if it is not there, the room is silent for a step and it looks again. So a
//! block goes before anything else our threads have to do.
pub mod convolver;

use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering::*};
use std::time::Instant;

use convolver::{BLOCK, Convolver, PART};

use crate::counts::{STEP, add, time};
use crate::crew::{Haste, Job};
use crate::{Sound, guard, lock, sound};

/// As many as the engine asks room for.
const ROOMS: usize = 128;
/// What the engine asks for: a convolution. (There are other kinds, which this build never uses.)
const CONVOLUTION: u32 = 1;
/// The first word of a last part of a response that is no response.
const MARK: u32 = 0xFFFF_ACE1;

/// What the engine reads of a room by itself: the number of the last block given and of the last one done, and whether something went wrong.
#[repr(C)]
#[derive(Default)]
pub struct Status {
    given: AtomicU32,
    done: AtomicU32,
    _8: u32,
    error: AtomicI32,
}

/// A room as the engine describes it.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct Description {
    kind: u32,
    _options: u32,
    frames: u32,
    channels: u32,
    floats: u32,
    response: *const f32,
}

/// A block of the room's sound: its strength at the first and past the last sample, where it is, and where its echo goes (it may be the same place).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Block {
    gains: [f32; 2],
    sound: *const f32,
    echo: *mut f32,
    _18: u64,
}

struct Work {
    /// The response's parts, a copy; none for a room that stays silent. (The console's part for sound took one as well: the engine gives the
    /// response's memory to others as soon as the room has done its first block.)
    response: Vec<[f32; PART]>,
    /// The floats of a block: more than [`BLOCK`] only where there is no echo.
    floats: usize,
    /// The block on its way, its number, and when it was given.
    block: Option<(Block, u32, Instant)>,
    /// The room has had no block yet: the convolver is still as the last one left it.
    anew: bool,
    convolver: Convolver,
}

// SAFETY: the pointers are those of the block on its way: the engine's memory, which stays until the room has ended, and is touched only under the
// room's lock.
unsafe impl Send for Work {}

struct Room {
    status: Status,
    work: Mutex<Work>,
}

pub struct Rooms {
    all: Vec<Room>,
    free: Mutex<Vec<usize>>,
    /// How many were begun: each has its number, which the engine keeps its buffers by.
    begun: AtomicI32,
}

impl Rooms {
    pub fn new() -> Rooms {
        let work = || Work { response: Vec::new(), floats: 0, block: None, anew: true, convolver: Convolver::new() };
        let all = (0..ROOMS).map(|_| Room { status: Status::default(), work: Mutex::new(work()) }).collect();
        Rooms { all, free: Mutex::new((0..ROOMS).rev().collect()), begun: AtomicI32::new(0) }
    }
}

/// What the engine knows a room of ours by: never 0, which is none for it.
type Handle = usize;

impl Sound {
    /// A room, its number and its handle. `None` when there is none left.
    ///
    /// # Safety
    /// The response is as long as it says.
    unsafe fn begin_room(&self, of: Description) -> Option<(i32, Handle, *const Status)> {
        let Some(at) = lock(&self.rooms.free).pop() else {
            once!(error, "sound: no reverb is left for another room");
            return None;
        };
        let room = &self.rooms.all[at];
        let Description { kind, frames, channels, floats, response, .. } = of;
        let mut work = lock(&room.work);
        if (kind, frames as usize, channels) != (CONVOLUTION, BLOCK, 1) || response.is_null() {
            once!(warn, "sound: a reverb of kind {kind} with {frames} frames of {channels} channels stays silent");
        } else {
            // SAFETY: as long as it says, by contract.
            let parts = unsafe { std::slice::from_raw_parts(response.cast::<[f32; PART]>(), floats as usize / PART) };
            work.response.extend_from_slice(match parts {
                [parts @ .., last] if last[0].to_bits() == MARK => parts,
                _ => parts,
            });
        }
        (work.block, work.anew) = (None, true);
        work.floats = (frames.min(1 << 16) * channels.min(8)) as usize;
        for number in [&room.status.given, &room.status.done] {
            number.store(0, Relaxed);
        }
        room.status.error.store(0, Relaxed);
        Some((self.rooms.begun.fetch_add(1, Relaxed), at + 1, &raw const room.status))
    }

    /// When this returns nobody touches the room's blocks any more, and nobody will.
    fn leave_blocks(&self, handle: Handle) {
        if let Some(room) = handle.checked_sub(1).and_then(|at| self.rooms.all.get(at)) {
            // (At the most as long as it takes to compute one block, if a thread is at this very room.)
            lock(&room.work).block = None;
        }
    }

    fn end_room(&self, handle: Handle) {
        if let Some(at) = handle.checked_sub(1)
            && let Some(room) = self.rooms.all.get(at)
        {
            let mut work = lock(&room.work);
            work.block = None;
            // (Its memory stays for the next room that is begun here.)
            work.response.clear();
            drop(work);
            lock(&self.rooms.free).push(at);
        }
    }

    /// Leaves an order for a block: its number, or `None` if the room has one on its way still.
    ///
    /// # Safety
    /// The block's memory is left alone until it is done or the room has ended.
    unsafe fn give_block(&self, handle: Handle, block: Block) -> Option<u32> {
        let at = handle.checked_sub(1)?;
        let Room { status, work } = self.rooms.all.get(at)?;
        let number = status.given.load(Relaxed);
        if status.done.load(Acquire) != number {
            add(&self.counts.late, 1);
            return None;
        }
        let number = number.wrapping_add(1);
        lock(work).block = Some((block, number, Instant::now()));
        status.given.store(number, Relaxed);
        self.crew.send(Job::Block(at), Haste::Now);
        Some(number)
    }

    /// A thread's turn: the block on its way in room `at`.
    pub fn compute_block(&self, at: usize) {
        let room = &self.rooms.all[at];
        let mut work = lock(&room.work);
        let begun = Instant::now();
        let Work { response, floats, block, anew, convolver } = &mut *work;
        let Some((Block { gains, sound, echo, .. }, number, given)) = *block else {
            return;
        };
        if std::mem::take(anew) {
            // (Here and not when the room begins, for that is on the engine's thread, and with a long response it takes a quarter of a millisecond.)
            convolver.begin(response.len());
        }
        // SAFETY: the block is there until the room has ended, and that waits for the lock. Installing made sure of the processor.
        unsafe {
            if response.is_empty() {
                echo.write_bytes(0, *floats);
            } else {
                let echoed = convolver.block(response, &sound.cast::<[f32; BLOCK]>().read(), gains);
                if echoed.iter().all(|x| x.is_finite()) {
                    echo.cast::<[f32; BLOCK]>().write(*echoed);
                } else {
                    // One of these in the engine's mixer, and nothing is to be heard any more, for good.
                    once!(warn, "sound: an echo that is no number: the room is silent and begins anew");
                    echo.write_bytes(0, *floats);
                    *anew = true;
                }
            }
        }
        *block = None;
        time(&self.counts.blocks, &self.counts.block_time, begun);
        let took = given.elapsed();
        add(&self.counts.late, (took > STEP) as u64);
        self.counts.longest.fetch_max(took.as_nanos() as u64, Relaxed);
        room.status.done.store(number, Release);
    }

    /// After an error of ours in the middle of a block: silence, and on with the next.
    pub fn give_up_block(&self, at: usize) {
        let room = &self.rooms.all[at];
        let mut work = lock(&room.work);
        if let Some((block, number, _)) = work.block.take() {
            // SAFETY: the block is there until the room has ended, and that waits for the lock.
            unsafe { block.echo.write_bytes(0, work.floats) };
            room.status.done.store(number, Release);
        }
    }
}

/// The engine's mixer, as much of it as is touched here.
#[repr(C)]
pub struct Mixer {
    _0: [u8; 0x488],
    /// Not 0 while there is a reverb.
    reverb: usize,
}

/// There is no other processor to be reached: only a sign that there is one.
///
/// # Safety
/// The engine's mixer.
pub unsafe extern "system" fn begin(mixer: *mut Mixer, _longest: u32) -> bool {
    // SAFETY: by contract.
    unsafe { (*mixer).reverb = 1 };
    true
}

pub extern "system" fn end(_reverb: usize) {}

/// # Safety
/// A description of the engine's, and room for the two answers.
pub unsafe extern "system" fn begin_room(_: usize, of: *const Description, handle: *mut Handle, status: *mut *const Status) -> i32 {
    guard(-1, || {
        // SAFETY: by contract.
        unsafe {
            let Some((number, room, its_status)) = sound().begin_room(*of) else {
                return -1;
            };
            handle.write(room);
            status.write(its_status);
            number
        }
    })
}

pub extern "system" fn end_room(handle: Handle) {
    guard((), || sound().end_room(handle));
}

/// Where the engine's object of a room has the room's number (less than 0: none), its handle, and its blocks.
const NUMBER: usize = 0x60;
const HANDLE: usize = 0x70;
const BLOCKS: usize = 0x98;

/// The room whose blocks these are, if it has one.
///
/// # Safety
/// The blocks in the engine's object of a room.
unsafe fn room_of(blocks: usize) -> Option<Handle> {
    let room = blocks - BLOCKS;
    // SAFETY: the engine's object.
    unsafe { (((room + NUMBER) as *const i32).read() >= 0).then(|| ((room + HANDLE) as *const Handle).read()) }
}

/// In place of the call that gives the memory of a room's blocks back. The engine does that before it ends the room, and until then a thread of
/// ours may be about to write an echo there.
///
/// # Safety
/// The blocks in the engine's object of a room.
pub unsafe extern "system" fn give_blocks_back(blocks: usize) {
    // SAFETY: by contract.
    guard((), || unsafe { room_of(blocks) }.into_iter().for_each(|room| sound().leave_blocks(room)));
    // SAFETY: the function the call was to.
    unsafe { crate::program::blocks_back()(blocks) };
}

/// # Safety
/// A block of the engine's, and room for its number.
pub unsafe extern "system" fn give_block(block: *const Block, handle: Handle, number: *mut u32) -> bool {
    guard(false, || {
        // SAFETY: by contract; the engine leaves a block alone until it is done.
        unsafe {
            let given = sound().give_block(handle, *block);
            if let Some(given) = given {
                number.write(given);
            }
            given.is_some()
        }
    })
}

const _: () = {
    use std::mem::offset_of;
    assert!(offset_of!(Status, error) == 12 && offset_of!(Description, response) == 0x14 && offset_of!(Mixer, reverb) == 0x488);
    assert!(offset_of!(Block, sound) == 8 && size_of::<Block>() == 0x20);
};

#[cfg(test)]
mod tests {
    use super::convolver::testing::spectra;
    use super::*;
    use crate::xma::testing::Dice;

    fn describe(response: &[[f32; PART]]) -> Description {
        let floats = (response.len() * PART) as u32;
        Description { kind: CONVOLUTION, _options: 0, frames: 1024, channels: 1, floats, response: response.as_ptr().cast() }
    }
    fn begin(sound: &Sound, of: Description) -> (Handle, &Status) {
        // SAFETY: as long as it says.
        unsafe {
            let (_, handle, status) = sound.begin_room(of).unwrap();
            (handle, &*status)
        }
    }
    /// The engine reads a block's sound from the place its echo goes to.
    fn give(sound: &Sound, handle: Handle, samples: &mut [f32]) -> Option<u32> {
        let echo = samples.as_mut_ptr();
        // SAFETY: the tests keep the block until it is done.
        unsafe { sound.give_block(handle, Block { gains: [1.0; 2], sound: echo, echo, _18: 0 }) }
    }
    fn work(sound: &Sound) {
        while let Some(job) = sound.crew.take() {
            sound.work(job);
        }
    }
    fn numbers(status: &Status) -> (u32, u32) {
        (status.given.load(Relaxed), status.done.load(Relaxed))
    }

    #[test]
    fn rooms_echo_side_by_side_and_each_block_has_its_number() {
        let sound = Sound::new(None);
        // One room gives its sound back half as strong, the other one block later; both twice as strong as their responses say.
        let mut late = [0.0; BLOCK + 1];
        late[BLOCK] = 0.5;
        let (half, mut later) = (spectra(&[0.25]), spectra(&late));
        let mark = later.len();
        later.push([f32::from_bits(MARK); PART]);
        let (one, two) = (begin(&sound, describe(&half)), begin(&sound, describe(&later)));
        assert_eq!(lock(&sound.rooms.all[two.0 - 1].work).response.len(), mark);
        assert_ne!(one.0, two.0);
        let mut before = vec![0.0; BLOCK];
        let mut dice = Dice(4);
        for number in 1..=6 {
            let block: Vec<f32> = (0..BLOCK / 2).flat_map(|_| [dice.below(100) as f32 / 100.0; 2]).collect();
            let (mut a, mut b) = (block.clone(), block.clone());
            assert_eq!((give(&sound, one.0, &mut a), give(&sound, two.0, &mut b)), (Some(number), Some(number)));
            // Another one before this one is done is not taken.
            assert_eq!(give(&sound, one.0, &mut [0.0; BLOCK]), None);
            assert_eq!(numbers(one.1), (number, number - 1));
            work(&sound);
            assert_eq!((numbers(one.1), numbers(two.1)), ((number, number), (number, number)));
            assert!(a.iter().zip(&block).all(|(a, x)| (a - x / 2.0).abs() < 1e-5));
            assert!(b.iter().zip(&before).all(|(b, x)| (b - x).abs() < 1e-5));
            before = block;
        }
        assert_eq!((sound.counts.blocks.load(Relaxed), one.1.error.load(Relaxed)), (12, 0));
    }

    /// The engine gives a response's memory to others while the room is still in use.
    #[test]
    fn a_room_has_a_response_of_its_own() {
        let sound = Sound::new(None);
        let mut response = spectra(&[0.5; 3000]);
        let (kept, taken) = (begin(&sound, describe(&response)).0, begin(&sound, describe(&response)).0);
        let (mut one, mut two) = (vec![0.5; BLOCK], vec![0.5; BLOCK]);
        for number in 1..=4 {
            give(&sound, kept, &mut one).unwrap();
            work(&sound);
            if number == 2 {
                response.iter_mut().for_each(|part| part.fill(f32::NAN));
            }
        }
        // The other room begins its first block only now.
        for _ in 1..=4 {
            give(&sound, taken, &mut two).unwrap();
            work(&sound);
        }
        assert!(one == two && one.iter().all(|x| x.is_finite() && *x != 0.0));
        // The next one here has nothing left of it.
        sound.end_room(kept);
        let short = spectra(&[0.25]);
        let (again, _) = begin(&sound, describe(&short));
        assert_eq!((again, lock(&sound.rooms.all[again - 1].work).response.len()), (kept, short.len()));
    }

    #[test]
    fn a_lone_block_is_done_though_no_other_order_wakes_a_thread() {
        let sound: &'static Sound = Box::leak(Box::new(Sound::new(None)));
        sound.begin();
        let response = spectra(&[0.5]);
        let (handle, status) = begin(sound, describe(&response));
        let mut block = vec![0.5; BLOCK];
        for number in 1..=3 {
            give(sound, handle, &mut block).unwrap();
            assert!(crate::crew::soon(|| status.done.load(Acquire) == number));
        }
        assert!(block.iter().all(|x| (x - 0.5).abs() < 1e-4));
        sound.end_room(handle);
    }

    #[test]
    fn a_room_that_ends_takes_its_block_back_and_the_next_one_is_new() {
        let sound = Sound::new(None);
        let response = spectra(&[0.5; 3000]);
        let (handle, status) = begin(&sound, describe(&response));
        let mut block = vec![0.5; BLOCK];
        give(&sound, handle, &mut block).unwrap();
        work(&sound);
        give(&sound, handle, &mut block).unwrap();
        let was = block.clone();
        sound.end_room(handle);
        // The order comes too late and finds nothing to do.
        work(&sound);
        assert!(block == was && numbers(status) == (2, 1));
        let (again, status) = begin(&sound, describe(&response));
        assert_eq!((again, numbers(status)), (handle, (0, 0)));
        let mut silence = vec![0.0; BLOCK];
        assert_eq!(give(&sound, again, &mut silence), Some(1));
        work(&sound);
        assert!(silence.iter().all(|&x| x == 0.0) && numbers(status) == (1, 1));
        // Given up after an error of ours it is done all the same, or the engine would wait for ever.
        give(&sound, again, &mut block).unwrap();
        sound.give_up_block(again - 1);
        assert!(block.iter().all(|&x| x == 0.0) && numbers(status) == (2, 2));
        sound.end_room(again);
        sound.end_room(0);
        assert_eq!(lock(&sound.rooms.free).len(), ROOMS);
    }

    /// The engine gives the blocks' memory to others before it ends the room.
    #[test]
    fn nobody_writes_into_blocks_that_are_given_back() {
        let sound: &'static Sound = Box::leak(Box::new(Sound::new(None)));
        sound.begin();
        let response = spectra(&[0.5; 30_000]);
        let (handle, status) = begin(sound, describe(&response));
        let mut dice = Dice(9);
        for _ in 0..300 {
            let mut block = vec![0.5; BLOCK];
            give(sound, handle, &mut block).unwrap();
            // At any moment of a block's way.
            (0..dice.below(3000)).for_each(|_| std::hint::spin_loop());
            sound.leave_blocks(handle);
            block.fill(7.0);
            std::thread::yield_now();
            (0..dice.below(3000)).for_each(|_| std::hint::spin_loop());
            assert!(block.iter().all(|&x| x == 7.0));
            // (As a room that is begun anew.)
            status.done.store(status.given.load(Relaxed), Release);
        }
        sound.leave_blocks(0);
        sound.leave_blocks(ROOMS + 1);
        sound.end_room(handle);
        // What the engine's object says.
        let mut object = [0usize; 0x14];
        object[HANDLE / 8] = 5;
        let blocks = &raw const object[BLOCKS / 8] as usize;
        // SAFETY: an object of ours.
        assert_eq!(unsafe { room_of(blocks) }, Some(5));
        let mut object = object;
        object[NUMBER / 8] = u32::MAX as usize;
        // SAFETY: as above.
        assert_eq!(unsafe { room_of(&raw const object[BLOCKS / 8] as usize) }, None);
    }

    /// Whatever the sound or the room's response is, nothing comes out that is no number.
    #[test]
    fn an_echo_is_always_a_number() {
        let sound = Sound::new(None);
        let response = spectra(&[0.5; 3000]);
        let (handle, status) = begin(&sound, describe(&response));
        let mut block = vec![0.5; BLOCK];
        block[7] = f32::NAN;
        give(&sound, handle, &mut block).unwrap();
        work(&sound);
        // (The convolution itself leaves such a sample out.)
        assert!(block.iter().all(|x| x.is_finite() && *x != 0.0) && numbers(status) == (1, 1));
        let was = std::mem::replace(&mut lock(&sound.rooms.all[handle - 1].work).response[0][3], f32::NAN);
        let mut next = vec![0.5; BLOCK];
        give(&sound, handle, &mut next).unwrap();
        work(&sound);
        assert!(next.iter().all(|&x| x == 0.0) && numbers(status) == (2, 2));
        // With a sound response again the room is as if it had just begun.
        lock(&sound.rooms.all[handle - 1].work).response[0][3] = was;
        let (fresh, _) = begin(&sound, describe(&response));
        let (mut one, mut two) = (vec![0.5; BLOCK], vec![0.5; BLOCK]);
        give(&sound, handle, &mut one).unwrap();
        give(&sound, fresh, &mut two).unwrap();
        work(&sound);
        assert!(one == two && one.iter().all(|x| x.is_finite() && *x != 0.0));
    }

    #[test]
    fn other_kinds_are_silent_and_there_are_as_many_rooms_as_there_are() {
        let sound = Sound::new(None);
        let response = spectra(&[1.0]);
        let (handle, _) = begin(&sound, Description { channels: 2, ..describe(&response) });
        let mut block = vec![1.0; 2 * BLOCK + 1];
        give(&sound, handle, &mut block).unwrap();
        work(&sound);
        assert!(block[..2 * BLOCK].iter().all(|&x| x == 0.0) && block[2 * BLOCK] == 1.0);
        for _ in 1..ROOMS {
            begin(&sound, describe(&response));
        }
        // SAFETY: as before.
        assert!(unsafe { sound.begin_room(describe(&response)) }.is_none());
    }

    /// Five rooms with echoes of five seconds, each given its block in the same moment, as the mixer does it: how long that takes the mixer, and
    /// after what time all five are done.
    /// `cargo test --release -p hustler-sound -- --ignored --nocapture how_soon_the_echoes_are_there`
    #[test]
    #[ignore = "measures; in a release build, with nothing else going on"]
    fn how_soon_the_echoes_are_there() {
        use std::time::Duration;
        const PARTS: u32 = 234;
        let sound: &'static Sound = Box::leak(Box::new(Sound::new(None)));
        sound.begin();
        let mut dice = Dice(5);
        let long: Vec<f32> = (1..PARTS as usize * BLOCK - BLOCK).map(|_| dice.below(2001) as f32 / 1e6 - 1e-3).collect();
        let response = spectra(&long);
        let rooms: Vec<_> = (0..5).map(|_| begin(sound, describe(&response))).collect();
        let (mut giving, mut all, mut longest) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
        // The first rounds fill the rooms with sound.
        for round in 1..=3 * PARTS {
            let mut blocks = vec![vec![0.5; BLOCK]; rooms.len()];
            let begun = Instant::now();
            for ((handle, _), block) in rooms.iter().zip(&mut blocks) {
                give(sound, *handle, block).unwrap();
            }
            let given = begun.elapsed();
            while rooms.iter().any(|(_, status)| status.done.load(Acquire) != round) {
                std::hint::spin_loop();
            }
            let done = begun.elapsed();
            if round > PARTS {
                (giving, all, longest) = (giving + given, all + done, longest.max(done));
                std::thread::sleep(2 * STEP);
            }
        }
        let us = |time: Duration| time.as_secs_f64() * 1e6;
        let each = |time: Duration| us(time) / f64::from(2 * PARTS);
        println!("five rooms: {:.0} us for the mixer, done after {:.0} us, the longest {:.0} us", each(giving), each(all), us(longest));
        println!("{}", sound.counts.line());
    }
}
