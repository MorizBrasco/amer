//! Native **Mod Settings** entry in the executable's pause menu, directly below its "Settings"
//! entry:
//!
//! - **Mod Settings**: opens the executable's own Settings screen filled with the mods' switches
//!   and choices, a tab per mod (see `crate::switches`; added only when a mod registered one).
//!
//! Each entry is a clone of the stock Settings button, made with the executable's own widget
//! clone routine. Every pointer the clone could share with the stock button is checked first
//! (a shared owned buffer would be freed twice when the pause page is torn down): shared owned
//! arrays and buffers are given back empty in the clone, a shared node rejects the clone.
//! Which entry was pressed is read from the sidebar's own focus record when the launch happens
//! (no lookups that could be handed a wrong object); the executable then opens its Settings
//! screen and `crate::native_screen` fills it.
//!
//! All addresses are offsets in the supported executable; every patched function's first bytes
//! and every patched slot's value are checked before anything is changed.
//!
//! From fxceless's bbc-mods (GPL-3.0-or-later), changed; see `lib.rs`.

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::switches;

// `the text lookup` (labels of our entries). First 12 bytes, 0 RIP-relative.
const RVA_TEXT_LOOKUP: usize = 0x0375_D280;
const PROLOGUE_TEXT_LOOKUP: &[u8] = &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40, 0x45, 0x31, 0xC9, 0x31, 0xF6];

// The title's own path-to-key function (`0x1a3f1e0` uses it before its lookup): writes only
// `out = (path[0], hash(path[1..]))`, the key a widget keeps at `+0x80`/`+0x84` (`0x66a840`).
const RVA_PATH_KEY: usize = 0x01A3_F210;
// The list panel's focus group behaviour: `[+0x78]` = path of the focused child, `[+0x80]` = its
// length (read by the title at `0x230b500`).
const VT_SP_FOCUS_GROUP: usize = 0x061B_9F10;

// The title's own `focusable behaviour::SetFocused` (called, not hooked).
const RVA_FOCUSABLE_SET_FOCUSED: usize = 0x0230_B020;

// Vtable pointer slots & expected targets.
const SLOT_PAGE_HOST_ENTER: u32 = 0x062F_6DA8; // page host enter slot
const EXP_PAGE_HOST_ENTER: usize = 0x057E_5680;
const SLOT_PAGE_HOST_EXIT: u32 = 0x062F_6DB0; // page host exit slot
const EXP_PAGE_HOST_EXIT: usize = 0x057E_5970;
const SLOT_LAUNCH_NODE_EXEC: u32 = 0x0658_E8D0; // launch node execute slot
const EXP_LAUNCH_NODE_EXEC: usize = 0x0403_20F0;

// `UI` helpers (the title's own sibling clone sequence).
const RVA_RESOLVE_HASH: usize = 0x0001_9DA0;
const RVA_LOOKUP_UIVIEW: usize = 0x0169_DA90;
const RVA_AS_CONTAINER: usize = 0x0059_3240;
const RVA_CLONE_REGISTRY: usize = 0x0697_35F0;
const RVA_DEEP_CLONE: usize = 0x019D_49E0;
const RVA_INIT_WIDGET: usize = 0x0195_C2C0;
const RVA_ASSIGN_UNIQUE_ID: usize = 0x0066_BD60;
const RVA_INSERT_CHILD: usize = 0x0199_8580;
const RVA_DESTROY_WIDGET: usize = 0x006B_9A90;
const RVA_UITEXT_REFRESH: usize = 0x00B8_51E0;

// Vtables & hashes.
const VT_LIST_PANEL: usize = 0x0631_AD00;
const VT_SIDEBAR_BUTTON: usize = 0x0631_0470;
const VT_TEXT: usize = 0x061A_2C90;
const VT_FOCUSABLE_BEH: usize = 0x061B_9AE0;
const VT_BUTTON_ACTION_BEH: usize = 0x061B_ED90;
const PAUSE_LANDING_PAGE_KEY: u32 = 0xEC21_20BE;
const SIDEBAR_STACK_PANEL_ID: u32 = 0x2482_E34C;
const HASH_SETTINGS_LABEL: u32 = 0x2226_FB22;
const APP_HASH_SETTINGS_MENU: u32 = 0x7241_7E17;

// Our label (served by `the text lookup` hook) and our launch id (stamped into the clone's own
// launch data; never a real app's id).
const HASH_MODS: u32 = 0xBEBE_0007;
const APP_MODS: u32 = 0xBEBE_00A2;
/// larp frontier: the Keyboard & Mouse entry (its screen: `native_screen::SCREEN_KBM`).
const HASH_KBM: u32 = 0xBEBE_000A;
const APP_KBM: u32 = 0xBEBE_00A3;

/// The entries, top to bottom, directly below Settings: (label, launch id).
/// larp frontier: the HDR Calibration entry (its screen: `native_screen::SCREEN_HDR`).
const HASH_HDR: u32 = 0xBEBE_000B;
const APP_HDR: u32 = 0xBEBE_00A4;
/// The PC Config entry (its screen: `native_screen::SCREEN_PC_CONFIG`).
const HASH_PC_CONFIG: u32 = 0xBEBE_000C;
const APP_PC_CONFIG: u32 = 0xBEBE_00A5;

/// The entries, top to bottom, directly below Settings: (label, launch id).
const ENTRIES: [(u32, u32); 4] =
    [(HASH_PC_CONFIG, APP_PC_CONFIG), (HASH_KBM, APP_KBM), (HASH_HDR, APP_HDR), (HASH_MODS, APP_MODS)];
/// The buttons by their focus code ([`LAST_FOCUS`]), for the log.
const FOCUS_NAMES: [&str; ENTRIES.len() + 3] =
    ["none", "PC Config", "Keyboard & Mouse", "HDR Calibration", "Mod Settings", "stock Settings", "another button"];

/// Whether an entry has anything to open.
fn offered(app: u32) -> bool {
    match app {
        APP_PC_CONFIG => switches::pc_config().is_some(),
        // Both inside PC Config while that is offered.
        APP_KBM => !switches::kbm_tabs().is_empty() && switches::pc_config().is_none(),
        APP_HDR => !switches::hdr_tabs().is_empty() && switches::pc_config().is_none(),
        APP_MODS => !switches::groups().is_empty(),
        _ => false,
    }
}
/// Where stock Settings is kept in [`BUTTONS`] and [`KEYS`]: after the entries.
const SETTINGS_AT: usize = ENTRIES.len();

/// Frames to keep trying per landing entry while the view is still being built.
const INJECT_MAX_TRIES: u32 = 240;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_TEXT_LOOKUP: AtomicUsize = AtomicUsize::new(0);
static ORIG_PAGE_HOST_ENTER: AtomicUsize = AtomicUsize::new(0);
static ORIG_PAGE_HOST_EXIT: AtomicUsize = AtomicUsize::new(0);
static ORIG_LAUNCH_NODE_EXEC: AtomicUsize = AtomicUsize::new(0);

/// Behaviour objects of our entry's subtree (and of stock Settings, for the log), collected right
/// after the entry is inserted; only compared, never dereferenced by the press hook.
const MAX_BEHS: usize = 48;
static ENTRY_BEHS: [[AtomicUsize; MAX_BEHS]; ENTRIES.len()] = [const { [const { AtomicUsize::new(0) }; MAX_BEHS] }; ENTRIES.len()];
static SETTINGS_BEHS: [AtomicUsize; MAX_BEHS] = [const { AtomicUsize::new(0) }; MAX_BEHS];
/// The button whose focus flag was last seen set while the landing page was up (0 none, 1 Mod
/// Settings, 2 stock Settings, 3 another button) and when (ms since start).
static LAST_FOCUS: AtomicU32 = AtomicU32::new(0);
/// The sidebar's focus group behaviour and the buttons (Mod Settings, then stock Settings), saved
/// at injection, read once when the landing page leaves (before the title tears it down).
static FOCUS_GROUP: AtomicUsize = AtomicUsize::new(0);
static BUTTONS: [AtomicUsize; ENTRIES.len() + 1] = [const { AtomicUsize::new(0) }; ENTRIES.len() + 1];
/// The registry keys (`[w+0x80]`, `[w+0x84]`) of every widget in each button's subtree (Mod
/// Settings, stock Settings), taken at injection: plain numbers, so the launch-time comparison
/// never walks widgets that may be gone.
static KEYS: std::sync::Mutex<[Vec<(u32, u32)>; ENTRIES.len() + 1]> = std::sync::Mutex::new([const { Vec::new() }; ENTRIES.len() + 1]);
/// Page-host calls logged (to learn the landing page's lifecycle), a few per run.
static HOST_LOGS: AtomicU32 = AtomicU32::new(0);
static LAST_FOCUS_MS: AtomicU64 = AtomicU64::new(0);
static CLOCK: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn now_ms() -> u64 {
    CLOCK.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}
/// Launches traced (call stack + focus flags), a few per run.
static LAUNCH_TRACES: AtomicU32 = AtomicU32::new(0);

static PAUSE_LANDING_ACTIVE: AtomicBool = AtomicBool::new(false);
static INJECT_DONE: AtomicBool = AtomicBool::new(false);
static INJECT_TRIES: AtomicU32 = AtomicU32::new(0);
/// Set for the rest of the run when the clone check finds a shared pointer (never insert again).
static INJECT_DISABLED: AtomicBool = AtomicBool::new(false);

unsafe fn lookup_live_pause_view(base: usize) -> *mut c_void {
    type ResolveHash = unsafe extern "system" fn(u32, *mut u32);
    type LookupView = unsafe extern "system" fn(u32) -> *mut c_void;
    let resolve: ResolveHash = unsafe { std::mem::transmute(base + RVA_RESOLVE_HASH) };
    let lookup: LookupView = unsafe { std::mem::transmute(base + RVA_LOOKUP_UIVIEW) };
    let mut resolved = 0u32;
    unsafe { resolve(PAUSE_LANDING_PAGE_KEY, &mut resolved) };
    if resolved == 0 {
        return std::ptr::null_mut();
    }
    unsafe { lookup(resolved) }
}

/// Returns the container view of `widget` (`0x593240`, its argument or null).
unsafe fn as_container(base: usize, widget: *mut c_void) -> *mut c_void {
    if widget.is_null() {
        return std::ptr::null_mut();
    }
    type AsContainer = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
    let f: AsContainer = unsafe { std::mem::transmute(base + RVA_AS_CONTAINER) };
    unsafe { f(widget) }
}

/// Returns `(child_count, children_ptr)` if `widget` is a `container`, else `None`.
unsafe fn container_children(base: usize, widget: *mut c_void) -> Option<(u32, *mut *mut c_void)> {
    let container = unsafe { as_container(base, widget) };
    if container.is_null() {
        return None;
    }
    let count = unsafe { *((container as usize + 0x16C) as *const u32) };
    let ptr = unsafe { *((container as usize + 0x170) as *const *mut *mut c_void) };
    if count == 0 || count > 256 || ptr.is_null() {
        return None;
    }
    Some((count, ptr))
}

/// Bounded search for the Pause Menu sidebar `list panel` (`vt == 0x0631_AD00`, id `0x2482_E34C`).
/// Checks the vtable before reading `+0x134` so smaller widget types are never over-read.
unsafe fn find_sidebar_stack_panel(base: usize, node: *mut c_void, depth: u32) -> *mut c_void {
    if node.is_null() || depth > 16 {
        return std::ptr::null_mut();
    }
    let vt = unsafe { *(node as *const usize) };
    if vt == base + VT_LIST_PANEL {
        let id = unsafe { *((node as usize + 0x134) as *const u32) };
        if id == SIDEBAR_STACK_PANEL_ID {
            return node;
        }
    }
    let Some((count, children)) = (unsafe { container_children(base, node) }) else {
        return std::ptr::null_mut();
    };
    for i in 0..count as usize {
        let found = unsafe { find_sidebar_stack_panel(base, *children.add(i), depth + 1) };
        if !found.is_null() {
            return found;
        }
    }
    std::ptr::null_mut()
}

/// Bounded search within ONE sidebar button's own subtree for its `text widget` (`vt == 0x061A_2C90`).
unsafe fn find_button_uitext(base: usize, node: *mut c_void, depth: u32) -> *mut c_void {
    if node.is_null() || depth > 8 {
        return std::ptr::null_mut();
    }
    let vt = unsafe { *(node as *const usize) };
    if vt == base + VT_TEXT {
        return node;
    }
    let Some((count, children)) = (unsafe { container_children(base, node) }) else {
        return std::ptr::null_mut();
    };
    for i in 0..count as usize {
        let found = unsafe { find_button_uitext(base, *children.add(i), depth + 1) };
        if !found.is_null() {
            return found;
        }
    }
    std::ptr::null_mut()
}

/// The button-action and focus behaviours of a sidebar button (`[w+0x78]` = behaviour set:
/// `[set]` = array, `u16 [set+8]` = count), picked by exact vtable.
unsafe fn button_behaviours(base: usize, button: *mut c_void) -> (usize, usize) {
    let bset = unsafe { *((button as usize + 0x78) as *const *const c_void) };
    if bset.is_null() {
        return (0, 0);
    }
    let arr = unsafe { *(bset as *const *const usize) };
    let count = usize::from(unsafe { *((bset as usize + 8) as *const u16) }).min(16);
    if arr.is_null() {
        return (0, 0);
    }
    let (mut action, mut focus) = (0usize, 0usize);
    for i in 0..count {
        let b = unsafe { *arr.add(i) };
        if b == 0 {
            continue;
        }
        let vt = unsafe { *(b as *const usize) };
        if vt == base + VT_BUTTON_ACTION_BEH && action == 0 {
            action = b;
        } else if vt == base + VT_FOCUSABLE_BEH && focus == 0 {
            focus = b;
        }
    }
    (action, focus)
}

// Owned pointer fields freed by the widget destructors. A field shared between clone and source
// would be freed twice when the page is torn down. Measured 2026-12-06 from the destructors:
// widget 0x16a5250 (pointers +0x78 +0x90 +0xB8 +0xE8 +0xF0 +0xF8 +0x100 +0x140), container
// 0x5798e60 (pointers +0x160 +0x170 +0x1B0), text widget 0x22b73e0: owned pointers only +0x168 (freed,
// 0x118 bytes) and +0x1B8 (freed, 0x20 bytes); +0x190/+0x1B0 are its strings (handled by the
// caller). NOT owned: text widget +0x170/+0x180 are EMBEDDED objects whose first qword is a static
// vtable (dtor 0x52fa20 -> 0x52f3130 releases a ref-counted handle at +8), and +0x1C0 is a
// ref-counted handle (0x503e5c0: lock dec [p+8]); clone and source legitimately hold the same
// values there (the first run's check stopped on the +0x170 vtable).
const OWNED_WIDGET_FIELDS: [usize; 8] = [0x78, 0x90, 0xB8, 0xE8, 0xF0, 0xF8, 0x100, 0x140];
const OWNED_CONTAINER_FIELDS: [usize; 3] = [0x160, 0x170, 0x1B0];
const OWNED_TEXT_FIELDS: [usize; 2] = [0x168, 0x1B8];

/// Walks `src` and its detached `clone` together. Returns the first shared owned pointer as
/// `(depth, field offset)`. The text's own string pointers `+0x190`/`+0x1B0` are handled by the
/// caller (plain owned `char*`, cleared in the clone when shared). Registry keys `[+0x80]` that
/// equal the source's are cleared in the clone so it registers itself (h1 §2.3).
unsafe fn clone_alias_check(
    base: usize,
    src: *mut c_void,
    clone: *mut c_void,
    depth: u32,
) -> Option<(u32, usize)> {
    if src.is_null() || clone.is_null() || depth > 8 {
        return None;
    }
    let read = |p: *mut c_void, off: usize| unsafe { *((p as usize + off) as *const usize) };
    for off in OWNED_WIDGET_FIELDS {
        let v = read(clone, off);
        if v != 0 && v == read(src, off) {
            return Some((depth, off));
        }
    }
    let key = read(clone, 0x80);
    if key != 0 && key == read(src, 0x80) {
        unsafe { *((clone as usize + 0x80) as *mut usize) = 0 };
    }
    if let Some(hit) = unsafe { behaviour_alias_check(base, src, clone, depth) } {
        return Some(hit);
    }
    let src_vt = unsafe { *(src as *const usize) };
    let clone_vt = unsafe { *(clone as *const usize) };
    if src_vt != clone_vt {
        return Some((depth, 0));
    }
    for &(off, count_at) in widget_class_fields(base, src_vt) {
        let v = read(clone, off);
        if v != 0 && v == read(src, off) {
            unsafe { empty_field(clone, off, count_at) };
            tracing::info!(
                depth,
                vt = format_args!("{:#x}", src_vt.wrapping_sub(base)),
                field = format_args!("{off:#x}"),
                "pause_menu: clone widget shared an owned field with Settings; the clone's is now its own (empty)"
            );
        }
    }
    if src_vt == base + VT_TEXT {
        for off in OWNED_TEXT_FIELDS {
            let v = read(clone, off);
            if v != 0 && v == read(src, off) {
                return Some((depth, off));
            }
        }
        return None;
    }
    let sc = unsafe { as_container(base, src) };
    let cc = unsafe { as_container(base, clone) };
    if sc.is_null() || cc.is_null() {
        return None;
    }
    for off in OWNED_CONTAINER_FIELDS {
        let v = read(cc, off);
        if v != 0 && v == read(sc, off) {
            return Some((depth, off));
        }
    }
    let (Some((sn, sp)), Some((cn, cp))) =
        (unsafe { container_children(base, src) }, unsafe { container_children(base, clone) })
    else {
        return None;
    };
    for i in 0..sn.min(cn) as usize {
        if let Some(hit) =
            unsafe { clone_alias_check(base, *sp.add(i), *cp.add(i), depth + 1) }
        {
            return Some(hit);
        }
    }
    None
}

/// What each behaviour class on a sidebar button frees in its destructor (measured 2026-12-06
/// from the vtables' slot 0): a field the clone shares with stock Settings would be freed twice
/// when the pause page is torn down, damaging the title's small-object pool (the crashes of 12-06
/// 14:41 and 14:49 followed exactly that pattern). `Clear`: a plain buffer whose free skips null
/// (`0x4fb0750` / a tested pointer), so the clone's copy is cleared; `Reject`: a node, array or
/// list link, so a shared one drops the clone.
#[derive(Clone, Copy)]
enum Owned {
    Clear,
    Reject,
}
const OWNED_BEHAVIOUR_FIELDS: &[(usize, &[(usize, Owned)])] = &[
    // Press behaviour, dtor 0x232c4d0: +0x80 free; +0x60/+0x68/+0x70 virtual delete.
    (0x061B_ED90, &[(0x80, Owned::Clear), (0x60, Owned::Reject), (0x68, Owned::Reject), (0x70, Owned::Reject)]),
    // dtor 0x234cd80: +0x1c0 and +0x80 free; +0xb8 unlinked from a list (lock cmpxchg).
    (0x061B_D1E0, &[(0x80, Owned::Clear), (0x1C0, Owned::Clear), (0xB8, Owned::Reject)]),
    // dtor 0x22faa60 -> 0x22fa550: +0x50 freed when non-null.
    (0x061B_0380, &[(0x50, Owned::Clear)]),
    // dtor 0x22fc200 -> 0x22fc230: +0x70 an array of objects (each deleted), count at +0x78.
    (0x061A_9EF0, &[(0x70, Owned::Reject)]),
    // dtor 0x234f2e0: +0x150 free.
    (0x061B_3B00, &[(0x150, Owned::Clear)]),
];

/// Widget classes inside the Settings button (logged 12-06 14:58) and the fields their own
/// destructors free beyond the generic widget / container / text widget ones (measured from slot 0):
/// 0x63100A0 (dtor 0x2a43b80): arrays +0x1C8 (count +0x1C0) and +0x1D8 (count +0x1D0);
/// 0x61A0F90 (dtor 0x22bf500 -> 0x22bf480): +0x178, then 0x22b9b60: +0x170, +0x168;
/// 0x61A7660 (dtor 0x22cbb30 -> 0x22b9b60): +0x170, +0x168. 0x619DBA0 frees nothing of its own.
/// Run of 12-06 15:05 (check in reject mode): the clone's 0x63100A0 SHARED its +0x1C8 array with
/// Settings (deep clone copies the array's address, not the array) -> freed twice at teardown, the
/// crash. Every free above skips null, so a shared field is given back as EMPTY in the clone:
/// pointer 0, and for the two arrays their count and capacity dwords 0 too (`(field, count)`,
/// count 0 = no count field). The clone then frees nothing of Settings'.
const OWNED_WIDGET_CLASS_FIELDS: &[(usize, &[(usize, usize)])] = &[
    (0x0631_00A0, &[(0x1C8, 0x1C0), (0x1D8, 0x1D0)]),
    (0x061A_0F90, &[(0x178, 0), (0x170, 0), (0x168, 0)]),
    (0x061A_7660, &[(0x170, 0), (0x168, 0)]),
];

fn widget_class_fields(base: usize, vt: usize) -> &'static [(usize, usize)] {
    OWNED_WIDGET_CLASS_FIELDS.iter().find(|(v, _)| base + v == vt).map_or(&[], |(_, f)| *f)
}

/// Empties a shared owned field of a widget: pointer 0 and, for an array, count + capacity 0.
unsafe fn empty_field(node: *mut c_void, off: usize, count_at: usize) {
    unsafe { *((node as usize + off) as *mut usize) = 0 };
    if count_at != 0 {
        unsafe { *((node as usize + count_at) as *mut u64) = 0 };
    }
}

fn owned_fields(base: usize, vt: usize) -> &'static [(usize, Owned)] {
    OWNED_BEHAVIOUR_FIELDS.iter().find(|(v, _)| base + v == vt).map_or(&[], |(_, f)| *f)
}

/// Compares the behaviour objects of `clone` with stock's, pairwise (same place in the set, same
/// vtable). A shared press-behaviour buffer (`+0x80`) is cleared in the clone (its destructor
/// skips a null one); a shared node aborts the clone. Any other shared heap pointer in the first
/// 0x100 bytes of a behaviour is logged (evidence, no change).
unsafe fn behaviour_alias_check(base: usize, src: *mut c_void, clone: *mut c_void, depth: u32) -> Option<(u32, usize)> {
    let mut sb = Vec::new();
    let mut cb = Vec::new();
    unsafe { collect_own_behaviours(src, &mut sb) };
    unsafe { collect_own_behaviours(clone, &mut cb) };
    if sb.len() != cb.len() {
        tracing::warn!(depth, stock = sb.len(), clone = cb.len(), "pause_menu: clone has a different behaviour count");
        return None;
    }
    let image = base..base + 0x0B00_0000;
    for (&s, &c) in sb.iter().zip(&cb) {
        if s == c {
            tracing::warn!(depth, beh = format_args!("{s:#x}"), "pause_menu: clone SHARES a behaviour object with Settings");
            return Some((depth, 0x78));
        }
        let svt = unsafe { *(s as *const usize) };
        let cvt = unsafe { *(c as *const usize) };
        if svt != cvt {
            continue;
        }
        let read = |p: usize, off: usize| unsafe { *((p + off) as *const usize) };
        for &(off, policy) in owned_fields(base, svt) {
            let v = read(c, off);
            if v == 0 || v != read(s, off) {
                continue;
            }
            match policy {
                Owned::Clear => {
                    unsafe { *((c + off) as *mut usize) = 0 };
                    tracing::warn!(
                        depth,
                        vt = format_args!("{:#x}", svt.wrapping_sub(base)),
                        field = format_args!("{off:#x}"),
                        "pause_menu: clone behaviour shared an owned buffer with Settings; cleared in the clone"
                    );
                }
                Owned::Reject => {
                    tracing::warn!(
                        depth,
                        vt = format_args!("{:#x}", svt.wrapping_sub(base)),
                        field = format_args!("{off:#x}"),
                        "pause_menu: clone behaviour shares an owned node with Settings; entry not added"
                    );
                    return Some((depth, off));
                }
            }
        }
        for off in (0x30..0x100).step_by(8) {
            let v = read(c, off);
            if v != 0 && v == read(s, off) && v % 8 == 0 && v >= 0x1_0000_0000 && v < 0x8_0000_0000 && !image.contains(&v) {
                tracing::info!(
                    depth,
                    vt = format_args!("{:#x}", svt.wrapping_sub(base)),
                    field = format_args!("{off:#x}"),
                    value = format_args!("{v:#x}"),
                    "pause_menu: clone behaviour field equal to Settings' (shared heap pointer?)"
                );
            }
        }
    }
    None
}

/// Clones stock Settings once, relabels it, checks it, and inserts it at `dst_idx`.
/// Returns the inserted clone, or null (the clone is destroyed on every failure).
unsafe fn clone_settings_button(
    base: usize,
    stack_panel: *mut c_void,
    settings_btn: *mut c_void,
    settings_text: *mut c_void,
    label_hash: u32,
    dst_idx: u32,
) -> *mut c_void {
    type GetCloneDesc = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
    type DeepCloneFn =
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void, *mut c_void) -> u8;
    type InitWidgetFn = unsafe extern "system" fn(*mut c_void);
    type AssignIdFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32);
    type InsertChildFn = unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> u8;
    type DestroyWidget = unsafe extern "system" fn(*mut c_void);
    type RefreshText = unsafe extern "system" fn(*mut c_void) -> u8;
    type SetFocused = unsafe extern "system" fn(*mut c_void, u8) -> u8;

    let btn_vt = unsafe { *(settings_btn as *const *const usize) };
    if btn_vt.is_null() {
        return std::ptr::null_mut();
    }
    let get_clone_desc: GetCloneDesc = unsafe { std::mem::transmute(*btn_vt.add(2)) };
    let clone_desc = unsafe { get_clone_desc(settings_btn) };
    let clone_registry = unsafe { *((base + RVA_CLONE_REGISTRY) as *const *mut c_void) };
    if clone_desc.is_null() || clone_registry.is_null() {
        return std::ptr::null_mut();
    }
    let deep_clone: DeepCloneFn = unsafe { std::mem::transmute(base + RVA_DEEP_CLONE) };
    let init_widget: InitWidgetFn = unsafe { std::mem::transmute(base + RVA_INIT_WIDGET) };
    let assign_unique_id: AssignIdFn =
        unsafe { std::mem::transmute(base + RVA_ASSIGN_UNIQUE_ID) };
    let insert_child: InsertChildFn = unsafe { std::mem::transmute(base + RVA_INSERT_CHILD) };
    let destroy_widget: DestroyWidget = unsafe { std::mem::transmute(base + RVA_DESTROY_WIDGET) };
    let refresh_text: RefreshText = unsafe { std::mem::transmute(base + RVA_UITEXT_REFRESH) };

    // The same sequence as the title's own sibling clone `0x2a37a00` (minus its list-item step).
    let mut cloned: *mut c_void = std::ptr::null_mut();
    let ok = unsafe { deep_clone(settings_btn, clone_desc, &mut cloned, clone_registry) };
    if ok == 0 || cloned.is_null() {
        tracing::warn!("pc_settings: deep clone of the Settings button failed");
        return std::ptr::null_mut();
    }
    unsafe { init_widget(cloned) };

    let cloned_text = unsafe { find_button_uitext(base, cloned, 0) };
    if cloned_text.is_null() {
        tracing::warn!("pc_settings: cloned button has no text widget; destroying clone");
        unsafe { destroy_widget(cloned) };
        return std::ptr::null_mut();
    }

    unsafe {
        // The text's own string pointers: never share the Settings button's; `+0x190` null so
        // the GXT hash at `+0x198` is used (`0x00B8_53F0`).
        let orig_190 = *((settings_text as usize + 0x190) as *const usize);
        let orig_1b0 = *((settings_text as usize + 0x1B0) as *const usize);
        let c190 = (cloned_text as usize + 0x190) as *mut usize;
        let c1b0 = (cloned_text as usize + 0x1B0) as *mut usize;
        if c190.read() != 0 && (c190.read() == orig_190 || orig_190 == 0) {
            c190.write(0);
        }
        if c1b0.read() != 0 && c1b0.read() == orig_1b0 {
            c1b0.write(0);
        }
    }

    // F3: no other owned pointer may be shared with the live Settings button.
    if let Some((depth, off)) = unsafe { clone_alias_check(base, settings_btn, cloned, 0) } {
        tracing::warn!(
            depth,
            field = format_args!("{off:#x}"),
            "pc_settings: clone shares an owned pointer with Settings; entry NOT added (disabled for this run)"
        );
        // Zero every shared field in the clone so destroying it cannot free Settings' memory.
        unsafe { destroy_after_unshare(base, settings_btn, cloned) };
        INJECT_DISABLED.store(true, Ordering::Release);
        return std::ptr::null_mut();
    }

    unsafe {
        *((cloned_text as usize + 0x198) as *mut u32) = label_hash;
    }
    let Some((count_now, _)) = (unsafe { container_children(base, stack_panel) }) else {
        unsafe { destroy_widget(cloned) };
        return std::ptr::null_mut();
    };
    unsafe { assign_unique_id(stack_panel, cloned, count_now) };
    let inserted = unsafe { insert_child(stack_panel, cloned, dst_idx as i32) };
    if inserted == 0 {
        tracing::warn!("pc_settings: child insert failed; destroying clone");
        unsafe { destroy_widget(cloned) };
        return std::ptr::null_mut();
    }
    let _ = unsafe { refresh_text(cloned_text) };

    // F4: a focus flag copied from Settings is cleared through the title's own SetFocused,
    // now that the clone is attached (the focus manager's bookkeeping stays right).
    let (_, focus) = unsafe { button_behaviours(base, cloned) };
    if focus != 0 && unsafe { *((focus + 0x40) as *const u8) } != 0 {
        let set_focused: SetFocused = unsafe { std::mem::transmute(base + RVA_FOCUSABLE_SET_FOCUSED) };
        let _ = unsafe { set_focused(focus as *mut c_void, 0) };
    }
    cloned
}

/// After a failed alias check: zero every owned field of the clone that equals the source's,
/// over the whole subtree, then destroy the clone (so nothing of Settings is freed).
unsafe fn destroy_after_unshare(base: usize, src: *mut c_void, clone: *mut c_void) {
    unsafe fn unshare(base: usize, src: *mut c_void, clone: *mut c_void, depth: u32) {
        if src.is_null() || clone.is_null() || depth > 8 {
            return;
        }
        let zero_if_shared = |s: *mut c_void, c: *mut c_void, off: usize| unsafe {
            let cp = (c as usize + off) as *mut usize;
            if cp.read() != 0 && cp.read() == *((s as usize + off) as *const usize) {
                cp.write(0);
            }
        };
        for off in OWNED_WIDGET_FIELDS {
            zero_if_shared(src, clone, off);
        }
        let node_vt = unsafe { *(clone as *const usize) };
        if node_vt == unsafe { *(src as *const usize) } {
            for &(off, count_at) in widget_class_fields(base, node_vt) {
                let (c, sv) = unsafe { (*((clone as usize + off) as *const usize), *((src as usize + off) as *const usize)) };
                if c != 0 && c == sv {
                    unsafe { empty_field(clone, off, count_at) };
                }
            }
        }
        // Behaviours: a behaviour object shared with Settings is dropped from the clone's set; a
        // shared press-behaviour node or buffer is cleared in the clone's behaviour.
        let (cset, sset) = unsafe { (*((clone as usize + 0x78) as *const usize), *((src as usize + 0x78) as *const usize)) };
        if cset != 0 && sset != 0 && cset != sset {
            let (carr, sarr) = unsafe { (*(cset as *const usize), *(sset as *const usize)) };
            let n = usize::from(unsafe { *((cset + 8) as *const u16) }).min(usize::from(unsafe { *((sset + 8) as *const u16) })).min(16);
            if carr != 0 && sarr != 0 && carr != sarr {
                for i in 0..n {
                    let (c, sb) = unsafe { (*((carr + i * 8) as *const usize), *((sarr + i * 8) as *const usize)) };
                    if c == 0 {
                        continue;
                    }
                    if c == sb {
                        unsafe { *((carr + i * 8) as *mut usize) = 0 };
                        continue;
                    }
                    let cvt = unsafe { *(c as *const usize) };
                    if sb != 0 && unsafe { *(sb as *const usize) } == cvt {
                        for &(off, _) in owned_fields(base, cvt) {
                            let cp = (c + off) as *mut usize;
                            if unsafe { cp.read() } != 0 && unsafe { cp.read() } == unsafe { *((sb + off) as *const usize) } {
                                unsafe { cp.write(0) };
                            }
                        }
                    }
                }
            }
        }
        let src_vt = unsafe { *(src as *const usize) };
        if src_vt == base + VT_TEXT {
            for off in OWNED_TEXT_FIELDS {
                zero_if_shared(src, clone, off);
            }
            return;
        }
        let sc = unsafe { as_container(base, src) };
        let cc = unsafe { as_container(base, clone) };
        if sc.is_null() || cc.is_null() {
            return;
        }
        let kids = (unsafe { container_children(base, src) }, unsafe { container_children(base, clone) });
        if let (Some((sn, sp)), Some((cn, cp))) = kids {
            for i in 0..sn.min(cn) as usize {
                unsafe { unshare(base, *sp.add(i), *cp.add(i), depth + 1) };
            }
        }
        for off in OWNED_CONTAINER_FIELDS {
            zero_if_shared(sc, cc, off);
        }
    }
    unsafe { unshare(base, src, clone, 0) };
    type DestroyWidget = unsafe extern "system" fn(*mut c_void);
    let destroy_widget: DestroyWidget = unsafe { std::mem::transmute(base + RVA_DESTROY_WIDGET) };
    unsafe { destroy_widget(clone) };
}


/// Every behaviour object of `node`'s subtree (`[w+0x78]` = behaviour set: `[set]` array,
/// `u16 [set+8]` count), in order, at most `out.len()`.
unsafe fn collect_behaviours(base: usize, node: *mut c_void, depth: u32, out: &mut Vec<usize>) {
    if node.is_null() || depth > 8 || out.len() >= MAX_BEHS {
        return;
    }
    let bset = unsafe { *((node as usize + 0x78) as *const usize) };
    if bset != 0 {
        let arr = unsafe { *(bset as *const usize) };
        let count = usize::from(unsafe { *((bset + 8) as *const u16) }).min(16);
        if arr != 0 {
            for i in 0..count {
                let b = unsafe { *((arr + i * 8) as *const usize) };
                if b != 0 && out.len() < MAX_BEHS && !out.contains(&b) {
                    out.push(b);
                }
            }
        }
    }
    if let Some((n, kids)) = unsafe { container_children(base, node) } {
        for i in 0..n as usize {
            unsafe { collect_behaviours(base, *kids.add(i), depth + 1, out) };
        }
    }
}

/// The behaviour objects of one widget itself (not its children).
unsafe fn collect_own_behaviours(node: *mut c_void, out: &mut Vec<usize>) {
    let bset = unsafe { *((node as usize + 0x78) as *const usize) };
    if bset == 0 {
        return;
    }
    let arr = unsafe { *(bset as *const usize) };
    let count = usize::from(unsafe { *((bset + 8) as *const u16) }).min(16);
    if arr == 0 {
        return;
    }
    for i in 0..count {
        let b = unsafe { *((arr + i * 8) as *const usize) };
        if b != 0 {
            out.push(b);
        }
    }
}

/// The widget classes (vtable offsets) of `node`'s subtree, by depth, for the log.
unsafe fn subtree_classes(base: usize, node: *mut c_void, depth: u32, out: &mut Vec<String>) {
    if node.is_null() || depth > 8 || out.len() >= 32 {
        return;
    }
    let vt = unsafe { *(node as *const usize) }.wrapping_sub(base);
    out.push(format!("d{depth}:{vt:#x}"));
    if let Some((n, kids)) = unsafe { container_children(base, node) } {
        for i in 0..n as usize {
            unsafe { subtree_classes(base, *kids.add(i), depth + 1, out) };
        }
    }
}

/// The registry keys of every widget in `node`'s subtree (keys of 0 skipped).
unsafe fn collect_keys(base: usize, node: *mut c_void, depth: u32, out: &mut Vec<(u32, u32)>) {
    if node.is_null() || depth > 8 || out.len() >= 64 {
        return;
    }
    let a = unsafe { *((node as usize + 0x80) as *const u32) };
    let b = unsafe { *((node as usize + 0x84) as *const u32) };
    if a != 0 {
        out.push((a, b));
    }
    if let Some((n, kids)) = unsafe { container_children(base, node) } {
        for i in 0..n as usize {
            unsafe { collect_keys(base, *kids.add(i), depth + 1, out) };
        }
    }
}

/// Reads the sidebar's focused-child path from its focus group and turns it into the widget key
/// with the title's own pure function; then finds which saved button holds that key.
/// Returns (focus code as `LAST_FOCUS`, the path's ids for the log).
unsafe fn focused_button(base: usize) -> (u32, String) {
    let group = FOCUS_GROUP.load(Ordering::Acquire);
    if group == 0 || unsafe { *(group as *const usize) } != base + VT_SP_FOCUS_GROUP {
        return (0, "no focus group".into());
    }
    let path = unsafe { *((group + 0x78) as *const usize) };
    let count = unsafe { *((group + 0x80) as *const usize) };
    if path == 0 || count == 0 || count > 32 {
        return (0, format!("path {path:#x} count {count}"));
    }
    let ids: Vec<String> = (0..count).map(|i| format!("{:#x}", unsafe { *((path + i * 4) as *const u32) })).collect();
    type PathKey = unsafe extern "system" fn(usize, usize, *mut [u32; 2]);
    let path_key: PathKey = unsafe { std::mem::transmute(base + RVA_PATH_KEY) };
    let mut key = [0u32; 2];
    unsafe { path_key(path, count, &mut key) };
    let key = (key[0], key[1]);
    let keys = KEYS.lock().unwrap_or_else(|e| e.into_inner());
    // 1.. an entry, SETTINGS_AT + 1 stock Settings, SETTINGS_AT + 2 another button.
    for k in 0..=SETTINGS_AT {
        if keys[k].contains(&key) {
            return ((k + 1) as u32, format!("path [{}] key {:#x}/{:#x}", ids.join(" "), key.0, key.1));
        }
    }
    ((SETTINGS_AT + 2) as u32, format!("path [{}] key {:#x}/{:#x} (entries {:?}, settings {:?})", ids.join(" "), key.0, key.1, &keys[..SETTINGS_AT], keys[SETTINGS_AT]))
}

fn store_behaviours(slots: &[AtomicUsize; MAX_BEHS], list: &[usize]) {
    for (i, slot) in slots.iter().enumerate() {
        slot.store(list.get(i).copied().unwrap_or(0), Ordering::Release);
    }
}

fn clear_behaviours() {
    for set in &ENTRY_BEHS {
        store_behaviours(set, &[]);
    }
    store_behaviours(&SETTINGS_BEHS, &[]);
}

/// One injection attempt on the live landing view. Returns true when done (inserted, already
/// present, or given up for good), false to try again next frame.
unsafe fn inject_entries(base: usize) -> bool {
    let view = unsafe { lookup_live_pause_view(base) };
    if view.is_null() {
        return false;
    }
    let stack_panel = unsafe { find_sidebar_stack_panel(base, view, 0) };
    if stack_panel.is_null() {
        return false;
    }
    let Some((count, children)) = (unsafe { container_children(base, stack_panel) }) else {
        return false;
    };
    let mut settings: Option<(u32, *mut c_void, *mut c_void)> = None;
    let mut present = [std::ptr::null_mut::<c_void>(); ENTRIES.len()];
    for i in 0..count as usize {
        let child = unsafe { *children.add(i) };
        if child.is_null() || unsafe { *(child as *const usize) } != base + VT_SIDEBAR_BUTTON {
            continue;
        }
        let text = unsafe { find_button_uitext(base, child, 0) };
        if text.is_null() {
            continue;
        }
        let label = unsafe { *((text as usize + 0x198) as *const u32) };
        if label == HASH_SETTINGS_LABEL {
            settings = Some((i as u32, child, text));
        }
        for (k, (hash, _)) in ENTRIES.iter().enumerate() {
            if label == *hash {
                present[k] = child;
            }
        }
    }
    let Some((settings_idx, settings_btn, settings_text)) = settings else {
        return false;
    };
    // The sidebar's focus group behaviour (the list panel's own behaviour set, exact vtable).
    let mut panel_behs = Vec::new();
    unsafe { collect_own_behaviours(stack_panel, &mut panel_behs) };
    let group = panel_behs.iter().copied().find(|&b| unsafe { *(b as *const usize) } == base + VT_SP_FOCUS_GROUP).unwrap_or(0);
    FOCUS_GROUP.store(group, Ordering::Release);
    BUTTONS[SETTINGS_AT].store(settings_btn as usize, Ordering::Release);
    let mut settings_behs = Vec::new();
    unsafe { collect_behaviours(base, settings_btn, 0, &mut settings_behs) };
    store_behaviours(&SETTINGS_BEHS, &settings_behs);
    for b in &BUTTONS[..SETTINGS_AT] {
        b.store(0, Ordering::Release);
    }
    let mut slot = settings_idx + 1;
    let mut added = 0u32;
    let mut counts = [0usize; ENTRIES.len()];
    for (k, (hash, app)) in ENTRIES.iter().enumerate() {
        if !offered(*app) {
            continue;
        }
        let button = if !present[k].is_null() {
            present[k]
        } else {
            if INJECT_DISABLED.load(Ordering::Acquire) {
                break;
            }
            let b = unsafe { clone_settings_button(base, stack_panel, settings_btn, settings_text, *hash, slot) };
            if b.is_null() {
                break;
            }
            added += 1;
            b
        };
        BUTTONS[k].store(button as usize, Ordering::Release);
        let mut behs = Vec::new();
        unsafe { collect_behaviours(base, button, 0, &mut behs) };
        // A behaviour shared with stock Settings would route Settings' presses to us: drop it.
        behs.retain(|b| !settings_behs.contains(b));
        counts[k] = behs.len();
        store_behaviours(&ENTRY_BEHS[k], &behs);
        slot += 1;
    }
    LAST_FOCUS.store(0, Ordering::Release);
    {
        let mut keys = KEYS.lock().unwrap_or_else(|e| e.into_inner());
        for (k, slot) in keys.iter_mut().enumerate() {
            slot.clear();
            let button = BUTTONS[k].load(Ordering::Acquire);
            if button != 0 {
                unsafe { collect_keys(base, button as *mut c_void, 0, slot) };
            }
        }
    }
    let key_counts = {
        let keys = KEYS.lock().unwrap_or_else(|e| e.into_inner());
        (keys[..SETTINGS_AT].iter().map(Vec::len).collect::<Vec<_>>(), keys[SETTINGS_AT].len())
    };
    {
        let mut classes = Vec::new();
        unsafe { subtree_classes(base, settings_btn, 0, &mut classes) };
        tracing::info!(widgets = %classes.join(" "), "pause_menu: widget classes inside the Settings button (and its copies)");
    }
    let focusables = |set: &[AtomicUsize; MAX_BEHS]| focus_flags(base, set).2;
    tracing::info!(
        added,
        settings_idx,
        focusable = ?(focusables(&ENTRY_BEHS[0]), focusables(&SETTINGS_BEHS)),
        focus_group = format_args!("{group:#x}"),
        keys = ?key_counts,
        settings_behaviours = settings_behs.len(),
        entry_behaviours = ?counts,
        "pause_menu: Mod Settings entry ready below Settings"
    );
    true
}

/// Texts mods serve through the game's own text lookup: their own label hashes, or a stock key a mod overrides for
/// a while (e.g. a prompt). Set with [`set_label`]; read without waiting by the lookup hook.
static LABELS: std::sync::Mutex<Vec<(u32, &'static std::ffi::CStr)>> = std::sync::Mutex::new(Vec::new());

/// Dynamic UTF-8 texts (e.g. live radio station / song / artist names), stored in a fixed static ring buffer so
/// pointers handed to the game's UI stay valid across many updates with zero heap leaks or use-after-free.
const DYN_RING_SLOTS: usize = 64;
const DYN_BUF_LEN: usize = 256;

struct DynRing {
    ring: Box<[[u8; DYN_BUF_LEN]; DYN_RING_SLOTS]>,
    next: usize,
    entries: Vec<(u32, *const c_char)>,
}

// SAFETY: pointers in `entries` always point into the leaked/heap-pinned `ring` buffer which lives for `'static`.
unsafe impl Send for DynRing {}

static DYN_LABELS: std::sync::OnceLock<std::sync::Mutex<DynRing>> = std::sync::OnceLock::new();

fn dyn_labels() -> &'static std::sync::Mutex<DynRing> {
    DYN_LABELS.get_or_init(|| {
        std::sync::Mutex::new(DynRing {
            ring: Box::new([[0u8; DYN_BUF_LEN]; DYN_RING_SLOTS]),
            next: 0,
            entries: Vec::new(),
        })
    })
}

/// Serves a dynamic runtime UTF-8 string for `hash` (`None` removes the override). Truncates safely at UTF-8 char
/// boundaries to fit the 255-byte slot and strips interior NUL bytes.
pub fn set_dynamic_label(hash: u32, text: Option<&str>) {
    let mut d = dyn_labels().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = text {
        let cleaned: String = s.chars().filter(|&c| c != '\0').collect();
        let mut end = cleaned.len().min(DYN_BUF_LEN - 1);
        while end > 0 && !cleaned.is_char_boundary(end) {
            end -= 1;
        }
        let bytes = &cleaned.as_bytes()[..end];
        // If this hash already points to identical bytes, avoid consuming a ring slot.
        if let Some(&(_, ptr)) = d.entries.iter().find(|(h, _)| *h == hash) {
            // SAFETY: `ptr` points into our NUL-terminated `ring` slot.
            let cur = unsafe { std::ffi::CStr::from_ptr(ptr) }.to_bytes();
            if cur == bytes {
                return;
            }
        }
        let slot = d.next;
        d.next = (d.next + 1) % DYN_RING_SLOTS;
        let buf = &mut d.ring[slot];
        buf[..bytes.len()].copy_from_slice(bytes);
        buf[bytes.len()] = 0;
        let ptr = buf.as_ptr() as *const c_char;
        d.entries.retain(|(h, _)| *h != hash);
        d.entries.push((hash, ptr));
    } else {
        d.entries.retain(|(h, _)| *h != hash);
    }
}

/// Serves `text` for the game text key `hash` (None stops serving it, the game's own text returns).
/// Needs the pause entries installed (they place the text-lookup hook).
pub fn set_label(hash: u32, text: Option<&'static std::ffi::CStr>) {
    let mut l = LABELS.lock().unwrap_or_else(|e| e.into_inner());
    l.retain(|(h, _)| *h != hash);
    if let Some(t) = text {
        l.push((hash, t));
    }
}

/// Told of every text looked up.
static LOOKED_UP: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Has the host told of every text the title looks up (once; later calls keep the first).
pub fn on_text_lookup(tell: fn()) {
    let _ = LOOKED_UP.set(tell);
}

unsafe extern "system" fn hook_text_lookup(ctx: *mut c_void, hash: u32, flag: u32) -> *const c_char {
    if let Some(tell) = LOOKED_UP.get() {
        tell();
    }
    if let Some(m) = DYN_LABELS.get()
        && let Ok(d) = m.try_lock()
        && let Some(&(_, ptr)) = d.entries.iter().find(|(h, _)| *h == hash)
    {
        return ptr;
    }
    if let Ok(l) = LABELS.try_lock()
        && let Some((_, t)) = l.iter().find(|(h, _)| *h == hash)
    {
        return t.as_ptr();
    }
    if hash == HASH_MODS {
        return c"Mod Settings".as_ptr();
    }
    if hash == HASH_KBM {
        return c"Keyboard & Mouse".as_ptr();
    }
    if hash == HASH_HDR {
        return c"HDR Calibration".as_ptr();
    }
    if hash == HASH_PC_CONFIG {
        return c"PC Config".as_ptr();
    }
    if let Some(text) = crate::native_screen::text_for(hash) {
        return text;
    }
    type Orig = unsafe extern "system" fn(*mut c_void, u32, u32) -> *const c_char;
    let orig: Orig = unsafe { std::mem::transmute(ORIG_TEXT_LOOKUP.load(Ordering::Acquire)) };
    let text = unsafe { orig(ctx, hash, flag) };
    if !text.is_null()
        && let Some(ours) = crate::native_screen::footer_text(hash)
    {
        return ours;
    }
    text
}

/// `page host enter slot` (ticks every frame while a page is up).
unsafe extern "system" fn hook_page_enter(host: *mut c_void, a1: usize, a2: usize, a3: usize) -> usize {
    type Orig = unsafe extern "system" fn(*mut c_void, usize, usize, usize) -> usize;
    let orig: Orig = unsafe { std::mem::transmute(ORIG_PAGE_HOST_ENTER.load(Ordering::Acquire)) };
    let ret = unsafe { orig(host, a1, a2, a3) };
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if base == 0 || host.is_null() {
        return ret;
    }
    let page = unsafe { *((host as usize + 0x188) as *const u32) };
    if page == PAUSE_LANDING_PAGE_KEY && HOST_LOGS.fetch_add(1, Ordering::AcqRel) < 40 {
        tracing::info!(host = format_args!("{:#x}", host as usize), "pause_menu: landing page host +0x48");
    }
    if page != PAUSE_LANDING_PAGE_KEY {
        return ret;
    }
    if !PAUSE_LANDING_ACTIVE.swap(true, Ordering::AcqRel) {
        INJECT_DONE.store(false, Ordering::Release);
        INJECT_TRIES.store(0, Ordering::Release);
    }
    // Only after the host finished its setup (`[host+0x181]`, set at `0x57e5774`), once per entry.
    let setup_done = unsafe { *((host as usize + 0x181) as *const u8) } != 0;
    if setup_done && !INJECT_DONE.load(Ordering::Acquire) {
        let tries = INJECT_TRIES.fetch_add(1, Ordering::AcqRel);
        if tries >= INJECT_MAX_TRIES {
            INJECT_DONE.store(true, Ordering::Release);
            tracing::warn!("pause_menu: sidebar not found on the landing page; entries not added");
        } else if unsafe { inject_entries(base) } {
            INJECT_DONE.store(true, Ordering::Release);
        }
    }
    ret
}

/// `page host exit slot`: the landing page leaves.
unsafe extern "system" fn hook_page_exit(host: *mut c_void, a1: usize, a2: usize, a3: usize) -> usize {
    if !host.is_null() && unsafe { *((host as usize + 0x188) as *const u32) } == PAUSE_LANDING_PAGE_KEY {
        if HOST_LOGS.fetch_add(1, Ordering::AcqRel) < 40 {
            tracing::info!(host = format_args!("{:#x}", host as usize), "pause_menu: landing page host +0x50");
        }
        let base = IMAGE_BASE.load(Ordering::Acquire);
        if base != 0 && INJECT_DONE.load(Ordering::Acquire) {
            // The press that leads to a launch closes this page first (run of 12-06 14:12), so the
            // sidebar's focus, read now while the page is whole, says which button was pressed.
            let (focus, detail) = unsafe { focused_button(base) };
            LAST_FOCUS.store(focus, Ordering::Release);
            LAST_FOCUS_MS.store(now_ms().max(1), Ordering::Release);
            tracing::info!(
                focus = FOCUS_NAMES.get(focus as usize).copied().unwrap_or("?"),
                detail = %detail,
                "pause_menu: landing page leaves"
            );
        }
        PAUSE_LANDING_ACTIVE.store(false, Ordering::Release);
        INJECT_DONE.store(false, Ordering::Release);
        INJECT_TRIES.store(0, Ordering::Release);
        clear_behaviours();
    }
    type Orig = unsafe extern "system" fn(*mut c_void, usize, usize, usize) -> usize;
    let orig: Orig = unsafe { std::mem::transmute(ORIG_PAGE_HOST_EXIT.load(Ordering::Acquire)) };
    unsafe { orig(host, a1, a2, a3) }
}

/// The focus flags (`[fb+0x40]`, the byte the title's SetFocused `0x230b020` writes; `+0x41`
/// hover) of every focusable behaviour (exact vtable `0x061B_9AE0`) in a set: (focused, hovered).
fn focus_flags(base: usize, set: &[AtomicUsize; MAX_BEHS]) -> (bool, bool, usize) {
    let (mut focused, mut hovered, mut n) = (false, false, 0);
    for slot in set {
        let b = slot.load(Ordering::Acquire);
        if b == 0 {
            continue;
        }
        // SAFETY: `b` is a live behaviour of a button on the landing page (the sets are cleared
        // when the page leaves, and this runs only while it is up); vtable checked first.
        unsafe {
            if *(b as *const usize) != base + VT_FOCUSABLE_BEH {
                continue;
            }
            n += 1;
            focused |= *((b + 0x40) as *const u8) != 0;
            hovered |= *((b + 0x41) as *const u8) != 0;
        }
    }
    (focused, hovered, n)
}


/// `launch node execute slot`. Every sidebar button shares one launch node (run of 12-06
/// 13:56), so which button it is comes from the buttons' own focus flags at this moment: one of
/// our entries focused (and stock Settings not) opens our screen and returns 1, as the title
/// does for an app that is already open (`0x4032105`). The first launches are traced in the log.
unsafe extern "system" fn hook_launch_node_exec(node: *mut c_void, a1: usize, a2: usize, a3: usize) -> usize {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if !node.is_null() && base != 0 {
        let app = unsafe { *((node as usize + 0x20) as *const u32) };
        if app == APP_HASH_SETTINGS_MENU {
            let landing = PAUSE_LANDING_ACTIVE.load(Ordering::Acquire);
            let (mods, stock) = if landing {
                (focus_flags(base, &ENTRY_BEHS[0]), focus_flags(base, &SETTINGS_BEHS))
            } else {
                ((false, false, 0), (false, false, 0))
            };
            if LAUNCH_TRACES.fetch_add(1, Ordering::AcqRel) < 10 {
                tracing::info!(
                    landing,
                    node = format_args!("{:#x}", node as usize),
                    mod_entry = ?mods,
                    stock_settings = ?stock,
                    "pause_menu: Settings launch (focused, hovered, focus behaviours)"
                );
            }
            // The landing page leaves before this launch (run of 12-06 14:12: landing=false every time),
            // so the focus seen on its last frames decides, if that was within the last two seconds.
            // The sidebar's focus now (its focus group object vtable-checked; the page may have
            // been closed: then the focus read when it closed, if within two seconds).
            let (now_focus, detail) = unsafe { focused_button(base) };
            let last = LAST_FOCUS.load(Ordering::Acquire);
            let fresh = now_ms().saturating_sub(LAST_FOCUS_MS.load(Ordering::Acquire)) <= 2_000;
            let decided = match now_focus {
                f if f >= 1 && f as usize <= SETTINGS_AT + 1 => now_focus,
                _ if fresh => last,
                _ => 0,
            };
            // One of our entries (1..=SETTINGS_AT): the title opens its own Settings screen and
            // `native_screen` fills it with that entry's screen.
            let entry = (decided >= 1 && decided as usize <= SETTINGS_AT).then(|| ENTRIES[decided as usize - 1].1);
            if LAUNCH_TRACES.load(Ordering::Acquire) <= 10 {
                tracing::info!(now_focus, detail = %detail, last_focus = last, fresh, ?entry, "pause_menu: launch decision");
            }
            match entry {
                Some(APP_MODS) => {
                    tracing::info!("pause_menu: opening the native Mod Settings screen");
                    crate::native_screen::request(crate::native_screen::SCREEN_MODS);
                }
                Some(APP_KBM) => {
                    tracing::info!("pause_menu: opening the Keyboard & Mouse screen");
                    crate::native_screen::request(crate::native_screen::SCREEN_KBM);
                }
                Some(APP_HDR) => {
                    tracing::info!("pause_menu: opening the HDR Calibration screen");
                    crate::native_screen::request(crate::native_screen::SCREEN_HDR);
                }
                Some(APP_PC_CONFIG) => {
                    tracing::info!("pause_menu: opening the PC Config screen");
                    crate::native_screen::request(crate::native_screen::SCREEN_PC_CONFIG);
                }
                // The title's own Settings: a screen of ours is asked for again as it closes (this node runs then
                // too), and would open here if that was in the last seconds.
                _ if decided as usize == SETTINGS_AT + 1 => crate::native_screen::request(crate::native_screen::SCREEN_NONE),
                _ => {}
            }
        }
    }
    type Orig = unsafe extern "system" fn(*mut c_void, usize, usize, usize) -> usize;
    let orig: Orig = unsafe { std::mem::transmute(ORIG_LAUNCH_NODE_EXEC.load(Ordering::Acquire)) };
    unsafe { orig(node, a1, a2, a3) }
}

/// Installs the pause-menu entries for the executable mapped at `base` (call once, after the
/// host's detour helper was given with `crate::host::set_detour`, before the executable runs).
/// `BBC_PAUSE_ENTRIES=0` turns them off.
pub fn install(base: usize) {
    if std::env::var_os("BBC_PAUSE_ENTRIES").is_some_and(|v| v == "0") {
        return;
    }
    // SAFETY: the executable is mapped at `base`; reading its code bytes.
    let actual = unsafe { std::slice::from_raw_parts((base + RVA_TEXT_LOOKUP) as *const u8, PROLOGUE_TEXT_LOOKUP.len()) };
    if actual != PROLOGUE_TEXT_LOOKUP {
        tracing::warn!("pause entries: text lookup entry bytes differ (unsupported executable); nothing installed");
        return;
    }
    let slots: [(&str, u32, usize, usize, &AtomicUsize); 3] = [
        ("page enter", SLOT_PAGE_HOST_ENTER, EXP_PAGE_HOST_ENTER, hook_page_enter as *const () as usize, &ORIG_PAGE_HOST_ENTER),
        ("page exit", SLOT_PAGE_HOST_EXIT, EXP_PAGE_HOST_EXIT, hook_page_exit as *const () as usize, &ORIG_PAGE_HOST_EXIT),
        ("app launch", SLOT_LAUNCH_NODE_EXEC, EXP_LAUNCH_NODE_EXEC, hook_launch_node_exec as *const () as usize, &ORIG_LAUNCH_NODE_EXEC),
    ];
    for (name, slot, expected, _, _) in slots {
        // SAFETY: the slot lies inside the mapped executable.
        let v = unsafe { crate::host::read_slot(base + slot as usize) };
        if v != base + expected {
            tracing::warn!("pause entries: {name} slot holds {v:#x}, not the expected function; nothing installed");
            return;
        }
    }
    use crate::native_screen as ns;
    let screen_detours: [(&str, usize, &[u8], usize, &AtomicUsize); 5] = [
        ("settings tabs", ns::RVA_FILL_TABS, ns::PROLOGUE_FILL_TABS, ns::hook_fill_tabs as *const () as usize, &ns::ORIG_FILL_TABS),
        ("settings rows", ns::RVA_FILL_ROWS, ns::PROLOGUE_FILL_ROWS, ns::hook_fill_rows as *const () as usize, &ns::ORIG_FILL_ROWS),
        ("settings update", ns::RVA_SCREEN_UPDATE, ns::PROLOGUE_SCREEN_UPDATE, ns::hook_screen_update as *const () as usize, &ns::ORIG_SCREEN_UPDATE),
        ("settings restore all", ns::RVA_RESTORE_ALL, ns::PROLOGUE_RESTORE_ALL, ns::hook_restore_all as *const () as usize, &ns::ORIG_RESTORE_ALL),
        ("settings restore default", ns::RVA_RESTORE_DEFAULT, ns::PROLOGUE_RESTORE_DEFAULT, ns::hook_restore_default as *const () as usize, &ns::ORIG_RESTORE_DEFAULT),
    ];
    for (name, rva, expected, _, _) in screen_detours {
        // SAFETY: the executable is mapped at `base`; reading its code bytes.
        let actual = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if actual != expected {
            tracing::warn!("pause entries: {name} entry bytes differ; nothing installed");
            return;
        }
    }
    // SAFETY: the slot lies inside the mapped executable.
    let exit_slot = unsafe { crate::host::read_slot(base + ns::SLOT_SETTINGS_APP_EXIT as usize) };
    if exit_slot != base + ns::EXP_SETTINGS_APP_EXIT {
        tracing::warn!("pause entries: settings-app exit slot holds {exit_slot:#x}; nothing installed");
        return;
    }
    IMAGE_BASE.store(base, Ordering::Release);
    ns::init(base);
    for (name, rva, entry, hook, orig) in screen_detours {
        if let Err(e) = crate::host::detour(base + rva, entry, hook, orig) {
            tracing::warn!("pause entries: failed to hook {name}: {e}");
            return;
        }
    }
    ns::ORIG_SETTINGS_APP_EXIT.store(base + ns::EXP_SETTINGS_APP_EXIT, Ordering::Release);
    // SAFETY: verified slot above; no executable threads run yet.
    if let Err(e) = unsafe { crate::host::write_slot(base + ns::SLOT_SETTINGS_APP_EXIT as usize, ns::hook_settings_app_exit as *const () as usize) } {
        tracing::warn!("pause entries: failed to hook the settings-app exit: {e}");
        return;
    }
    if let Err(e) = crate::host::detour(base + RVA_TEXT_LOOKUP, PROLOGUE_TEXT_LOOKUP, hook_text_lookup as *const () as usize, &ORIG_TEXT_LOOKUP) {
        tracing::warn!("pause entries: failed to hook the text lookup: {e}");
        return;
    }
    let mut placed = 7;
    let mut swapped: Vec<(u32, usize)> = Vec::new();
    for (name, slot, expected, hook, orig) in slots {
        orig.store(base + expected, Ordering::Release);
        // SAFETY: verified slot above; no executable threads run yet.
        if let Err(e) = unsafe { crate::host::write_slot(base + slot as usize, hook) } {
            tracing::warn!("pause entries: failed to hook {name}: {e}");
            for (s, a) in swapped {
                let _ = unsafe { crate::host::write_slot(base + s as usize, a) };
            }
            return;
        }
        swapped.push((slot, base + expected));
        placed += 1;
    }
    tracing::info!(mod_tabs = switches::groups().len(), "pause entries: {placed}/10 hooks placed");
}
