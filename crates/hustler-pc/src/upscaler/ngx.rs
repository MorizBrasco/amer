//! NVIDIA's NGX, as far as DLSS and Ray Reconstruction need it (`nvsdk_ngx.h`, `nvsdk_ngx_defs.h`, `nvsdk_ngx_defs_dlssd.h`): its core, which comes with
//! the driver, found, begun and asked whether the card can do them. The models themselves (`nvngx_dlss.dll`, `nvngx_dlssd.dll`) the core loads out of
//! the folder it is told.
//!
//! Made of larp's (`crates/larp-gpu/src/dlss.rs` on `prior-base`; GPL-3.0-or-later).
use std::ffi::{CStr, c_void};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
use windows::core::{HSTRING, Interface, PCSTR};

/// What is made with it.
pub(super) const SUPER_RESOLUTION: i32 = 1;
pub(super) const RAY_RECONSTRUCTION: i32 = 13;

/// `NVSDK_NGX_SUCCEED`.
pub(super) fn well(result: u32) -> bool {
    result & 0xFFF0_0000 != 0xBAD0_0000
}

type Begin = unsafe extern "C" fn(project: *const i8, engine: i32, its_version: *const i8, data: *const u16, device: *mut c_void, version: u32, info: *const Info) -> u32;
type NewWords = unsafe extern "C" fn(to: *mut *mut Object) -> u32;
type EndWords = unsafe extern "C" fn(words: *mut Object) -> u32;
type Make = unsafe extern "C" fn(list: *mut c_void, feature: i32, words: *mut Object, to: *mut *mut c_void) -> u32;
type Run = unsafe extern "C" fn(list: *mut c_void, feature: *const c_void, words: *const Object, progress: *const c_void) -> u32;
type Release = unsafe extern "C" fn(feature: *mut c_void) -> u32;
type Says = unsafe extern "C" fn(message: *const i8, level: u32, feature: i32);

/// `NVSDK_NGX_FeatureCommonInfo`.
#[repr(C)]
struct Info {
    folders: *const *const u16,
    count: u32,
    _its_own: *mut c_void,
    says: Option<Says>,
    level: u32,
    _only_there: bool,
}

/// `NVSDK_NGX_Parameter`: names with a number or an object each. An object of C++, its table of functions first.
#[repr(C)]
struct Object {
    table: *const usize,
}

/// Where the functions for each kind of value are in that table. It is declared `Set` for u64, f32, f64, u32, i32, two kinds of objects of Direct3D
/// and pointers, then as many `Get`. Microsoft's compiler lays functions of one name out from the last to the first, others as declared; which of them
/// made the core is tried at the start ([`Ngx::order`]).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Order {
    set_u32: usize,
    set_i32: usize,
    set_f32: usize,
    set_resource: usize,
    set_place: usize,
    get_u32: usize,
    get_i32: usize,
    get_f32: usize,
}

const ORDERS: [Order; 2] = [
    Order { set_u32: 4, set_i32: 3, set_f32: 6, set_resource: 1, set_place: 0, get_u32: 12, get_i32: 11, get_f32: 14 },
    Order { set_u32: 3, set_i32: 4, set_f32: 1, set_resource: 6, set_place: 7, get_u32: 11, get_i32: 12, get_f32: 9 },
];

/// Such an object of the core's.
#[derive(Clone, Copy)]
pub(super) struct Words {
    object: *mut Object,
    order: Order,
}

impl Words {
    fn function(self, n: usize) -> usize {
        // SAFETY: an object of the core's that is there, whose table has 17 places; all of ours are below that.
        unsafe { (*self.object).table.add(n).read() }
    }

    fn set<T>(self, n: usize, name: &CStr, value: T) {
        // SAFETY: the function for this kind of value ([`Order`]), an object that is there, and a name with its end.
        unsafe {
            let set: unsafe extern "C" fn(*mut Object, *const i8, T) = std::mem::transmute(self.function(n));
            set(self.object, name.as_ptr().cast(), value);
        }
    }

    pub(super) fn number(self, name: &CStr, value: u32) {
        self.set(self.order.set_u32, name, value);
    }

    pub(super) fn whole(self, name: &CStr, value: i32) {
        self.set(self.order.set_i32, name, value);
    }

    pub(super) fn real(self, name: &CStr, value: f32) {
        self.set(self.order.set_f32, name, value);
    }

    /// (Nothing counts the object: it is there until the card has run what reads it.)
    pub(super) fn resource(self, name: &CStr, value: *mut c_void) {
        self.set(self.order.set_resource, name, value);
    }

    /// (It looks there when it is run, and copies nothing before.)
    pub(super) fn place<T>(self, name: &CStr, value: *const T) {
        self.set(self.order.set_place, name, value.cast::<c_void>());
    }

    fn get(self, n: usize, name: &CStr) -> Option<u32> {
        let mut to = 0u64;
        // SAFETY: as for `set`; none of them writes more than eight bytes.
        let result = unsafe {
            let get: unsafe extern "C" fn(*const Object, *const i8, *mut u64) -> u32 = std::mem::transmute(self.function(n));
            get(self.object, name.as_ptr().cast(), &mut to)
        };
        well(result).then_some(to as u32)
    }
}

/// The core, begun on the card's device.
///
/// It must not be called from two threads at once, so whoever has it has it alone.
pub(super) struct Ngx {
    new_words: NewWords,
    end_words: EndWords,
    make: Make,
    run: Run,
    release: Release,
    order: Order,
    /// What the log says of it.
    pub(super) line: String,
    /// Whether there is Ray Reconstruction besides DLSS, or why not.
    pub(super) reconstructs: Result<(), String>,
}

/// The folders where the driver says that it has the core, in the order in which NVIDIA's own loader looks (`nvsdk_ngx_loader.h`).
fn folders() -> Vec<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let text = |(key, value): (&str, &str)| {
        let (mut text, [key, value]) = ([0u16; 1024], [key, value].map(HSTRING::from));
        let mut bytes = size_of_val(&text) as u32;
        // SAFETY: names with their end, and a place of `bytes` bytes.
        let result = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, null_mut(), text.as_mut_ptr().cast(), &mut bytes) };
        let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
        (result == 0 && end > 0).then(|| String::from_utf16_lossy(&text[..end]))
    };
    [
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\Parameters\NGXCore", "NGXPath"),
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\NGXCore", "NGXPath"),
        // (An older one, and Wine's.)
        (r"SOFTWARE\NVIDIA Corporation\Global\NGXCore", "FullPath"),
    ]
    .into_iter()
    .filter_map(text)
    .collect()
}

/// Loads the core. (It stays.)
fn load() -> Result<(windows::Win32::Foundation::HMODULE, PathBuf), String> {
    let of_the_driver = folders().into_iter().map(|folder| (Path::new(&folder).join("_nvngx.dll"), LOAD_WITH_ALTERED_SEARCH_PATH));
    let of_windows = ["_nvngx.dll", "nvngx.dll"].map(|name| (PathBuf::from(name), LOAD_LIBRARY_SEARCH_SYSTEM32));
    of_the_driver
        .chain(of_windows)
        // SAFETY: a library of the driver's.
        .find_map(|(path, how)| unsafe { LoadLibraryExW(&HSTRING::from(path.as_path()), None, how) }.ok().map(|library| (library, path)))
        .ok_or_else(|| "NVIDIA's driver has no NGX (_nvngx.dll)".into())
}

/// What the library says itself (`LARP_DLSS_LOG`).
unsafe extern "C" fn says(message: *const i8, _level: u32, _feature: i32) {
    if !message.is_null() {
        // SAFETY: a text with its end, there for the call.
        let text = unsafe { CStr::from_ptr(message.cast()) }.to_string_lossy();
        tracing::info!("NGX: {}", text.trim_end());
    }
}

/// Whether it can do something, of its answers: that it is there, that the driver is too old, and how it began.
fn can(what: &str, model: &str, [able, old, began]: [Option<u32>; 3], models: &Path) -> Result<(), String> {
    match (able, old) {
        (_, Some(1..)) => Err(format!("{what} wants a newer driver")),
        (Some(1), _) => Ok(()),
        _ => Err(format!("{what} is not there ({:#x}): is {model} in {}?", began.unwrap_or(0), models.display())),
    }
}

impl Ngx {
    /// Finds and begins it. `models`: the folder with the models.
    pub(super) fn begin(device: &ID3D12Device, models: &Path) -> Result<Ngx, String> {
        /// Who asks: a number of ours, for an engine that has none of its own.
        const PROJECT: &CStr = c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10";
        const OWN_ENGINE: i32 = 0;
        const VERSION: u32 = 0x15;
        let (library, path) = load()?;
        let function = |name: &CStr| {
            // SAFETY: a library that is loaded, and a name with its end.
            unsafe { GetProcAddress(library, PCSTR(name.as_ptr().cast())) }.map(|f| f as usize).ok_or_else(|| format!("{} has no {}", path.display(), name.to_string_lossy()))
        };
        // SAFETY: the core's functions, with the signatures of `nvsdk_ngx.h`.
        let (begin, abilities, mut ngx) = unsafe {
            (
                std::mem::transmute::<usize, Begin>(function(c"NVSDK_NGX_D3D12_Init_ProjectID")?),
                std::mem::transmute::<usize, NewWords>(function(c"NVSDK_NGX_D3D12_GetCapabilityParameters")?),
                Ngx {
                    new_words: std::mem::transmute::<usize, NewWords>(function(c"NVSDK_NGX_D3D12_AllocateParameters")?),
                    end_words: std::mem::transmute::<usize, EndWords>(function(c"NVSDK_NGX_D3D12_DestroyParameters")?),
                    make: std::mem::transmute::<usize, Make>(function(c"NVSDK_NGX_D3D12_CreateFeature")?),
                    run: std::mem::transmute::<usize, Run>(function(c"NVSDK_NGX_D3D12_EvaluateFeature")?),
                    release: std::mem::transmute::<usize, Release>(function(c"NVSDK_NGX_D3D12_ReleaseFeature")?),
                    order: ORDERS[0],
                    line: String::new(),
                    reconstructs: Ok(()),
                },
            )
        };
        let level = std::env::var("LARP_DLSS_LOG").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0u32).min(2);
        // (Kept for good: it may look at them later.)
        let folder: &'static HSTRING = Box::leak(Box::new(HSTRING::from(models)));
        let folders: &'static [*const u16; 1] = Box::leak(Box::new([folder.as_ptr()]));
        let info: &'static Info = Box::leak(Box::new(Info {
            folders: folders.as_ptr(),
            count: 1,
            _its_own: null_mut(),
            says: (level > 0).then_some(says as Says),
            level,
            _only_there: false,
        }));
        // (What it writes for itself.)
        let data = HSTRING::from(std::env::temp_dir().as_path());
        // SAFETY: texts with their ends, the card's device, and an `Info` that stays.
        let result = unsafe { begin(PROJECT.as_ptr().cast(), OWN_ENGINE, c"1.0".as_ptr().cast(), data.as_ptr(), device.as_raw(), VERSION, info) };
        if !well(result) {
            return Err(format!("NVIDIA's NGX cannot be begun on this card ({result:#x}, {})", path.display()));
        }
        ngx.order = ngx.order().ok_or("NVIDIA's NGX has its functions in an order nobody knows")?;

        let mut object = null_mut();
        // SAFETY: a place for the object.
        let result = unsafe { abilities(&mut object) };
        if !well(result) || object.is_null() {
            return Err(format!("NVIDIA's NGX does not say what it can do ({result:#x})"));
        }
        let words = Words { object, order: ngx.order };
        let ask = |name: &CStr| words.get(ngx.order.get_i32, name);
        let enlarges = [c"SuperSampling.Available", c"SuperSampling.NeedsUpdatedDriver", c"SuperSampling.FeatureInitResult"].map(ask);
        let reconstructs = [c"SuperSamplingDenoising.Available", c"SuperSamplingDenoising.NeedsUpdatedDriver", c"SuperSamplingDenoising.FeatureInitResult"].map(ask);
        ngx.end(words);
        can("DLSS", "nvngx_dlss.dll", enlarges, models)?;
        ngx.reconstructs = can("Ray Reconstruction", "nvngx_dlssd.dll", reconstructs, models);
        ngx.line = format!("{}, models from {}", path.display(), models.display());
        Ok(ngx)
    }

    /// Which order the core's objects have: the one in which a number of each kind comes back as it was put in.
    fn order(&self) -> Option<Order> {
        ORDERS.into_iter().find(|order| {
            let Ok(object) = self.object() else { return false };
            let words = Words { object, order: *order };
            words.number(c"hustler.whole", 0x1234_5678);
            words.real(c"hustler.real", 2.5);
            let same = words.get(order.get_u32, c"hustler.whole") == Some(0x1234_5678) && words.get(order.get_f32, c"hustler.real") == Some(2.5f32.to_bits());
            self.end(words);
            same
        })
    }

    fn object(&self) -> Result<*mut Object, String> {
        let mut object = null_mut();
        // SAFETY: a place for the object.
        let result = unsafe { (self.new_words)(&mut object) };
        if well(result) && !object.is_null() { Ok(object) } else { Err(format!("NVIDIA's NGX gives no parameters ({result:#x})")) }
    }

    pub(super) fn words(&self) -> Result<Words, String> {
        Ok(Words { object: self.object()?, order: self.order })
    }

    pub(super) fn end(&self, words: Words) {
        // SAFETY: an object of the core's, which nobody uses from here on.
        unsafe { (self.end_words)(words.object) };
    }

    /// Makes something that `words` describe; `list` is to run before it is used.
    ///
    /// # Safety
    /// A list of the card's that is open.
    pub(super) unsafe fn make(&self, list: *mut c_void, what: i32, words: Words) -> Result<usize, u32> {
        let mut made = null_mut();
        // SAFETY: by contract; an object of the core's, and a place for what is made.
        let result = unsafe { (self.make)(list, what, words.object, &mut made) };
        if well(result) && !made.is_null() { Ok(made as usize) } else { Err(result) }
    }

    /// # Safety
    /// `made` is there, `list` is open, and what `words` name is there until the card has run it.
    pub(super) unsafe fn run(&self, list: *mut c_void, made: usize, words: Words) -> Result<(), u32> {
        // SAFETY: by contract.
        let result = unsafe { (self.run)(list, made as *const c_void, words.object, null_mut()) };
        if well(result) { Ok(()) } else { Err(result) }
    }

    /// # Safety
    /// The card is through with every list that `made` was used in, and nobody uses it again.
    pub(super) unsafe fn release(&self, made: usize) {
        // SAFETY: by contract.
        unsafe { (self.release)(made as *mut c_void) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// An object as a core of either order has it: what is put in by a function of one kind comes out by that kind only.
    #[repr(C)]
    struct Its {
        table: *const usize,
        all: RefCell<HashMap<(usize, String), u64>>,
    }

    fn name(name: *const i8) -> String {
        // SAFETY: a name with its end.
        unsafe { CStr::from_ptr(name.cast()) }.to_str().unwrap().to_owned()
    }
    unsafe extern "C" fn put<const N: usize>(this: *mut Its, of: *const i8, value: u64) {
        // SAFETY: the test's object.
        unsafe { &*this }.all.borrow_mut().insert((N, name(of)), value & 0xFFFF_FFFF);
    }
    unsafe extern "C" fn put_real<const N: usize>(this: *mut Its, of: *const i8, value: f32) {
        // SAFETY: the test's object.
        unsafe { &*this }.all.borrow_mut().insert((N, name(of)), value.to_bits().into());
    }
    unsafe extern "C" fn get<const N: usize>(this: *const Its, of: *const i8, to: *mut u64) -> u32 {
        // SAFETY: the test's object, and the asker's place.
        match unsafe { &*this }.all.borrow().get(&(N, name(of))) {
            // SAFETY: as above.
            Some(v) => unsafe { to.write(*v) },
            None => return 0xBAD0_0005,
        }
        1
    }

    /// (Kinds: 1 f32, 3 u32, 4 i32, 6 a resource, 7 any place, as they are declared.)
    fn table(from_the_last: bool) -> [usize; 17] {
        let mut declared = [0usize; 16];
        let all: [(usize, *const (), *const ()); 5] = [
            (1, put_real::<1> as *const (), get::<1> as *const ()),
            (3, put::<3> as *const (), get::<3> as *const ()),
            (4, put::<4> as *const (), get::<4> as *const ()),
            (6, put::<6> as *const (), get::<6> as *const ()),
            (7, put::<7> as *const (), get::<7> as *const ()),
        ];
        for (n, set, get) in all {
            (declared[n], declared[8 + n]) = (set as usize, get as usize);
        }
        let mut all = [0; 17];
        for (n, f) in declared.into_iter().enumerate() {
            all[if from_the_last { n / 8 * 8 + 7 - n % 8 } else { n }] = f;
        }
        all
    }

    #[test]
    fn every_kind_of_number_goes_where_it_belongs_in_both_orders() {
        for (order, from_the_last) in ORDERS.into_iter().zip([true, false]) {
            let table = table(from_the_last);
            let mut its = Its { table: table.as_ptr(), all: RefCell::default() };
            let words = Words { object: (&raw mut its).cast(), order };
            words.number(c"a", 7);
            words.whole(c"a", -7);
            words.real(c"a", 2.5);
            words.resource(c"a", 0x1000 as *mut c_void);
            words.place(c"a", 0x2000 as *const [f32; 4]);
            let want = [(1, 2.5f32.to_bits()), (3, 7), (4, -7i32 as u32), (6, 0x1000), (7, 0x2000)].map(|(kind, v)| ((kind, "a".to_owned()), u64::from(v)));
            assert_eq!(*its.all.borrow(), HashMap::from(want), "{order:?}");
            assert_eq!([order.get_u32, order.get_i32, order.get_f32].map(|n| words.get(n, c"a")), [Some(7), Some(-7i32 as u32), Some(2.5f32.to_bits())]);
            assert_eq!(words.get(order.get_u32, c"b"), None);
        }
    }

    #[test]
    fn a_result_says_whether_it_went_well() {
        assert!(well(1) && well(0) && !well(0xBAD0_0001) && !well(0xBAD0_0010));
    }

    #[test]
    fn what_there_is_not_is_said_with_a_reason() {
        let can = |answers| can("DLSS", "a.dll", answers, Path::new("here"));
        assert_eq!([can([Some(1), Some(0), Some(1)]), can([Some(1), None, None])], [Ok(()), Ok(())]);
        assert!(can([Some(1), Some(1), None]).is_err_and(|why| why.contains("driver")));
        for answers in [[Some(0), Some(0), Some(0xBAD0_000B)], [None; 3]] {
            assert!(can(answers).is_err_and(|why| why.contains("is a.dll in here?")));
        }
    }
}
