//! Copies of ours of what the engine writes over again before its upscaler is called.
//!
//! The program that writes such a thing and the call may be recorded by two threads, either of them first. Whoever comes first leaves word: a copy that
//! was made waits for the call; or the call says beforehand where it is going to read, and the program's copy goes there. Whether the copy was there in
//! time only the card knows. So each has a number, its ticket: the card writes it down behind the copy ([`Markers`]), and the pass that reads compares.
//!
//! A place is free again when nobody has it and the card is through with every list that was begun before the last one let go of it.
//!
//! From Fidelity (`larp-gpu`'s `rr/hit.rs`, GPL-3.0-or-later).
use std::ops::Deref;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;

use super::super::hooks::through;
use super::super::rays::own_buffer;
use super::Now;

/// So many places for one kind of thing: one for each frame the card is not through with, and some more.
pub(crate) const MOST: usize = 8;

/// What there are copies of. Each kind has its own [`MOST`] markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Distances,
    Finish,
    Bias,
}
const KINDS: usize = 3;

impl Kind {
    pub(crate) fn marker(self, place: u32) -> u32 {
        self as u32 * MOST as u32 + place
    }
}

/// Two words for each place, which the card writes: the ticket of what is in it, and a word that belongs to that.
pub(crate) struct Markers {
    pub(crate) buffer: ID3D12Resource,
    va: u64,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Markers {}
// SAFETY: as above.
unsafe impl Sync for Markers {}

impl Markers {
    pub(super) fn new(device: &ID3D12Device) -> Result<Markers, String> {
        let buffer = own_buffer(device, (8 * MOST * KINDS) as u64)?;
        // SAFETY: a plain query.
        let va = unsafe { buffer.GetGPUVirtualAddress() };
        Ok(Markers { buffer, va })
    }

    /// Where marker `m` is in the buffer.
    pub(crate) fn at(m: u32) -> u64 {
        8 * u64::from(m)
    }

    /// The card writes the ticket down when it is through with everything that is in the list so far.
    pub(crate) fn sign(&self, list: &ID3D12GraphicsCommandList7, m: u32, ticket: u32) {
        let what = D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: self.va + Self::at(m), Value: ticket };
        // SAFETY: an open list; a word of a buffer of ours that is there as long as the program runs.
        unsafe { list.WriteBufferImmediate(1, &what, Some(&D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT)) };
    }
}

/// The next ticket. Never nought: that is what a marker says before anything was written.
fn ticket() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    loop {
        let t = NEXT.fetch_add(1, Relaxed);
        if t != 0 {
            return t;
        }
    }
}

/// A texture of ours.
pub(crate) struct Ours(pub(crate) ID3D12Resource);

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Ours {}
// SAFETY: as above.
unsafe impl Sync for Ours {}

/// A place for copies of one form.
pub(crate) struct Place<F, T> {
    pub(crate) form: F,
    /// The textures.
    pub(crate) of: T,
    /// Which one of its kind it is.
    pub(crate) number: u32,
    /// When the last one let go of it.
    left: Mutex<Instant>,
}

/// A place somebody has: a list of theirs copies into it or reads it.
pub(crate) struct Held<F, T>(Arc<Place<F, T>>);

impl<F, T> Clone for Held<F, T> {
    fn clone(&self) -> Self {
        Held(self.0.clone())
    }
}

impl<F, T> Deref for Held<F, T> {
    type Target = Place<F, T>;
    fn deref(&self) -> &Place<F, T> {
        &self.0
    }
}

impl<F, T> Drop for Held<F, T> {
    fn drop(&mut self) {
        *lock(&self.0.left) = Instant::now();
    }
}

pub(crate) fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What tells two copies of a kind apart.
pub(crate) trait Of: Copy + PartialEq {
    /// Both are the same thing, if of one frame.
    fn is(&self, other: &Self) -> bool {
        self == other
    }
    /// Whoever had this copied in one frame has that one in the next.
    fn leads(&self, next: &Self) -> bool {
        self.is(next)
    }
}

/// A copy, made or to come.
struct Entry<K, F, T> {
    of: K,
    copy: Copied<F, T>,
}

/// Where it is and its ticket.
pub(crate) struct Copied<F, T> {
    pub(crate) place: Held<F, T>,
    pub(crate) ticket: u32,
}

/// The places for one kind of thing.
pub(crate) struct Places<F, T>(Vec<Arc<Place<F, T>>>);

impl<F: Copy + PartialEq, T> Places<F, T> {
    pub(crate) const fn new() -> Self {
        Places(Vec::new())
    }

    /// One of this form that nobody uses, or a new one. (Those of other forms go when they are free.)
    pub(crate) fn one(&mut self, form: F, make: impl FnOnce(&F) -> Result<T, String>) -> Result<Held<F, T>, String> {
        let free = |p: &Arc<Place<F, T>>| Arc::strong_count(p) == 1 && through(*lock(&p.left));
        self.0.retain(|p| p.form == form || !free(p));
        if let Some(p) = self.0.iter().find(|p| p.form == form && free(p)) {
            return Ok(Held(p.clone()));
        }
        let number = (0..MOST as u32).find(|n| self.0.iter().all(|p| p.number != *n)).ok_or("the card is not through with any of the copies yet")?;
        let made = Arc::new(Place { form, of: make(&form)?, number, left: Mutex::new(Instant::now()) });
        self.0.push(made.clone());
        Ok(Held(made))
    }
}

/// The copies of one kind.
pub(crate) struct Book<K, F, T> {
    places: Places<F, T>,
    now: Now,
    /// Of this frame: those nobody has read yet, and those a call waits for.
    made: Vec<Entry<K, F, T>>,
    waited: Vec<Entry<K, F, T>>,
    /// What was copied last, and when.
    last: Option<(Now, K, F)>,
}

impl<K: Of, F: Copy + PartialEq, T> Book<K, F, T> {
    pub(crate) const fn new() -> Self {
        Book { places: Places::new(), now: Now { frame: 0, generation: 0 }, made: Vec::new(), waited: Vec::new(), last: None }
    }

    /// A copy is of one frame, as is who reads it: what others left goes.
    fn turn(&mut self, now: Now) -> Result<(), String> {
        if (now.generation, now.frame) < (self.now.generation, self.now.frame) {
            return Err("others are at the next frame already".into());
        }
        if now != self.now {
            self.made.clear();
            self.waited.clear();
            self.now = now;
        }
        Ok(())
    }

    /// Something is about to be copied: where to, and with which ticket.
    pub(crate) fn write(&mut self, now: Now, of: K, form: F, make: impl FnOnce(&F) -> Result<T, String>) -> Result<Copied<F, T>, String> {
        self.turn(now)?;
        self.last = Some((now, of, form));
        if let Some(i) = self.waited.iter().position(|w| w.of.is(&of) && w.copy.place.form == form) {
            return Ok(self.waited.swap_remove(i).copy);
        }
        // (One of the same name is over: nobody took it. One of another name may be another picture's all the same.)
        self.made.retain(|m| m.of != of);
        let (place, ticket) = (self.places.one(form, make)?, ticket());
        self.made.push(Entry { of, copy: Copied { place: place.clone(), ticket } });
        Ok(Copied { place, ticket })
    }

    /// A call is about to read a copy: where from, and which ticket says that it is there. `fits`: whether such a form will do. An error says why there is
    /// none to wait for.
    pub(crate) fn read(
        &mut self,
        now: Now,
        of: K,
        make: impl FnOnce(&F) -> Result<T, String>,
        fits: impl Fn(&F) -> Result<(), String>,
    ) -> Result<Copied<F, T>, String> {
        self.turn(now)?;
        let there = self.made.iter().position(|m| m.of == of).or_else(|| self.made.iter().position(|m| m.of.is(&of)));
        if let Some(i) = there {
            let copy = self.made.swap_remove(i).copy;
            return fits(&copy.place.form).map(|()| copy);
        }
        if self.waited.iter().any(|w| w.of.is(&of)) {
            return Err("another call waits for this one already".into());
        }
        let form = match self.last {
            Some((then, ..)) if then.generation != now.generation || then.frame + 1 < now.frame => return Err("nothing was copied in this frame or the last".into()),
            Some((_, last, form)) if last.leads(&of) => form,
            Some(_) => return Err("what was copied last belongs to another picture".into()),
            None => return Err("nothing was copied yet".into()),
        };
        fits(&form)?;
        let (place, ticket) = (self.places.one(form, make)?, ticket());
        self.waited.push(Entry { of, copy: Copied { place: place.clone(), ticket } });
        Ok(Copied { place, ticket })
    }

    /// What was copied last.
    pub(crate) fn last(&self) -> Option<K> {
        self.last.map(|l| l.1)
    }

    /// Nothing seen so far counts any more. (The places stay for the lists that have them, and for the next copies.)
    pub(crate) fn forget(&mut self) {
        self.made.clear();
        self.waited.clear();
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (A picture, its shift): another name for the same picture is ten more.
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Name(u32, u32);
    impl Of for Name {
        fn is(&self, other: &Name) -> bool {
            self.0 % 10 == other.0 % 10 && self.1 == other.1
        }
    }

    type Test = Book<Name, [u32; 2], ()>;
    const SIZE: [u32; 2] = [1328, 552];
    const HALF: [u32; 2] = [664, 276];
    const ONE: Name = Name(1, 0);

    fn at(frame: u64) -> Now {
        Now { frame, generation: 3 }
    }
    fn write(book: &mut Test, now: Now, of: Name, form: [u32; 2]) -> Result<Copied<[u32; 2], ()>, String> {
        book.write(now, of, form, |_| Ok(()))
    }
    fn read(book: &mut Test, now: Now, of: Name) -> Result<Copied<[u32; 2], ()>, String> {
        book.read(now, of, |_| Ok(()), |_| Ok(()))
    }
    fn same(a: &Copied<[u32; 2], ()>, b: &Copied<[u32; 2], ()>) -> bool {
        a.ticket == b.ticket && a.place.number == b.place.number
    }

    #[test]
    fn a_copy_and_its_call_meet_whoever_is_first() {
        let mut book = Test::new();
        // The copy first: the call of its frame has it, once.
        let made = write(&mut book, at(5), ONE, SIZE).unwrap();
        assert_ne!(made.ticket, 0);
        assert!(same(&made, &read(&mut book, at(5), Name(11, 0)).unwrap()), "by another name");
        // The call first: the copy goes where it reads.
        let waits = read(&mut book, at(6), ONE).unwrap();
        assert!(read(&mut book, at(6), ONE).err().unwrap().contains("waits"), "its ticket would be another's");
        assert!(!same(&waits, &write(&mut book, at(6), ONE, HALF).unwrap()), "a copy of another size");
        assert!(same(&waits, &write(&mut book, at(6), Name(21, 0), SIZE).unwrap()));
        assert_eq!(book.last(), Some(Name(21, 0)));
    }

    #[test]
    fn a_call_takes_the_copy_by_its_own_name_first() {
        let mut book = Test::new();
        let other = write(&mut book, at(5), Name(11, 0), SIZE).unwrap();
        let _over = write(&mut book, at(5), ONE, SIZE).unwrap();
        let own = write(&mut book, at(5), ONE, SIZE).unwrap();
        assert_eq!(book.made.len(), 2, "the last of each name");
        assert!(same(&own, &read(&mut book, at(5), ONE).unwrap()));
        assert!(same(&other, &read(&mut book, at(5), ONE).unwrap()));
    }

    #[test]
    fn a_call_waits_only_for_what_the_frame_before_had() {
        let mut book = Test::new();
        assert!(read(&mut book, at(5), ONE).err().unwrap().contains("nothing was copied yet"));
        write(&mut book, at(5), ONE, SIZE).unwrap();
        assert!(read(&mut book, at(6), Name(2, 0)).err().unwrap().contains("another picture"));
        assert!(read(&mut book, at(6), Name(1, 1)).err().unwrap().contains("another picture"), "another shift");
        assert!(read(&mut book, at(7), ONE).err().unwrap().contains("this frame or the last"));
        assert!(read(&mut book, Now { frame: 7, generation: 4 }, ONE).is_err(), "the textures are others since");
        // What nobody took and what nobody brought goes with its frame.
        let mut book = Test::new();
        write(&mut book, at(5), ONE, SIZE).unwrap();
        let late = read(&mut book, at(6), ONE).unwrap();
        assert!(book.made.is_empty(), "the copy of the frame before");
        assert!(!same(&late, &write(&mut book, at(7), ONE, SIZE).unwrap()));
        assert!(book.waited.is_empty());
        assert!(write(&mut book, at(6), ONE, SIZE).err().unwrap().contains("next frame"), "a thread that is late");
        book.forget();
        assert!(book.last().is_none() && read(&mut book, at(7), ONE).is_err());
    }

    #[test]
    fn a_place_is_nobody_elses_while_somebody_has_it() {
        let mut book = Test::new();
        let held: Vec<_> = (0..MOST as u64).map(|n| write(&mut book, at(5 + n), ONE, SIZE).unwrap()).collect();
        let mut numbers: Vec<u32> = held.iter().map(|h| h.place.number).collect();
        numbers.sort_unstable();
        assert_eq!(numbers, (0..MOST as u32).collect::<Vec<_>>());
        assert!(write(&mut book, at(50), ONE, SIZE).err().unwrap().contains("not through"));
        drop(held);
        // (Without a renderer the card is through with everything.) Those of another size go when they are free.
        let new = write(&mut book, at(51), ONE, HALF).unwrap();
        assert_eq!((book.places.0.len(), new.place.number, new.place.form), (1, 0, HALF));
        // A copy too small for the call is none.
        assert!(book.read(at(51), ONE, |_| Ok(()), |_| Err("too small".into())).err().unwrap().contains("too small"));
    }

    #[test]
    fn every_kind_has_markers_of_its_own() {
        let all: Vec<u32> = [Kind::Distances, Kind::Finish, Kind::Bias].iter().flat_map(|k| (0..MOST as u32).map(|n| k.marker(n))).collect();
        assert_eq!(all, (0..(MOST * KINDS) as u32).collect::<Vec<_>>());
        assert_eq!(Markers::at(3), 24);
    }
}
