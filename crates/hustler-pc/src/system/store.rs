//! Textures as they are once unpacked, kept from one run of the game to the next (docs/PC_SYSTEM.md, "Files"): reading them again is quicker than
//! unpacking them.
//!
//! Two files. `data.bin` has them one behind the other, each with a head: a mark, the length of the file's name, what was asked for ([`Key`]),
//! the name. `index.bin` has an entry of a fixed size for each: the key, where it begins, three lengths and sums, and a sum over the entry. It is
//! written behind the data, so whatever the program was doing when it ended, an entry is whole or it is none. Both begin with sixteen letters and
//! a sum over the unpacking code and its tables: with another one, they start anew.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::OpenOptions;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, RwLock};
use std::time::Duration;

use larp_formats::bcpack;
use zlib_rs::crc32::crc32;

use super::files::File;
use super::Patience;
use super::saves::roomy;

const LETTERS: &[u8; 16] = b"larp dstorage\0\0\0";
/// How the two files are laid out.
const LAYOUT: u32 = 1;
const START: usize = 48;
const KEY: usize = 48;
/// A key, where it begins, the lengths of name and texture, the texture's sum, the entry's own.
const ENTRY: usize = KEY + 8 + 4 * 4;
const MARK: u32 = u32::from_le_bytes(*b"LDSR");
/// The mark, the name's length, the key.
const HEAD: usize = 4 + 4 + KEY;
/// So many bytes may wait to be written. What is more is not kept.
const WAITING: usize = 64 << 20;
/// Of so many parts one is free: then it is not looked whether what is kept can still be asked for.
const FREE: u64 = 8;

/// Whether the file of this name still has this length and time.
pub(super) type Same<'a> = &'a dyn Fn(&str, u64, u64) -> bool;

/// What was asked for: which file as it was then, where, and what became of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Key([u8; KEY]);

impl Key {
    pub(super) fn new(file: &File, at: u64, stored: u32, bytes: u32, format: u8) -> Key {
        let name = file.name.bytes().fold(0xCBF2_9CE4_8422_2325, |sum: u64, byte| (sum ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3));
        let mut key = [0; KEY];
        for (place, word) in key[..32].chunks_exact_mut(8).zip([name, file.bytes, file.time, at]) {
            place.copy_from_slice(&word.to_le_bytes());
        }
        for (place, word) in key[32..].chunks_exact_mut(4).zip([stored, 0, bytes, u32::from(format) << 1]) {
            place.copy_from_slice(&word.to_le_bytes());
        }
        Key(key)
    }

    /// The file: its name's sum, its length, its time.
    fn file(&self) -> [u64; 3] {
        [0, 8, 16].map(|at| u64::from_le_bytes(self.0[at..at + 8].try_into().unwrap_or_default()))
    }
}

/// Where a texture lies in the data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    at: u64,
    name: u32,
    bytes: u32,
    sum: u32,
}

impl Place {
    /// With its head.
    fn all(&self) -> usize {
        HEAD + self.name as usize + self.bytes as usize
    }

    fn entry(&self, key: &Key) -> [u8; ENTRY] {
        let mut entry = [0; ENTRY];
        entry[..KEY].copy_from_slice(&key.0);
        entry[KEY..KEY + 8].copy_from_slice(&self.at.to_le_bytes());
        for (place, word) in entry[KEY + 8..].chunks_exact_mut(4).zip([self.name, self.bytes, self.sum]) {
            place.copy_from_slice(&word.to_le_bytes());
        }
        let sum = crc32(0, &entry[..ENTRY - 4]);
        entry[ENTRY - 4..].copy_from_slice(&sum.to_le_bytes());
        entry
    }

    /// Nothing: this is no whole entry.
    fn of(entry: &[u8]) -> Option<(Key, Place)> {
        let word = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap_or_default());
        let place = Place { at: u64::from(word(KEY)) | u64::from(word(KEY + 4)) << 32, name: word(KEY + 8), bytes: word(KEY + 12), sum: word(KEY + 16) };
        (crc32(0, &entry[..ENTRY - 4]) == word(ENTRY - 4)).then_some((Key(entry[..KEY].try_into().ok()?), place))
    }

    fn head(&self, key: &Key, name: &str) -> Vec<u8> {
        [&MARK.to_le_bytes(), &self.name.to_le_bytes(), &key.0[..], name.as_bytes()].concat()
    }
}

/// One to be written.
struct New {
    key: Key,
    name: Box<str>,
    bytes: Vec<u8>,
}

/// The two files, and where each ends.
struct Files {
    data: std::fs::File,
    index: std::fs::File,
    ends: [u64; 2],
}

/// Those that wait, and how many bytes they have.
#[derive(Default)]
struct Queue {
    new: VecDeque<New>,
    bytes: usize,
}

pub(super) struct Store {
    /// The data once more, for reading.
    data: File,
    known: RwLock<HashMap<Key, Place>>,
    queue: Mutex<Queue>,
    more: Condvar,
    files: Mutex<Files>,
    /// So many bytes of data, and no more.
    most: u64,
    /// One did not fit any more: no others are taken in this run.
    full: AtomicBool,
    folder: PathBuf,
    new: AtomicU64,
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

/// How both files begin.
fn start() -> [u8; START] {
    let mut sum = blake3::Hasher::new();
    sum.update(&LAYOUT.to_le_bytes());
    for part in bcpack::IDENTITY {
        sum.update(&(part.len() as u64).to_le_bytes());
        sum.update(part);
    }
    sum.update(&[u8::from(bcpack::old_bc7_reading())]);
    let mut start = [0; START];
    start[..16].copy_from_slice(LETTERS);
    start[16..].copy_from_slice(sum.finalize().as_bytes());
    start
}

fn write_at(file: &std::fs::File, mut bytes: &[u8], mut at: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        match file.seek_write(bytes, at)? {
            0 => return Err(io::ErrorKind::WriteZero.into()),
            n => {
                bytes = &bytes[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

/// How many bytes of the data are of files that are still the ones they were made from. A file is asked for once, by the name that stands before
/// one of its textures.
fn of_use(data: &std::fs::File, known: &HashMap<Key, Place>, same: Same) -> u64 {
    let mut files: HashMap<[u64; 3], bool> = HashMap::new();
    let mut bytes = 0;
    for (key, place) in known {
        let still = *files.entry(key.file()).or_insert_with(|| {
            let mut head = vec![0; HEAD + (place.name as usize).min(1 << 10)];
            let [_, length, time] = key.file();
            // (What cannot be read here is no reason to throw anything away.)
            !matches!(data.seek_read(&mut head, place.at), Ok(n) if n == head.len()) || std::str::from_utf8(&head[HEAD..]).map_or(true, |name| same(name, length, time))
        });
        if still {
            bytes += place.all() as u64;
        }
    }
    bytes
}

impl Store {
    /// The one in this folder, with at most so many bytes of data. If it is almost full, and most of it is of files that are no longer what they were
    /// (the game was updated or repaired), it starts anew: nothing of that is ever asked for again.
    pub(super) fn open(folder: &Path, most: u64, same: Same) -> io::Result<Store> {
        std::fs::create_dir_all(folder)?;
        const SHARE_READ: u32 = 1;
        // (No second program writes to it. Who only looks at it is soon through.)
        let patience = Patience::of(Duration::from_secs(2));
        let file = |name: &str| OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(SHARE_READ).open(folder.join(name));
        let open = |name: &str| patience.with(|| file(name));
        let (data, index) = (open("data.bin")?, open("index.bin")?);
        let path: Vec<u16> = folder.join("data.bin").as_os_str().encode_wide().chain([0]).collect();
        let begin = |file: &std::fs::File| {
            let mut found = [0; START];
            matches!(file.seek_read(&mut found, 0), Ok(START)) && found == start()
        };
        let mut known = HashMap::new();
        let mut ends = [START as u64; 2];
        if begin(&data) && begin(&index) {
            let (there, entries) = (data.metadata()?.len(), std::fs::read(folder.join("index.bin"))?);
            let whole = (entries.len() - START) / ENTRY;
            for (key, place) in entries[START..].chunks_exact(ENTRY).filter_map(Place::of) {
                let end = place.at.saturating_add(place.all() as u64);
                if place.at >= START as u64 && end <= there {
                    // (A later one of the same key was written because there was something wrong with the first.)
                    known.insert(key, place);
                    ends[0] = ends[0].max(end);
                }
            }
            ends[1] = (START + whole * ENTRY) as u64;
        } else {
            for file in [&data, &index] {
                file.set_len(0)?;
                write_at(file, &start(), 0)?;
            }
        }
        if ends[0] > most - most / FREE {
            let good = of_use(&data, &known, same);
            if good < ends[0] / 2 {
                tracing::info!("files: of {} MiB of textures kept, {} MiB are of files the game has no more: they are kept anew", ends[0] >> 20, (ends[0] - good) >> 20);
                known.clear();
                ends = [START as u64; 2];
            }
        }
        // (What the last run did not finish goes. The index first: a data file without its entries is none, entries without their data are.)
        for (file, end) in [(&index, ends[1]), (&data, ends[0])] {
            if file.metadata()?.len() > end {
                file.set_len(end)?;
            }
        }
        tracing::info!("files: {} textures of earlier runs, {} MiB, in {}", known.len(), ends[0] >> 20, folder.display());
        Ok(Store {
            data: File::open(&path, "")?,
            known: RwLock::new(known),
            queue: Mutex::default(),
            more: Condvar::new(),
            files: Mutex::new(Files { data, index, ends }),
            most,
            full: AtomicBool::new(false),
            folder: folder.to_owned(),
            new: AtomicU64::new(0),
        })
    }

    /// Puts what was kept for `key` into `out`, and says how many bytes it has.
    pub(super) fn get(&self, key: &Key, name: &str, out: &mut [u8], room: &mut Vec<u8>) -> Option<usize> {
        let place = *self.known.read().unwrap_or_else(|e| e.into_inner()).get(key)?;
        let (all, bytes) = (place.all(), place.bytes as usize);
        if room.len() < all {
            room.resize(all, 0);
        }
        let there = &mut room[..all];
        let right = bytes <= out.len()
            && place.name as usize == name.len()
            && self.data.read(place.at, there).is_ok()
            && there[..all - bytes] == place.head(key, name)
            && crc32(0, &there[all - bytes..]) == place.sum;
        if !right {
            self.known.write().unwrap_or_else(|e| e.into_inner()).remove(key);
            return None;
        }
        out[..bytes].copy_from_slice(&there[all - bytes..]);
        Some(bytes)
    }

    /// Keeps these for the next time, if there is time to write them.
    pub(super) fn keep(&self, key: Key, name: &str, bytes: &[u8]) {
        if self.full.load(Relaxed) {
            return;
        }
        {
            let mut queue = lock(&self.queue);
            if queue.bytes + bytes.len() > WAITING {
                return;
            }
            queue.bytes += bytes.len();
        }
        let new = New { key, name: name.into(), bytes: bytes.to_vec() };
        lock(&self.queue).new.push_back(new);
        self.more.notify_one();
    }

    /// Writes what is to be kept: what one thread does.
    pub(super) fn work(&self) {
        loop {
            let new: Vec<New> = {
                let mut queue = lock(&self.queue);
                while queue.new.is_empty() {
                    queue = self.more.wait(queue).unwrap_or_else(|e| e.into_inner());
                }
                queue.new.drain(..).collect()
            };
            let bytes: usize = new.iter().map(|new| new.bytes.len()).sum();
            let written = self.write(&new);
            drop(new);
            if let Err(why) = written {
                // (Nothing is taken any more: the bytes that wait stay counted.)
                tracing::warn!("files: nothing more is kept for the next run: {why}");
                lock(&self.queue).bytes = WAITING;
                return;
            }
            lock(&self.queue).bytes -= bytes;
        }
    }

    fn write(&self, new: &[New]) -> io::Result<()> {
        if !roomy(&self.folder) {
            return Err(io::Error::other("there is little room left on the disk"));
        }
        let mut files = lock(&self.files);
        let mut end = files.ends[0];
        let (mut entries, mut places, mut keys) = (Vec::new(), Vec::new(), HashSet::new());
        for New { key, name, bytes } in new {
            let place = Place { at: end, name: name.len() as u32, bytes: bytes.len() as u32, sum: crc32(0, bytes) };
            let there = self.known.read().unwrap_or_else(|e| e.into_inner()).contains_key(key) || !keys.insert(*key);
            if there {
                continue;
            }
            if end + place.all() as u64 > self.most {
                if !self.full.swap(true, Relaxed) {
                    let (is, most) = (end >> 20, self.most >> 20);
                    tracing::info!("files: {is} of {most} MiB of unpacked textures are kept, and no more: others are unpacked each time (LARP_DSTORAGE_CACHE_GB)");
                }
                continue;
            }
            write_at(&files.data, &[&place.head(key, name)[..], bytes].concat(), end)?;
            end += place.all() as u64;
            entries.extend_from_slice(&place.entry(key));
            places.push((*key, place));
        }
        write_at(&files.index, &entries, files.ends[1])?;
        files.ends = [end, files.ends[1] + entries.len() as u64];
        self.new.fetch_add(places.len() as u64, Relaxed);
        self.known.write().unwrap_or_else(|e| e.into_inner()).extend(places);
        Ok(())
    }

    pub(super) fn line(&self) -> String {
        let known = self.known.read().unwrap_or_else(|e| e.into_inner()).len();
        let full = if self.full.load(Relaxed) { " (full)" } else { "" };
        format!("{known} textures kept, {} of them new, {} MiB{full}", self.new.load(Relaxed), lock(&self.files).ends[0] >> 20)
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
