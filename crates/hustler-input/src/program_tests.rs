//! Against the game's program itself, which is only read: `HUSTLER_TEST_PROGRAM=<the game's exe>`. What this crate replaces and patches is where
//! it says, nothing it leaves in place comes to the console's library, and the engine's own book gives our pad to a player.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use larp_pe::{ImageInfo, ImportSymbol};
use tracing::field::{Field, Visit};
use tracing::span;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};

use super::*;

/// The function that asks the library for its object, and who may be asking still: the end of the keyboards, for a token that only the function
/// that begins them would have made, and three small functions with callers of their own.
const LIBRARY: usize = 0x592_58A0;
const END_OF_KEYBOARDS: std::ops::Range<usize> = 0x43A_1B50..0x43A_1BDD;
const READING: std::ops::Range<usize> = 0x221_1B40..0x221_1BE0;
const READING_BEFORE: std::ops::Range<usize> = 0x221_1BE0..0x221_1C80;
const DEVICE_BY_NAME: std::ops::Range<usize> = 0x221_2780..0x221_2810;
const DEVICE: std::ops::Range<usize> = 0x221_2730..0x221_2780;

/// The functions replaced, and how long each is.
const REPLACED: [(usize, usize); 10] = [
    (0x592_57E0, 149),
    (0x221_1010, 55),
    (0x29_90A0, 122),
    (0x6A_ECE0, 593),
    (0x7A_4150, 1499),
    (0x53_98D0, 284),
    (0x29_8EE0, 336),
    (0x43A_0F00, 545),
    (0x43A_1C30, 810),
    (0x43A_16F0, 88),
];

/// What the rest of this crate changes in the program, and how many bytes at most.
const CHANGED_TOO: [(usize, usize, &str); 14] = [
    (0x7C_5EE1, 5, "the camera's turn back to the middle in a vehicle"),
    (0xD1_AB6A, 5, "the notch in a PlayStation pad's trigger in vehicles"),
    (0xE4_E3D0, 8, "the camera by the mouse"),
    (0x223_2FF0, 6, "the actions no pad has a button for"),
    (0x22B_F310, 7, "the mouse on the menus"),
    (0x232_2A20, 5, "the map's end of its input"),
    (0x232_2DC0, 6, "the map's end"),
    (0x232_2EA0, 8, "the mouse on the map"),
    (0x232_2EC3, 5, "the map's zoom"),
    (0x232_3392, 5, "the map's cursor"),
    (0x232_3DF0, 7, "the map's beginning of its input"),
    (0x4E5_9960, 17, "a PlayStation pad's haptics"),
    (0x619_4E18, 8, "a PlayStation pad's motors"),
    (0x65F_1CF0, 8, "a PlayStation pad's triggers and light"),
];

struct Program {
    file: Vec<u8>,
    info: ImageInfo,
}

impl Program {
    fn read() -> Self {
        let file = std::fs::read(std::env::var_os("HUSTLER_TEST_PROGRAM").expect("HUSTLER_TEST_PROGRAM")).unwrap();
        let info = ImageInfo::parse(&file).unwrap();
        Self { file, info }
    }

    fn at(&self, rva: usize, count: usize) -> &[u8] {
        let section = self.info.sections.iter().find(|s| (s.rva..s.rva + s.virtual_size).contains(&(rva as u32))).unwrap();
        let at = section.file_offset as usize + rva - section.rva as usize;
        &self.file[at..at + count]
    }

    /// Whence `function` is called or jumped to, and where its address is written.
    fn users(&self, function: usize) -> BTreeSet<usize> {
        let mut users = BTreeSet::new();
        let address = (self.info.image_base + function as u64).to_le_bytes();
        for section in &self.info.sections {
            let begin = section.file_offset as usize;
            let bytes = &self.file[begin..begin + section.file_size.min(section.virtual_size) as usize];
            let code = section.characteristics & 0x2000_0000 != 0;
            for (i, window) in bytes.windows(8).enumerate() {
                let rva = section.rva as usize + i;
                let jump = code && matches!(window[0], 0xE8 | 0xE9) && {
                    let far = i32::from_le_bytes([window[1], window[2], window[3], window[4]]);
                    (rva + 5).wrapping_add_signed(far as isize) == function
                };
                if jump || (window[0] == address[0] && window == address) {
                    users.insert(rva);
                }
            }
        }
        users
    }
}

#[test]
#[ignore = "needs the game's program"]
fn what_is_replaced_is_there_and_nothing_else_comes_to_the_library() {
    let program = Program::read();
    for (engine::Replaced { rva, entry, .. }, function) in engine::replaced().into_iter().zip(REPLACED) {
        assert_eq!(rva, function.0);
        assert_eq!(program.at(rva, entry.len()), entry, "+{rva:x}");
        assert!(matches!(program.at(rva - 1, 1), [0xCC | 0xC3]), "+{rva:x} is no beginning");
    }
    let (unused, call, _) = engine::UNUSED_CALL;
    assert_eq!(program.at(unused, 5), call);

    let is_ours = |at: usize| at == unused || REPLACED.iter().any(|&(rva, size)| (rva..rva + size).contains(&at));
    for (function, may) in [
        (LIBRARY, &[END_OF_KEYBOARDS, READING, READING_BEFORE, DEVICE_BY_NAME][..]),
        (READING.start, &[]),
        (READING_BEFORE.start, &[]),
        (DEVICE_BY_NAME.start, &[DEVICE]),
        (DEVICE.start, &[]),
    ] {
        let users = program.users(function);
        assert!(!users.is_empty(), "+{function:x}");
        let others: Vec<_> = users.iter().filter(|&&at| !is_ours(at) && !may.iter().any(|known| known.contains(&at))).collect();
        assert!(others.is_empty(), "+{function:x} is used at {others:x?} too");
    }

    // What `larp_game` changes for the prompts: a function's beginning, and a pointer to another function.
    let prompts = larp_game::identify(BUILD).unwrap().key_prompts;
    assert_eq!(program.at(prompts.class_lookup.0 as usize, prompts.class_lookup_entry.len()), prompts.class_lookup_entry);
    let pointer = u64::from_le_bytes(program.at(prompts.movie_address_builder.0 as usize, 8).try_into().unwrap());
    let builder = (pointer - program.info.image_base) as u32;
    let code = program.info.sections.iter().find(|s| (s.rva..s.rva + s.virtual_size).contains(&builder)).unwrap();
    assert_ne!(code.characteristics & 0x2000_0000, 0);

    let [(library, function, _)] = imports()[..] else { panic!("one function") };
    let import = program.info.imports.iter().find(|import| import.dll.eq_ignore_ascii_case(library)).unwrap();
    let functions: Vec<_> = import.entries.iter().map(|entry| entry.symbol.to_string()).collect();
    assert_eq!(functions, [function]);
    assert!(matches!(import.entries[0].symbol, ImportSymbol::Ordinal(1)));
}

/// Collects what is said as a warning or worse.
#[derive(Clone, Default)]
struct Warnings(Arc<Mutex<Vec<String>>>);

struct Text(String);

impl Visit for Text {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0 += &format!("{field}={value:?} ");
    }
}

impl tracing::Subscriber for Warnings {
    fn enabled(&self, of: &tracing::Metadata<'_>) -> bool {
        *of.level() <= tracing::Level::INFO
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut text = Text(String::new());
        event.record(&mut text);
        println!("{}: {}", event.metadata().level(), text.0);
        if *event.metadata().level() <= tracing::Level::WARN {
            self.0.lock().unwrap().push(text.0);
        }
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

/// The program as Windows would map it, at the place it wants, where its own addresses hold as they are in the file. Nothing it needs of Windows
/// is there.
fn map(program: &Program) -> (usize, usize) {
    let (base, size) = (program.info.image_base as usize, program.info.size_of_image as usize);
    // SAFETY: room of our own, if the place is free.
    let room = unsafe { VirtualAlloc(base as _, size, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) } as usize;
    assert_eq!(room, base, "the program's place is taken in this process");
    for section in &program.info.sections {
        let begin = section.file_offset as usize;
        let bytes = &program.file[begin..begin + section.file_size.min(section.virtual_size) as usize];
        // SAFETY: inside the room.
        unsafe { ((base + section.rva as usize) as *mut u8).copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
    }
    (base, size)
}

/// Where the program mapped at `base` is no longer what its file has: each place's beginning and end, those less than 16 bytes apart as one.
fn changed(program: &Program, base: usize) -> Vec<(usize, usize)> {
    const PAGE: usize = 4096;
    let mut places: Vec<(usize, usize)> = Vec::new();
    for section in &program.info.sections {
        let begin = section.file_offset as usize;
        let file = &program.file[begin..begin + section.file_size.min(section.virtual_size) as usize];
        // SAFETY: the section as `map` put it there.
        let mapped = unsafe { std::slice::from_raw_parts((base + section.rva as usize) as *const u8, file.len()) };
        for (page, (is, was)) in mapped.chunks(PAGE).zip(file.chunks(PAGE)).enumerate().filter(|(_, (is, was))| is != was) {
            for i in (0..is.len()).filter(|&i| is[i] != was[i]) {
                let rva = section.rva as usize + page * PAGE + i;
                match places.last_mut() {
                    Some((_, end)) if rva < *end + 16 => *end = rva + 1,
                    _ => places.push((rva, rva + 1)),
                }
            }
        }
    }
    places
}

#[test]
#[ignore = "needs the game's program"]
fn everything_finds_its_place_in_the_program() {
    let ini = std::env::temp_dir().join(format!("hustler-program-{}.ini", std::process::id()));
    let this = concat!(module_path!(), "::everything_finds_its_place_in_the_program");
    if !alone(this, &[("LARP_MNK", &"1"), ("LARP_MNK_BINDINGS", &ini), ("LARP_DS_TRIGGERS", &"1")]) {
        std::fs::remove_file(ini).unwrap();
        return;
    }
    let program = Program::read();
    let (base, size) = map(&program);
    assert!(mnk::enabled());
    assert_eq!(changed(&program, base), []);
    let warnings = Warnings::default();
    tracing::subscriber::with_default(warnings.clone(), || {
        // SAFETY: the program is mapped at `base`, and none of it runs.
        unsafe {
            engine::install(base).unwrap();
            playstation::install_hook(base, size);
            haptics::install(base);
            mouselook::install_asked(base);
            vehicle::install(base);
            native_actions::install(base);
        }
    });
    assert_eq!(*warnings.0.lock().unwrap(), [""; 0]);
    assert!(mouselook::installed() && mouselook::menus_complete());
    assert!(vehicle::auto_center_hook_active() && native_actions::installed());
    let replaced = engine::replaced().into_iter().map(|function| (function.rva, function.entry.len(), "the engine's own function"));
    let mut wanted: Vec<_> = replaced.chain([(engine::UNUSED_CALL.0, 5, "the unused call")]).chain(CHANGED_TOO).collect();
    wanted.sort_unstable();
    let changed = changed(&program, base);
    assert_eq!(changed.len(), wanted.len(), "{changed:x?}");
    for ((begin, end), (rva, size, what)) in changed.into_iter().zip(wanted) {
        assert!(rva <= begin && end <= rva + size, "+{begin:x} to +{end:x} is not +{rva:x}, {what}");
    }
    // A second time nothing is as expected, so nothing is changed.
    // SAFETY: as above.
    assert!(unsafe { engine::install(base) }.unwrap_err().contains("other code"));
}

/// What the engine's functions below need of the rest of the engine.
mod rest_of_the_engine {
    pub(super) extern "system" fn nothing() -> usize {
        0
    }
    pub(super) extern "system" fn fill(to: *mut u8, byte: i32, count: usize) -> *mut u8 {
        // SAFETY: the engine's own memory.
        unsafe { to.write_bytes(byte as u8, count) };
        to
    }
    pub(super) extern "system" fn copy(to: *mut u8, from: *const u8, count: usize) -> *mut u8 {
        // SAFETY: the engine's own memory.
        unsafe { to.copy_from(from, count) };
        to
    }
    pub(super) extern "system" fn room(align: usize, size: usize) -> usize {
        // SAFETY: a layout of the engine's own; it is never freed here.
        unsafe { std::alloc::alloc_zeroed(std::alloc::Layout::from_size_align(size.max(1), align.max(16)).unwrap()) as usize }
    }
}

/// The book and the first pad object are the program's own, made by its own code; of the engine around them there is only room, and locks that
/// nobody else wants.
#[test]
#[ignore = "needs the game's program"]
fn the_programs_own_book_gives_our_pad_to_a_player() {
    use crate::pad::{A, B, PadState, UP, Y};
    const BOOK: usize = 0x9AB_3020;
    const PAD: usize = 0x9AB_1CE0;
    if !alone(concat!(module_path!(), "::the_programs_own_book_gives_our_pad_to_a_player"), &[]) {
        return;
    }

    let program = Program::read();
    let (base, _) = map(&program);
    // SAFETY: the program is mapped at `base`, and only this thread runs any of it.
    unsafe { engine::install(base) }.unwrap();
    let nothing = rest_of_the_engine::nothing as *const () as usize;
    let room = rest_of_the_engine::room as *const () as usize;
    for import in program.info.imports.iter().flat_map(|library| &library.entries) {
        let ours = match import.symbol.to_string().as_str() {
            "memset" => rest_of_the_engine::fill as *const () as usize,
            "memcpy" | "memmove" => rest_of_the_engine::copy as *const () as usize,
            _ => nothing,
        };
        // SAFETY: an address slot of the program's in the room that `map` made.
        unsafe { ((base + import.iat_slot_rva as usize) as *mut usize).write(ours) };
    }
    // Locks, room and its return, the list of what to do at the end, and the service that tells of users.
    for (rva, ours) in [
        (0x4B40, nothing),
        (0x4D9_DAB0, nothing),
        (0x4D9_C140, room),
        (0x4D9_C130, nothing),
        (0x55D_CC0C, nothing),
        (0x592_5880, nothing),
        (0x55D_CD58, nothing),
    ] {
        let mut code = [0x48, 0xB8, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xE0]; // mov rax, ours; jmp rax
        code[2..10].copy_from_slice(&ours.to_le_bytes());
        // SAFETY: the beginning of a function in the room that `map` made.
        unsafe { ((base + rva) as *mut [u8; 12]).write(code) };
    }
    // SAFETY: each a function of the program's with this signature, or with no argument, and then it does not mind this one.
    let call = |function: usize, object: usize| unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> usize>(function)(object) };
    let word = |at: usize| unsafe { (at as *const u32).read_unaligned() };
    let float = |at: usize| f32::from_bits(word(at));
    let method = |object: usize, slot: usize| unsafe { *((*(object as *const usize) + slot) as *const usize) };

    let (book, pad) = (base + BOOK, base + PAD);
    call(base + 0x597_8850, 0);
    call(base + 0x439_E080, 0);
    assert_eq!((method(book, 0x18), method(pad, 0x10)), (base + 0x53_9470, base + 0x7A_4150));
    call(method(book, 8), book);
    call(base + 0x58B_8BB0, 0); // the pads' beginning
    let free_pads = || word(book + 0x564);
    assert_eq!(free_pads(), 1);

    // The engine's order in a frame.
    let frame = |buttons: u32| {
        frame::show(PadState { buttons, left_trigger: 1.0, left_x: 1.0, left_y: 1.0, right_y: -1.0, ..PadState::REST });
        call(method(book, 0x18), book);
        call(method(pad, 0x10), pad);
        word(pad + 0x30)
    };
    assert_eq!(frame(0), 0);
    assert_eq!(free_pads(), 1, "nobody pressed anything");
    frame(A);
    // The pad is the first player's with the first press, or as that is let go.
    let reads = frame(0);
    assert_eq!((free_pads(), reads), (0, 0));
    for (button, number) in [(A, 6), (B, 5), (UP, 12), (Y, 4)] {
        assert_eq!(frame(button), 1 << number);
        assert_eq!(float(pad + 0x48 + 4 * number), 1.0);
        assert_eq!(frame(0), 0);
        assert_eq!(word(pad + 0x34), 1 << number, "the buttons before");
        assert_eq!(float(pad + 0x48 + 4 * number), 0.0);
    }
    assert_eq!((float(pad + 0x48), float(pad + 0x4C)), (1.0, 0.0), "the triggers");
    // Down is positive, and a stick in the corner stays on the circle.
    let sticks = [0x38, 0x3C, 0x40, 0x44].map(|at| float(pad + at));
    let corner = 0.5f32.sqrt();
    assert!(sticks.iter().zip([corner, -corner, 0.0, 1.0]).all(|(is, wanted)| (is - wanted).abs() < 1e-6), "{sticks:?}");
    assert_eq!(call(method(pad, 0x68), pad) as u32, 5);

    // Motors: as the engine leaves its levels for the pad's next update.
    unsafe {
        ((pad + 0x494) as *mut f32).write(1.0);
        ((pad + 0x490) as *mut f32).write(0.5);
        ((pad + 0x46C) as *mut u8).write(1);
    }
    frame(0);
    assert_eq!(rumble::wanted_speeds(), (0xFFFF, 0x7FFF));
    frame(0);
    assert_eq!(rumble::wanted_speeds(), (0, 0));

    // The keyboards: there is one, and a frame of them.
    assert_eq!(call(base + 0x43A_15F0, 0) & 0xFF, 1);
    let holds = word(base + 0x9AB_1AE8);
    call(base + 0x43A_1C30, 0);
    assert_eq!(word(base + 0x9AB_1AE8), holds ^ 1);
}
