//! What stands where the game's program asks for functions that nobody has here (docs/PC_SYSTEM.md, "What nobody has"): the console's library for
//! requests over the network, and single functions of others. Whoever calls one gets an error, and the log says once which it was.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use larp_pe::ImageInfo;

use super::imports;

/// Libraries of which nothing is needed.
const LIBRARIES: [&str; 1] = ["libHttpClient.GDK.dll"];
/// Single functions: what files, structures for rays and memory did with those is done in the engine's place.
const FUNCTIONS: [(&str, &str); 4] = [
    ("XCRDAPI.dll", "DStorageGetFactory"),
    ("XboxBvhBuilder.dll", "?BuildRaytracingAccelerationStructureBatched2X@"),
    ("XboxBvhBuilder.dll", "?CopyRaytracingAccelerationStructure@"),
    ("XboxBvhBuilder.dll", "?RehydrateRaytracingAccelerationStructureBatched2X@"),
];
/// The console's memory by its pages, for tools and reports.
const PAGES: [&str; 7] = [
    "XMemAllocatePhysicalPages",
    "XMemFreePhysicalPages",
    "XMemGetWorkingSetStatistics",
    "XMemIsToolsMemAvailable",
    "XMemMapPhysicalPages",
    "XMemMapPhysicalPagesScatter",
    "XMemTransferMemory",
];
/// (It would open files and addresses by their names, past the engine's own files, and from anywhere.)
const MEDIA: (&str, &str) = ("MFPlat.DLL", "MFCreateSourceResolver");

/// The slots of all these, each with something to call.
pub(super) fn places(info: &ImageInfo) -> Result<Vec<(u32, usize)>, String> {
    let mut slots = Vec::new();
    let mut names = Vec::new();
    let mut take = |library: &str, wanted: &dyn Fn(&str) -> bool| {
        for (slot, symbol) in imports::of_library(info, library).filter(|(_, symbol)| wanted(&symbol.to_string())) {
            slots.push(slot);
            names.push(format!("{library}!{symbol}"));
        }
    };
    for library in LIBRARIES {
        take(library, &|_| true);
    }
    for (library, begins) in FUNCTIONS.into_iter().chain([MEDIA]) {
        take(library, &|name| name.starts_with(begins));
    }
    take("xmem.dll", &|name| PAGES.contains(&name));
    Ok(slots.into_iter().zip(instead(names)?).collect())
}

/// How many there can be.
const MOST: usize = 100;
static NAMES: OnceLock<Vec<String>> = OnceLock::new();

extern "system" fn absent<const N: usize>() -> i32 {
    const NOT_THERE: i32 = 0x8000_4001_u32 as i32;
    static SAID: [AtomicBool; MOST] = [const { AtomicBool::new(false) }; MOST];
    if !SAID[N].swap(true, Relaxed) {
        let name = NAMES.get().and_then(|names| names.get(N)).map_or("a function", |name| name);
        tracing::warn!("the game calls {name}, which there is none of");
    }
    NOT_THERE
}

/// One function for each number.
macro_rules! each {
    ($($ten:literal)*) => {
        [$(
            absent::<{ $ten * 10 }>, absent::<{ $ten * 10 + 1 }>, absent::<{ $ten * 10 + 2 }>, absent::<{ $ten * 10 + 3 }>, absent::<{ $ten * 10 + 4 }>,
            absent::<{ $ten * 10 + 5 }>, absent::<{ $ten * 10 + 6 }>, absent::<{ $ten * 10 + 7 }>, absent::<{ $ten * 10 + 8 }>, absent::<{ $ten * 10 + 9 }>,
        )*]
    };
}
static ABSENT: [extern "system" fn() -> i32; MOST] = each!(0 1 2 3 4 5 6 7 8 9);

/// What to call instead of each of these.
fn instead(names: Vec<String>) -> Result<Vec<usize>, String> {
    if names.len() > MOST {
        return Err(format!("{} functions that nobody has are more than expected: {}", names.len(), names.join(", ")));
    }
    let instead = ABSENT[..names.len()].iter().map(|&absent| absent as *const () as usize).collect();
    let _ = NAMES.set(names);
    Ok(instead)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_has_one_of_its_own_that_fails() {
        let names: Vec<String> = (0..MOST).map(|i| format!("library!function{i}")).collect();
        let mut at = instead(names).unwrap();
        assert_eq!(absent::<7>(), 0x8000_4001_u32 as i32);
        assert_eq!(at.len(), MOST);
        at.sort_unstable();
        at.dedup();
        assert_eq!(at.len(), MOST);
        assert!(instead(vec![String::new(); MOST + 1]).is_err());
    }
}
