//! The game's films (docs/PC_SYSTEM.md, "Films"): a library that came with the game plays them.
//!
//! It is the processor's code alone, and it asks Windows for nearly all it needs. It is mapped beside the program, from a copy that begins nothing
//! by itself; its memory comes from the engine's heap, as the program's own does, and its threads run where Windows puts them.
use std::path::Path;
use std::sync::OnceLock;

use larp_loader::{ImportResolver, LoadedImage, Provenance, Resolution, UnimplementedPolicy};
use larp_pe::{ImageInfo, ImportSymbol};

use super::imports::{self, Ours};
use super::program::of_windows;

const LIBRARY: &str = "Bink2Scarlett.dll";

/// It, with its name: whoever begins the program begins it first.
static MAPPED: OnceLock<Vec<(String, LoadedImage)>> = OnceLock::new();
pub fn libraries() -> &'static [(String, LoadedImage)] {
    MAPPED.get().map_or(&[], Vec::as_slice)
}

/// Whoever has a function it asks for: we, else Windows.
struct Asked<'a>(&'a [Ours]);

impl ImportResolver for Asked<'_> {
    fn resolve(&self, library: &str, symbol: &ImportSymbol) -> Resolution {
        let name = symbol.to_string();
        let ours = self.0.iter().find(|ours| ours.0.eq_ignore_ascii_case(library) && ours.1 == name);
        let found = ours.map(|ours| (ours.2, Provenance::Hle)).or_else(|| Some((of_windows(library, symbol)?, Provenance::Host)));
        found.map_or(Resolution::Missing, |(address, provenance)| Resolution::Found { address, provenance })
    }
}

/// Maps it from the game's folder (`copies`: where the copy goes), with `ours` for what it does not get from Windows, and tells where the program's
/// slots for its functions are and what belongs there.
pub(super) fn places(info: &ImageInfo, folder: &Path, copies: &Path, ours: &[Ours]) -> Result<Vec<(u32, usize)>, String> {
    let said = |e: &dyn std::fmt::Display| format!("the library for films, {LIBRARY}: {e}");
    let mapped = larp_loader::load_title_dll(LIBRARY, folder, copies, &|name| name.eq_ignore_ascii_case(LIBRARY)).map_err(|e| said(&format_args!("{e:#}")))?;
    let Some((_, library)) = mapped.last() else { return Err(said(&"the game's folder has none")) };
    let bound = library.bind_imports(&Asked(ours), UnimplementedPolicy::ReturnZero).map_err(|e| said(&format_args!("{e:#}")))?;
    if !bound.missing.is_empty() {
        return Err(said(&format_args!("{} functions it asks for are nowhere", bound.missing.len())));
    }
    let place = |(slot, symbol): (u32, &ImportSymbol)| match library.export_symbol(symbol) {
        Some(at) => Ok((slot, at)),
        None => Err(said(&format_args!("it has no {symbol}"))),
    };
    let places = imports::of_library(info, LIBRARY).map(place).collect();
    let _ = MAPPED.set(mapped);
    places
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (Mapped only: none of its code runs.)
    #[test]
    #[ignore = "needs the game's program and its folder (HUSTLER_TEST_PROGRAM, HUSTLER_TEST_GAME)"]
    fn the_library_has_all_the_program_asks_it_for() {
        let of = |name: &str| std::path::PathBuf::from(std::env::var_os(name).unwrap());
        let info = ImageInfo::parse(&std::fs::read(of("HUSTLER_TEST_PROGRAM")).unwrap()).unwrap();
        let copies = std::env::temp_dir().join(format!("hustler-movies-{}", std::process::id()));
        let own = [super::super::memory::imports(0x1000), super::super::threads::imports()].concat();
        let places = places(&info, &of("HUSTLER_TEST_GAME"), &copies, &own).unwrap();
        assert_eq!(places.len(), 23);
        let library = &libraries()[0].1;
        assert!(places.iter().all(|&(_, at)| (library.base()..library.base() + library.info().size_of_image as usize).contains(&at)));
        // What it asks for is there, and ours where we have it.
        let slot = |dll: &str, name: &str| imports::of_library(library.info(), dll).find(|(_, symbol)| symbol.to_string() == name).unwrap().0;
        // SAFETY: slots of the image just mapped.
        let holds = |dll: &str, name: &str| unsafe { crate::title::get::<usize>(library.base() + slot(dll, name) as usize) };
        let ours = |name: &str| own.iter().find(|ours| ours.1 == name).unwrap().2;
        assert_eq!(holds("api-ms-win-core-processthreads-l1-1-0.dll", "CreateThread"), ours("CreateThread"));
        assert_eq!(holds("xmem.dll", "XMemAlloc"), ours("XMemAlloc"));
        assert!(holds("api-ms-win-core-synch-l1-2-0.dll", "Sleep") > 0x1_0000);
    }
}
