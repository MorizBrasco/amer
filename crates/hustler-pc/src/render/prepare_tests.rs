use super::*;
use crate::render::compiled::Compiled;
use crate::render::compiled::tests::folder as test_folder;
use crate::render::desc::Stage;
use crate::render::pack::{name, tests::real};
use crate::render::testgpu::Gpu;

/// The other process of [`another_process_compiles_what_is_missing`]: its folder.
const OTHER: &str = "HUSTLER_TEST_COMPILES";

/// A PC on which the first version switched Windows' cache off has its word that nothing is missing, and Windows' file is there as it was: 4096 bytes.
#[test]
fn what_the_first_version_said_counts_only_if_windows_file_can_have_it() {
    let folder = test_folder("ready-first");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(compiled::LIST), vec![1; compiled::HEAD + 2000 * compiled::ENTRY]).unwrap();
    let ready = Ready::new(&folder, Path::new("larp.exe"), b"a card", &[]);
    for (bytes, first) in [(20 << 20, true), (4096, false)] {
        ready.say(Some(&Place { name: "a1".into(), made: 7, bytes })).unwrap();
        assert!(ready.is_where(|_| true).is_some(), "this version's own word");
        assert!(ready.is_where(|_| false).is_none(), "Windows' file is gone");
        let mut said = std::fs::read(&ready.file).unwrap();
        said[..Ready::TAG.len()].copy_from_slice(Ready::FIRST);
        std::fs::write(&ready.file, said).unwrap();
        assert_eq!(ready.is_where(|_| true).is_some(), first, "the first version's, with {bytes} bytes");
    }
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn nothing_is_missing_only_for_what_was_looked_at() {
    let folder = test_folder("ready");
    std::fs::create_dir_all(&folder).unwrap();
    let file = |name: &str, bytes: usize| {
        let path = folder.join(name);
        std::fs::write(&path, vec![1; bytes]).unwrap();
        path
    };
    let (pack, list, kept) = (file("render.pack", 100), file("render.pipelines", 50), file(compiled::LIST, 64 + 48));
    let from = |program: &str, head: &[u8]| Ready::new(&folder, Path::new(program), head, &[pack.clone(), list.clone(), folder.join("not there")]);
    let ready = |head: &[u8]| from(r"D:\Games\VI\larp.exe", head);
    assert!(!ready(b"a card").is().is_some(), "nobody looked yet");
    ready(b"a card").say(None).unwrap();
    assert!(ready(b"a card").is().is_some() && !ready(b"another driver").is().is_some());
    // Windows keeps its half for one path, however that is written.
    assert!(from(r"d:\games\vi\LARP.exe", b"a card").is().is_some() && !from(r"D:\Games\Other\larp.exe", b"a card").is().is_some());
    // More is kept than then: that is as good. Less: somebody deleted it.
    file(compiled::LIST, 64 + 2 * 48);
    assert!(ready(b"a card").is().is_some());
    file(compiled::LIST, 64);
    assert!(!ready(b"a card").is().is_some());
    std::fs::remove_file(&kept).unwrap();
    assert!(!ready(b"a card").is().is_some());
    file(compiled::LIST, 64 + 48);
    assert!(ready(b"a card").is().is_some());
    // Another list, or the same one as another file.
    file("render.pipelines", 51);
    assert!(!ready(b"a card").is().is_some());
    ready(b"a card").say(None).unwrap();
    let other = std::time::SystemTime::now() + Duration::from_secs(100);
    std::fs::File::options().write(true).open(&list).unwrap().set_modified(other).unwrap();
    assert!(!ready(b"a card").is().is_some());
    ready(b"a card").say(None).unwrap();
    assert!(ready(b"a card").is().is_some());
    ready(b"a card").no_longer();
    assert!(!ready(b"a card").is().is_some());
    // Where Windows keeps its half there is nothing any more.
    ready(b"a card").say(Some(&Place { name: "0".into(), made: 5, bytes: 7 })).unwrap();
    assert!(!ready(b"a card").is().is_some());
    // Cut short, or something else.
    let name = ready(b"a card").file.file_name().unwrap().to_string_lossy().into_owned();
    for bytes in [0, 8, 24, 47, 49] {
        file(&name, bytes);
        assert!(!ready(b"a card").is().is_some(), "{bytes} bytes");
    }
    let _ = std::fs::remove_dir_all(&folder);
}

/// Of a kind that fades for the first time all forms with the quad mask are missing. What is drawn whole tells nothing new.
#[test]
fn something_is_missing_when_a_new_kind_fades() {
    let folder = test_folder("ready-fading");
    let (drawn, _) = crate::render::ahead::Drawn::open(&folder).unwrap();
    let of = || Ready::new(&folder, Path::new("larp.exe"), b"a card", &[]).of;
    let words = [&[1, 0][..], &5u64.to_le_bytes(), &[1]].concat();
    let vertex = created::pipeline(&words).unwrap();
    let before = of();
    drawn.note(&vertex, false, &words);
    assert_eq!(of(), before);
    drawn.note(&vertex, true, &words);
    assert_ne!(of(), before);
    drop(drawn);
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn it_is_not_whole_while_another_start_could_do_more() {
    assert!(is_whole(true, 0, 0));
    assert_eq!([(false, 0, 0), (true, 1, 0), (true, 0, 1)].map(|(through, another, lost)| is_whole(through, another, lost)), [false; 3]);
    // What could not be written is known when all of it had its turn.
    let folder = test_folder("not_written");
    std::fs::create_dir_all(&folder).unwrap();
    let kept = compiled::Compiled::open(&folder, [7; compiled::HEAD]).unwrap();
    let lost = kept.not_written_at_last();
    kept.put(1, vec![5; 100]);
    kept.put(2, Vec::new());
    drop(kept);
    assert_eq!(lost(), 1);
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn both_see_the_same_sheet() {
    let one = Shared::new().unwrap();
    // (The other process has a handle of its own for the same memory.)
    let mut same = HANDLE::default();
    // SAFETY: plain calls about this process.
    unsafe {
        use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
        use windows::Win32::System::Threading::GetCurrentProcess;
        let own = GetCurrentProcess();
        DuplicateHandle(own, one.memory.0, own, &mut same, 0, false, DUPLICATE_SAME_ACCESS).unwrap();
    }
    let other = Shared::of(Owned(same)).unwrap();
    assert_eq!((other.far(), other.names()), (Far::default(), Vec::new()));
    let far = Far { looked: 20, missing: 9, made: 3, work: 700, done: 500 };
    other.is(far);
    let names = [r"NVIDIA\DXCache\0002a91ab3aa6b95.nvph", r"D3DSCache\c20a976f3ebf293a\A.dxcache-shm"].map(str::to_owned);
    other.write(&names);
    assert_eq!((one.far(), one.names()), (far, names.to_vec()));
    // More than there is room for: whole names, as many as fit.
    let many: Vec<String> = (0..1000).map(|i| format!("a file with number {i:04}")).collect();
    other.write(&many);
    let read = one.names();
    assert_eq!(read, many[..read.len()]);
    assert_eq!(read.len(), (16 << 10) / (many[0].len() + 1));
}

#[test]
fn how_long_it_takes_follows_the_last_half_minute() {
    let (mut speed, began) = (Speed::default(), Instant::now());
    let far = |done, work| Far { looked: 7, missing: 5, made: 1, work, done };
    let mut at = |s: u64, done| speed.left(began + Duration::from_secs(s), far(done, 10_000)).map(|l| l.as_secs());
    assert_eq!((at(0, 0), at(3, 300)), (None, None), "too early to say");
    assert_eq!(at(10, 1000), Some(90));
    // From here on it is ten times slower; half a minute later nothing of the first is counted any more.
    for s in 11..=60 {
        at(s, 1000 + 10 * (s as u32 - 10));
    }
    assert_eq!(at(61, 1510), Some(849));
    assert_eq!(at(62, 10_000), Some(0));
    // Nothing done for long: nobody knows.
    let mut speed = Speed::default();
    assert_eq!((speed.left(began, far(5, 10)), speed.left(began + Duration::from_secs(9), far(5, 10))), (None, None));
}

#[test]
fn work_is_shared_and_can_be_broken_off() {
    let done = Mutex::new(Vec::new());
    let mut looked = 0;
    let whole = each(100, 4, &mut |n| {
        looked = n;
        true
    }, &|i| lock(&done).push(i));
    let mut all = lock(&done).clone();
    all.sort_unstable();
    assert_eq!((whole, all, looked), (true, (0..100).collect(), 100));
    // What is begun is brought to its end, and no more is begun.
    let count = AtomicUsize::new(0);
    let whole = each(1_000_000, 4, &mut |_| false, &|_| {
        std::thread::sleep(Duration::from_millis(1));
        count.fetch_add(1, Relaxed);
    });
    assert!(!whole && count.load(Relaxed) < 1000, "{}", count.load(Relaxed));
    assert!(each(0, 4, &mut |_| true, &|_| unreachable!()));
}

#[test]
fn what_is_wanted_most_goes_first_and_the_same_programs_not_at_once() {
    // A pipeline of a mesh and a pixel program, which cost as much as their sum.
    let of = |mesh: u64, pixel: u64| Pipeline { compute: None, mesh: Some(mesh), vertex: None, pixel: Some(pixel), graphics: None };
    let wanted = [
        (0, (of(1, 5), false)),
        (0, (of(1, 5), false)),
        (0, (of(90, 5), false)),
        // (Another form of the pixel program: the driver does not know that one.)
        (0, (of(1, 5), true)),
        (2, (of(1, 5), false)),
        (2, (of(1, 60), false)),
        (2, (of(300, 60), false)),
        (2, (of(1, 60), false)),
    ];
    let work = |p: &Pipeline| (p.mesh.unwrap() + p.pixel.unwrap()) as u32;
    let in_turn = |wanted: &[(u8, Wanted)], missing: &[(usize, Missing)]| in_turn(wanted, missing, &work).iter().map(|t| (t.i, t.work)).collect::<Vec<_>>();
    let whole = |all: &[usize]| all.iter().map(|&i| (i, Missing::Whole)).collect::<Vec<_>>();
    let all = whole(&(0..wanted.len()).collect::<Vec<_>>());
    assert_eq!(in_turn(&wanted, &all), [(2, 95), (0, 6), (3, 6), (1, AGAIN), (6, 360), (5, 61), (4, AGAIN), (7, AGAIN)]);
    // What was compiled in an earlier start is nothing the driver still knows.
    assert_eq!(in_turn(&wanted, &whole(&[1, 4, 7])), [(1, 6), (7, 61), (4, AGAIN)]);
    assert!(in_turn(&wanted, &[]).is_empty());
    // Where the first half is kept, there is less to do.
    let some = [(5, Missing::Rest), (6, Missing::Rest), (7, Missing::Whole)];
    assert_eq!(in_turn(&wanted, &some), [(6, 60), (5, 11), (7, AGAIN)]);
}

/// Some pipelines of the engine's own list, as a list of its own.
fn some_of(list: &Path, every: usize, most: usize, to: &Path) -> usize {
    let have = std::fs::read(list).unwrap();
    let mut rest = &have[8..];
    let (mut out, mut n, mut taken) = (have[..8].to_vec(), 0, 0);
    while let Some((len, _)) = rest.split_first_chunk::<4>() {
        let (record, more) = rest.split_at(4 + u32::from_le_bytes(*len) as usize);
        if n % every == 0 && taken < most {
            out.extend(record);
            taken += 1;
        }
        (rest, n) = (more, n + 1);
    }
    std::fs::write(to, out).unwrap();
    taken
}

/// Both sides, with the game's own programs and the card: the other process compiles what is missing, says how far it is, ends when nobody wants to wait
/// any more, and the next one goes on there. What Windows has of it is known for as long as it is there.
#[test]
fn another_process_compiles_what_is_missing() {
    let Some(gpu) = Gpu::get() else { return };
    let pack = real();
    let engine = pack.with_extension("pipelines");
    let work_in = |folder: &Path| (folder.join("kept"), folder.join("some.pipelines"));
    let open = |folder: &Path| Compiled::open(folder, compiled::card(&gpu.device).unwrap());
    if let Some(folder) = std::env::var_os(OTHER).map(PathBuf::from) {
        let (kept, list) = work_in(&folder);
        let pipelines = Pipelines::with(&gpu.device, Arc::new(Pack::open(&pack).unwrap()), 0, Some(open(&kept).unwrap())).unwrap();
        let pipelines = pipelines.finishing(finished(&gpu.device, Some(&kept)));
        let ended = work(pipelines, &[list], Vec::new(), 4, ByGame::handed());
        gone(if ended.is_ok() { 0 } else { 5 });
    }
    if !pack.is_file() || !engine.is_file() {
        eprintln!("the game's programs are not here: {}", pack.display());
        return;
    }
    let folder = test_folder("another");
    let (kept, list) = work_in(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let half = some_of(&engine, 1500, 24, &list) as u32;
    let other = || {
        let mut other = Command::new(std::env::current_exe().unwrap());
        other.args(["--exact", "render::prepare::tests::another_process_compiles_what_is_missing", "--test-threads=1"]).env(OTHER, &folder);
        other.stdout(std::process::Stdio::null());
        other
    };
    // Nobody wants to wait at all.
    assert_eq!(by_another(other(), &mut |_| false).unwrap().0, false);
    let first = open(&kept).unwrap().len() as u32;
    assert!(first <= half);
    // The next one has the rest to do, one with a longer list what is new in it; and then there is nothing left.
    let mut last = Far::default();
    let mut whole = || {
        let look = &mut |far| {
            last = far;
            true
        };
        let (came, names) = by_another(other(), look).unwrap();
        assert!(came);
        assert_eq!(last.done, last.work);
        (last, names)
    };
    let made = |far: Far| (far.made, far.missing);
    assert_eq!(made(whole().0), (half - first, half - first));
    assert_eq!(open(&kept).unwrap().len() as u32, half);
    let n = some_of(&engine, 1500, 48, &list) as u32;
    assert_eq!(made(whole().0), (n - half, n - half));
    assert_eq!(open(&kept).unwrap().len() as u32, n);
    let (far, names) = whole();
    // (Also then it says that it is at work.)
    assert_eq!((made(far), far.looked), ((0, 0), n));
    // Somebody emptied Windows' folder, as far as this knows: the other half is made of all of them, and no first one.
    if let Some(place) = Place::among(&names) {
        assert!(place.is_there() && place.bytes > 0);
        let list = || std::fs::read_dir(&kept).unwrap().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).filter(|f| f.starts_with("finished-"));
        assert_eq!(list().collect::<Vec<_>>(), [format!("finished-{}.bin", place.name)]);
        std::fs::remove_file(kept.join(list().next().unwrap())).unwrap();
        assert_eq!(made(whole().0), (n, n));
        assert_eq!(open(&kept).unwrap().len() as u32, n);
        assert_eq!(made(whole().0), (0, 0));
    }
    // One that cannot do it says so: here somebody else writes the files.
    let held = open(&kept).unwrap();
    let why = by_another(other(), &mut |_| true).unwrap_err();
    assert!(why.contains("ended with"), "{why}");
    drop(held);
    // And one that is not there.
    assert!(by_another(Command::new(folder.join("nobody.exe")), &mut |_| true).is_err());
    let _ = std::fs::remove_dir_all(&folder);
}

/// What it costs to have the engine's pipelines compiled: one line for each of some of them, in the file `HUSTLER_TEST_COSTS`. For the order they are
/// compiled in, and for saying how long it takes. It tells nothing in a program the driver already keeps something for: start it under a new name.
/// `HUSTLER_TEST_HOW`: `random` (so many as `HUSTLER_TEST_COUNT`), or `same` (some of each pixel program's, one after another).
#[test]
#[ignore = "a measurement"]
fn what_a_pipeline_costs() {
    let Some(gpu) = Gpu::get() else { return };
    let variable = |name: &str| std::env::var(name).ok();
    let pack = Arc::new(Pack::open(&real()).unwrap());
    let all = created::pipelines(&real().with_extension("pipelines")).unwrap();
    let count = |of: &dyn Fn(&Pipeline) -> Option<(u64, u64)>| all.iter().filter_map(of).collect::<std::collections::HashSet<_>>().len();
    println!(
        "{} pipelines: {} of compute ({} programs), {} without a pixel program ({} programs before it), {} pixel programs, {} pairs with one",
        all.len(),
        all.iter().filter(|p| p.compute.is_some()).count(),
        count(&|p| p.compute.map(|c| (c, 0))),
        all.iter().filter(|p| p.compute.is_none() && p.pixel.is_none()).count(),
        count(&|p| if p.compute.is_none() && p.pixel.is_none() { p.mesh.or(p.vertex).map(|v| (v, 0)) } else { None }),
        count(&|p| p.pixel.map(|p| (p, 0))),
        count(&|p| p.pixel.map(|x| (x, p.mesh.or(p.vertex).unwrap_or(0)))),
    );
    // (A plain row of numbers that looks like chance, the same every time.)
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut chance = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let most: usize = variable("HUSTLER_TEST_COUNT").and_then(|n| n.parse().ok()).unwrap_or(1500);
    // Groups: the pipelines of one are compiled one after another.
    let groups: Vec<Vec<usize>> = if variable("HUSTLER_TEST_HOW").as_deref() == Some("same") {
        let mut of = std::collections::BTreeMap::<u64, Vec<usize>>::new();
        all.iter().enumerate().filter_map(|(i, p)| Some((p.pixel?, i))).for_each(|(p, i)| of.entry(p).or_default().push(i));
        let mut many: Vec<_> = of.into_values().filter(|g| g.len() >= 6).collect();
        (0..most.min(many.len())).map(|_| many.swap_remove(chance(many.len()))).map(|g| g.into_iter().take(6).collect()).collect()
    } else {
        (0..most).map(|_| vec![chance(all.len())]).collect()
    };
    let folder = test_folder("costs");
    let kept = Compiled::open(&folder, compiled::card(&gpu.device).unwrap()).unwrap();
    let pipelines = Pipelines::with(&gpu.device, pack.clone(), 0, Some(kept)).unwrap();
    let lines = Mutex::new(vec!["group,place,index,kind,first,pixel,first_bytes,pixel_bytes,ms".to_owned()]);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get() - 2);
    let began = Instant::now();
    each(groups.len(), threads, &mut |_| true, &|g| {
        for (place, &i) in groups[g].iter().enumerate() {
            let p = &all[i];
            let (first, stage) = if let Some(c) = p.compute { (c, Stage::Compute) } else if let Some(m) = p.mesh { (m, Stage::Mesh) } else { (p.vertex.unwrap_or(0), Stage::Vertex) };
            let bytes = |hash: u64, stage| pack.find(hash, stage).map_or(0, |f| f.code.len());
            let pixel = p.pixel.map_or(0, |h| bytes(h, Stage::Pixel));
            let began = Instant::now();
            let made = pipelines.keep(p, false);
            let ms = began.elapsed().as_secs_f64() * 1000.0;
            if made == Ok(true) {
                let line = format!("{g},{place},{i},{},{first:x},{:x},{},{pixel},{ms:.2}", name(stage), p.pixel.unwrap_or(0), bytes(first, stage));
                lock(&lines).push(line);
            }
        }
    });
    let lines = lock(&lines).join("\n");
    println!("{} compiled in {:.1} s with {threads} threads", lines.lines().count() - 1, began.elapsed().as_secs_f64());
    if let Some(file) = variable("HUSTLER_TEST_COSTS") {
        std::fs::write(file, lines).unwrap();
    }
    println!("kept beside it: {:?}", driver::files());
    drop(pipelines);
    let _ = std::fs::remove_dir_all(&folder);
}
