use super::*;
use std::path::PathBuf;

/// A folder of a test's own, which goes with it.
pub(in crate::system) struct Folder(pub(in crate::system) PathBuf);
impl Folder {
    pub(in crate::system) fn new(name: &str) -> Folder {
        let folder = std::env::temp_dir().join(format!("hustler-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        Folder(folder)
    }

    /// Makes a file of these bytes and opens it as the engine does.
    pub(in crate::system) fn file(&self, name: &str, bytes: &[u8]) -> &'static GameFile {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        open_at(&path)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(in crate::system) fn open_at(path: &Path) -> &'static GameFile {
    let there: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let name = format!("g:\\{}", path.file_name().unwrap().to_string_lossy());
    Box::leak(Box::new(GameFile::new(File::open(&there, &name).unwrap()).unwrap()))
}

/// The threads that read, for all tests.
pub(in crate::system) fn threads() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| reads::install(3, None).unwrap());
}

/// Bytes that are not alike.
pub(in crate::system) fn bytes(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    let next = || {
        x = x.wrapping_mul(0x9E37_79B1).rotate_left(13) ^ 0x5bd1_e995;
        (x >> 7) as u8
    };
    std::iter::repeat_with(next).take(n).collect()
}

/// A zlib stream that says these bytes as they are.
pub(in crate::system) fn stream(bytes: &[u8]) -> Vec<u8> {
    let mut all = vec![0x78, 0x01];
    let mut parts = bytes.chunks(0xFFFF).peekable();
    while let Some(part) = parts.next() {
        all.push(u8::from(parts.peek().is_none()));
        all.extend_from_slice(&(part.len() as u16).to_le_bytes());
        all.extend_from_slice(&(!(part.len() as u16)).to_le_bytes());
        all.extend_from_slice(part);
    }
    let (a, b) = bytes.iter().fold((1u32, 0u32), |(a, b), &byte| {
        let a = (a + u32::from(byte)) % 65521;
        (a, (b + a) % 65521)
    });
    all.extend_from_slice(&(b << 16 | a).to_be_bytes());
    all
}

/// A packed file of these blocks: each one's kind, and what it says.
pub(in crate::system) fn packed(blocks: &[(u64, Vec<u8>)]) -> Vec<u8> {
    let head = BEFORE + (blocks.len() + 1) * 8 + 16;
    let (mut place, mut first) = (head.next_multiple_of(STEP as usize), 0usize);
    let (mut words, mut data) = (Vec::new(), Vec::new());
    for (kind, says) in blocks {
        assert!(says.len().is_multiple_of(PART as usize));
        let stored = if *kind == 0 { says.clone() } else { stream(says) };
        let room = stored.len().next_multiple_of(STEP as usize);
        let unused = if *kind == 0 { 0 } else { (room - stored.len()) as u64 };
        words.push(place as u64 / STEP | kind << 26 | (first as u64 / PART) << 30 | unused << 52);
        data.resize(place, 0);
        data.extend_from_slice(&stored);
        place += room;
        first += says.len();
    }
    words.push(place as u64 / STEP | (first as u64 / PART) << 30);
    data.resize(place, 0);
    data[..4].copy_from_slice(PACKED);
    data[4..8].copy_from_slice(&(words.len() as u32).to_le_bytes());
    data[8..16].copy_from_slice(&(first as u64).to_le_bytes());
    for (i, word) in words.iter().enumerate() {
        data[BEFORE + i * 8..BEFORE + i * 8 + 8].copy_from_slice(&word.to_le_bytes());
    }
    let first_bytes = BEFORE + words.len() * 8;
    data[first_bytes..first_bytes + 16].copy_from_slice(b"behind its table");
    data
}

#[test]
fn a_path_goes_to_its_drive() {
    let drives = [Drive::new(b'g', Path::new(r"C:\a game")), Drive::new(b't', Path::new(r"D:\while\"))];
    let real = |path: &str| String::from_utf16(&real(&drives, &spelled(path))).unwrap();
    assert_eq!(real("g:/common/data.meta"), r"C:\a game\common\data.meta");
    assert_eq!(real(r"G:\one\two"), r"C:\a game\one\two");
    assert_eq!(real("G://settings/"), r"C:\a game\settings\");
    assert_eq!(real("xg:/xbs_splash.png"), r"C:\a game\xbs_splash.png");
    assert_eq!(real("g:"), r"C:\a game\");
    assert_eq!(real("/??/T:"), r"D:\while\");
    assert_eq!(real(r"\??\t:\x.tmp"), r"D:\while\x.tmp");
    assert_eq!(real("/?/T:"), r"D:\while\");
    assert_eq!(real(r"\\?\g:\x"), r"C:\a game\x");
    // What is on none of them stays as it is.
    assert_eq!(real("D:/LocalDumps"), r"D:\LocalDumps");
    assert_eq!(real("a name.txt"), "a name.txt");
    assert_eq!(real(""), "");
}

/// This machine may have a drive G: or T: of its own. A path that begins with one of the real folders is real already.
#[test]
fn a_real_path_stays() {
    let drives = [Drive::new(b'g', Path::new(r"G:\Games\Größe")), Drive::new(b't', Path::new("T:/while/")), Drive::only(Path::new(r"G:\data\storage"))];
    let real = |path: &str| String::from_utf16(&real(&drives, &spelled(path))).unwrap();
    let once = real("g:/common/data.meta");
    assert_eq!(once, r"G:\Games\Größe\common\data.meta");
    assert_eq!(real(&once), once);
    assert_eq!(real("g:/games/GRÖSSE/x"), r"G:\Games\Größe\games\GRÖSSE\x");
    assert_eq!(real("g:/games/GRÖßE/x"), r"g:\games\GRÖßE\x");
    assert_eq!(real(r"\\?\G:\Games\Größe"), r"\\?\G:\Games\Größe");
    assert_eq!(real(&real("t:/x.tmp")), r"T:\while\x.tmp");
    assert_eq!(real(r"G:\data\storage\kept.bin"), r"G:\data\storage\kept.bin");
    // A name that only begins like a folder's is not in it.
    assert_eq!(real("g:/data/storage2/x"), r"G:\Games\Größe\data\storage2\x");
    // A drive's root holds everything of its letter: there the engine's way of naming counts.
    let drives = [Drive::new(b'g', Path::new(r"T:\")), Drive::new(b't', Path::new(r"G:\"))];
    let real = |path: &str| String::from_utf16(&super::real(&drives, &spelled(path))).unwrap();
    assert_eq!((real("g:/x"), real("t:/x")), (r"T:\x".into(), r"G:\x".into()));
}

/// A file that is not packed is read as it is, in pieces if it is long, and not beyond its end.
#[test]
fn a_plain_file_is_read_anywhere() {
    threads();
    let folder = Folder::new("plain");
    let says = bytes(70_000, 7);
    let file = folder.file("Plain.DAT", &says);
    assert_eq!((file.bytes, &*file.file.name, &file.mark[..]), (70_000, "g:\\plain.dat", &says[..16]));
    assert!(file.time > 0 && file.table().is_empty());
    let mut out = vec![0; 30_001];
    read(file, 12_345, out.as_mut_ptr(), 30_001);
    assert_eq!(out, says[12_345..42_346]);
    assert_eq!(file.reads(0, 0, 70_000).unwrap().len(), 1);
    assert!(file.reads(1, 0, 70_000).is_none());
    assert!(file.reads(70_000, 0, 0).unwrap().is_empty());
}

/// Of a packed one, the bytes asked for come out of its blocks.
#[test]
fn a_packed_file_is_read_by_its_blocks() {
    threads();
    let folder = Folder::new("packed");
    let parts = [(0, bytes(8192, 1)), (8, bytes(12_288, 2)), (10, bytes(4096, 3)), (0, bytes(4096, 4)), (0, bytes(16_384, 5)), (8, bytes(131_072, 6))];
    let says: Vec<u8> = parts.iter().flat_map(|(_, says)| says.clone()).collect();
    let file = folder.file("packed.bin", &packed(&parts));
    assert_eq!((file.bytes, file.table().len(), &file.mark), (says.len() as u64, 7, b"behind its table"));
    let get = |at: usize, n: usize| {
        let mut out = vec![0xCC; n];
        read(file, at as u64, out.as_mut_ptr(), n as u32);
        out
    };
    assert_eq!(get(0, says.len()), says);
    // How it begins is what its first block says. (What stands behind its table is something else.)
    assert_eq!(get(0, 16), says[..16]);
    // One packed block, and two that are not with what is between them.
    assert_eq!(get(8192, 12_288), says[8192..20_480]);
    assert_eq!(get(100, 8092 + 12_288 + 4096 + 50), says[100..24_626]);
    assert_eq!(get(24_600, 5000), says[24_600..29_600]);
    let count = |at: u64, n: u64| file.reads(at, 0, n).map(|reads| reads.len());
    assert_eq!((count(0, says.len() as u64), count(8192, 12_288), count(24_600, 5000)), (Some(6), Some(1), Some(2)));
    // A packed one can only be had whole, and there is nothing behind the last one.
    assert_eq!((count(8192, 100), count(9000, 11_480), count(0, says.len() as u64 + 1)), (None, None, None));
}

#[test]
fn a_file_with_a_table_beyond_its_end_is_not_opened() {
    let folder = Folder::new("broken");
    let path = folder.0.join("broken.bin");
    let mut all = PACKED.to_vec();
    all.extend_from_slice(&1000u32.to_le_bytes());
    all.resize(600, 0);
    std::fs::write(&path, all).unwrap();
    let there: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    assert!(GameFile::new(File::open(&there, "").unwrap()).is_err());
}

/// Many files at once, by several threads: each one's place gets its file, and who waits is told once.
#[test]
fn many_files_are_opened_at_once() {
    let folder = Folder::new("many");
    for i in 0..6 {
        std::fs::write(folder.0.join(format!("{i}.x")), vec![i as u8; 100 + i]).unwrap();
    }
    let names: Vec<_> = (0..8).map(|i| std::ffi::CString::new(folder.0.join(format!("{i}.x")).to_str().unwrap()).unwrap()).collect();
    let paths: Vec<*const c_char> = names.iter().map(|name| name.as_ptr()).chain([std::ptr::null()]).collect();
    // SAFETY: an event of this test's.
    let done = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    let left = Left { parts: std::sync::atomic::AtomicU32::new(3 | 0x8000_0000), _0: 0, done };
    let mut files = [std::ptr::dangling::<GameFile>(); 9];
    let there = files.as_mut_ptr() as usize;
    std::thread::scope(|scope| {
        for (i, paths) in paths.chunks(3).enumerate() {
            let many = Many { _0: [0; 4], paths: paths.as_ptr(), count: 3, left: &left, first: i * 3, files: there as *mut _ };
            let many = &raw const many as usize;
            assert_eq!(scope.spawn(move || open_many(many as *const Many)).join().unwrap(), 1);
        }
    });
    assert_eq!(left.parts.load(Relaxed), 0x8000_0000);
    // SAFETY: the event, and files that were opened for good.
    unsafe {
        assert_eq!(windows_sys::Win32::System::Threading::WaitForSingleObject(done, 0), 0);
        for (i, file) in files.iter().enumerate() {
            assert_eq!(file.as_ref().map(|file| file.bytes), (i < 6).then_some(100 + i as u64), "{i}");
        }
        CloseHandle(done);
    }
}

/// Every file of the game's can be opened, and a block of every kind in it be read.
#[test]
#[ignore = "needs the game's folder (HUSTLER_TEST_GAME)"]
fn the_games_own_files_can_be_read() {
    threads();
    let mut folders = vec![PathBuf::from(std::env::var("HUSTLER_TEST_GAME").unwrap())];
    let (mut files, mut blocks, mut bytes) = (0, [0; 16], 0);
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap()) {
            if entry.file_type().unwrap().is_dir() {
                folders.push(entry.path());
                continue;
            }
            let file = open_at(&entry.path());
            files += 1;
            let table = file.table();
            let step = (table.len() / 150).max(1);
            for i in (0..table.len().saturating_sub(1)).step_by(step) {
                let block = Block::between(table[i], table[i + 1]);
                let mut out = vec![0; block.bytes as usize];
                let reads = file.reads(block.first, out.as_mut_ptr() as usize, block.bytes).unwrap();
                assert!(block.packing.is_some() && reads.len() == usize::from(block.bytes != 0), "{} block {i}: {block:?}", file.file.name);
                assert!(reads::now(reads), "{} block {i}: {block:?}", file.file.name);
                blocks[(table[i] >> 26 & 0xF) as usize] += 1;
                bytes += out.len();
            }
        }
    }
    println!("{files} files, blocks by kind {blocks:?}, {} MiB", bytes >> 20);
    assert!(files > 100 && blocks[8] > 1000 && blocks[1] > 100 && blocks[7] > 10);
}
