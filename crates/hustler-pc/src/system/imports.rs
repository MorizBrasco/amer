//! The game's address slots: what stands where its program asks for a function of somebody else's.
use std::ffi::c_void;

use larp_pe::{ImageInfo, ImportSymbol};
use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};

/// A library, a function of it by its name (`#1`: by its number), and ours in its place.
pub(crate) type Ours = (&'static str, &'static str, usize);

/// What the program asks a library for: the slot (from where the program is mapped) and the function.
pub(super) fn of_library<'a>(info: &'a ImageInfo, library: &'a str) -> impl Iterator<Item = (u32, &'a ImportSymbol)> {
    let modules = info.imports.iter().filter(move |module| module.dll.eq_ignore_ascii_case(library));
    modules.flat_map(|module| &module.entries).map(|entry| (entry.iat_slot_rva, &entry.symbol))
}

/// Where the program keeps the address of a function.
fn slot(info: &ImageInfo, library: &str, name: &str) -> Option<u32> {
    of_library(info, library).find(|(_, symbol)| symbol.to_string() == name).map(|(slot, _)| slot)
}

/// Ours, each with its slot.
pub(super) fn places(info: &ImageInfo, ours: &[Ours]) -> Result<Vec<(u32, usize)>, String> {
    let place = |&(library, name, ours): &Ours| match slot(info, library, name) {
        Some(slot) => Ok((slot, ours)),
        None => Err(format!("the program does not ask {library} for {name}")),
    };
    ours.iter().map(place).collect()
}

/// Puts an address into each of the slots.
///
/// # Safety
/// `base` is where the program is mapped whose slots these are, and nothing of it runs yet.
pub(super) unsafe fn fill(base: usize, places: &[(u32, usize)]) -> Result<(), String> {
    for &(slot, address) in places {
        let slot = base + slot as usize;
        let mut before = PAGE_PROTECTION_FLAGS::default();
        // SAFETY: a slot of the program's, which nobody reads yet.
        unsafe {
            VirtualProtect(slot as *const c_void, 8, PAGE_READWRITE, &mut before).map_err(|e| format!("the slot at {slot:#x}: {e}"))?;
            (slot as *mut usize).write(address);
            let _ = VirtualProtect(slot as *const c_void, 8, before, &mut before);
        }
    }
    Ok(())
}

/// The functions whose slots nobody has filled: the file's own words stand there, a place in it or a number.
///
/// # Safety
/// `base` is where the program that `info` describes is mapped.
pub(super) unsafe fn empty(base: usize, info: &ImageInfo) -> Vec<String> {
    let entries = info.imports.iter().flat_map(|module| module.entries.iter().map(move |entry| (&module.dll, entry)));
    let unfilled = |slot: u32| {
        // SAFETY: a slot of the program's.
        let word: u64 = unsafe { crate::title::get(base + slot as usize) };
        word < u64::from(info.size_of_image) || word >> 63 != 0
    };
    entries.filter(|(_, entry)| unfilled(entry.iat_slot_rva)).map(|(library, entry)| format!("{library}!{}", entry.symbol)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_pe::{ImportEntry, ImportModule};

    fn program() -> ImageInfo {
        ImageInfo::parse(&std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").unwrap()).unwrap()).unwrap()
    }

    /// Every name one of ours stands for is one the game's program asks for, and no two are for one slot.
    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn the_program_asks_for_all_of_ours() {
        let info = program();
        let ours = super::super::ours(0);
        let mut slots: Vec<u32> = places(&info, &ours).unwrap().into_iter().chain(super::super::absent::places(&info).unwrap()).map(|(slot, _)| slot).collect();
        let all = slots.len();
        slots.sort_unstable();
        slots.dedup();
        assert_eq!(slots.len(), all);
        assert_eq!(slot(&info, "xmem.dll", "XMemNothing"), None);
        assert!(slot(&info, "GameInput.dll", "#1").is_some());
    }

    /// All that Windows does not have is ours, comes with the game, or is somebody else's to bring.
    /// (`__XMemAllocationHooks__` is two addresses in its data.)
    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn the_program_names_the_allocator_we_use() {
        let file = std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").unwrap()).unwrap();
        let info = ImageInfo::parse(&file).unwrap();
        let hooks = info.exports.iter().find(|e| e.name.as_deref() == Some("__XMemAllocationHooks__")).unwrap();
        let at = info.rva_to_file_offset(hooks.rva.unwrap()).unwrap() as usize;
        let named = [0, 8].map(|i| u64::from_le_bytes(file[at + i..at + i + 8].try_into().unwrap()) - info.image_base);
        // SAFETY: only their addresses are looked at.
        let (take, give) = unsafe { crate::system::allocator(0x1000_0000) };
        assert_eq!([take as usize, give as usize].map(|at| at as u64 - 0x1000_0000), named);
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn nothing_the_program_asks_for_is_nowhere() {
        /// Sound, films and gamepads.
        const OTHERS: [&str; 5] = ["AcpHal.dll", "chad.dll", "xapu.dll", "Bink2Scarlett.dll", "GameInput.dll"];
        let info = program();
        let mut filled: Vec<u32> = places(&info, &super::super::ours(0)).unwrap().into_iter().map(|(slot, _)| slot).collect();
        filled.extend(super::super::absent::places(&info).unwrap().into_iter().map(|(slot, _)| slot));
        filled.extend(OTHERS.iter().flat_map(|library| of_library(&info, library)).map(|(slot, _)| slot));
        let nowhere: Vec<String> = (info.imports.iter())
            .flat_map(|module| module.entries.iter().map(move |entry| (&module.dll, entry)))
            .filter(|(library, entry)| !filled.contains(&entry.iat_slot_rva) && !super::super::program::given(library, &entry.symbol))
            .map(|(library, entry)| format!("{library}!{}", entry.symbol))
            .collect();
        assert!(nowhere.is_empty(), "{nowhere:?}");
    }

    #[test]
    fn slots_are_filled_and_empty_ones_are_seen() {
        let mut slots = [0x40u64, 1 << 63 | 7, 0x60];
        let base = slots.as_mut_ptr() as usize;
        let named = |name: &str| ImportSymbol::Name { hint: 0, name: name.into() };
        let entries = |of: &[(ImportSymbol, u32)]| of.iter().map(|(symbol, slot)| ImportEntry { symbol: symbol.clone(), iat_slot_rva: *slot }).collect();
        let info = ImageInfo {
            size_of_image: 0x1000,
            imports: vec![
                ImportModule { dll: "one.dll".into(), entries: entries(&[(named("first"), 0), (ImportSymbol::Ordinal(7), 8)]) },
                ImportModule { dll: "Two.dll".into(), entries: entries(&[(named("first"), 16)]) },
            ],
            ..ImageInfo::default()
        };
        // SAFETY: the test's own words.
        unsafe {
            assert_eq!(empty(base, &info), ["one.dll!first", "one.dll!#7", "Two.dll!first"]);
            let places = places(&info, &[("two.dll", "first", 0x7FF0_1234_5678), ("ONE.dll", "#7", 0x7FF0_1234_0000)]).unwrap();
            fill(base, &places).unwrap();
            assert_eq!(empty(base, &info), ["one.dll!first"]);
            assert_eq!(crate::title::get::<[u64; 3]>(base), [0x40, 0x7FF0_1234_0000, 0x7FF0_1234_5678]);
        }
        assert!(places(&info, &[("two.dll", "second", 1)]).is_err());
    }
}
