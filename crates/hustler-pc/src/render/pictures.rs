// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What the window shows, as files (PNG) for whoever asks: the test scenes ([`crate::scene`]).
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use zlib_rs::crc32::crc32;

use super::frames;

/// So many frames later than it was asked for a picture is taken: the ones before are on their way, without what the engine does now.
const LATER: u64 = 3;

struct Wish {
    path: PathBuf,
    /// The first frame it may be of.
    from: u64,
    taken: bool,
    done: Option<Result<(), String>>,
}

static WISHES: Mutex<Vec<Wish>> = Mutex::new(Vec::new());

fn wishes() -> MutexGuard<'static, Vec<Wish>> {
    WISHES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wants the window's picture as it will be a few frames from now, as the file `path`. Which frame that is. (Asked for the same file again, the wish
/// before is forgotten.)
pub fn want(path: &Path) -> u64 {
    want_frame(path, frames::so_far() + LATER)
}

/// Schedules a PNG capture of the window starting at exact frame `from`.
pub(crate) fn want_frame(path: &Path, from: u64) -> u64 {
    let mut all = wishes();
    all.retain(|w| w.path != path);
    all.push(Wish { path: path.to_owned(), from, taken: false, done: None });
    from
}

/// How it went with the picture for `path`: said once, and nothing before the file is written.
pub fn there(path: &Path) -> Option<Result<(), String>> {
    let mut all = wishes();
    let i = all.iter().position(|w| w.path == path && w.done.is_some())?;
    all.remove(i).done
}

/// Whether somebody waits for frame `n`.
pub(super) fn wanted(n: u64) -> bool {
    wishes().iter().any(|w| !w.taken && w.from <= n)
}

/// Frame `n`: its size and its texels (red, green, blue), or why there is none of it.
pub(super) fn give(n: u64, picture: Result<([u32; 2], Vec<u8>), String>) {
    let paths: Vec<_> = {
        let mut all = wishes();
        all.iter_mut().filter(|w| !w.taken && w.from <= n).map(|w| (w.taken = true, w.path.clone()).1).collect()
    };
    // (Packing it takes longer than a frame.)
    let write = move || {
        let file = picture.map(|(size, texels)| png(size, &texels));
        for path in paths {
            let done = file.as_ref().map_err(Clone::clone).and_then(|file| std::fs::write(&path, file).map_err(|e| e.to_string()));
            if let Some(w) = wishes().iter_mut().find(|w| w.path == path && w.taken) {
                w.done = Some(done);
            }
        }
    };
    // (Without a thread nobody hears of it, and who waits gives up by itself.)
    if let Err(e) = std::thread::Builder::new().name("pc-picture".into()).spawn(write) {
        tracing::warn!("PC renderer: a picture of the window: {e}");
    }
}

/// A picture of eight bits a colour as a PNG file.
fn png([width, height]: [u32; 2], texels: &[u8]) -> Vec<u8> {
    let mut rows = Vec::with_capacity(texels.len() + height as usize);
    for row in texels.chunks_exact(3 * width.max(1) as usize) {
        // (No row is told by the one above it.)
        rows.push(0);
        rows.extend_from_slice(row);
    }
    let mut packed = vec![0; zlib_rs::compress_bound(rows.len())];
    let (packed, _) = zlib_rs::compress_slice(&mut packed, &rows, zlib_rs::DeflateConfig::new(3));
    let head = [&width.to_be_bytes()[..], &height.to_be_bytes(), &[8, 2, 0, 0, 0]].concat();
    let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
    for (name, data) in [(b"IHDR", &head[..]), (b"IDAT", packed), (b"IEND", &[])] {
        file.extend((data.len() as u32).to_be_bytes());
        let from = file.len();
        file.extend(name);
        file.extend(data);
        let sum = crc32(0, &file[from..]);
        file.extend(sum.to_be_bytes());
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_written_for_who_asked_and_told_once() {
        let folder = std::env::temp_dir().join(format!("hustler-pictures-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (one, two, nowhere) = (folder.join("one.png"), folder.join("two.png"), folder.join("no such folder").join("three.png"));
        let from = want(&one);
        assert_eq!((want(&two), want(&nowhere)), (from, from));
        assert!(!wanted(from - 1) && wanted(from) && wanted(from + 9));
        let texels: Vec<u8> = (0..3 * 5 * 4).map(|i| i * 4).collect();
        give(from - 1, Err("nobody waits for this one".into()));
        give(from + 1, Ok(([5, 4], texels.clone())));
        assert!(!wanted(from + 9), "it is taken once");
        let wait = |path: &Path| (0..2000).find_map(|_| there(path).or_else(|| (std::thread::sleep(std::time::Duration::from_millis(5)), None).1)).unwrap();
        assert_eq!((wait(&one), wait(&two)), (Ok(()), Ok(())));
        assert!(wait(&nowhere).is_err());
        assert!(there(&one).is_none());
        let file = std::fs::read(&one).unwrap();
        assert_eq!(file, std::fs::read(&two).unwrap());
        // Its parts, each with its sum; the rows are what was given.
        let word = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap());
        let (mut at, mut parts) = (8, Vec::new());
        while at < file.len() {
            let len = word(at) as usize;
            assert_eq!(word(at + 8 + len), crc32(0, &file[at + 4..at + 8 + len]));
            parts.push((String::from_utf8_lossy(&file[at + 4..at + 8]).into_owned(), at + 8, len));
            at += 12 + len;
        }
        assert_eq!(parts.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["IHDR", "IDAT", "IEND"]);
        assert_eq!((word(parts[0].1), word(parts[0].1 + 4)), (5, 4));
        let mut rows = vec![0; 1000];
        let (rows, _) = zlib_rs::decompress_slice(&mut rows, &file[parts[1].1..][..parts[1].2], zlib_rs::InflateConfig::default());
        let want: Vec<u8> = texels.chunks(15).flat_map(|row| [&[0], row].concat()).collect();
        assert_eq!(rows, want);
        // A frame there is no picture of.
        let from = want_again(&one);
        give(from, Err("no such format".into()));
        assert_eq!(wait(&one), Err("no such format".into()));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    fn want_again(path: &Path) -> u64 {
        want(path);
        want(path)
    }

    #[test]
    fn consecutive_want_frame_captures_distinct_frames() {
        let folder = std::env::temp_dir().join(format!("hustler-pictures-consec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let base = frames::so_far() + 1000;
        let paths = [folder.join("f1.png"), folder.join("f2.png"), folder.join("f3.png")];
        for (i, path) in paths.iter().enumerate() {
            assert_eq!(want_frame(path, base + i as u64), base + i as u64);
        }
        assert!(!wanted(base - 1));
        for i in 0..3u64 {
            assert!(wanted(base + i), "frame offset {i} must be wanted");
            let val = (i as u8 + 1) * 40;
            give(base + i, Ok(([2, 2], vec![val; 3 * 4])));
        }
        assert!(!wanted(base + 3));
        let wait = |path: &Path| {
            (0..2000)
                .find_map(|_| there(path).or_else(|| (std::thread::sleep(std::time::Duration::from_millis(5)), None).1))
                .unwrap()
        };
        for path in &paths {
            assert_eq!(wait(path), Ok(()));
            assert!(std::fs::read(path).unwrap().starts_with(b"\x89PNG"));
        }
        assert_ne!(std::fs::read(&paths[0]).unwrap(), std::fs::read(&paths[1]).unwrap());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
