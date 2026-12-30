use super::super::files::tests::{Folder, bytes};
use super::*;

/// Every file is as it was.
const SAME: Same = &|_, _, _| true;

fn key(i: u32) -> Key {
    let mut key = [7; KEY];
    key[..4].copy_from_slice(&i.to_le_bytes());
    Key(key)
}

fn new(i: u32, n: usize) -> New {
    New { key: key(i), name: format!("g:\\{i}.x").into(), bytes: bytes(n, i) }
}

fn there(store: &Store, i: u32, n: usize) -> bool {
    let mut out = vec![0; n + 5];
    let got = store.get(&key(i), &format!("g:\\{i}.x"), &mut out, &mut Vec::new());
    got.is_some_and(|got| got == n && out[..n] == bytes(n, i) && out[n..] == [0; 5])
}

/// Those kept by the versions before this one are still good: both files begin as they did.
#[test]
fn the_files_begin_as_they_always_did() {
    let known = "6c617270206473746f726167650000008a35770443ef2dee53f75ab9e21b3e6d5a159a54732db122db60b2a6f305805f";
    assert_eq!(start().iter().map(|byte| format!("{byte:02x}")).collect::<String>(), known);
}

#[test]
fn what_is_kept_is_there_the_next_time() {
    let folder = Folder::new("kept");
    let most = 1 << 20;
    {
        let store = Store::open(&folder.0, most, SAME).unwrap();
        assert!(!there(&store, 1, 1000));
        store.write(&[new(1, 1000), new(2, 70_000), new(1, 1000)]).unwrap();
        store.write(&[new(3, 0), new(2, 70_000)]).unwrap();
        assert!(there(&store, 1, 1000) && there(&store, 2, 70_000) && there(&store, 3, 0) && !there(&store, 4, 10));
        assert_eq!(store.new.load(Relaxed), 3);
        // Another name, or too little room: not that one.
        assert_eq!(store.get(&key(2), "g:\\2.x", &mut [0; 100], &mut Vec::new()), None);
    }
    let store = Store::open(&folder.0, most, SAME).unwrap();
    assert!(there(&store, 1, 1000) && there(&store, 2, 70_000) && there(&store, 3, 0));
    assert_eq!(store.get(&key(1), "g:\\other", &mut [0; 1000], &mut Vec::new()), None);
    // No more than it may have.
    store.write(&[new(5, 900_000), new(6, 100_000)]).unwrap();
    assert!(there(&store, 5, 900_000) && !there(&store, 6, 100_000));
}

/// Full: it is said, nothing more waits to be written, and what is there stays.
#[test]
fn a_full_one_takes_no_more() {
    let folder = Folder::new("full");
    let store = Store::open(&folder.0, 10_000, SAME).unwrap();
    store.write(&[new(1, 9000)]).unwrap();
    assert!(!store.line().contains("full"));
    store.write(&[new(1, 9000)]).unwrap();
    assert!(!store.full.load(Relaxed), "one that is there needs no room");
    store.write(&[new(2, 5000)]).unwrap();
    assert!(store.line().ends_with("(full)"), "{}", store.line());
    store.keep(key(3), "g:\\3.x", &bytes(10, 3));
    let queue = lock(&store.queue);
    assert_eq!((queue.bytes, queue.new.len()), (0, 0));
    assert!(there(&store, 1, 9000) && !there(&store, 2, 5000));
}

/// After an update of the game most of a full store can be of files that are gone: it starts anew. With room left, or if most of it is still good, it stays.
#[test]
fn what_an_update_left_behind_goes_when_there_is_no_room() {
    let of_file = |i: u32, file: u64, n: usize| {
        let mut one = new(i, n);
        one.key.0[8..16].copy_from_slice(&file.to_le_bytes());
        one.name = format!("g:\\{file}.x").into();
        one
    };
    let most = 100_000;
    // So many bytes of a file that is gone, and of one that is there. What stays?
    let stays = |gone: usize, good: usize| {
        let folder = Folder::new("left-behind");
        Store::open(&folder.0, most, SAME).unwrap().write(&[of_file(1, 5, gone), of_file(2, 6, good)]).unwrap();
        let asked = std::cell::RefCell::new(Vec::new());
        let same = |name: &str, length: u64, _: u64| {
            asked.borrow_mut().push((name.to_owned(), length));
            length == 6
        };
        let store = Store::open(&folder.0, most, &same).unwrap();
        let known = store.known.read().unwrap().len();
        // It works as one that is new, and as one that is not.
        store.write(&[new(3, 100)]).unwrap();
        assert!(there(&store, 3, 100));
        drop(store);
        let again = Store::open(&folder.0, most, SAME).unwrap();
        assert!(there(&again, 3, 100) && again.known.read().unwrap().len() == known + 1);
        let mut asked = asked.into_inner();
        asked.sort();
        (known, asked)
    };
    let both = vec![("g:\\5.x".to_owned(), 5), ("g:\\6.x".to_owned(), 6)];
    assert_eq!(stays(60_000, 30_000), (0, both.clone()));
    assert_eq!(stays(30_000, 60_000), (2, both));
    assert_eq!(stays(60_000, 10_000), (2, vec![]));
}

/// The game's own files are told by length and time.
#[test]
fn a_file_is_still_the_same_or_not() {
    let folder = Folder::new("still");
    std::fs::write(folder.0.join("a.rpf"), [1; 10]).unwrap();
    let path: Vec<u16> = folder.0.join("a.rpf").as_os_str().encode_wide().chain([0]).collect();
    let now = File::open(&path, "").unwrap();
    let is = |name: &str, bytes, time| File::is_still(&folder.0, name, bytes, time);
    assert!(is("g:\\a.rpf", 10, now.time));
    assert!(!is("g:\\a.rpf", 11, now.time) && !is("g:\\a.rpf", 10, now.time + 1) && !is("g:\\b.rpf", 10, now.time));
    assert!(is("t:\\b.rpf", 10, 0), "of another drive nothing is known");
}

/// However the last run ended, what was whole is there, and what comes next is whole.
#[test]
fn a_torn_end_is_cut_off() {
    let folder = Folder::new("torn");
    let sizes = |folder: &Folder| ["data.bin", "index.bin"].map(|name| std::fs::metadata(folder.0.join(name)).unwrap().len());
    Store::open(&folder.0, 1 << 30, SAME).unwrap().write(&[new(1, 1000), new(2, 2000)]).unwrap();
    let whole = sizes(&folder);
    // Bytes of a third texture without its entry, and half an entry.
    for (name, more) in [("data.bin", 777), ("index.bin", 30)] {
        use std::io::Write;
        OpenOptions::new().append(true).open(folder.0.join(name)).unwrap().write_all(&vec![9; more]).unwrap();
    }
    let store = Store::open(&folder.0, 1 << 30, SAME).unwrap();
    assert!(sizes(&folder) == whole && there(&store, 1, 1000) && there(&store, 2, 2000));
    store.write(&[new(3, 3000)]).unwrap();
    drop(store);
    // An entry whose texture never arrived.
    let data = OpenOptions::new().write(true).open(folder.0.join("data.bin")).unwrap();
    data.set_len(sizes(&folder)[0] - 1).unwrap();
    drop(data);
    let store = Store::open(&folder.0, 1 << 30, SAME).unwrap();
    assert!(there(&store, 1, 1000) && there(&store, 2, 2000) && !there(&store, 3, 3000));
    store.write(&[new(3, 3000), new(4, 4000)]).unwrap();
    drop(store);
    let store = Store::open(&folder.0, 1 << 30, SAME).unwrap();
    assert!((1..=4).all(|i| there(&store, i, i as usize * 1000)));
}

/// A texture that is not what it was is not given out, and the next one in its place is.
#[test]
fn wrong_bytes_are_found() {
    let folder = Folder::new("wrong");
    let store = Store::open(&folder.0, 1 << 30, SAME).unwrap();
    store.write(&[new(1, 1000), new(2, 2000)]).unwrap();
    let place = store.known.read().unwrap()[&key(1)];
    write_at(&lock(&store.files).data, &[!bytes(1000, 1)[500]], place.at + place.all() as u64 - 500).unwrap();
    assert!(!there(&store, 1, 1000) && there(&store, 2, 2000) && !store.known.read().unwrap().contains_key(&key(1)));
    store.write(&[new(1, 1000)]).unwrap();
    assert!(there(&store, 1, 1000));
    drop(store);
    let store = Store::open(&folder.0, 1 << 30, SAME).unwrap();
    assert!(there(&store, 1, 1000) && there(&store, 2, 2000));
}

/// Other unpacking code: nothing of the old one's is used.
#[test]
fn another_beginning_starts_anew() {
    let folder = Folder::new("anew");
    Store::open(&folder.0, 1 << 30, SAME).unwrap().write(&[new(1, 1000)]).unwrap();
    let index = OpenOptions::new().write(true).open(folder.0.join("index.bin")).unwrap();
    write_at(&index, &[1], 20).unwrap();
    drop(index);
    let store = Store::open(&folder.0, 1 << 30, SAME).unwrap();
    assert!(!there(&store, 1, 1000));
    assert_eq!(lock(&store.files).ends, [START as u64; 2]);
    store.write(&[new(1, 1000)]).unwrap();
    assert!(there(&store, 1, 1000));
}

/// What the thread that writes is given it writes, and the count of what waits goes down again.
#[test]
fn what_is_handed_over_is_written() {
    let folder = Folder::new("handed");
    let store: &'static Store = Box::leak(Box::new(Store::open(&folder.0, 1 << 30, SAME).unwrap()));
    std::thread::spawn(|| store.work());
    for i in 1..50 {
        store.keep(key(i), &format!("g:\\{i}.x"), &bytes(i as usize * 100, i));
    }
    store.keep(key(99), "g:\\99.x", &vec![0; WAITING]);
    let began = std::time::Instant::now();
    while lock(&store.queue).bytes != 0 || store.new.load(Relaxed) < 49 {
        assert!(began.elapsed().as_secs() < 20);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!((1..50).all(|i| there(store, i, i as usize * 100)));
}

/// Textures the versions before this one unpacked are found by the same key, and unpacking them here gives the same bytes. Nothing is written.
#[test]
#[ignore = "needs the game's folder (HUSTLER_TEST_GAME) and one with textures kept earlier (HUSTLER_TEST_UNPACKED)"]
fn earlier_versions_kept_the_same() {
    let from = |name: &str| std::path::PathBuf::from(std::env::var(name).unwrap());
    let (game, kept) = (from("HUSTLER_TEST_GAME"), from("HUSTLER_TEST_UNPACKED"));
    let index = std::fs::read(kept.join("index.bin")).unwrap();
    let data = std::fs::File::open(kept.join("data.bin")).unwrap();
    assert_eq!(index[..START], start());
    let entries: Vec<_> = index[START..].chunks_exact(ENTRY).filter_map(Place::of).collect();
    let tables = bcpack::Tables::builtin().unwrap();
    let mut files: HashMap<String, File> = HashMap::new();
    let mut formats = [0; 8];
    for (key, place) in entries.iter().step_by((entries.len() / 1500).max(1)) {
        let mut all = vec![0; place.all()];
        data.seek_read(&mut all, place.at).unwrap();
        let name = String::from_utf8(all[HEAD..HEAD + place.name as usize].to_vec()).unwrap();
        assert!(all.starts_with(&place.head(key, &name)));
        let file = files.entry(name.clone()).or_insert_with(|| {
            let path = game.join(name.strip_prefix("g:\\").unwrap());
            File::open(&path.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>(), &name).unwrap()
        });
        let word = |at: usize| u32::from_le_bytes(key.0[at..at + 4].try_into().unwrap());
        let (at, stored, bytes, format) = (u64::from_le_bytes(key.0[24..32].try_into().unwrap()), word(32), word(40), (word(44) >> 1) as u8);
        assert_eq!(*key, Key::new(file, at, stored, bytes, format), "{name} at {at:#x}");
        let (mut packed, mut out) = (vec![0; stored as usize], vec![0; bytes as usize]);
        file.read(at, &mut packed).unwrap();
        bcpack::decode(format, &packed, &mut out, &tables).unwrap();
        assert!(out[..place.bytes as usize] == all[place.all() - place.bytes as usize..], "{name} at {at:#x}, format {format}");
        formats[format as usize] += 1;
    }
    println!("{} entries of {} files, looked at by format: {formats:?}", entries.len(), files.len());
}
