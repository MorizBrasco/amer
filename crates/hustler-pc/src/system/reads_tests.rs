use super::super::files::tests::{Folder, bytes, stream, threads};
use super::*;

fn read_from(from: Source, stored: usize, packing: Packing, out: &mut [u8]) -> Read {
    Read { from, stored: stored as u32, packing, to: out.as_mut_ptr() as usize, bytes: out.len() as u32 }
}

/// What is urgent goes first, and nothing waits for ever.
#[test]
fn every_kind_gets_its_share() {
    let mut lanes = Lanes::default();
    let mut there = [0; 64];
    let left = Arc::new(Left::default());
    let mut add = |lanes: &mut Lanes, lane: usize, n: usize| {
        let read = read_from(Source::Memory(lane + 1), 64, Packing::None, &mut there);
        lanes.add(lane, (0..n).map(|_| Underway::new(read, left.clone())));
    };
    for lane in [SOMETIME, SOON, URGENT] {
        add(&mut lanes, lane, 100);
    }
    let next = |lanes: &mut Lanes| match lanes.next()?.read.from {
        Source::Memory(at) => Some(at - 1),
        Source::File(..) => None,
    };
    assert_eq!(next(&mut lanes), Some(URGENT));
    let mut taken = [1, 0, 0];
    for _ in 1..42 {
        taken[next(&mut lanes).unwrap()] += 1;
    }
    assert!((30..=33).contains(&taken[URGENT]) && (7..=9).contains(&taken[SOON]) && (2..=3).contains(&taken[SOMETIME]), "{taken:?}");
    // Whoever comes back after a while has not saved up for it.
    while next(&mut lanes).is_some() {}
    add(&mut lanes, SOMETIME, 50);
    for _ in 0..40 {
        next(&mut lanes);
    }
    add(&mut lanes, URGENT, 50);
    let first: Vec<_> = (0..12).filter_map(|_| next(&mut lanes)).collect();
    assert!((first.iter().filter(|&&lane| lane == URGENT).count() >= 10 && first.contains(&SOMETIME)) || first.iter().all(|&lane| lane == URGENT), "{first:?}");
}

/// The helpers come when many reads wait, for what plays next as well, and are told how urgent it is.
#[test]
fn helpers_come_when_many_wait() {
    let mut lanes = Lanes::default();
    let mut there = [0; 64];
    let left = Arc::new(Left::default());
    let mut add = |lanes: &mut Lanes, lane: usize, n: usize| {
        let read = read_from(Source::Memory(lane + 1), 64, Packing::None, &mut there);
        lanes.add(lane, (0..n).map(|_| Underway::new(read, left.clone())));
    };
    add(&mut lanes, SOON, 11);
    assert!(lanes.next_for_help(12).is_none() && lanes.waiting() == 11);
    add(&mut lanes, SOMETIME, 2);
    assert!(lanes.next_for_help(12).is_some() && lanes.next_for_help(12).is_some() && lanes.next_for_help(12).is_none());
    while lanes.next().is_some() {}
    add(&mut lanes, URGENT, 40);
    assert!((0..29).all(|_| lanes.next_for_help(12).is_some_and(|(lane, _)| lane == URGENT)));
    assert!(lanes.next_for_help(12).is_none() && lanes.waiting() == 11);
}

#[test]
fn it_knows_what_is_being_read_into() {
    let mut places = Places::default();
    places.add(0x10_0000, 1, 0x1000);
    places.add(0x10_0000, 2, 0x100);
    places.add(0x100_0000, 3, 5 << 20);
    let any = |places: &Places, at: usize, bytes: usize| places.any_in(at, bytes);
    assert!(any(&places, 0x10_0FFF, 1) && any(&places, 0xF_FFFF, 2) && any(&places, 0, 0x200_0000));
    assert!(!any(&places, 0x10_1000, 0x1000) && !any(&places, 0xF_0000, 0x1_0000));
    assert!(any(&places, 0x14F_FFFF, 1) && !any(&places, 0x150_0000, 0x1000));
    places.remove(0x10_0000, 1);
    assert!(any(&places, 0x10_00FF, 1) && !any(&places, 0x10_0100, 0xF00));
    places.remove(0x10_0000, 2);
    places.remove(0x100_0000, 3);
    assert!(!any(&places, 0, usize::MAX));
}

/// With a read go those right behind it in its line and its file, up to so many bytes.
#[test]
fn what_lies_behind_a_read_goes_with_it() {
    let folder = Folder::new("behind");
    let [a, b] = ["a.bin", "b.bin"].map(|name| folder.file(name, &bytes(100, 1)).file());
    let mut there = [0; 64];
    let left = Arc::new(Left::default());
    let mut lanes = Lanes::default();
    let mut with = |line: &[(&'static File, u64, usize, Packing)]| {
        lanes = Lanes::default();
        let reads: Vec<_> = line.iter().map(|&(file, at, stored, packing)| read_from(Source::File(file, at), stored, packing, &mut there)).collect();
        lanes.add(URGENT, reads.into_iter().map(|read| Underway::new(read, left.clone())));
        let (lane, first) = lanes.take().unwrap();
        let (paid, all) = (lanes.paid[lane], lanes.behind(lane, &first.read));
        assert_eq!(lanes.paid[lane] - paid, all.iter().map(Underway::cost).sum::<u64>());
        assert_eq!(all.len() + lanes.waiting() + 1, line.len());
        all.len()
    };
    let (stream, plain) = (Packing::Stream, Packing::None);
    // (Up to fifteen bytes between two of them belong to nobody.)
    assert_eq!(with(&[(a, 100, 1000, stream), (a, 1100, 500, plain), (a, 1608, 10, stream), (a, 1618, 9, stream)]), 3);
    // One that lies elsewhere, before it, in it or in another file ends that, though one behind it would fit again.
    for (file, at) in [(a, 9000), (a, 0), (a, 1099), (b, 1100)] {
        assert_eq!(with(&[(a, 100, 1000, stream), (file, at, 100, stream), (a, 1100, 100, stream)]), 0);
    }
    // Large ones are read by themselves, and a texture the console's way always is.
    assert_eq!(with(&(0..20).map(|i| (a, i * 40_000, 40_000, stream)).collect::<Vec<_>>()), 5);
    assert_eq!(with(&[(a, 0, 300_000, stream), (a, 300_000, 100, stream)]), 0);
    assert_eq!(with(&[(a, 0, 100, stream), (a, 100, 100, Packing::Blocks(1)), (a, 200, 100, stream)]), 0);
    assert_eq!(with(&[(a, 0, 100, Packing::Blocks(1)), (a, 100, 100, stream)]), 0);
    // Where the engine's memory is read there is no drive to spare.
    let read = read_from(Source::Memory(1), 64, plain, &mut there);
    lanes = Lanes::default();
    lanes.add(SOON, (0..3).map(|_| Underway::new(read, left.clone())));
    assert!(lanes.behind(SOON, &read).is_empty() && lanes.waiting() == 3);
}

/// Pieces that were read together are as if each had been read by itself, also where one is damaged or the file ends too soon.
#[test]
fn pieces_read_together_end_up_in_their_places() {
    threads();
    let folder = Folder::new("together");
    let whole: Vec<Vec<u8>> = (0..6).map(|i| bytes(20_000 + i * 700, i as u32 + 20)).collect();
    let (mut all, mut places) = (bytes(77, 3), Vec::new());
    for (i, says) in whole.iter().enumerate() {
        let (packed, packing) = if i == 2 { (says.clone(), Packing::None) } else { (stream(says), Packing::Stream) };
        places.push((all.len() as u64, packed.len(), packing));
        all.extend(packed);
        all.extend([0xEE; 9]);
    }
    all.truncate(all.len() - 9);
    let ours = Reads::new(1, None);
    let done = |file: &'static File, count: usize| {
        let left = Arc::new(Left::default());
        left.add(count);
        let mut out: Vec<Vec<u8>> = whole.iter().take(count).map(|says| vec![1; says.len() + 5]).collect();
        let mut reads = out.iter_mut().zip(&places).map(|(out, &(at, stored, packing))| {
            let out = if packing == Packing::None { &mut out[..stored] } else { &mut out[..] };
            Underway::new(read_from(Source::File(file, at), stored, packing, out), left.clone())
        });
        let first = reads.next().unwrap();
        ours.finish_all(first, reads.collect(), &mut Room::default());
        assert!(left.none());
        (out, left.failed.load(SeqCst))
    };
    let right = |out: &[u8], i: usize| out[..whole[i].len()] == whole[i] && out[whole[i].len()..].iter().all(|&byte| byte == if i == 2 { 1 } else { 0 });
    let (out, failed) = done(folder.file("good.bin", &all).file(), 6);
    assert!(failed == 0 && out.iter().enumerate().all(|(i, out)| right(out, i)));
    assert_eq!((ours.counts.reads.load(Relaxed), ours.counts.together.load(Relaxed)), (6, 5));
    // The fourth is damaged: it alone is nought.
    let mut bad = all.clone();
    bad[places[3].0 as usize + 900] ^= 0x40;
    let (out, failed) = done(folder.file("bad.bin", &bad).file(), 6);
    assert!(failed == 1 && out.iter().enumerate().all(|(i, out)| if i == 3 { out.iter().all(|&byte| byte == 0) } else { right(out, i) }));
    // The file ends within the last one: together they cannot be read, the others can.
    let (out, failed) = done(folder.file("short.bin", &all[..all.len() - 50]).file(), 6);
    assert!(failed == 1 && out.iter().enumerate().all(|(i, out)| if i == 5 { out.iter().all(|&byte| byte == 0) } else { right(out, i) }));
    // As the threads do it, with many in line.
    let file = folder.file("many.bin", &all).file();
    let mut out: Vec<Vec<u8>> = (0..600).map(|i| vec![1; whole[i % 6].len()]).collect();
    let good = now(out.iter_mut().enumerate().map(|(i, out)| read_from(Source::File(file, places[i % 6].0), places[i % 6].1, places[i % 6].2, out)).collect());
    assert!(good && out.iter().enumerate().all(|(i, out)| *out == whole[i % 6]));
    assert!(reads().counts.together.load(Relaxed) > 0);
}

/// Bytes come from files and from memory, packed or not, and what is behind the end of a stream is nought.
#[test]
fn reads_end_up_in_their_places() {
    threads();
    let folder = Folder::new("reads");
    let says = bytes(50_000, 11);
    let mut all = bytes(333, 12);
    all.extend(stream(&says));
    let n = all.len() - 333;
    let file = folder.file("a.bin", &all).file();
    let (mut a, mut b, mut c, mut d) = (vec![1; 50_000], vec![1; 60_000], vec![1; 50_000], vec![1; 333]);
    let packed = stream(&says);
    let good = now(vec![
        read_from(Source::File(file, 333), n, Packing::Stream, &mut a),
        read_from(Source::File(file, 333), n, Packing::Stream, &mut b),
        read_from(Source::Memory(packed.as_ptr() as usize), packed.len(), Packing::Stream, &mut c),
        read_from(Source::File(file, 0), 333, Packing::None, &mut d),
    ]);
    assert!(good && a == says && c == says && d == all[..333]);
    assert!(b[..50_000] == says && b[50_000..].iter().all(|&byte| byte == 0));
    // One or two are read by whoever asks.
    a.fill(0);
    assert!(now(vec![read_from(Source::File(file, 333), n, Packing::Stream, &mut a)]) && a == says);
}

/// What cannot be read is nought, whoever waits goes on, and it is counted.
#[test]
fn a_read_that_fails_ends_too() {
    threads();
    let folder = Folder::new("fails");
    let mut all = stream(&bytes(5000, 13));
    all[2000] ^= 0x40;
    let file = folder.file("a.bin", &all).file();
    for ask in [1, 5] {
        let mut out = vec![vec![1; 5000]; ask];
        assert!(!now(out.iter_mut().map(|out| read_from(Source::File(file, 0), all.len(), Packing::Stream, out)).collect()));
        assert!(out.iter().flatten().all(|&byte| byte == 0));
    }
    let mut out = vec![1; 100];
    assert!(!now(vec![read_from(Source::File(file, all.len() as u64 - 50), 100, Packing::None, &mut out)]));
    assert!(out.iter().all(|&byte| byte == 0));
}

/// What cannot be read for a moment is read a moment later.
#[test]
fn a_file_that_is_out_of_reach_for_a_moment_is_read_all_the_same() {
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LockFileEx, UnlockFile};
    threads();
    let folder = Folder::new("moment");
    let all = bytes(20_000, 14);
    let file = folder.file("a.bin", &all).file();
    // Another one's lock on some of it: reads of that fail, others do not.
    let other = std::fs::File::open(folder.0.join("a.bin")).unwrap();
    let locked = std::thread::scope(|s| {
        // SAFETY: a file that is open, and a structure of numbers.
        unsafe {
            let mut place = std::mem::zeroed();
            assert!(LockFileEx(other.as_raw_handle(), LOCKFILE_EXCLUSIVE_LOCK, 0, 10_000, 0, &mut place) != 0);
        }
        let before = crate::system::files::AGAIN.load(Relaxed);
        let mut out = vec![1; 1000];
        assert!(now(vec![read_from(Source::File(file, 15_000), 1000, Packing::None, &mut out)]) && out == all[15_000..16_000]);
        let (tells, begins) = std::sync::mpsc::channel();
        let reader = s.spawn(move || {
            let began = Instant::now();
            tells.send(()).unwrap();
            let mut out = vec![1; 20_000];
            let ok = now(vec![read_from(Source::File(file, 0), 20_000, Packing::None, &mut out)]);
            (ok, out, began.elapsed())
        });
        begins.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
        // SAFETY: as above.
        assert!(unsafe { UnlockFile(other.as_raw_handle(), 0, 0, 10_000, 0) } != 0);
        let (ok, out, took) = reader.join().unwrap();
        assert!(ok && out == all, "it was given up");
        assert!(crate::system::files::AGAIN.load(Relaxed) >= before + 2);
        took
    });
    assert!(locked >= std::time::Duration::from_millis(60), "{locked:?}");
}

/// Many at once from many threads: all of them right, and nothing is left on the way.
#[test]
fn many_threads_ask_at_once() {
    threads();
    let folder = Folder::new("crowd");
    let says = bytes(1 << 20, 14);
    let file = folder.file("a.bin", &says).file();
    std::thread::scope(|scope| {
        for t in 0..6u32 {
            let says = &says;
            scope.spawn(move || {
                let mut out = vec![0u8; 64 * 3000];
                for round in 0..20u32 {
                    out.fill(0);
                    let from = |i: usize| (bytes(4, t * 1000 + round * 70 + i as u32)[1] as usize * 3989 + i * 7) % ((1 << 20) - 3000);
                    let left = Arc::new(Left::default());
                    let reads: Vec<_> = out.chunks_mut(3000).enumerate().map(|(i, out)| read_from(Source::File(file, from(i) as u64), 3000, Packing::None, out)).collect();
                    left.add(reads.len());
                    let first = reads[0].to;
                    start((t % 3) as usize, reads.into_iter().map(|read| Underway::new(read, left.clone())).collect());
                    left.wait();
                    assert!(!into(first, 64 * 3000), "round {round}");
                    for (i, out) in out.chunks(3000).enumerate() {
                        assert!(out == &says[from(i)..from(i) + 3000], "thread {t}, round {round}, read {i}");
                    }
                }
            });
        }
    });
}
