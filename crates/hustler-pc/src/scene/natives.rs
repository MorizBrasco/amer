//! The title's script natives, called from a tick that runs on the title's
//! own script thread, once a frame.
//!
//! Ported from PengVIn, GPL-3, crates/pengvin-loader/src/script_hook.rs.
//!
//! 12-20. For build 1.0.2.1 only (the PE timestamp 0x6AF783D4, which
//! `larp-ultrawide` keys its offsets on too; every address below is an offset
//! in that image). The title's script interpreter is entered through
//! `script_call(thread, ...)`. A detour of it (`script_call_hook`) keeps every
//! register of the call, asks [`script_ticking`] whether this call is the
//! first outermost one of a new frame, and goes on to the function as it
//! was. A native is a function `handler(context*)` of the title's: the tick
//! calls it with the script thread's context made current, as the
//! interpreter would, so the title runs the native itself at that moment.
//! A native that faults ends the run: only natives whose handlers were read
//! are called, and each is found by the id it registers and compared with
//! its expected offset before the first tick.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

/// The one build the offsets below are for (`larp_game::KNOWN_BUILDS`).
pub(super) const BUILD_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
/// Its PE `TimeDateStamp`, 1_794_606_036.
const TIMESTAMP: u32 = 0x6AF7_83D4;

/// `script_call(thread, ...)`: the title's entry into a script's thread.
const SCRIPT_CALL: usize = 0x3de_1f10;
/// Its first fourteen bytes (seven pushes and the frame's allocation),
/// compared before the detour is placed and displaced by it.
const SCRIPT_CALL_HEAD: [u8; 14] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x30];
/// The title's frame number (a dword) and the player ped's pointer, in its data.
const FRAME_NUMBER: usize = 0xa94_37ac;
const PLAYER_PED: usize = 0xab5_6e38;
/// In the calling thread's block of the title's thread-local data: the
/// current script's thread, its id, and a byte that is 0 until the script
/// machine is ready.
const TLS_SCRIPT_THREAD: usize = 0x1478;
const TLS_SCRIPT_ID: usize = 0xf38;
const TLS_VM_READY: usize = 0xf48;
/// `thread+8` is its instance; the instance's id is a dword at +0x348.
const THREAD_INSTANCE: usize = 0x8;
const INSTANCE_ID: usize = 0x348;
/// The thread's calls under way (a dword): `script_call` adds one before the
/// interpreter and takes it off after, so 0 at its entry is an outermost call.
const THREAD_CALLS: usize = 0x60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Native {
    PlayerPedId,
    GetEntityCoords,
    RequestCollisionAtCoord,
    HasCollisionLoadedAroundEntity,
    SetMaxWantedLevel,
    SetEntityInvincible,
    StartPlayerTeleport,
    UpdatePlayerTeleport,
    IsPlayerTeleportActive,
    StopPlayerTeleport,
    GetClockHours,
    GetClockMinutes,
    SetClockTime,
    SetWeatherType,
    SetTimeScale,
    SetWindSpeed,
    SetEntityVisible,
    IsEntityVisible,
    SetPedDensityThisFrame,
    SetScenarioPedDensityThisFrame,
    SetVehicleDensityThisFrame,
    SetRandomVehicleDensityThisFrame,
    SetParkedVehicleDensityThisFrame,
    ClearArea,
    GetFinalRenderedCamCoord,
    SetControlValueNextFrame,
    ResetGameplayCam,
    IsIdleCam,
    EndIdleCam,
    IsSaveInProgress,
    SetCamCoord,
    SetCamRot,
    SetCamFov,
    SetCamActive,
    SetFocusPosAndVel,
    ClearFocus,
    FreezeEntityPosition,
    SetCurrWeatherState,
    DoesCamExist,
    ClearAllPedPopulation,
    ClearAmbientRoadPopulation,
    FillPedPopulation,
    IsPedPopulationFilled,
    FillVehiclePopulation,
    SetWanderingPedDensityThisFrame,
    IsScreenFadedIn,
}

/// Each native: its slot, its name, the id its handler registers (`mov rcx,
/// id`), and the handler's offset in the image. The last four of the engine's
/// own teleport were read in their handlers, which have the usual shape.
const NATIVES: [(Native, &str, u64, usize); 46] = [
    (Native::PlayerPedId, "PLAYER_PED_ID", 0x6471_F11F_F69D_8A77, 0x450_4480),
    (Native::GetEntityCoords, "GET_ENTITY_COORDS", 0x6C66_0BB2_5792_A0F9, 0x3c0_9d00),
    (Native::RequestCollisionAtCoord, "REQUEST_COLLISION_AT_COORD", 0x9D5F_CC36_F5C8_DF0E, 0x446_9e80),
    (Native::HasCollisionLoadedAroundEntity, "HAS_COLLISION_LOADED_AROUND_ENTITY", 0xAD46_30A3_414E_9FF6, 0x3c0_ce60),
    (Native::SetMaxWantedLevel, "SET_MAX_WANTED_LEVEL", 0x11DC_91E6_D75B_42D3, 0x3e9_0b70),
    (Native::SetEntityInvincible, "SET_ENTITY_INVINCIBLE", 0x3BD9_0347_5A3C_78C9, 0x3c1_4370),
    (Native::StartPlayerTeleport, "START_PLAYER_TELEPORT", 0xA122_59A4_2077_DD3A, 0x450_9330),
    (Native::UpdatePlayerTeleport, "UPDATE_PLAYER_TELEPORT", 0x8D34_043E_3C62_31B9, 0x450_ac70),
    (Native::IsPlayerTeleportActive, "IS_PLAYER_TELEPORT_ACTIVE", 0x787C_014A_F7A1_1514, 0x450_3460),
    (Native::StopPlayerTeleport, "STOP_PLAYER_TELEPORT", 0xB99F_E417_F7A7_479E, 0x450_93d0),
    (Native::GetClockHours, "GET_CLOCK_HOURS", 0x3D4E_6E66_37D3_0DF7, 0x3cd_0e10),
    (Native::GetClockMinutes, "GET_CLOCK_MINUTES", 0x47DC_2440_B1E9_DDCE, 0x3cd_0e60),
    (Native::SetClockTime, "SET_CLOCK_TIME", 0x04D2_1127_C5AD_3A60, 0x3cd_69a0),
    (Native::SetWeatherType, "SET_WEATHER_TYPE", 0x01F6_A4A5_A6E8_B0E5, 0x3E9_20D0),
    (Native::SetTimeScale, "SET_TIME_SCALE", 0xAF7A_B7A9_697D_509F, 0x3E9_1720),
    (Native::SetWindSpeed, "SET_WIND_SPEED", 0x23FB_5660_2FF3_D27D, 0x3E9_21A0),
    (Native::SetEntityVisible, "SET_ENTITY_VISIBLE", 0x37B2_7ED0_E86B_4B03, 0x3C1_4F80),
    (Native::IsEntityVisible, "IS_ENTITY_VISIBLE", 0x805B_FB35_0036_9134, 0x3C0_E7D0),
    (Native::SetPedDensityThisFrame, "SET_PED_DENSITY_MULTIPLIER_THIS_FRAME", 0x20E1_0293_D13A_DD21, 0x4BD_8960),
    (
        Native::SetScenarioPedDensityThisFrame,
        "SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME",
        0x5E3F_C767_85AA_9EBC,
        0x4BD_B5E0,
    ),
    (Native::SetVehicleDensityThisFrame, "SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME", 0x03D8_4ECC_9F9C_8B14, 0x4A9_2990),
    (
        Native::SetRandomVehicleDensityThisFrame,
        "SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME",
        0x6F1E_15F3_E06E_2BBB,
        0x4A9_0FD0,
    ),
    (
        Native::SetParkedVehicleDensityThisFrame,
        "SET_PARKED_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME",
        0xC729_E2B5_0120_5689,
        0x4A9_08C0,
    ),
    (Native::ClearArea, "CLEAR_AREA", 0x1588_2A4E_C477_D569, 0x3E8_2F40),
    (Native::GetFinalRenderedCamCoord, "GET_FINAL_RENDERED_CAM_COORD", 0x13D4_BE90_ACAD_1FDA, 0x3CD_2F10),
    (Native::SetControlValueNextFrame, "SET_CONTROL_VALUE_NEXT_FRAME", 0x045C_4FA1_175D_A798, 0x4BD_5E70),
    (Native::ResetGameplayCam, "_RESET_GAMEPLAY_CAM_HEADING_AND_PITCH", 0x9594_1094_E5DD_8264, 0x3CD_6210),
    (Native::IsIdleCam, "IS_CINEMATIC_IDLE_CAM_RENDERING", 0x7A1B_32DF_74B5_2D9A, 0x3CD_3DC0),
    (Native::EndIdleCam, "_TRIGGER_CINEMATIC_CAM_EXIT", 0x2C3F_3E76_6539_A5C9, 0x3CD_9730),
    (Native::IsSaveInProgress, "_IS_SAVE_IN_PROGRESS", 0xF5B0_5E48_C919_637E, 0x446_00C0),
    (Native::SetCamCoord, "SET_CAM_COORD", 0x611B_6219_0611_82BE, 0x3CD_6540),
    (Native::SetCamRot, "SET_CAM_ROT", 0xF528_78E6_9C20_597E, 0x3CD_67E0),
    (Native::SetCamFov, "SET_CAM_FOV", 0x7726_2BD6_D899_91A6, 0x3CD_6640),
    (Native::SetCamActive, "SET_CAM_ACTIVE", 0x9EC7_FF37_78D6_A435, 0x3CD_64A0),
    // (These twelve as larp frontier's flown benchmark calls them, the earlier layer's crates/larp-script/src/gameplay/bench.rs.)
    (Native::SetFocusPosAndVel, "SET_FOCUS_POS_AND_VEL", 0x99BA_BF1D_DA09_1077, 0x446_A220),
    (Native::ClearFocus, "CLEAR_FOCUS", 0x1B6C_1041_7933_5083, 0x445_C750),
    (Native::FreezeEntityPosition, "FREEZE_ENTITY_POSITION", 0x294E_68AB_8261_0485, 0x3C0_8A00),
    (Native::SetCurrWeatherState, "SET_CURR_WEATHER_STATE", 0x5E21_92A2_05C1_C357, 0x3E9_2010),
    (Native::DoesCamExist, "DOES_CAM_EXIST", 0x89B0_28FB_EAC5_2BA8, 0x3CD_0250),
    (Native::ClearAllPedPopulation, "_CLEAR_ALL_PED_POPULATION", 0x6191_1F28_A157_AEF7, 0x4BC_7700),
    (Native::ClearAmbientRoadPopulation, "_CLEAR_AMBIENT_ROAD_POPULATION", 0xAA02_2C2D_AAC9_1D0E, 0x44F_D090),
    (Native::FillPedPopulation, "INSTANTLY_FILL_PED_POPULATION", 0xF06B_837E_B8A6_338C, 0x4BC_F1D0),
    (Native::IsPedPopulationFilled, "IS_INSTANTLY_FILL_PED_POPULATION_FINISHED", 0x0133_3AB0_F11C_0F28, 0x4BC_F900),
    (Native::FillVehiclePopulation, "INSTANTLY_FILL_VEHICLE_POPULATION", 0xCFD9_4ED0_E00F_F24B, 0x4A8_8660),
    (Native::SetWanderingPedDensityThisFrame, "SET_WANDERING_PED_DENSITY_MULTIPLIER_THIS_FRAME", 0x1DF5_91DA_54F2_AAC0, 0x4BD_BD40),
    (Native::IsScreenFadedIn, "IS_SCREEN_FADED_IN", 0x0430_B50D_C806_5BD9, 0x3CD_48C0),
];

/// The offsets `i` in `code` where `48 B9 <8-byte id>` (`mov rcx, id`) starts,
/// in order, with the id inside `code`.
fn mov_rcx_id_sites(code: &[u8]) -> impl Iterator<Item = usize> + '_ {
    // A candidate at `i` needs 8 more bytes: `i + 10 <= code.len()`, so the
    // search ends 8 bytes before the end of `code`.
    let searched = &code[..code.len().saturating_sub(8)];
    memchr::memmem::find_iter(searched, &[0x48, 0xB9])
}

/// An id counts when `48 B9 <id>` (`mov rcx, id`) is in `.text` exactly once,
/// in a function that starts with the handlers' shape.
fn find_handlers(image: &[u8], text: std::ops::Range<usize>, functions: &[(u32, u32)], ids: &[u64]) -> Vec<Result<usize, String>> {
    let mut hits: Vec<Vec<usize>> = vec![Vec::new(); ids.len()];
    let code = &image[text.clone()];
    for i in mov_rcx_id_sites(code) {
        let value = u64::from_le_bytes(code[i + 2..i + 10].try_into().unwrap_or_default());
        if let Some(n) = ids.iter().position(|&id| id == value) {
            hits[n].push(text.start + i);
        }
    }
    hits.into_iter()
        .zip(ids)
        .map(|(sites, id)| {
            let [site] = sites[..] else {
                return Err(format!("id {id:#018x}: `mov rcx, id` found {} times, not once", sites.len()));
            };
            let at = functions.partition_point(|&(begin, _)| begin as usize <= site);
            let Some(&(begin, end)) = at.checked_sub(1).and_then(|k| functions.get(k)) else {
                return Err(format!("id {id:#018x} at +{site:#x}: in no function of .pdata"));
            };
            if site >= end as usize {
                return Err(format!("id {id:#018x} at +{site:#x}: in no function of .pdata"));
            }
            let start = begin as usize;
            if handler_shape(image, start, site) {
                Ok(start)
            } else {
                Err(format!("id {id:#018x} at +{site:#x}: its function +{start:#x} does not start as a native's handler"))
            }
        })
        .collect()
}

/// `cmp dword [rcx+10h], 0` (`83 79 10 00`), then (after an optional `mov r,
/// rcx`, absent in STOP_PLAYER_TELEPORT) a `js` whose target is the `mov rax,
/// [r]` (`48 8B`) three bytes before `site`.
fn handler_shape(image: &[u8], start: usize, site: usize) -> bool {
    let Some(head) = start.checked_add(40).and_then(|end| image.get(start..end)) else {
        return false;
    };
    (0..24).any(|k| {
        if head[k..k + 4] != [0x83, 0x79, 0x10, 0x00] {
            return false;
        }
        let j = if head[k + 4] == 0x48 && head[k + 5] == 0x89 && head[k + 6] & 0xF8 == 0xC8 { k + 7 } else { k + 4 };
        let target = match head[j] {
            0x78 => (start + j + 2).wrapping_add_signed(isize::from(head[j + 1] as i8)),
            0x0F if head[j + 1] == 0x88 => {
                let rel = i32::from_le_bytes(head[j + 2..j + 6].try_into().unwrap_or_default());
                (start + j + 6).wrapping_add_signed(rel as isize)
            }
            _ => return false,
        };
        target.checked_add(3) == Some(site) && image.get(target..target + 2) == Some(&[0x48, 0x8B][..])
    })
}

/// The title's functions as `.pdata` lists them: (begin, end), sorted.
fn functions(base: usize, pdata: &larp_pe::SectionInfo) -> Vec<(u32, u32)> {
    let count = pdata.virtual_size as usize / 12;
    // SAFETY: `.pdata` is part of the mapped image, `count` entries of 12 bytes.
    let words = unsafe { std::slice::from_raw_parts((base + pdata.rva as usize) as *const u32, count * 3) };
    let mut all: Vec<(u32, u32)> = words.chunks_exact(3).map(|w| (w[0], w[1])).filter(|&(b, e)| b != 0 && e > b).collect();
    all.sort_unstable();
    all
}

struct Hook {
    base: usize,
    handlers: [usize; NATIVES.len()],
}

static HOOK: OnceLock<Hook> = OnceLock::new();
/// `script_call` as it was, for the stub to go on to.
static SCRIPT_CALL_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The last frame a tick ran on: the tick runs once for each new frame number.
static LAST_FRAME: AtomicU32 = AtomicU32::new(0);
/// A tick is under way (a native may enter the interpreter again).
static BUSY: AtomicBool = AtomicBool::new(false);
/// A tick panicked: no more ticks.
static STOPPED: AtomicBool = AtomicBool::new(false);

/// What a handler reads (the title's own code does; Rust only writes it).
#[repr(C)]
#[allow(dead_code)]
struct Context {
    args: *mut u64,
    ret: *mut u64,
    argc: i32,
    retc: u32,
}

/// The cells a native reads its arguments from and writes its results to.
#[repr(C, align(16))]
pub(super) struct Cells(pub(super) [u64; 16]);

/// The natives, as called on the script thread whose tick this is (its
/// context is current while the tick runs).
pub(super) struct Natives<'a>(&'a Hook);

impl Natives<'_> {
    /// Where the title's image is.
    pub(super) fn base(&self) -> usize {
        self.0.base
    }

    /// Calls the title's handler of `native` with `argc` argument cells and
    /// `retc` result cells, and gives the results.
    pub(super) fn call(&self, native: Native, args: &mut Cells, argc: usize, retc: usize) -> Cells {
        let mut ret = Cells([0; 16]);
        assert!(argc <= args.0.len() && retc <= ret.0.len());
        // A slot is bound at install, with its handler found and compared, or not at all.
        let handler = self.0.handlers[native as usize];
        assert_ne!(handler, 0, "unbound native {native:?}");
        let mut context = Context {
            args: args.0.as_mut_ptr(),
            ret: if retc == 0 { std::ptr::null_mut() } else { ret.0.as_mut_ptr() },
            argc: argc as i32,
            retc: retc as u32,
        };
        // SAFETY: a handler found by its id at install, of the shape
        // `fn(context*)`; the cells are what its body reads (each caller in
        // `world.rs` says which).
        let f: extern "system" fn(*mut Context) = unsafe { std::mem::transmute(handler) };
        f(&mut context);
        ret
    }
}

/// Whether a call of `script_call` may run the tick: the script machine is
/// ready, and neither this thread nor the thread the title has as current is
/// inside the interpreter (an outermost call).
fn may_tick(thread: usize, vm_ready: bool, thread_running: bool, current_running: bool) -> bool {
    thread != 0 && vm_ready && !thread_running && !current_running
}

/// Puts back the script thread and script id the title had as current.
struct ScriptContext {
    current: *mut usize,
    was: usize,
    id: *mut u32,
    id_was: u32,
}

impl Drop for ScriptContext {
    fn drop(&mut self) {
        // SAFETY: pointers into this same call's live title thread-local block.
        unsafe {
            self.id.write(self.id_was);
            self.current.write(self.was);
        }
    }
}

/// One call of `script_call` on the title's script thread `thread`. Runs the
/// scene's tick if this is the first outermost call on a new frame.
fn tick(hook: &Hook, thread: usize, frame: u32) {
    let block = crate::engine::thread_block();
    if block == 0 {
        return;
    }
    // SAFETY: reads of the title's globals (in its image) and of this
    // thread's block and of the script thread's records, as the interpreter
    // reads them.
    unsafe {
        let current = (block + TLS_SCRIPT_THREAD) as *mut usize;
        let was = current.read();
        let running = |t: usize| t != 0 && ((t + THREAD_CALLS) as *const u32).read() != 0;
        let ready = ((block + TLS_VM_READY) as *const u8).read() != 0;
        if !may_tick(thread, ready, running(thread), running(was)) {
            return;
        }
        let instance = ((thread + THREAD_INSTANCE) as *const usize).read();
        if instance == 0 {
            return;
        }
        let thread_id = ((instance + INSTANCE_ID) as *const u32).read();
        let ped = ((hook.base + PLAYER_PED) as *const usize).read_volatile();
        let id = (block + TLS_SCRIPT_ID) as *mut u32;
        let _scope = ScriptContext { current, was, id, id_was: id.read() };
        current.write(thread);
        id.write(thread_id);
        LAST_FRAME.store(frame, Ordering::Relaxed);
        super::tick(frame, ped != 0, &Natives(hook));
    }
}

/// Called with every call of `script_call` (`script_call_hook`), `thread` its
/// first argument.
extern "C" fn script_ticking(thread: usize) {
    let Some(hook) = HOOK.get() else { return };
    // SAFETY: the title's frame number, in its image.
    let frame = unsafe { ((hook.base + FRAME_NUMBER) as *const u32).read_volatile() };
    if frame == LAST_FRAME.load(Ordering::Relaxed) || STOPPED.load(Ordering::Relaxed) {
        return;
    }
    if BUSY.swap(true, Ordering::Acquire) {
        return;
    }
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tick(hook, thread, frame)));
    if ran.is_err() {
        STOPPED.store(true, Ordering::Relaxed);
        tracing::error!("scene: the tick panicked; no more ticks");
    }
    BUSY.store(false, Ordering::Release);
}

/// In place of `script_call`, whose arguments are not all known: the flags
/// and every register a caller may pass something in are kept over
/// [`script_ticking`] (called with its shadow space, the stack on 16 bytes),
/// then `script_call` as it was runs with them and its stack arguments.
#[unsafe(naked)]
extern "C" fn script_call_hook() {
    core::arch::naked_asm!(
        "pushfq",
        "push rax",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "sub rsp, 0x88",
        "movups [rsp + 0x20], xmm0",
        "movups [rsp + 0x30], xmm1",
        "movups [rsp + 0x40], xmm2",
        "movups [rsp + 0x50], xmm3",
        "movups [rsp + 0x60], xmm4",
        "movups [rsp + 0x70], xmm5",
        "call {ticking}",
        "movups xmm0, [rsp + 0x20]",
        "movups xmm1, [rsp + 0x30]",
        "movups xmm2, [rsp + 0x40]",
        "movups xmm3, [rsp + 0x50]",
        "movups xmm4, [rsp + 0x60]",
        "movups xmm5, [rsp + 0x70]",
        "add rsp, 0x88",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "popfq",
        "jmp qword ptr [rip + {original}]",
        ticking = sym script_ticking,
        original = sym SCRIPT_CALL_ORIGINAL,
    )
}

/// Places the script hook in the title image at `base` and binds the natives,
/// if the image is the one build the offsets are for; says why not if it is
/// not (nothing is then changed). Call before the title runs.
pub(super) fn install(blake3_hex: &str, base: usize, info: &larp_pe::ImageInfo) -> Result<(), String> {
    if !blake3_hex.eq_ignore_ascii_case(BUILD_BLAKE3) {
        return Err(format!("this title is build {blake3_hex}; the addresses are for {BUILD_BLAKE3} (1.0.2.1) only"));
    }
    if info.timestamp != TIMESTAMP {
        return Err(format!("the title's PE timestamp is {}, the addresses know {TIMESTAMP} (1.0.2.1) only", info.timestamp));
    }
    let size = info.size_of_image as usize;
    if [SCRIPT_CALL + SCRIPT_CALL_HEAD.len(), FRAME_NUMBER + 4, PLAYER_PED + 8].iter().any(|&end| end > size) {
        return Err("the image is too small for the hook's offsets".into());
    }
    // SAFETY: inside the mapped image.
    let head = unsafe { std::slice::from_raw_parts((base + SCRIPT_CALL) as *const u8, SCRIPT_CALL_HEAD.len()) };
    if head != SCRIPT_CALL_HEAD {
        return Err(format!("script_call (+{SCRIPT_CALL:#x}) starts {head:02x?}, not {SCRIPT_CALL_HEAD:02x?}"));
    }
    let section = |name: &str| info.sections.iter().find(|s| s.name == name);
    let (Some(text), Some(pdata)) = (section(".text"), section(".pdata")) else {
        return Err("the image has no .text or .pdata section".into());
    };
    let text_range = text.rva as usize..(text.rva + text.virtual_size) as usize;
    if text_range.end > size {
        return Err("the .text section is past the end of the image".into());
    }
    let start = std::time::Instant::now();
    // SAFETY: the image is mapped from its base to the end of `.text`.
    let bytes = unsafe { std::slice::from_raw_parts(base as *const u8, text_range.end) };
    let ids: Vec<u64> = NATIVES.iter().map(|n| n.2).collect();
    let found = find_handlers(bytes, text_range, &functions(base, pdata), &ids);
    let mut handlers = [0; NATIVES.len()];
    let mut refused = Vec::new();
    for (&(native, name, _, expected), found) in NATIVES.iter().zip(found) {
        match found {
            Ok(at) if at == expected => handlers[native as usize] = base + at,
            Ok(at) => refused.push(format!("{name} found at +{at:#x}, 1.0.2.1 has it at +{expected:#x}")),
            Err(why) => refused.push(format!("{name}: {why}")),
        }
    }
    if !refused.is_empty() {
        return Err(format!("natives not found as expected: {}", refused.join("; ")));
    }
    tracing::info!("scene: {} natives found by their ids in {} ms", NATIVES.len(), start.elapsed().as_millis());
    if HOOK.set(Hook { base, handlers }).is_err() {
        return Err("the script hook is already placed".into());
    }
    // SAFETY: the table is for this exact image (its hash and timestamp, and
    // the displaced bytes compared above), mapped at `base`, and no title
    // code runs yet; the stub keeps `script_call`'s registers and stack.
    let placed = unsafe {
        larp_loader::detour(base + SCRIPT_CALL, &SCRIPT_CALL_HEAD, &[], script_call_hook as *const () as usize, &SCRIPT_CALL_ORIGINAL)
    };
    placed.map_err(|e| format!("script_call at title+{SCRIPT_CALL:#x} not placed: {e}"))?;
    tracing::info!("scene: the script hook is placed at title+{SCRIPT_CALL:#x}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_native_has_its_own_slot_id_and_handler() {
        for (i, &(native, name, _, _)) in NATIVES.iter().enumerate() {
            assert_eq!(native as usize, i, "{name} is out of its slot");
        }
        let mut ids: Vec<u64> = NATIVES.iter().map(|n| n.2).collect();
        let mut at: Vec<usize> = NATIVES.iter().map(|n| n.3).collect();
        ids.sort_unstable();
        at.sort_unstable();
        ids.dedup();
        at.dedup();
        assert_eq!(ids.len(), NATIVES.len(), "two natives share an id");
        assert_eq!(at.len(), NATIVES.len(), "two natives share a handler");
        assert!(NATIVES.iter().all(|n| n.3 % 16 == 0), "a handler starts on 16 bytes");
    }

    #[test]
    fn the_build_is_the_one_hustler_knows_by_hash_and_by_timestamp() {
        assert_eq!(TIMESTAMP, 1_794_606_036);
        assert!(larp_game::KNOWN_BUILDS.iter().any(|b| b.blake3 == BUILD_BLAKE3 && b.label.contains("1.0.2.1")));
        assert!(larp_game::hooks::hooks(BUILD_BLAKE3).is_some());
    }

    #[test]
    fn the_displaced_head_is_whole_instructions_a_detour_can_move() {
        // Seven pushes (r15, r14, r12, rsi, rdi, rbp, rbx) and `sub rsp, 30h`.
        assert_eq!(SCRIPT_CALL_HEAD.len(), 14);
        assert_eq!(SCRIPT_CALL_HEAD[10..], [0x48, 0x83, 0xEC, 0x30]);
        assert!((5..=19).contains(&SCRIPT_CALL_HEAD.len()));
    }

    #[test]
    fn a_tick_runs_only_on_an_outermost_call_of_a_ready_machine() {
        assert!(may_tick(1, true, false, false));
        assert!(!may_tick(0, true, false, false), "no thread");
        assert!(!may_tick(1, false, false, false), "the machine is not ready");
        assert!(!may_tick(1, true, true, false), "the thread is inside the interpreter");
        assert!(!may_tick(1, true, false, true), "another script's thread is");
    }

    fn handler(id: u64, short_js: bool) -> Vec<u8> {
        let mut f = vec![0x56, 0x57, 0x48, 0x83, 0xEC, 0x38, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE];
        let body = [0x90u8; 20];
        let js_at = f.len();
        f.extend(if short_js { vec![0x78, 0] } else { vec![0x0F, 0x88, 0, 0, 0, 0] });
        f.extend(body);
        f.extend([0x48, 0x83, 0xC4, 0x38, 0x5F, 0x5E, 0xC3]);
        let id_at = f.len();
        let rel = id_at - (js_at + if short_js { 2 } else { 6 });
        if short_js {
            f[js_at + 1] = rel as u8;
        } else {
            f[js_at + 2..js_at + 6].copy_from_slice(&(rel as u32).to_le_bytes());
        }
        f.extend([0x48, 0x8B, 0x06, 0x48, 0xB9]);
        f.extend(id.to_le_bytes());
        f.extend([0x48, 0x89, 0x08, 0xEB, 0x00, 0xCC, 0xCC, 0xCC]);
        f
    }

    #[test]
    fn handlers_are_found_by_their_ids_once_and_in_shape() {
        let mut image = vec![0xCCu8; 0x400];
        let mut functions = Vec::new();
        let mut place = |image: &mut Vec<u8>, code: Vec<u8>| {
            let at = image.len();
            image.extend(&code);
            image.resize(image.len().next_multiple_of(16), 0xCC);
            functions.push((at as u32, (at + code.len()) as u32));
            at
        };
        let a = place(&mut image, handler(0x1111_2222_3333_4444, true));
        let b = place(&mut image, handler(0x5555_6666_7777_8888, false));
        // A handler with no `mov r, rcx` after the compare.
        let mut bare = vec![0x56, 0x48, 0x83, 0xEC, 0x20, 0x83, 0x79, 0x10, 0x00, 0x78, 0];
        bare.extend([0x90u8; 8]);
        bare.extend([0x48, 0x83, 0xC4, 0x20, 0x5E, 0xC3]);
        bare[10] = (bare.len() - 11) as u8;
        bare.extend([0x48, 0x8B, 0x01, 0x48, 0xB9]);
        bare.extend(0xDDDD_u64.to_le_bytes());
        bare.extend([0x48, 0x89, 0x08, 0xEB, 0x00]);
        let c = place(&mut image, bare);
        // The same id twice, one id in a function of another shape, one outside every function.
        place(&mut image, handler(0x9999, true));
        place(&mut image, handler(0x9999, true));
        let mut other = handler(0xAAAA, true);
        other[6] = 0x90;
        place(&mut image, other);
        image.extend(handler(0xBBBB, true));
        image.resize(image.len() + 0x40, 0xCC);
        let text = 0x400..image.len();
        let ids = [0x1111_2222_3333_4444, 0x5555_6666_7777_8888, 0x9999, 0xAAAA, 0xBBBB, 0xCCCC, 0xDDDD];
        let found = find_handlers(&image, text, &functions, &ids);
        assert_eq!(found[0], Ok(a));
        assert_eq!(found[1], Ok(b));
        assert!(found[2].as_ref().is_err_and(|e| e.contains("found 2 times")), "{found:?}");
        assert!(found[3].as_ref().is_err_and(|e| e.contains("does not start")), "{found:?}");
        assert!(found[4].as_ref().is_err_and(|e| e.contains("in no function")), "{found:?}");
        assert!(found[5].as_ref().is_err_and(|e| e.contains("found 0 times")), "{found:?}");
        assert_eq!(found[6], Ok(c));
    }

    /// The stub keeps the title's registers over the tick and goes on to the
    /// function as it was with the stack as it came: a function that takes
    /// four register arguments and a fifth on the stack gets all five.
    #[test]
    fn the_stub_passes_register_and_stack_arguments_on() {
        use std::sync::atomic::AtomicU64;
        static SEEN: AtomicU64 = AtomicU64::new(0);
        extern "C" fn original(a: u64, b: u64, c: u64, d: u64, e: u64) -> u64 {
            SEEN.store(a + b + c + d + e, Ordering::Relaxed);
            a * 2
        }
        // The stub's own tick looks for the hook of the title and finds none.
        SCRIPT_CALL_ORIGINAL.store(original as *const () as usize, Ordering::Relaxed);
        // SAFETY: the stub is a function that takes what its original takes.
        let stub: extern "C" fn(u64, u64, u64, u64, u64) -> u64 = unsafe { std::mem::transmute(script_call_hook as *const ()) };
        assert_eq!(stub(1, 20, 300, 4000, 50000), 2);
        assert_eq!(SEEN.load(Ordering::Relaxed), 54321);
    }
}
