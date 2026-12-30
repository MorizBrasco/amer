//! The PC program (docs/PC_SYSTEM.md, "The program"): the game's own exe, made into one that Windows starts by itself.
//!
//! The exe is an ordinary 64-bit Windows program; only some of the libraries it asks for are a console's. [`make`] writes a copy that asks
//! Windows for all that Windows has, and our library for one function, in which it begins; our beginning ([`START`]) sees to the rest and hands
//! over to the program's own. Not a byte of the original moves: what is new stands in two sections at its end, and header fields point there.
//! Being the process's program, it has the first thread-local index, which its code counts on, and Windows calls its thread callbacks (they call
//! functions of Windows: those have to be there before the first thread). The copy is game data and stays on the user's disk.

use larp_pe::layout::{self, dir, read_u32};
use larp_pe::{ImageInfo, ImportEntry, ImportModule, ImportSymbol, SectionInfo};

/// Our library, beside the program, and the function of it the program begins with.
pub const LIBRARY: &str = "hustler_game.dll";
pub const START: &str = "hustler_start";

/// Libraries Windows has too, but which only ours may answer: the network (the game stays on this computer) and the gamepads.
const OURS: [&str; 3] = ["ws2_32.dll", "winhttp.dll", "gameinput.dll"];

/// Microsoft's Direct3D 12 runtime beside the program: the system's Direct3D asks the program's exports for its version and folder.
const D3D12_VERSION: u32 = 620;
const D3D12_FOLDER: &str = ".\\D3D12\\";

const DATA: &[u8; 8] = b".pcdata\0";
const CODE: &[u8; 8] = b".pctext\0";
const MAGIC: [u8; 8] = *b"HUSTLER2";
/// Bytes of one entry of the section table, and of the relocation block for one address.
const SECTION: usize = 40;
const RELOCATION: u32 = 12;
/// Where the optional header has the size of the image in memory.
const SIZE_OF_IMAGE: usize = 56;

/// What the copy keeps of the original, at the beginning of its `.pcdata`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Kept {
    magic: [u8; 8],
    /// BLAKE3 of the original file.
    hash: [u8; 32],
    image_base: u64,
    size_of_image: u32,
    entry: u32,
    /// The original's import table, which Windows is not shown.
    imports: u32,
    sections: u32,
    /// Where the version's name stands.
    name: u32,
    _even: u32,
}

fn read_u16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

/// The bytes of a section being put together, and where they will stand in the image.
struct Block {
    rva: u32,
    bytes: Vec<u8>,
}

impl Block {
    fn at(&self) -> u32 {
        self.rva + self.bytes.len() as u32
    }

    fn put(&mut self, align: usize, bytes: &[u8]) -> u32 {
        self.bytes.resize(self.bytes.len().next_multiple_of(align), 0);
        let at = self.at();
        self.bytes.extend_from_slice(bytes);
        at
    }

    fn room(&mut self, align: usize, len: usize) -> u32 {
        self.put(align, &vec![0; len])
    }

    fn text(&mut self, text: &str) -> u32 {
        let at = self.put(1, text.as_bytes());
        self.bytes.push(0);
        at
    }

    fn set(&mut self, rva: u32, bytes: &[u8]) {
        let at = (rva - self.rva) as usize;
        self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
    }
}

/// A row of the table of what a program asks for (an empty row ends it): the names, two words of dates, the library, and where the addresses
/// go. `entries` stand one behind the other there.
fn asked(data: &mut Block, library: &str, entries: &[ImportEntry]) -> [u32; 5] {
    let mut names: Vec<u64> = Vec::new();
    for entry in entries {
        names.push(match &entry.symbol {
            ImportSymbol::Ordinal(number) => 1 << 63 | u64::from(*number),
            ImportSymbol::Name { hint, name } => {
                let at = data.put(2, &hint.to_le_bytes());
                data.text(name);
                u64::from(at)
            }
        });
    }
    names.push(0);
    let library = data.text(library);
    let names = data.put(8, &names.iter().flat_map(|name| name.to_le_bytes()).collect::<Vec<u8>>());
    [names, 0, 0, library, entries[0].iat_slot_rva]
}

/// Whether this Windows has a function, by its library's name.
pub fn windows_has(library: &str, symbol: &ImportSymbol) -> bool {
    of_windows(library, symbol).is_some()
}

/// Whether a program made here ([`make`]) gets a function from Windows itself.
#[cfg(test)]
pub(super) fn given(library: &str, symbol: &ImportSymbol) -> bool {
    !OURS.contains(&library.to_ascii_lowercase().as_str()) && windows_has(library, symbol)
}

/// A function of this Windows'.
pub(super) fn of_windows(library: &str, symbol: &ImportSymbol) -> Option<usize> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    let wide: Vec<u16> = library.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a name that ends in a zero; the system's own folder alone is looked in.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    let name;
    let symbol = match symbol {
        ImportSymbol::Name { name: text, .. } => {
            name = std::ffi::CString::new(text.as_str()).unwrap_or_default();
            name.as_ptr().cast()
        }
        ImportSymbol::Ordinal(number) => std::ptr::without_provenance(usize::from(*number)),
    };
    if module.is_null() {
        return None;
    }
    // SAFETY: a library just loaded, and a name or a number as the call takes them.
    unsafe { GetProcAddress(module, symbol) }.map(|at| at as *const () as usize)
}

/// What [`make`] made.
pub struct Made {
    pub bytes: Vec<u8>,
    /// How many of the functions the program asks for Windows itself will give it, and how many our library has to.
    pub from_windows: usize,
    pub from_us: usize,
}

/// The PC program made of `original` (the game's exe; `hash`: BLAKE3 of the file as it was dumped, which names the build). `has` tells what this
/// Windows has ([`windows_has`]). `name`: what this version is called (nothing: it has no name). What is new in a version is in our library, but
/// launchers tell programs apart by their files, so the name is in this one.
pub fn make(original: &[u8], hash: [u8; 32], name: &str, has: &dyn Fn(&str, &ImportSymbol) -> bool) -> Result<Made, String> {
    let info = ImageInfo::parse(original).map_err(|e| e.to_string())?;
    if info.is_dll() || info.entry_rva == 0 || !info.delay_imports.is_empty() {
        return Err("not a program of the kind expected (a library, no beginning, or libraries asked for late)".to_owned());
    }
    let short = || "the headers are cut short".to_owned();
    let (file, opt) = (layout::file_header_offset(original).ok_or_else(short)?, layout::optional_header_offset(original).ok_or_else(short)?);
    let word = |at: usize| read_u32(original, at).ok_or_else(short);
    let (section_align, file_align, headers) = (word(opt + 32)?, word(opt + 36)? as usize, word(opt + 60)? as usize);
    if !section_align.is_power_of_two() || !file_align.is_power_of_two() {
        return Err("alignments that are no powers of two".to_owned());
    }
    let table = opt + usize::from(read_u16(original, file + 16).ok_or_else(short)?);
    let count = info.sections.len();
    let free = original.get(table + count * SECTION..table + (count + 2) * SECTION).ok_or_else(short)?;
    if table + (count + 2) * SECTION > headers || free.iter().any(|&b| b != 0) {
        return Err("no room for two more sections in the section table".to_owned());
    }
    let directory = |index: usize| -> Result<(usize, u32, u32), String> {
        let at = layout::data_directory_offset(original, index).ok_or_else(short)?;
        Ok((at, word(at)?, word(at + 4)?))
    };

    let mut data = Block { rva: info.size_of_image.next_multiple_of(section_align), bytes: Vec::new() };
    let first = data.room(8, size_of::<Kept>());
    let kept = Kept {
        magic: MAGIC,
        hash,
        image_base: info.image_base,
        size_of_image: info.size_of_image,
        entry: info.entry_rva,
        imports: directory(dir::IMPORT)?.1,
        sections: count as u32,
        name: data.text(name),
        _even: 0,
    };
    // SAFETY: plain words without gaps between them.
    data.set(first, unsafe { std::slice::from_raw_parts((&raw const kept).cast::<u8>(), size_of::<Kept>()) });

    // What it asks for: one function of our library, and of the others what Windows has of them, whose addresses go where the game's code looks.
    let mut rows = Vec::new();
    let slot = data.room(8, 16);
    rows.push(asked(&mut data, LIBRARY, &[ImportEntry { symbol: ImportSymbol::Name { hint: 0, name: START.to_owned() }, iat_slot_rva: slot }]));
    // (Windows passes over a library whose first address is empty: until it is filled in, the name stands there, as in the original's.)
    let name = (rows[0][0] - data.rva) as usize;
    let name = data.bytes[name..name + 8].to_vec();
    data.set(slot, &name);
    for module in info.imports.iter().filter(|m| !OURS.contains(&m.dll.to_ascii_lowercase().as_str())) {
        let had: Vec<(bool, &ImportEntry)> = module.entries.iter().map(|e| (has(&module.dll, &e.symbol), e)).collect();
        for run in had.chunk_by(|a, b| a.0 == b.0).filter(|run| run[0].0) {
            let run: Vec<ImportEntry> = run.iter().map(|(_, e)| (*e).clone()).collect();
            rows.push(asked(&mut data, &module.dll, &run));
        }
    }
    let table_len = size_of::<[u32; 5]>() * (rows.len() + 1);
    let imports = data.room(4, table_len);
    for (at, word) in (imports..).step_by(4).zip(rows.iter().flatten()) {
        data.set(at, &word.to_le_bytes());
    }

    // What it shows: the original's own exports, the Direct3D runtime to take, and the wish for the fast card of a notebook.
    let version = data.put(4, &D3D12_VERSION.to_le_bytes());
    let fast = data.put(4, &1u32.to_le_bytes());
    let folder = data.text(D3D12_FOLDER);
    let path = data.put(8, &(info.image_base + u64::from(folder)).to_le_bytes());
    let mut exports: Vec<(String, u32)> = info.exports.iter().filter_map(|e| Some((e.name.clone()?, e.rva?))).collect();
    for (name, at) in
        [("D3D12SDKVersion", version), ("D3D12SDKPath", path), ("NvOptimusEnablement", fast), ("AmdPowerXpressRequestHighPerformance", fast)]
    {
        exports.push((name.to_owned(), at));
    }
    exports.sort();
    // (Readers look for the directory's tables and names in its own range; what is exported stands before it, as an address inside that range
    // is read as the name of another library's export.)
    let shown = data.room(4, 40);
    let functions = data.room(4, 4 * exports.len());
    let titles = data.room(4, 4 * exports.len());
    let numbers = data.room(2, 2 * exports.len());
    let own_name = data.text("hustler.exe");
    for (i, (name, at)) in exports.iter().enumerate() {
        let text = data.text(name);
        data.set(functions + 4 * i as u32, &at.to_le_bytes());
        data.set(titles + 4 * i as u32, &text.to_le_bytes());
        data.set(numbers + 2 * i as u32, &(i as u16).to_le_bytes());
    }
    let (n, shown_len) = (exports.len() as u32, data.at() - shown);
    for (at, value) in [(12, own_name), (16, 1), (20, n), (24, n), (28, functions), (32, titles), (36, numbers)] {
        data.set(shown + at, &value.to_le_bytes());
    }

    // Where it begins: `jmp [our start]`.
    let mut code = Block { rva: data.at().next_multiple_of(section_align), bytes: Vec::new() };
    code.put(1, &[0xFF, 0x25]);
    code.put(1, &slot.wrapping_sub(code.rva + 6).to_le_bytes());

    let mut out = original.to_vec();
    let set = |out: &mut Vec<u8>, at: usize, bytes: &[u8]| out[at..at + bytes.len()].copy_from_slice(bytes);
    for (i, (name, block, flags)) in [(DATA, &data, 0xC000_0040u32), (CODE, &code, 0x6000_0020)].into_iter().enumerate() {
        out.resize(out.len().next_multiple_of(file_align), 0);
        let from = out.len();
        out.extend_from_slice(&block.bytes);
        out.resize(out.len().next_multiple_of(file_align), 0);
        let (row, raw) = (table + (count + i) * SECTION, (out.len() - from) as u32);
        set(&mut out, row, name);
        for (at, value) in [(8, block.bytes.len() as u32), (12, block.rva), (16, raw), (20, from as u32), (36, flags)] {
            set(&mut out, row + at, &value.to_le_bytes());
        }
    }

    // The folder's text is found through an address, which moves with the image: one more block of relocations, right behind the last.
    let (relocations, first, bytes) = directory(dir::BASERELOC)?;
    let end = first + bytes;
    let (i, section) = (info.sections.iter().enumerate())
        .find(|(_, s)| s.rva <= first && end + RELOCATION <= s.rva + s.file_size)
        .ok_or("no room behind the relocations")?;
    let behind = (section.file_offset + end - section.rva) as usize;
    if out[behind..behind + RELOCATION as usize].iter().any(|&b| b != 0) || !end.is_multiple_of(4) {
        return Err("the bytes behind the relocations are in use".to_owned());
    }
    set(&mut out, behind, &(path & !0xFFF).to_le_bytes());
    set(&mut out, behind + 4, &RELOCATION.to_le_bytes());
    set(&mut out, behind + 8, &(10u16 << 12 | (path & 0xFFF) as u16).to_le_bytes());
    let row = table + i * SECTION;
    set(&mut out, row + 8, &section.virtual_size.max(end + RELOCATION - section.rva).to_le_bytes());

    // The headers. (No checksum: Windows asks for one of drivers only.)
    set(&mut out, file + 2, &((count + 2) as u16).to_le_bytes());
    let size = code.at().next_multiple_of(section_align);
    for (at, value) in [(layout::OPT_ADDRESS_OF_ENTRY_POINT, code.rva), (SIZE_OF_IMAGE, size), (layout::OPT_CHECKSUM, 0)] {
        set(&mut out, opt + at, &value.to_le_bytes());
    }
    const SECURITY: usize = 4;
    // (The range of addresses Windows fills in, `dir::IAT`, stays the original's: ours stand where one can write anyway.)
    for (index, at, len) in [
        (0, shown, shown_len),
        (dir::IMPORT, imports, table_len as u32),
        (dir::BOUND_IMPORT, 0, 0),
        (SECURITY, 0, 0),
    ] {
        let entry = directory(index)?.0;
        set(&mut out, entry, &at.to_le_bytes());
        set(&mut out, entry + 4, &len.to_le_bytes());
    }
    set(&mut out, relocations + 4, &(bytes + RELOCATION).to_le_bytes());

    // Read back as any reader of such files would.
    let made = ImageInfo::parse(&out).map_err(|e| format!("the program made does not read back: {e}"))?;
    let ours = made.imports.first().is_some_and(|m| m.dll == LIBRARY && m.entries.len() == 1);
    if !ours || made.imports.len() != rows.len() || made.entry_rva != code.rva || made.sections.len() != count + 2 {
        return Err("the program made does not read back as it was meant".to_owned());
    }
    let from_windows = made.import_count() - 1;
    Ok(Made { bytes: out, from_windows, from_us: info.import_count() - from_windows })
}

/// The process's program, when it is one of [`make`]'s.
pub struct Own {
    /// The original as it describes itself: its sections, what it asks for, where it begins.
    pub info: ImageInfo,
    /// BLAKE3 of the original file.
    pub hash: [u8; 32],
    /// What this version is called, if it has a name.
    pub name: String,
}

/// The program this process was started as, if [`make`] wrote it.
pub fn own() -> Option<Own> {
    // SAFETY: the handle of the process's program; no reference is taken.
    let base = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) } as usize;
    // SAFETY: Windows has mapped it whole and checked its headers.
    unsafe { read(base) }
}

/// # Safety
/// `base` is an image Windows has mapped.
unsafe fn read(base: usize) -> Option<Own> {
    // SAFETY: the first page of an image holds its headers.
    let head = unsafe { std::slice::from_raw_parts(base as *const u8, 0x1000) };
    let (file, opt) = (layout::file_header_offset(head)?, layout::optional_header_offset(head)?);
    let half = |at| read_u16(head, at);
    let word = |at| read_u32(head, at);
    let long = |at| Some(u64::from(word(at)?) | u64::from(word(at + 4)?) << 32);
    let table = opt + usize::from(half(file + 16)?);
    let sections: Option<Vec<SectionInfo>> = (0..usize::from(half(file + 2)?))
        .map(|i| {
            let row = table + i * SECTION;
            let name = head.get(row..row + 8)?;
            Some(SectionInfo {
                name: String::from_utf8_lossy(&name[..name.iter().position(|&b| b == 0).unwrap_or(8)]).into_owned(),
                virtual_size: word(row + 8)?,
                rva: word(row + 12)?,
                file_size: word(row + 16)?,
                file_offset: word(row + 20)?,
                characteristics: word(row + 36)?,
            })
        })
        .collect();
    let mut sections = sections?;
    // (Not the header's size: that may be the original's by now, [`original_size`].)
    let image = Mapped { base, size: sections.iter().filter_map(|s| s.rva.checked_add(s.virtual_size)).max()? };
    let data = sections.iter().find(|s| s.name.as_bytes() == &DATA[..7])?;
    let kept: Kept = image.word(data.rva)?;
    if kept.magic != MAGIC || kept.sections as usize + 2 != sections.len() {
        return None;
    }
    sections.truncate(kept.sections as usize);
    let info = ImageInfo {
        machine: half(file)?,
        characteristics: half(file + layout::FILE_HEADER_CHARACTERISTICS)?,
        timestamp: word(file + 4)?,
        subsystem: half(opt + 68)?,
        dll_characteristics: half(opt + layout::OPT_DLL_CHARACTERISTICS)?,
        image_base: kept.image_base,
        size_of_image: kept.size_of_image,
        entry_rva: kept.entry,
        stack_reserve: long(opt + 72)?,
        stack_commit: long(opt + 80)?,
        sections,
        imports: image.imports(kept.imports)?,
        delay_imports: Vec::new(),
        exports: Vec::new(),
        // (Windows sets its thread-local data up and calls its callbacks: nobody else has to know them.)
        tls: None,
        has_relocations: true,
        has_exception_table: true,
        has_load_config: true,
        codeview: None,
    };
    Some(Own { info, hash: kept.hash, name: image.text(kept.name)? })
}

/// Writes the original's size into the header of the program in memory. Script extenders know a build of the game by it (VISE looks through the
/// memory for exactly that size, the time stamp and some code), and the two sections of ours made it larger. Windows has a note of its own of how
/// large the program is, from when it was mapped.
pub fn original_size() -> Result<(), String> {
    // SAFETY: the handle of the process's program; no reference is taken.
    let base = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) } as usize;
    // SAFETY: Windows has mapped it whole and checked its headers.
    unsafe { show_original_size(base) }
}

/// # Safety
/// `base` is an image Windows has mapped, and nobody reads its headers now.
unsafe fn show_original_size(base: usize) -> Result<(), String> {
    // SAFETY: by contract.
    let own = unsafe { read(base) }.ok_or("the program is not one of ours")?;
    // SAFETY: the first page of an image holds its headers.
    let head = unsafe { std::slice::from_raw_parts(base as *const u8, 0x1000) };
    let at = layout::optional_header_offset(head).ok_or("the headers are cut short")? + SIZE_OF_IMAGE;
    let is: [u8; 4] = head[at..at + 4].try_into().map_err(|_| "the headers are cut short")?;
    // SAFETY: four bytes of the header, which stay what they are but for their value.
    unsafe { larp_loader::patch(base + at, &is, &own.info.size_of_image.to_le_bytes()) }.map_err(|e| e.to_string())
}

/// An image in memory, read by the places it names itself.
struct Mapped {
    base: usize,
    size: u32,
}

impl Mapped {
    fn word<T: Copy>(&self, rva: u32) -> Option<T> {
        let inside = rva as usize + size_of::<T>() <= self.size as usize;
        // SAFETY: inside the image; the tables read lie in sections that can be read.
        inside.then(|| unsafe { ((self.base + rva as usize) as *const T).read_unaligned() })
    }

    fn text(&self, rva: u32) -> Option<String> {
        let bytes: Option<Vec<u8>> = (rva..rva.checked_add(1024)?).map(|at| self.word::<u8>(at)).take_while(|b| *b != Some(0)).collect();
        String::from_utf8(bytes?).ok()
    }

    /// The import table at `rva`, by its lists of names (the lists of addresses may hold addresses by now).
    fn imports(&self, rva: u32) -> Option<Vec<ImportModule>> {
        let mut modules = Vec::new();
        for row in (rva..).step_by(20) {
            let [names, _, _, library, slots]: [u32; 5] = self.word(row)?;
            if library == 0 {
                break;
            }
            let mut entries = Vec::new();
            for i in 0.. {
                let name: u64 = self.word(names + 8 * i)?;
                if name == 0 {
                    break;
                }
                let symbol = if name >> 63 != 0 {
                    ImportSymbol::Ordinal(name as u16)
                } else {
                    ImportSymbol::Name { hint: self.word(name as u32)?, name: self.text(name as u32 + 2)? }
                };
                entries.push(ImportEntry { symbol, iat_slot_rva: slots + 8 * i });
            }
            modules.push(ImportModule { dll: self.text(library)?, entries });
        }
        Some(modules)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, GetProcAddress, LoadLibraryExW};

    /// A copy of `original` as [`make`] writes it, mapped by Windows (which runs none of it), shown to `look` with its base.
    fn mapped(original: &[u8], look: impl FnOnce(windows_sys::Win32::Foundation::HMODULE)) {
        let made = make(original, [7; 32], "Seven (d7)", &windows_has).unwrap();
        println!("from Windows {}, from us {}", made.from_windows, made.from_us);
        assert!(made.from_windows > 0);
        let path = std::env::temp_dir().join(format!("hustler-program-{}.exe", std::process::id()));
        std::fs::write(&path, &made.bytes).unwrap();
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: the flag maps and relocates the image and runs nothing of it.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE_DLL_REFERENCES) };
        let error = std::io::Error::last_os_error();
        if !module.is_null() {
            look(module);
            // SAFETY: loaded above, nothing of it is kept.
            unsafe { FreeLibrary(module) };
        }
        let _ = std::fs::remove_file(&path);
        assert!(!module.is_null(), "Windows does not take it: {error}");
    }

    /// Where the table of what an image in memory asks for is.
    fn table(base: usize) -> u32 {
        // SAFETY: the first page of an image holds its headers.
        let head = unsafe { std::slice::from_raw_parts(base as *const u8, 0x1000) };
        read_u32(head, layout::data_directory_offset(head, dir::IMPORT).unwrap()).unwrap()
    }

    fn check(original: &[u8]) {
        let info = ImageInfo::parse(original).unwrap();
        mapped(original, |module| {
            let base = module as usize;
            // SAFETY: Windows has just mapped it.
            let own = unsafe { read(base) }.expect("one of ours");
            assert_eq!((own.hash, own.name.as_str()), ([7; 32], "Seven (d7)"));
            assert_eq!((own.info.entry_rva, own.info.size_of_image), (info.entry_rva, info.size_of_image));
            assert_eq!((own.info.timestamp, own.info.image_base), (info.timestamp, info.image_base));
            let places = |i: &ImageInfo| {
                let rows = i.imports.iter().flat_map(|m| m.entries.iter().map(|e| (m.dll.clone(), e.symbol.clone(), e.iat_slot_rva)));
                (rows.collect::<Vec<_>>(), i.sections.iter().map(|s| (s.name.clone(), s.rva, s.virtual_size.min(1))).collect::<Vec<_>>())
            };
            assert!(places(&own.info) == places(&info), "what it asks for, or its sections, read otherwise than in the file");
            // Who looks for the game by its size finds the original's, and we still read all of ours, which lies behind it.
            // SAFETY: Windows has just mapped it.
            let (size, again) = unsafe {
                let size = || {
                    let head = std::slice::from_raw_parts(base as *const u8, 0x1000);
                    read_u32(head, layout::optional_header_offset(head).unwrap() + SIZE_OF_IMAGE).unwrap()
                };
                assert!(size() > info.size_of_image);
                show_original_size(base).unwrap();
                (size(), read(base).expect("still one of ours"))
            };
            assert_eq!(size, info.size_of_image);
            assert!(again.name == own.name && places(&again.info) == places(&info), "read otherwise with the original's size");
            // What Direct3D reads: the version, and the folder through an address moved with the image.
            // SAFETY: names that end in a zero; the exports are data of the image.
            unsafe {
                let export = |name: &std::ffi::CStr| GetProcAddress(module, name.as_ptr().cast()).map(|f| f as usize).expect("exported");
                assert_eq!((export(c"D3D12SDKVersion") as *const u32).read(), D3D12_VERSION);
                let folder = (export(c"D3D12SDKPath") as *const usize).read();
                assert!((base..base + 0x1000_0000).contains(&folder), "not moved with the image: {folder:#x} of {base:#x}");
                assert_eq!(std::ffi::CStr::from_ptr(folder as *const _).to_str().unwrap(), D3D12_FOLDER);
                assert_eq!((export(c"NvOptimusEnablement") as *const u32).read(), 1);
            }
            for export in info.exports.iter().filter(|e| e.rva.is_some()) {
                let name = std::ffi::CString::new(export.name.clone().unwrap()).unwrap();
                // SAFETY: as above.
                let at = unsafe { GetProcAddress(module, name.as_ptr().cast()) }.map(|f| f as usize);
                assert_eq!(at, Some(base + export.rva.unwrap() as usize));
            }
            // Where it begins: a jump through the slot of our start, whose name stands there until it is bound.
            // SAFETY: inside the image, as its headers say.
            unsafe {
                let begins = base + ((base + layout::optional_header_offset(std::slice::from_raw_parts(base as *const u8, 0x1000)).unwrap() + 16) as *const u32).read() as usize;
                assert_eq!((begins as *const [u8; 2]).read(), [0xFF, 0x25]);
                let slot = (begins + 6).wrapping_add_signed(((begins + 2) as *const i32).read_unaligned() as isize);
                let imports = Mapped { base, size: (own.info.size_of_image).next_multiple_of(0x1000) + 0x10_0000 }.imports(table(base)).unwrap();
                assert_eq!((imports[0].dll.as_str(), imports[0].entries[0].symbol.to_string().as_str()), (LIBRARY, START));
                assert_eq!(base + imports[0].entries[0].iat_slot_rva as usize, slot);
                for row in &imports {
                    assert_ne!(((base + row.entries[0].iat_slot_rva as usize) as *const u64).read(), 0, "{}: Windows would pass over it", row.dll);
                }
                // The others put their addresses where the original wants them, each its own.
                let wanted: Vec<_> = own.info.imports.iter().flat_map(|m| m.entries.iter().map(|e| (m.dll.clone(), e.symbol.to_string(), e.iat_slot_rva))).collect();
                for (dll, symbol, slot) in imports[1..].iter().flat_map(|m| m.entries.iter().map(|e| (m.dll.clone(), e.symbol.to_string(), e.iat_slot_rva))) {
                    assert!(wanted.contains(&(dll.clone(), symbol.clone(), slot)), "{dll} {symbol} {slot:#x}");
                }
            }
        });
    }

    #[test]
    fn windows_maps_the_program_made_and_everything_is_where_it_says() {
        // (Not every program has room for one more relocation; the game's exe has.)
        let small = ["csrss.exe", "wuapihost.exe", "xgamecontrol.exe", "tttracer.exe", "setupcl.exe"];
        let fits = small.iter().filter_map(|name| std::fs::read(format!(r"C:\Windows\System32\{name}")).ok()).find(|exe| make(exe, [0; 32], "", &windows_has).is_ok());
        check(&fits.expect("a program of the system's with room"));
        // A program without the console's ways is left alone: this one is a library.
        assert!(make(&std::fs::read(r"C:\Windows\System32\version.dll").unwrap(), [0; 32], "", &windows_has).is_err());
        assert!(own().is_none(), "the test's own program is not one of ours");
    }

    #[test]
    fn what_windows_has_is_asked_of_windows() {
        let name = |name: &str| ImportSymbol::Name { hint: 0, name: name.to_owned() };
        assert!(windows_has("api-ms-win-core-synch-l1-1-0.dll", &name("SetEvent")));
        assert!(!windows_has("api-ms-win-core-synch-l1-1-0.dll", &name("NoSuchFunction")));
        assert!(windows_has("WS2_32.dll", &ImportSymbol::Ordinal(115)));
        assert!(!windows_has("no-such-library.dll", &name("SetEvent")));
    }

    /// The game's own: `HUSTLER_TEST_PROGRAM=<its exe>`.
    #[test]
    #[ignore = "needs the game's exe"]
    fn the_games_exe_becomes_a_program_windows_maps() {
        check(&std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").unwrap()).unwrap());
    }
}
