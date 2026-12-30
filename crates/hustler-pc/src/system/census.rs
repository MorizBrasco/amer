//! What the game asks of the system, and how often: which of the console's functions are still called, by whom, and when ("The census" in
//! docs/PC_SYSTEM.md). `LARP_PC_CENSUS=<file>`; nothing without it.
//!
//! Every place of an import table leads to a few bytes of ours that count and jump on, so the function finds its caller, the stack and all
//! registers as they were. The console's services are not imported: one helper of the game's hands them out, a call at a time, and its calls are
//! counted by who asks and who asked that one.
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use larp_loader::LoadedImage;
use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualAlloc, VirtualProtect};
use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;

const EVERY: Duration = Duration::from_secs(10);
/// Libraries whose places may hold things that are no functions, or that are asked for the arc tangent a million times a second.
const LEFT_OUT: [&str; 4] = ["msvcp140", "vcruntime140", "api-ms-win-crt-math", "concrt140"];
/// The helper: (provider, interface, where to put the object) -> result.
const SERVICE: usize = 0x55D_E048;
const SERVICE_ENTRY: [u8; 15] = [0x48, 0x89, 0x5C, 0x24, 8, 0x48, 0x89, 0x74, 0x24, 0x10, 0x57, 0x48, 0x83, 0xEC, 0x20];

/// How often a place was called, and where it leads.
#[repr(C)]
struct Count {
    calls: AtomicU64,
    goes: usize,
}

/// `lock inc qword ptr [count.calls]`, `jmp qword ptr [count.goes]`, for a stub at `at`.
fn stub(at: usize, count: usize) -> [u8; STUB] {
    let mut code = [0xCC; STUB];
    code[..4].copy_from_slice(&[0xF0, 0x48, 0xFF, 0x05]);
    code[4..8].copy_from_slice(&((count - (at + 8)) as u32).to_le_bytes());
    code[8..10].copy_from_slice(&[0xFF, 0x25]);
    code[10..14].copy_from_slice(&((count + 8 - (at + 14)) as u32).to_le_bytes());
    code
}
const STUB: usize = 16;

struct Book {
    base: usize,
    began: Instant,
    places: Vec<(String, &'static Count)>,
    /// By who asks the helper and who asked that one (places in the game's code, from its beginning).
    services: Mutex<HashMap<(u32, u32), u64>>,
}
static BOOK: OnceLock<Book> = OnceLock::new();
static SERVICE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// `images`: the game's program first, then the libraries that come with it, each with its name. Before any of their code runs.
pub fn install(images: &[(&str, &LoadedImage)]) -> Result<(), String> {
    let Some(file) = std::env::var_os("LARP_PC_CENSUS").filter(|file| !file.is_empty()) else { return Ok(()) };
    let base = images.first().ok_or("no program")?.1.base();
    let mut places = Vec::new();
    for (whose, image) in images {
        for library in &image.info().imports {
            let name = library.dll.to_ascii_lowercase();
            if LEFT_OUT.iter().any(|left| name.starts_with(left)) {
                continue;
            }
            for entry in &library.entries {
                // SAFETY: a place of a bound import table; nothing of the image runs yet.
                let goes = unsafe { image.read_pointer(entry.iat_slot_rva) }.map_err(|e| format!("{whose}: {e}"))?;
                places.push((format!("{whose} {name} {}", entry.symbol), *image, entry.iat_slot_rva, goes));
            }
        }
    }
    let code_bytes = (places.len() * STUB).next_multiple_of(0x1000);
    // SAFETY: memory of our own.
    let room = unsafe { VirtualAlloc(None, code_bytes + places.len() * size_of::<Count>(), MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
    if room == 0 {
        return Err("no memory for the census".into());
    }
    let mut named = Vec::with_capacity(places.len());
    for (n, (what, image, slot, goes)) in places.into_iter().enumerate() {
        let (at, count) = (room + n * STUB, room + code_bytes + n * size_of::<Count>());
        // SAFETY: both in the room, which stays; then a place as above.
        unsafe {
            (count as *mut Count).write(Count { calls: AtomicU64::new(0), goes });
            (at as *mut [u8; STUB]).write(stub(at, count));
            image.write_pointer(slot, at).map_err(|e| format!("{what}: {e}"))?;
            named.push((what, &*(count as *const Count)));
        }
    }
    let mut before = PAGE_PROTECTION_FLAGS(0);
    // SAFETY: the room's first part, which is written.
    unsafe { VirtualProtect(room as *const _, code_bytes, PAGE_EXECUTE_READ, &mut before) }.map_err(|e| e.to_string())?;
    let places = named.len();
    BOOK.set(Book { base, began: Instant::now(), places: named, services: Mutex::default() }).map_err(|_| "a second census")?;
    // (Ours need no counting, and say themselves what they do not know.)
    if !super::services::installed() {
        // SAFETY: the function's first instructions, compared before anything is written; nothing of the image runs yet.
        unsafe { larp_loader::detour(base + SERVICE, &SERVICE_ENTRY, &[], service as *const () as usize, &SERVICE_ORIGINAL) }
            .map_err(|e| e.to_string())?;
    }
    let path = std::path::PathBuf::from(file);
    tracing::info!("the census counts {places} places of import tables, in {}", path.display());
    std::thread::Builder::new().name("pc-census".into()).spawn(move || write(&path)).map_err(|e| e.to_string())?;
    Ok(())
}

extern "system" fn service(provider: usize, interface: usize, object: usize) -> i32 {
    let mut up = [std::ptr::null_mut(); 3];
    // SAFETY: room for as many as asked for.
    let got = unsafe { RtlCaptureStackBackTrace(0, 3, up.as_mut_ptr(), std::ptr::null_mut()) };
    if let (Some(book), 3) = (BOOK.get(), got) {
        let of = |at: *mut core::ffi::c_void| (at as usize).wrapping_sub(book.base) as u32;
        *book.services.lock().unwrap_or_else(|e| e.into_inner()).entry((of(up[1]), of(up[2]))).or_default() += 1;
    }
    // SAFETY: the function as it was, with what its caller gave.
    unsafe {
        let original: extern "system" fn(usize, usize, usize) -> i32 = std::mem::transmute(SERVICE_ORIGINAL.load(Relaxed));
        original(provider, interface, object)
    }
}

/// Every ten seconds a line for each that was called since the last: seconds, calls, what.
fn write(path: &std::path::Path) {
    let Some(book) = BOOK.get() else { return };
    let mut said = vec![0u64; book.places.len()];
    let mut served: HashMap<(u32, u32), u64> = HashMap::new();
    let mut text = String::new();
    loop {
        std::thread::sleep(EVERY);
        let at = book.began.elapsed().as_secs();
        for ((what, count), said) in book.places.iter().zip(&mut said) {
            let now = count.calls.load(Relaxed);
            if now != *said {
                let _ = writeln!(text, "{at} {} import {what}", now - *said);
                *said = now;
            }
        }
        for (&(who, by), &now) in book.services.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let before = served.insert((who, by), now).unwrap_or(0);
            if now != before {
                let _ = writeln!(text, "{at} {} service {who:x} {by:x}", now - before);
            }
        }
        if let Err(e) = std::fs::write(path, &text) {
            tracing::warn!("the census cannot be written: {e}");
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stub_counts_and_leads_on() {
        extern "system" fn seven(a: u32) -> u32 {
            a + 7
        }
        // SAFETY: two pages of our own: a stub in the first, its count in the second.
        unsafe {
            let room = VirtualAlloc(None, 0x2000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
            let count = room + 0x1000 + 5 * size_of::<Count>();
            (count as *mut Count).write(Count { calls: AtomicU64::new(0), goes: seven as *const () as usize });
            ((room + 32) as *mut [u8; STUB]).write(stub(room + 32, count));
            let mut before = PAGE_PROTECTION_FLAGS(0);
            VirtualProtect(room as *const _, 0x1000, PAGE_EXECUTE_READ, &mut before).unwrap();
            let call: extern "system" fn(u32) -> u32 = std::mem::transmute(room + 32);
            assert_eq!([call(1), call(5)], [8, 12]);
            assert_eq!((*(count as *const Count)).calls.load(Relaxed), 2);
        }
    }
}
