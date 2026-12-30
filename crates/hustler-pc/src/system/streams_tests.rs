use super::super::files::tests::{Folder, bytes, packed, stream as packed_stream, threads};
use super::*;

fn count(stream: *mut Stream) -> (u32, bool) {
    // SAFETY: a stream of the test's.
    unsafe { ((*stream).count, (*stream).handed_in) }
}

/// Parts of files, as the engine's streaming asks for them: queued, handed in, asked about until they are there.
#[test]
fn a_stream_goes_round_as_the_engine_has_it() {
    threads();
    let folder = Folder::new("stream");
    let parts = [(8, bytes(8192, 1)), (0, bytes(4096, 2)), (8, bytes(20_480, 3))];
    let says: Vec<u8> = parts.iter().flat_map(|(_, says)| says.clone()).collect();
    let (a, b) = (folder.file("a.bin", &packed(&parts)), folder.file("b.bin", &says));
    let s = make(0x1234, 0x1000, 1, 2, 0);
    // SAFETY: a stream of the test's.
    assert_eq!(unsafe { ((*s).device, (*s).room, (*s).lane) }, (0x1234, 0x1000, reads::URGENT));
    assert_eq!((done(0, s), count(s)), (0, (0, false)));
    for round in 0..3 {
        let mut out = vec![0xCCu8; says.len() * 2 + 10];
        let to = out.as_mut_ptr() as usize;
        assert_eq!(reads_for(0, s, a, 0, says.len() as u64), 3);
        assert_eq!(read_file(0, s, a, 0, to, 0, says.len() as u64), 1);
        assert_eq!(read_file(0, s, b, 5, to, says.len(), says.len() as u64 - 5), 1);
        assert_eq!(count(s), (4, round == 1));
        // (Nothing has begun: the engine may still be at it.)
        assert!(out.iter().all(|&byte| byte == 0xCC));
        assert_eq!((hand_in(0, s), count(s)), (1, (5, true)));
        if round == 0 {
            while done(0, s) == 0 {
                std::thread::yield_now();
            }
            // It takes new ones now, but counts as handed in until somebody waits.
            assert_eq!(count(s), (0, true));
        } else {
            assert_eq!((wait(0, s), count(s)), (1, (0, false)));
        }
        assert!(out[..says.len()] == says && out[says.len()..says.len() * 2 - 5] == says[5..] && out[says.len() * 2 - 5..] == [0xCC; 15]);
    }
    // An empty one that is handed in is there at once.
    assert_eq!((hand_in(0, s), count(s), done(0, s), wait(0, s), count(s)), (1, (0, true), 1, 1, (0, false)));
    end(0, s);
    end(0, std::ptr::null_mut());
}

/// The word that describes a piece of kind 2, 3 or 4.
fn word(kind: u8, piece: Piece) -> u64 {
    let unused = u64::from(piece.step - piece.stored);
    let (step, bytes, how) = (u64::from(piece.step), u64::from(piece.bytes), if piece.packed { 3u64 } else { 0 });
    match kind {
        2 => bytes >> 4 | step << 28 | unused << 58 | how << 62,
        3 => (0x1_0000 - bytes) | (0x1_0000 - u64::from(piece.stored)) << 16 | how << 60,
        _ => bytes | step << 24 | unused << 52 | how << 56,
    }
}

/// Pieces one behind the other go into the ranges there is room in, from the first that is wanted on: from a file and from memory.
#[test]
fn pieces_go_into_their_ranges() {
    threads();
    let folder = Folder::new("pieces");
    // Each step a multiple of 16, for the words have no more of it.
    let says: Vec<Vec<u8>> = [0x4000, 0x4000, 0x8000, 0x2000, 0x6000].iter().enumerate().map(|(i, &n)| bytes(n, 20 + i as u32)).collect();
    let mut all = bytes(48, 9);
    let mut words = Vec::new();
    for (i, says) in says.iter().enumerate() {
        let packed = i != 2;
        let stored = if packed { packed_stream(says) } else { says.clone() };
        let step = stored.len().next_multiple_of(16);
        let piece = Piece { stored: stored.len() as u32, step: step as u32, bytes: says.len() as u32, packed };
        words.push(word(2, piece));
        assert_eq!(Piece::of(words[i], 2), piece);
        let end = all.len() + step;
        all.extend(stored);
        all.resize(end, 0);
    }
    let file = folder.file("a.bin", &all);
    for (memory, first) in [(0, 0), (1, 0), (0, 2), (1, 3)] {
        let (mut one, mut two, mut three) = (vec![1u8; 0x8000], vec![1u8; 0xA000], vec![1u8; 0x6000]);
        let ranges = [&mut one, &mut two, &mut three].map(|range| Range { at: range.as_mut_ptr() as usize, bytes: range.len() as u64 });
        let ranges = Listed { first: ranges.as_ptr(), count: 3 };
        let list = Listed { first: words.as_ptr(), count: 5 };
        let s = make(0, 0x100, 0, 0, memory);
        let from = if memory == 1 { all.as_ptr() as usize } else { &raw const *file as usize };
        assert_eq!(read_many(0, s, from, 48, first, &ranges, &list, 2), 1);
        assert_eq!(count(s).0, 5 - first);
        hand_in(0, s);
        wait(0, s);
        end(0, s);
        let got = [&one[..0x4000], &one[0x4000..], &two[..0x8000], &two[0x8000..], &three];
        for (i, (got, says)) in got.iter().zip(&says).enumerate() {
            let right = if i < first as usize { got.iter().all(|&byte| byte == 1) } else { *got == &says[..] };
            assert!(right, "piece {i} from {memory} on {first}");
        }
    }
    // One at a time as well.
    let mut out = vec![1u8; 0x4000 + 7];
    let s = make(0, 0x100, 0, 1, 0);
    assert_eq!(read(0, s, &raw const *file as usize, 48, out.as_mut_ptr() as usize, 7, words[0], 2), 1);
    hand_in(0, s);
    wait(0, s);
    end(0, s);
    assert!(out[7..] == says[0] && out[..7] == [1; 7]);
}

#[test]
fn a_word_says_what_a_piece_is() {
    let piece = |stored, step, bytes, packed| Piece { stored, step, bytes, packed };
    for (kind, piece) in [
        (2, piece(0x1235, 0x1240, 0x4000, true)),
        (2, piece(0x4000, 0x4000, 0x4000, false)),
        (3, piece(0x1_0000, 0x1_0000, 0x1_0000, true)),
        (3, piece(0x8FF3, 0x9000, 0x1_0000, true)),
        (4, piece(0x123_4561, 0x123_4570, 0xABC_DEF1, true)),
        (4, piece(0x10, 0x10, 0x10, false)),
    ] {
        assert_eq!(Piece::of(word(kind, piece), kind), piece, "kind {kind}");
    }
    assert_eq!(Piece::of(u64::MAX, 7), piece(0, 0, 0, false));
}

/// The engine's own function for these words says the same: run from the game's program, which it needs nothing else of.
#[test]
#[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
fn the_engine_reads_a_word_the_same_way() {
    use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
    let program = std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").unwrap()).unwrap();
    let info = larp_pe::ImageInfo::parse(&program).unwrap();
    let at = info.rva_to_file_offset(0x550_DB40).unwrap() as usize;
    // SAFETY: a page of the test's, with the function in it.
    let engine: extern "system" fn(u64, u8, *mut [u32; 5]) = unsafe {
        let page = VirtualAlloc(None, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
        std::ptr::copy_nonoverlapping(program[at..].as_ptr(), page.cast(), 1024);
        std::mem::transmute(page)
    };
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for i in 0..200_000 {
        x = x.wrapping_mul(0xD129_0DDB_53C4_3E49).rotate_left(23) ^ 0x94D0_49BB_1331_11EB;
        for kind in 1..=5 {
            let mut says = [0; 5];
            engine(x, kind, &mut says);
            let ours = Piece::of(x, kind);
            let [stored, _, bytes, step, how] = says;
            assert_eq!((ours.stored, ours.bytes, ours.step, ours.packed), (stored, bytes, step, how & 0xFF == 3), "word {i}: {x:#x}, kind {kind}");
        }
    }
}
