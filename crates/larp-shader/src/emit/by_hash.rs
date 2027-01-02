// SPDX-License-Identifier: GPL-3.0-or-later
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
//! Rules for single programs, keyed by hash: what the general forms cannot give a program, and
//! what in its console code justifies the exception. The title is never updated, so a program's
//! code never changes and a rule here is for good. A rule belongs here when only that program
//! needs it; what many programs need is a rule of the translation itself.
//!
//! Three kinds of rule, each with the key available where it is consulted:
//!
//! - Replaced code ([`CODE`], [`SUN_TILE_PACK`], [`WATER_TAPS`]): a stretch of the program's GFX10 code is
//!   swapped for other GFX10 code before decoding (a program may have several such stretches),
//!   on a host of 32-lane waves or on every host as the rule says ([`replace_code`],
//!   consulted from [`crate::native::NativeProgram::patched_code`], which every translation
//!   path builds its IR from). What follows – IR, structurisation, lowering – then treats the
//!   program like any other. The key is the length and FNV-1a of the code, the only bytes
//!   that path holds. Code replaced to keep more in LDS than the title's build of the program
//!   allocates gets its LDS by the same key ([`LDS_BYTES`]).
//! - Lowering rules ([`Rules`], [`TABLE`]): what the lowering does differently for the
//!   program ([`rules`], entered in `emit` for every form tried). The key is the first 8
//!   bytes of the BLAKE3 hash of the container's `DXIL` part (the console code and its stage
//!   data): the 16 hex digits whose first 8 the `translate` tool prints as `~code` beside a
//!   container's `#hash`.
//!
//! - Rules by the program's own hash ([`Rule`], [`WHOLE`], [`IDLE_LDS_READS`], and the
//!   lowering lists [`ALIKE`], [`HALF_WAVE_LDS`], [`BATCHED_LANE_READS`], [`COUNTED_VIEWS`],
//!   [`CHOSEN_SAMPLERS`], [`OWN_BARRIERS`], [`ORDERED_VIEWS`], [`EXCHANGED_ADDS`],
//!   [`STRIPPED_GONE`]): a
//!   form chosen for the program in `emit`, or a lowering detail ([`rule`], [`idle_lds_reads`],
//!   [`lowering`], [`stripped_gone`]: the lists' analyses are general, the lists say for which
//!   programs they are on). The key is the hash a program is known by ([`hash`]): the first 16 hex digits of the BLAKE3 of
//!   its container, which the saved shaders, the logs and the crash reports name it with.
//!
//! Containers that differ only around the code share either of the first two keys, so such a
//! rule holds for each of them; a rule of the third kind is for the one container.

use crate::dxbc::{Container, FourCC};
use crate::ir::Reg;

/// A stretch of one program's code replaced by other code.
pub(crate) struct Code {
    /// The key: the length in bytes and the FNV-1a (64-bit) of the program's GFX10 code as
    /// stored, which is what is replaced. (Containers that differ only around the code share a
    /// rule.)
    pub len: usize,
    pub fnv: u64,
    /// The bytes replaced, `from..to`: `words`, then `s_nop` up to `to`.
    pub from: usize,
    pub to: usize,
    pub words: &'static [u32],
    /// Whether the rule holds on every host, or only on one of 32-lane waves (code that has
    /// no form there; a host with the console's waves runs the title's code as it is).
    pub every_host: bool,
}

/// The table.
pub(crate) const CODE: &[Code] = include!("by_hash/code.rs");

/// The replacement of CS_DefragHeap_ComputeRelocations' scan (0xcc..0x5dc), for the two builds
/// of the program in [`CODE`]: see the comment of the first.
const DEFRAG_SCAN: &[u32] = include!("by_hash/defrag_scan.rs");

// Adapted from @frizzynero (nerofrizzy/Whiskey v0.1.1), sun tiles in 2f03a2df10503cef.
// s20 holds the OR reduction read at 0xbe8. Keep its low nibble before the load at
// 0x1334 replaces s20. Nothing else uses s9 before the pack. s8 comes from s21 & 15
// or 2 via readfirstlane, so shifting and adding cannot carry between fields.
// Neither SCC result is read before the next shift at 0x1390. s46 feeds v23..v26
// for image_store at 0x13e4. Whether that view saturates to a byte is unverified.
const SUN_TILE_PACK: &[Code] = &[
    Code {
        len: 7424,
        fnv: 0x7c6d_ae8c_1b0c_607b,
        from: 0x1330,
        to: 0x1334,
        words: &[0x8709_8F14], // s_and_b32 s9, s20, 15
        every_host: true,
    },
    Code {
        len: 7424,
        fnv: 0x7c6d_ae8c_1b0c_607b,
        from: 0x1354,
        to: 0x1358,
        words: &[0x98AE_0809], // s_lshl4_add_u32 s46, s9, s8
        every_host: true,
    },
];

// Only the matching program's feed_code digest depends on this experiment.
fn sun_tile_pack() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| sun_tile_requested(std::env::var("LARP_SUN_TILE_PACK").ok().as_deref()))
}

fn sun_tile_requested(value: Option<&str>) -> bool {
    value == Some("1")
}

// Private A/B for CS_TemporalResolve2_Water, adapted from PoolBoyVI's VODKA #1285.
// The 3x3 temporal search uses all four projected taps even when only store zero
// survives. Reuse the existing s96 (half = 1, full = 0). As in #1285, the
// v_nop at 0x114 can set SCC before 0x118 replaces it. The next writer after
// the loop index is at 0x1e0, before its reader at 0x1e8. Preserve s74 and
// the loop back-edge. This experiment leaves the one/four-store split intact.
const WATER_TAPS: &[Code] = &[
    Code {
        len: 78528,
        fnv: 0x50dd_1599_dd20_8467,
        from: 0x114,
        to: 0x118,
        every_host: true,
        words: &[0x8F59_8160], // s_lshl_b32 s89, s96, 1
    },
    Code {
        len: 78528,
        fnv: 0x50dd_1599_dd20_8467,
        from: 0x1d8,
        to: 0x1dc,
        every_host: true,
        words: &[0x9302_594A], // s_mul_i32 s2, s74, s89
    },
];

fn water_taps_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_WATER_TAPS").ok().as_deref() == Some("1"))
}

fn water_tap_rules(
    len: usize,
    fnv: u64,
    enabled: impl Fn() -> bool,
) -> impl Iterator<Item = &'static Code> {
    WATER_TAPS
        .iter()
        .filter(move |r| r.len == len && r.fnv == fnv && enabled())
}

const S_NOP: u32 = 0xBF80_0000;

/// The rules for a program's GFX10 code as stored, on this host, in the table's
/// order: a program may have several, each a stretch of its own.
pub(super) fn code_rules(code: &[u8]) -> impl Iterator<Item = &'static Code> {
    code_rules_for(code.len(), code_key(code))
}

fn code_rules_for(len: usize, fnv: u64) -> impl Iterator<Item = &'static Code> {
    code_rules_with(len, fnv, sun_tile_pack)
        .chain(water_tap_rules(len, fnv, water_taps_enabled))
}

fn code_rules_with(
    len: usize,
    fnv: u64,
    sun_pack: impl Fn() -> bool,
) -> impl Iterator<Item = &'static Code> {
    let matches = move |r: &&Code| r.len == len && r.fnv == fnv;
    let sun = SUN_TILE_PACK
        .iter()
        .filter(move |r| matches(r) && sun_pack());
    CODE.iter()
        .filter(matches)
        .chain(sun)
        .chain(TILES_OUTSIDE.iter().filter(matches))
        .filter(|r| r.every_host || super::host_uses_wave32())
}

/// Apply the active rules to the program's GFX10 code as stored.
pub(crate) fn replace_code(code: &mut [u8]) {
    let rules: Vec<&Code> = code_rules(code).collect();
    apply_code_rules(code, rules);
}

fn apply_code_rules(code: &mut [u8], rules: impl IntoIterator<Item = &'static Code>) {
    for rule in rules {
        let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (rule.from..rule.to).step_by(4).zip(words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
}

/// The FNV-1a (64-bit) of a program's code as stored: with the code's length, the key of a
/// [`Code`] rule.
pub fn code_key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Shared memory required by replacement code on every host, keyed by the same
/// (length, FNV-1a) as CODE. The last field is the allocation in bytes.
const LDS_BYTES: &[(usize, u64, u32)] = include!("by_hash/lds_bytes.rs");

fn lds_rule(len: usize, fnv: u64) -> Option<u32> {
    LDS_BYTES.iter().find(|e| e.0 == len && e.1 == fnv).map(|e| e.2)
}

/// Only hash candidates. This runs once per lowering attempt, on the original code.
pub(super) fn lds_bytes(code: &[u8], cs: &crate::native::ComputeIo) -> u32 {
    if !LDS_BYTES.iter().any(|e| e.0 == code.len()) {
        return cs.lds_bytes();
    }
    lds_rule(code.len(), code_key(code)).unwrap_or_else(|| cs.lds_bytes())
}

/// What is overridden for one program. The default overrides nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Rules {
    /// `ds_swizzle_b32` gives 0 for a source lane outside EXEC, as the ISA has it (the
    /// instruction reads `thread_valid[j] ? data[j] : 0`), where every lane of the wave walks
    /// the code and EXEC is each lane's guard. Without the rule a swizzle reads whatever the
    /// source lane's register holds.
    pub swizzle_exec: bool,
    /// Registers whose values coming into a join over one of its edges the console never
    /// reads ([`Unread`]): the lowering takes those edges for dead (`Lower::live_edges`), so a
    /// value without a host form there stops nothing. The entry's comment says why no lane
    /// that comes that way reads them.
    pub unread: &'static [Unread],
}

/// Registers no lane carries to a read over one edge into a join: the join's and the
/// predecessor's block, each by the offset of its first instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unread {
    pub join: usize,
    pub from: usize,
    pub regs: &'static [Reg],
}

/// (code hash, the saved container and the program's name, what is overridden).
const TABLE: &[(u64, &str, Rules)] = include!("by_hash/rules.rs");

/// The key of the program in `c`: see the module notes. None without a `DXIL` part.
fn key(c: &Container) -> Option<u64> {
    let code = c.part(FourCC::DXIL)?.data;
    let hash = blake3::hash(code);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    Some(u64::from_be_bytes(first))
}

/// The rules of the program in `c`.
pub(super) fn rules(c: &Container) -> Rules {
    let Some(key) = key(c) else {
        return Rules::default();
    };
    let Some(row) = TABLE.iter().find(|row| row.0 == key) else {
        return Rules::default();
    };
    row.2
}

thread_local! {
    /// The rules of the program being emitted on this thread ([`enter`]).
    static CURRENT: std::cell::Cell<Rules> =
        const { std::cell::Cell::new(Rules { swizzle_exec: false, unread: &[] }) };
}

/// Restores the rules that held before [`enter`] when dropped.
pub(super) struct Entered(Rules);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0);
    }
}

/// Makes `rules` the current ones on this thread until the result is dropped: the lowering
/// reads them ([`current`]) for every form of the program it tries.
pub(super) fn enter(rules: Rules) -> Entered {
    Entered(CURRENT.replace(rules))
}

/// The rules of the program being emitted on this thread; none outside [`enter`].
pub(super) fn current() -> Rules {
    CURRENT.get()
}

thread_local! {
    /// The hash of the program being emitted on this thread ([`enter_hash`]).
    static HASH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Restores the hash that held before [`enter_hash`] when dropped.
pub(super) struct EnteredHash(u64);

impl Drop for EnteredHash {
    fn drop(&mut self) {
        HASH.set(self.0);
    }
}

/// Makes `hash` ([`hash`]) the current program's on this thread until the result is dropped.
pub(super) fn enter_hash(hash: u64) -> EnteredHash {
    EnteredHash(HASH.replace(hash))
}

/// The hash of the program being emitted on this thread; 0 outside [`enter_hash`].
pub(super) fn current_hash() -> u64 {
    HASH.get()
}

/// What is done differently for a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form. For a program whose wave is its unit of work (a tile, a probe):
    /// each half-wave on its own would compute half-tile results.
    WaveWide,
    /// A console wave64 compute program on a host of 32-lane waves: before any other form
    /// for such a host, the program as the console runs it with every thread carrying two
    /// console lanes (`lane_pairs` in the parent module). A host wave then is a whole console
    /// wave and gives the wave-wide values itself. A group of one wave can keep its own
    /// group memory and barriers. Larger groups use only the dword and initial barrier
    /// the host waves count themselves with. The entry's comment names the wave-wide
    /// values and why each half-wave's own would be wrong.
    LanePairs,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: before any approximate form, the program as the console runs it. The
    /// per-lane branches around its wave-wide values are taken by the whole console wave
    /// (`widen` in the parent module, on the program with every skip left in), and the two
    /// host waves exchange those values through group memory. The entry's comment names the
    /// wave-wide values and why each half-wave's own would be wrong.
    ///
    /// Unlike [`Rule::WaveWide`] it is tried after the exact forms, with the resources
    /// (waterfall proofs) tracked on the per-lane form of the program and with the lowering's
    /// rules for console branches (`lower::with_console_branches`: lane loops kept whole in
    /// their regions, values made of scalars read without an exchange).
    ConsoleBranches,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form – and its first-lane reads of values made of scalars alone
    /// given as what each thread's scalars make (`lower::with_made`, `made`), with no
    /// exchange. For a program whose wave is its unit of work: each half-wave on its own would
    /// compute half-wave results.
    ///
    /// Not `emit`'s own wave-wide form, which starts from the program with its skips left
    /// out: there a wave with no lane in EXEC walks into loops the console never enters with
    /// EXEC empty, and a loop left by a VCC test (`s_cbranch_vccz` back while no lane's compare
    /// holds) never ends, since no lane's compare can hold. It runs to the iteration limit
    /// with every group barrier inside it, which is what stood on the card in four runs
    /// (`ptfx_CS_lightAtlas_Sprite`, 0x3898..0x612c, entered with the skip at 0x377c gone).
    WaveWideMade,
    /// A console wave64 compute program on a host of 32-lane waves whose only wave-wide values
    /// are the allocation idiom's (`lower::wave_local` proves it, or the rule does nothing):
    /// before any other form, each host wave as a wave of its own (`lower::with_local_waves`).
    /// Each host wave counts its own lanes and reserves its own slots with its own atomic add:
    /// no group barrier and no group memory but the dword the host waves count themselves with.
    /// For a program whose first form translates, with the two host waves exchanging lane masks
    /// and the reservation's base through group memory, and loses one host wave's slots on a
    /// host: the entry's comment says what was seen.
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("by_hash/whole.rs");

/// Optimization profile selected for a single program by hash (`PROFILES` or
/// `LARP_SHADER_PROFILES`), trading cross-block CSE, hoisting, and
/// rematerialization against Wave32 register pressure and occupancy.
/// Adapted from @frizzynero (nerofrizzy/Whiskey v0.1.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) enum OptProfile {
    /// Default pressure-aware heuristic (`Balanced` / `WideLoads` / `Standard`).
    #[default]
    Auto,
    /// Pure baseline: full cross-block CSE, `DOM_LOADS`, descriptor hoisting, LICM.
    Standard,
    /// Pressure-aware relief: local handles/host-table/fixed/const-int,
    /// no `DOM_LOADS`, no heap-handle hoisting, capped header LICM & loop handles.
    Balanced,
    /// Full pressure relief: all CSE block-local, no `DOM_LOADS`,
    /// no `place_descriptors`, no heap-handle hoisting, no LICM.
    Aggressive,
    /// Baseline minus `place_descriptors`, `hoist_heap_handles`, and cross-block
    /// `FIXED`/`DOM_LOADS`; keeps full cross-block pure `REUSE` and LICM.
    NoFixed,
    /// Baseline minus `place_descriptors`, `hoist_heap_handles`, and LICM;
    /// keeps full cross-block pure `REUSE` and `FIXED`/`DOM_LOADS`.
    NoHoist,
    /// Baseline + Phase 1 cross-block sinking + Phase 2 selective rematerialization.
    RematOnly,
    /// `Balanced` + Phase 1 cross-block sinking + Phase 2 selective rematerialization.
    BalancedRemat,
    /// `Balanced` + Phase 1 + Phase 2 + Phase 3 intra-block sinking.
    BalancedSinkRemat,
    /// `Aggressive` + Phase 1 cross-block sinking + Phase 2 selective rematerialization.
    AggressiveRemat,
    /// `Aggressive` + Phase 1 + Phase 2 + Phase 3 intra-block sinking.
    AggressiveSinkRemat,
    /// `NoHoist` + Phase 1 cross-block sinking + Phase 2 selective rematerialization.
    NoHoistRemat,
    /// `NoFixed` + Phase 1 cross-block sinking + Phase 2 selective rematerialization.
    NoFixedRemat,
    /// `Standard` + aggressive shifted & reassociated 128-bit `Load4` raw-buffer vectorization.
    WideLoads,
    /// `Balanced` + `wide_shifted_loads`.
    BalancedWide,
    /// `BalancedRemat` + `wide_shifted_loads`.
    BalancedRematWide,
    /// `BalancedSinkRemat` + `wide_shifted_loads`.
    BalancedSinkRematWide,
    /// `NoHoist` + `wide_shifted_loads`.
    NoHoistWide,
    /// `AggressiveSinkRemat` + `wide_shifted_loads`.
    AggressiveSinkRematWide,
    /// `Standard` CSE/LICM/dom_loads, but `place_descriptors` hoists only loop descriptors.
    LoopOnlyDesc,
    /// `LoopOnlyDesc` + `wide_shifted_loads`.
    LoopOnlyDescWide,
}

impl OptProfile {
    fn tag(self) -> u64 {
        match self {
            Self::Auto => 0,
            Self::Standard => 1,
            Self::Balanced => 2,
            Self::Aggressive => 3,
            Self::NoFixed => 4,
            Self::NoHoist => 5,
            Self::RematOnly => 6,
            Self::BalancedRemat => 7,
            Self::BalancedSinkRemat => 8,
            Self::AggressiveRemat => 9,
            Self::AggressiveSinkRemat => 10,
            Self::NoHoistRemat => 11,
            Self::NoFixedRemat => 12,
            Self::WideLoads => 13,
            Self::BalancedWide => 14,
            Self::BalancedRematWide => 15,
            Self::BalancedSinkRematWide => 16,
            Self::NoHoistWide => 17,
            Self::AggressiveSinkRematWide => 18,
            Self::LoopOnlyDesc => 19,
            Self::LoopOnlyDescWide => 20,
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "default" => Some(Self::Auto),
            "standard" | "std" | "baseline" => Some(Self::Standard),
            "balanced" | "bal" | "exp9b" => Some(Self::Balanced),
            "aggressive" | "agg" | "exp9" => Some(Self::Aggressive),
            "nofixed" | "no_fixed" => Some(Self::NoFixed),
            "nohoist" | "no_hoist" => Some(Self::NoHoist),
            "rematonly" | "remat_only" | "remat" => Some(Self::RematOnly),
            "balancedremat" | "balanced_remat" | "balremat" => Some(Self::BalancedRemat),
            "balancedsinkremat" | "balanced_sink_remat" | "balsink" | "exp10" => {
                Some(Self::BalancedSinkRemat)
            }
            "aggressiveremat" | "aggressive_remat" | "aggremat" => Some(Self::AggressiveRemat),
            "aggressivesinkremat" | "aggressive_sink_remat" | "aggsink" => {
                Some(Self::AggressiveSinkRemat)
            }
            "nohoistremat" | "nohoist_remat" | "no_hoist_remat" => Some(Self::NoHoistRemat),
            "nofixedremat" | "nofixed_remat" | "no_fixed_remat" => Some(Self::NoFixedRemat),
            "wideloads" | "wide_loads" | "load4" => Some(Self::WideLoads),
            "balancedwide" | "balanced_wide" => Some(Self::BalancedWide),
            "balancedrematwide" | "balanced_remat_wide" => Some(Self::BalancedRematWide),
            "balancedsinkrematwide" | "balanced_sink_remat_wide" => {
                Some(Self::BalancedSinkRematWide)
            }
            "nohoistwide" | "no_hoist_wide" => Some(Self::NoHoistWide),
            "aggressivesinkrematwide" | "aggressive_sink_remat_wide" => {
                Some(Self::AggressiveSinkRematWide)
            }
            "looponlydesc" | "loop_only_desc" => Some(Self::LoopOnlyDesc),
            "looponlydescwide" | "loop_only_desc_wide" => Some(Self::LoopOnlyDescWide),
            _ => None,
        }
    }
}

const PROFILES: &[(u64, OptProfile)] = include!("by_hash/profiles.rs");

struct EnvProfiles {
    map: std::collections::HashMap<u64, OptProfile>,
    wildcard: Option<OptProfile>,
}

fn parse_profile_spec(spec: &str) -> EnvProfiles {
    let mut map = std::collections::HashMap::new();
    let mut wildcard = None;
    for raw_line in spec.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        for token in line.split([',', ';']) {
            let token = token.trim();
            if token.is_empty() {
                continue;
            }
            let Some((lhs, rhs)) = token.split_once('=') else {
                continue;
            };
            let Some(prof) = OptProfile::parse(rhs) else {
                continue;
            };
            let key = lhs.trim();
            if key == "*" {
                wildcard = Some(prof);
            } else {
                let hex = key
                    .strip_prefix("0x")
                    .or_else(|| key.strip_prefix("0X"))
                    .unwrap_or(key);
                if let Ok(h) = u64::from_str_radix(hex, 16) {
                    map.insert(h, prof);
                }
            }
        }
    }
    EnvProfiles { map, wildcard }
}

fn env_profiles() -> &'static EnvProfiles {
    static ENV: std::sync::OnceLock<EnvProfiles> = std::sync::OnceLock::new();
    ENV.get_or_init(|| {
        let Some(val) = std::env::var("LARP_SHADER_PROFILES").ok() else {
            return EnvProfiles {
                map: std::collections::HashMap::new(),
                wildcard: None,
            };
        };
        let trimmed = val.trim();
        let text = if let Some(path) = trimmed.strip_prefix('@') {
            std::fs::read_to_string(path).unwrap_or_default()
        } else {
            trimmed.to_owned()
        };
        parse_profile_spec(&text)
    })
}

/// The resolved optimization profile for program hash `h`.
/// Returns `OptProfile::Auto` for `h == 0` (synthetic modules outside `enter_hash`).
pub(crate) fn opt_profile_of(h: u64) -> OptProfile {
    if h == 0 {
        return OptProfile::Auto;
    }
    let env = env_profiles();
    if let Some(&prof) = env.map.get(&h) {
        return prof;
    }
    if let Some(prof) = env.wildcard {
        return prof;
    }
    PROFILES
        .iter()
        .find(|e| e.0 == h)
        .map_or(OptProfile::Auto, |e| e.1)
}

/// The resolved optimization profile of the program currently being emitted on this thread.
pub(crate) fn current_opt_profile() -> OptProfile {
    opt_profile_of(current_hash())
}

/// Programs whose LDS reads stay inside the group's memory in the lanes outside EXEC
/// (`lower::with_idle_lds_reads`). Each of them runs on a host of 32-lane waves in a form that
/// leaves skips or early-outs out, so that every lane walks to the group barriers its LDS
/// accesses need; the lanes the console keeps out of a region then stand at its `ds_read`s
/// with whatever their address registers last held (the places of each program with its
/// entries).
// The same holds for every program that reads LDS under a guard; the rule is by hash only so
// that the other programs' translations stay as they are.
const IDLE_LDS_READS: &[u64] = include!("by_hash/idle_lds_reads.rs");

/// Whether the program in `c` is one of [`IDLE_LDS_READS`].
pub(super) fn idle_lds_reads(c: &Container) -> bool {
    idle_lds_reads_of(hash(c))
}

fn idle_lds_reads_of(h: u64) -> bool {
    IDLE_LDS_READS.contains(&h)
}

/// Programs that are one console wave per group and keep wave-uniform data in VGPRs: the
/// lowering asks [`super::alike`] what every lane of the console wave holds alike and which
/// blocks the wave reaches together, instead of the plainer `lower::lane_uniform` and
/// `lower::all_lane_blocks`. A first-lane read of a value alike in every lane is then the
/// lane's own value (no exchange), and a branch on such values is one the wave takes
/// together (the two host waves can meet behind it).
const ALIKE: &[u64] = include!("by_hash/alike.rs");

/// Programs whose LDS is read and written in one lane-branch region that only lanes of one
/// half of the console wave enter (`lower::lds_meetings` with the lane's number): one host wave
/// holds all of them, and the halves meet before and after the region.
const HALF_WAVE_LDS: &[u64] = include!("by_hash/half_wave_lds.rs");

/// Programs whose lane reads (`v_readlane_b32` at a lane of the other host wave, in a block
/// every lane runs) that stand together in one block share their two group barriers, one LDS
/// dword each (`Lower::lane_reads`).
const BATCHED_LANE_READS: &[u64] = include!("by_hash/batched_lane_reads.rs");

/// Programs that load a 4-dword buffer view from their table only to read its record count
/// (dword 2) as a number, and use the view for nothing else (`Lower::descriptor_data`): the
/// count is the host view's size over the stride of the program's used-resource entry, as for
/// a view an instruction uses.
const COUNTED_VIEWS: &[u64] = include!("by_hash/counted_views.rs");

/// Programs whose immediate sampler is one of two constants by the branch the wave took
/// (`Lower::chosen_samplers`): each constant gets a static sampler of its own, the sample is made
/// with each at the same place and coordinates, and each channel is taken from the sample of the
/// edge the wave came into the join by. The host has no sampler handle that control flow picks
/// (neither a phi nor a select of handles), so the program does not translate otherwise. What
/// the console code does, and the places of each program: with the entries.
const CHOSEN_SAMPLERS: &[u64] = include!("by_hash/chosen_samplers.rs");

/// Programs of several console waves per group, on a host of 32-lane waves, whose LDS needs no
/// barrier beyond the console's own when each host wave runs as a wave of its own (local waves,
/// `lower::with_local_waves`): between two of the console's `s_barrier`s, every LDS dword that
/// one lane writes and another lane reads is touched only by atomics, or by one lane alone. The
/// two host waves of a console wave then keep every order the program relies on without the
/// group barriers a console wave split in two otherwise gets before its LDS accesses
/// (`lower::lds_meetings`), and the wave-wide values are the allocation idiom's, whose
/// reservation may be an atomic add on a counter in LDS (`lower::wave_local`), shared by the
/// whole group as a buffer counter is by every group. These programs' local waves reserve no
/// exchange dwords. (The host waves' own count, `wave_base`, keeps its barrier in the prologue.)
///
/// The number is the LDS the program's own arrays take, in dwords (the console allocates in
/// 512-byte steps): the dword the host waves count themselves with (`wave_base`) goes after it,
/// inside the 32 KiB a host group may have. Every form of the program gets its LDS cut to that
/// number, so the program must not reach past it: say in the entry what bounds its addresses.
const OWN_BARRIERS: &[(u64, u32)] = include!("by_hash/own_barriers.rs");

/// Pixel programs whose unordered views are all rasterizer ordered on the console (its
/// primitive-ordered section, which waits for the earlier overlapping waves before it reads
/// and writes them): every UAV handle of the program is declared rasterizer ordered
/// (`Shader::heap_handle`). What in the console code shows which views the section orders:
/// with the entries.
const ORDERED_VIEWS: &[u64] = include!("by_hash/ordered_views.rs");

/// Compute programs whose LDS atomic adds (`ds_add_u32`, `ds_add_rtn_u32`) are emitted as a
/// compare-exchange loop on the dword (`lower::Lower::lds_exchanged_add`) instead of an
/// `atomicrmw add`: the same value stored, the same old value returned, for a host driver that
/// refuses the pipeline of the program with the atomic add. What the program adds and what
/// the driver refuses: with the entries.
const EXCHANGED_ADDS: &[u64] = include!("by_hash/exchanged_adds.rs");

/// Programs whose scalar buffer reads (`s_buffer_load_dword*`) of a table's SRV at an offset
/// the code computes must stop at the title's view (`Lower::smem`): each such entry is taken
/// as a slot alone (`HostShader::slot_views`), so the host binds a raw view with the title's
/// bounds and D3D12 gives zero past it, as the console's range check does. Elsewhere the
/// entry may be served from the whole-heap view (`BYTES_IN_HEAP`), which keeps the view's
/// start but not its end. What the program reads past its view: with the entries.
const BOUNDED_SCALAR_READS: &[u64] = include!("by_hash/bounded_scalar_reads.rs");

/// Programs whose point samples through an immediate sampler that rounds (truncation bit clear)
/// move their coordinates up by 1/512 of a texel, half the 1/256 grid read back on PC RDNA2 (the
/// console's own is not measured), so the host reads the texel that grid rounds to at an edge
/// (`lower`, `point_rounds`). Each entry's comment says which samples read at texel edges and
/// what reading the texel before them breaks.
const ROUNDED_POINT_SAMPLES: &[u64] = include!("by_hash/rounded_point_samples.rs");

/// `Rule::WaveWide` compute programs whose cross-lane operations inside the byte-offset range
/// `[from, to)` are wave-local early-outs or wave-uniform scalar spills rather than 64-lane
/// tile reductions: on a Wave32 host (`exchange.is_some()`), masks, mask-SCC tests, lane
/// reads/writes, and `v_readfirstlane_b32` inside `[from, to)` run per host wave with no
/// cross-wave LDS barriers and no outer branch widening, while everything outside `[from, to)`
/// (e.g. the tile reduction and first-lane atomic epilogue) keeps exact 64-lane `WaveWide`.
const LOCAL_WAVE_BODY: &[(u64, usize, usize)] = include!("by_hash/local_wave_body.rs");

/// The local shadows' atlas in the layer's layout, `value << 2 | class` for the title's `class << 6 | value`: seven of the nine
/// programs that write or read it (`lower`, `atlas`). The other two are in [`CODE`], where the layout is told; all nine have to
/// have the same.
const SHADOW_ATLAS_LAYOUT: &[u64] = &[
    0x002e_93a6_cc2a_a355,
    0x07c9_3bfb_77fe_cebb,
    0x0e64_f14f_ae06_0d04,
    0x96cc_b14e_f981_fd85,
    0xb1eb_5db3_61c1_0621,
    0xc078_2359_1d4c_66c0,
    0xdbdb_f362_9872_7135,
];

/// Programs whose products and sums stay as the console makes them: a legacy multiply gives 0 for 0 times anything, also times infinity, and
/// nothing is marked `fast` ([`super::shader_opt`] leaves out its three passes for them). They read light and depth that may be infinite, or 0
/// where nothing was hit, and a read is taken for finite everywhere else (`Module::may_be_non_finite`): 0 times infinity is then no number, and a
/// denoiser, the bounced light or bloom spreads it over the picture and keeps it for the next frame. The denoisers of ray-traced reflections,
/// light and shadows, the final gather, bloom and corona, two of the decals.
///
/// The list is `prior-base`'s (`SOUND_LEGACY_MULS`), which found them one by one.
const FINITE_PRODUCTS: &[u64] = include!("by_hash/finite_products.rs");

/// Two decal programs whose roots stay finite, and the second one's reciprocals too: a root of 0, of less or of infinity gives 0, and so does one
/// over them. Both make lengths and ratios from depth and normals that may be 0 or missing, and what is then no number goes into the tiles or the
/// surface and stays there. (On `prior-base`: `DECAL_FINITE_MATH`.)
const FINITE_DECALS: &[(u64, FiniteDecal)] = &[
    (0xb968_8048_2a17_f632, FiniteDecal::Roots),
    (0xc418_3d3c_bee2_8e8e, FiniteDecal::RootsAndReciprocals),
];

/// The program that writes the water's volume of light. A group of threads stands for 8 x 8 pixels, and each writes one column of the volume, the one
/// its place falls in. That comes out even at the console's sizes alone: at others some columns are written twice and some never. Here a group writes
/// all columns whose edges, rounded, lie in its part of the picture. (On `prior-base`: `SUBMERGED_VOLUME_COLUMNS`.)
const WATER_COLUMNS: u64 = 0x926c_46ba_b3b8_6bd6;

/// Which operations of a program of [`FINITE_DECALS`] give 0 where they have no finite answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FiniteDecal {
    /// `v_rsq_f32` and `v_sqrt_f32`.
    Roots,
    /// `v_rcp_f32` and `v_rcp_iflag_f32` as well.
    RootsAndReciprocals,
}

/// The lowering details switched on for one program. The default switches nothing on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Lowering {
    /// [`ALIKE`].
    pub alike: bool,
    /// [`HALF_WAVE_LDS`].
    pub halves: bool,
    /// [`BATCHED_LANE_READS`].
    pub batch: bool,
    /// [`COUNTED_VIEWS`].
    pub counted: bool,
    /// [`CHOSEN_SAMPLERS`].
    pub chosen_samplers: bool,
    /// [`OWN_BARRIERS`]: the dwords of LDS the program's own arrays take.
    pub own_barriers: Option<u32>,
    /// [`ORDERED_VIEWS`].
    pub ordered_views: bool,
    /// [`EXCHANGED_ADDS`].
    pub exchanged_adds: bool,
    /// [`BOUNDED_SCALAR_READS`].
    pub bounded_scalar_reads: bool,
    /// [`ROUNDED_POINT_SAMPLES`].
    pub rounded_points: bool,
    /// [`LOCAL_WAVE_BODY`]: byte-offset range `[from, to)` kept wave-local on Wave32 hosts.
    pub local_wave_body: Option<(usize, usize)>,
    /// Table view containing a scalar unsigned UAV: user-data index and table dword.
    pub uint_buffer: Option<(u8, u32)>,
    /// [`SHADOW_ATLAS_LAYOUT`].
    pub shadow_atlas: bool,
    /// [`FINITE_PRODUCTS`].
    pub finite_products: bool,
    /// [`FINITE_DECALS`].
    pub finite_decal: Option<FiniteDecal>,
    /// [`WATER_COLUMNS`].
    pub water_columns: bool,
}

/// The lowering details of the program in `c`.
pub(super) fn lowering(c: &Container) -> Lowering {
    lowering_of(hash(c))
}

pub(super) fn lowering_of(h: u64) -> Lowering {
    Lowering {
        alike: ALIKE.contains(&h),
        halves: HALF_WAVE_LDS.contains(&h),
        batch: BATCHED_LANE_READS.contains(&h),
        counted: COUNTED_VIEWS.contains(&h),
        chosen_samplers: CHOSEN_SAMPLERS.contains(&h),
        own_barriers: OWN_BARRIERS.iter().find(|e| e.0 == h).map(|e| e.1),
        ordered_views: ORDERED_VIEWS.contains(&h),
        exchanged_adds: EXCHANGED_ADDS.contains(&h),
        bounded_scalar_reads: BOUNDED_SCALAR_READS.contains(&h),
        rounded_points: ROUNDED_POINT_SAMPLES.contains(&h),
        local_wave_body: LOCAL_WAVE_BODY.iter().find(|e| e.0 == h).map(|e| (e.1, e.2)),
        uint_buffer: classifier_flags(h, classifier_uint()),
        shadow_atlas: SHADOW_ATLAS_LAYOUT.contains(&h),
        finite_products: FINITE_PRODUCTS.contains(&h),
        finite_decal: FINITE_DECALS.iter().find(|e| e.0 == h).map(|e| e.1),
        water_columns: h == WATER_COLUMNS,
    }
}

/// Whether the classifiers use R32_UINT for packed tile flags. Adapted from
/// VGLALALA/vodka-rdna 6b35050 and iceboerg00/larp-amd 526e909. This loses
/// tiled shadows on RTX 5060, so only AMD uses it by default.
pub fn classifier_uint() -> bool {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = ASKED.get_or_init(|| {
        super::lighting_override(std::env::var("LARP_CLASSIFIER_UINT").ok().as_deref())
    });
    asked.unwrap_or_else(super::host_is_amd)
}

fn classifier_flags(hash: u64, enabled: bool) -> Option<(u8, u32)> {
    (enabled && matches!(hash, 0x9991e29feaa26e3e | 0x67353810417f6c19 | 0x4e9b58cc637d9272))
        .then_some((4, 480))
}

#[test]
fn amd_lighting_only_types_the_three_classifier_flag_buffers() {
    for amd in [false, true] {
        for (value, enabled) in [
            (None, amd),
            (Some("invalid"), amd),
            (Some("0"), false),
            (Some(" off "), false),
            (Some("FALSE"), false),
            (Some("1"), true),
            (Some(" On "), true),
        ] {
            let uint = super::lighting_override(value).unwrap_or(amd);
            for hash in [0x9991e29feaa26e3e, 0x67353810417f6c19, 0x4e9b58cc637d9272] {
                assert_eq!(classifier_flags(hash, uint), enabled.then_some((4, 480)));
            }
            assert_eq!(classifier_flags(0x9991e29feaa26e3f, uint), None);
        }
    }
}

thread_local! {
    /// The lowering details of the program being emitted on this thread ([`enter_lowering`]).
    static LOWERING: std::cell::Cell<Lowering> =
        const { std::cell::Cell::new(Lowering {
            alike: false,
            halves: false,
            batch: false,
            counted: false,
            chosen_samplers: false,
            own_barriers: None,
            ordered_views: false,
            exchanged_adds: false,
            bounded_scalar_reads: false,
            rounded_points: false,
            local_wave_body: None,
            uint_buffer: None,
            shadow_atlas: false,
            finite_products: false,
            finite_decal: None,
            water_columns: false,
        }) };
}

/// Restores the details that held before [`enter_lowering`] when dropped.
pub(super) struct EnteredLowering(Lowering);

impl Drop for EnteredLowering {
    fn drop(&mut self) {
        LOWERING.set(self.0);
    }
}

/// Makes `l` the current details on this thread until the result is dropped: the lowering
/// reads them ([`current_lowering`]) for every form of the program it tries.
pub(super) fn enter_lowering(l: Lowering) -> EnteredLowering {
    EnteredLowering(LOWERING.replace(l))
}

/// The lowering details of the program being emitted on this thread; none outside
/// [`enter_lowering`].
pub(super) fn current_lowering() -> Lowering {
    LOWERING.get()
}

/// Programs whose stripped forms (`ir::without_early_outs`, `ir::without_skips`, alone or under
/// the wave-wide branches) keep each `s_cbranch_execz` they leave out as a mark, and keep a wave
/// that has no lane left there from what the console does not run behind it (`ir::gone_on`,
/// `lower::Lower::gone`): at an early-out it ends; behind a skip it loads and stores nothing and
/// leaves every loop at its next test. What in the console code asks for it: with the entries.
///
/// Keyed by hash so that no other program reaches the code: CS_ClusterLightsWorldSpace
/// (d3e5b737ea7cc150), whose APPROXIMATE local-waves form also leaves early-outs out, chose
/// another form with it and stays as it was.
pub(super) const STRIPPED_GONE: &[u64] = include!("by_hash/stripped_gone.rs");

/// Programs of [`STRIPPED_GONE`] whose stripped forms also leave out the cautious half of the
/// stall guard (`ir::loops_open`): the tiled shadow programs, which keep skips to it and fall
/// to the approximate local-waves form with them (5 each in the first three). Their marks already end every loop
/// of a region for a wave with no lane left. Keyed by hash so that the water program the guard
/// was written for (CS_TransmissionVolumetrics_Tiled, dark 8 x 8 slabs without it) keeps it.
pub(super) const LOOPS_OPEN: &[u64] = &[
    0xd7db57731ada919b, // CS_ShadowRenderTiledCascadesAlphaPPPC
    0xb4b0427232707598, // CS_ShadowRenderTiledMiscHairPPPC
    0xabd7a22106898c66, // CS_ShadowRenderTiledMiscHairAlphaPPPC
    0xf133e35efed2a48a, // CS_ShadowRenderTiledCascadesAlphaCBPPPC
    0x20b78ee12ecdb57d, // CS_ShadowRenderTiledCascadesCBPPPC
    0xce79e9eba7ae0348, // CS_ShadowRenderTiledCascadesPPPC
    0xfa0bd10a35bfef3c, // CS_ShadowRenderTiledMiscAlphaPPPC
    0x922e1d0ee1e19a85, // CS_ShadowRenderTiledCascadesAlphaCB
    0xbe6ce5d849d51127, // CS_ShadowRenderTiledCascadesCB
];

/// Whether the program in `c` is one of [`LOOPS_OPEN`].
pub(super) fn loops_open(c: &Container) -> bool {
    LOOPS_OPEN.contains(&hash(c))
}

/// Whether the program in `c` is one of [`STRIPPED_GONE`].
pub(super) fn stripped_gone(c: &Container) -> bool {
    stripped_gone_of(hash(c))
}

fn stripped_gone_of(h: u64) -> bool {
    STRIPPED_GONE.contains(&h)
}

/// The hash `c` is known by, as a number (its 16 hex digits).
pub(super) fn hash(c: &Container) -> u64 {
    let h = blake3::hash(c.raw);
    u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"))
}

/// The rule for the program in `c`, if it has one.
pub(super) fn rule(c: &Container) -> Option<Rule> {
    rule_of(hash(c))
}

fn rule_of(h: u64) -> Option<Rule> {
    if matches!(h, 0x922e1d0ee1e19a85 | 0xbe6ce5d849d51127 | 0x2620_6188_6907_2a85)
        && !crate::paired_shadows()
    {
        return (h == 0x2620_6188_6907_2a85).then_some(Rule::WaveWide);
    }
    WHOLE.iter().find(|e| e.0 == h).map(|e| e.1)
}

// CS_TemporalResolve2_Water. Adapted from TibixDev, iceboerg00/larp-amd #720
// (d13781ef). The two five-tap fallback searches omit the depth-guided
// taps' ray-ID check. These are byte offsets in this exact program.
const WATER_RESOLVE: u64 = 0x9a33_a94e_2820_9a2f;
const WATER_FALLBACK_LOADS: &[usize] = &[
    0x12244, 0x12294, 0x122d0, 0x12314, 0x1236c,
    0x1246c, 0x124bc, 0x124f8, 0x1253c, 0x12594,
];
// (root table slot, dword in the table), as returned by Lower::table_place.
const WATER_RADIANCE: (u8, u32) = (1, 13 * 8);
const WATER_RAY_ID: (u8, u32) = (1, 6 * 8);
// The center and all 85 guided neighbors mask bit 29 before accepting
// radiance (first v_and_b32 at 0x5f8). The no-ray sentinel also sets it.
pub(super) const WATER_REJECT_BIT: u32 = 1 << 29;

pub(super) fn water_ray_load(hash: u64, place: Option<(u8, u32)>) -> bool {
    hash == WATER_RESOLVE && place == Some(WATER_RAY_ID)
}

pub(super) fn water_fallback_load(hash: u64, offset: usize) -> bool {
    hash == WATER_RESOLVE && WATER_FALLBACK_LOADS.contains(&offset)
}

/// Reuse the ray ID only if the same table already supplies its texture SRV.
pub(super) fn water_ray_view(
    radiance: Option<(u8, u32)>,
    user_data: u8,
    used: &[crate::UsedResource],
) -> Option<(u8, u32)> {
    (radiance == Some(WATER_RADIANCE)
        && used.iter().any(|u| {
            u.root == crate::RootType::Table
                && u.kind == crate::ResourceType::Srv
                && u.user_data == user_data
                && (u.slot, u.table_offset_dwords) == WATER_RAY_ID
                && u.dwords == 8
        }))
    .then_some(WATER_RAY_ID)
}

const RT_PROCEDURAL_TAG: u64 = 44;
const RT_COMMITTED_GUARD_TAG: u64 = 46;

// Adapted from SavageCore/EngineHook `enginehook-shader-tuning` (`one-level`, GPL-3.0-or-later).
// The two fog-composite compute shaders sample three single-mip 2D fog textures
// (scene depth at fog res, rebuilt fog color and cover) 14 times each (42 total) with
// implicit LOD (`image_sample`), forcing compute quad-derivative emulation (`sampleGrad` +
// 3x `quadReadLaneAt` + 2x `fsub`) and 2 prologue wave barriers for zero visual effect
// because all three textures have only mip level 0.
const ONE_LEVEL_FOG_SHADERS: &[u64] = &[
    0x5772_4872_8544_d74b,
    0xe9f0_44cc_2135_ac16,
];
// (root table slot, dword in the table) for the three 1-mip fog views (`t2`/`t3`/`t4, space2`).
const ONE_LEVEL_FOG_VIEWS: &[(u8, u32)] = &[
    (1, 2 * 8),
    (1, 3 * 8),
    (1, 4 * 8),
];

pub(super) fn one_level_fog_shader(hash: u64) -> bool {
    ONE_LEVEL_FOG_SHADERS.contains(&hash)
}

pub(super) fn one_level_fog_sample(hash: u64, place: Option<(u8, u32)>) -> bool {
    one_level_fog_shader(hash) && place.is_some_and(|p| ONE_LEVEL_FOG_VIEWS.contains(&p))
}

fn feed_one_level_fog(f: &mut Feed, hash: u64) -> bool {
    if !one_level_fog_shader(hash) {
        return false;
    }
    f.u64(15);
    for &(slot, dword) in ONE_LEVEL_FOG_VIEWS {
        f.u8(slot);
        f.u32(dword);
    }
    true
}

// Adapted from SavageCore/EngineHook `enginehook-shader-tuning` (`one-texel`, GPL-3.0-or-later).
// FinalGather_0_1_1_0 (2dc364df5d3278b8) and FinalGather_1_1_1_0 (940c2635dc1312f4) read the
// pixel's own depth at `first` (dominator) and then re-read the same depth SRV at the scaled
// full-res coordinate at `second`. When running at full resolution the two coordinates match,
// so each lane compares `(x, y) == (x0, y0)` and skips the redundant `textureLoad`.
const ONE_TEXEL_DEPTH_LOADS: &[(u64, usize, usize)] = &[
    (0x2dc3_64df_5d32_78b8, 0x00110, 0x002d4),
    (0x940c_2635_dc13_12f4, 0x00148, 0x002f4),
];

pub(super) fn one_texel_depth_first(hash: u64, offset: usize) -> bool {
    ONE_TEXEL_DEPTH_LOADS.iter().any(|&(h, first, _)| h == hash && first == offset)
}

pub(super) fn one_texel_depth_second(hash: u64, offset: usize) -> bool {
    ONE_TEXEL_DEPTH_LOADS.iter().any(|&(h, _, second)| h == hash && second == offset)
}

fn feed_one_texel_depth(f: &mut Feed, hash: u64) -> bool {
    let Some(&(_, first, second)) = ONE_TEXEL_DEPTH_LOADS.iter().find(|&&(h, _, _)| h == hash) else {
        return false;
    };
    f.u64(16);
    f.usize(first);
    f.usize(second);
    true
}

// Adapted from SavageCore/EngineHook `enginehook-shader-tuning/src/corrections/`
// (`lamp-filter`, `tiles-outside`, GPL-3.0-or-later).
// Note: `tile-edges` (`559d9f0184e15fe3`, RT-HOST RayQuery) is intentionally excluded because
// NVIDIA `nvgpucomp64.dll` (`617.42`) hits `0xC0000005` during `CreateComputePipelineState` on
// any modified DXIL of that shader.
//
// 1) `lamp-filter` (`b1eb5db361c10621`, `c07823591d4c66c0`): widest local-lamp shadow blur sums
//    9 lanes (own + 8 neighbours at ±2) without dividing by 9 before `sqrt` & 6-bit packing,
//    overflowing into the top 2 history bits. Multiply the final 9-tap sum by `1.0 / 9.0`.
const LAMP_FILTER_NINTH: &[(u64, usize)] = &[
    (0xb1eb_5db3_61c1_0621, 0x02418),
    (0xc078_2359_1d4c_66c0, 0x023e0),
];

pub(super) fn lamp_filter_ninth(hash: u64, offset: usize) -> bool {
    LAMP_FILTER_NINTH.iter().any(|&(h, at)| h == hash && at == offset)
}

fn feed_lamp_filter_ninth(f: &mut Feed, hash: u64) -> bool {
    let Some(&(_, at)) = LAMP_FILTER_NINTH.iter().find(|&&(h, _)| h == hash) else {
        return false;
    };
    f.u64(17);
    f.usize(at);
    true
}

// 2) `tiles-outside`: sun-shadow tile classification masks EXEC on `tile_in_bounds` before
//    `s_barrier` and thread-0 LDS clear/reduction. If thread 0 falls outside the screen width,
//    LDS is never cleared or summed for up to 1,023 valid tiles. NOPing the early mask/branch
//    keeps thread 0 active; out-of-bounds lanes already hold tile word `0` (`bit 0 == 0`) and
//    contribute zero to all class counts and lists.
const TILES_OUTSIDE: &[Code] = &[
    // eae3498e6553afa8: 00134 v_cmpx_eq_u32 exec, -1, v3; 00138 s_cbranch_execz label_1240
    Code { len: 4864, fnv: 0x42c4_d6d2_d42c_eca5, from: 0x00134, to: 0x0013c, words: &[], every_host: true },
    // 67353810417f6c19: 00134 v_cmpx_eq_u32 exec, -1, v3; 00138 s_cbranch_execz label_1230
    Code { len: 4800, fnv: 0xf674_d57a_15df_1e2c, from: 0x00134, to: 0x0013c, words: &[], every_host: true },
    // b8f3f7979d6bbc50: 00130 v_cmpx_eq_u32 exec, -1, v5; 00134 s_cbranch_execz label_1110
    Code { len: 4544, fnv: 0xd906_e19b_df67_973c, from: 0x00130, to: 0x00138, words: &[], every_host: true },
    // 4e9b58cc637d9272: 00130 v_cmpx_eq_u32 exec, -1, v5; 00134 s_cbranch_execz label_1100
    Code { len: 4544, fnv: 0x4fdb_e2f0_c8d3_ea21, from: 0x00130, to: 0x00138, words: &[], every_host: true },
];

// Stage 5B visual corrections adapted from SavageCore/EngineHook
// `enginehook-shader-tuning/src/corrections/` (`skin-tiles`, `untraced-rays`, GPL-3.0-or-later).
//
// 3) `skin-tiles` (2 PS + 3 CS): skin subsurface scattering maps UV to the 16x16 shadow-tile
//    grid by multiplying by `float(ceil(dim / 16))` from CB offsets 20/24 instead of `dim / 16.0`.
//    At 1080p (`1080 / 16 = 67.5`, `ceil = 68`), the bottom half of the screen shifts downward into
//    neighbouring shadow tiles. Capture `(view_size.x, view_size.y)` from the entry-block
//    `s_buffer_load_dwordx4` at offset `0x44` and replace the two `v_cvt_f32_u32` tile-count
//    conversions with `view_size.{x,y} * (1.0 / 16.0)`.
//    Tuple: (hash, view_size_load_offset, cvt_x_offset, cvt_y_offset).
const SKIN_TILES: &[(u64, usize, usize, usize)] = &[
    (0x3fda_1840_1a28_1695, 0x000dc, 0x0166c, 0x01604), // PS (+ Quad)
    (0xe070_816c_3b88_9df0, 0x000dc, 0x0166c, 0x01604), // PS (+ Quad)
    (0xeb05_09de_8210_a2ee, 0x00054, 0x014d8, 0x014fc), // CS
    (0x7146_7c35_bb72_1a24, 0x00058, 0x014c0, 0x014e4), // CS
    (0x0606_143b_82b9_8517, 0x00058, 0x014c0, 0x014e4), // CS
];

pub(super) fn skin_tiles_view_load(hash: u64, offset: usize) -> bool {
    SKIN_TILES.iter().any(|&(h, load_off, _, _)| h == hash && load_off == offset)
}

/// Returns `Some(0)` for X tile count, `Some(1)` for Y tile count.
pub(super) fn skin_tiles_cvt(hash: u64, offset: usize) -> Option<u8> {
    SKIN_TILES.iter().find_map(|&(h, _, cx, cy)| {
        if h != hash {
            None
        } else if offset == cx {
            Some(0)
        } else if offset == cy {
            Some(1)
        } else {
            None
        }
    })
}

fn feed_skin_tiles(f: &mut Feed, hash: u64) -> bool {
    let Some(&(_, load_off, cx, cy)) = SKIN_TILES.iter().find(|&&(h, _, _, _)| h == hash) else {
        return false;
    };
    f.u64(18);
    f.usize(load_off);
    f.usize(cx);
    f.usize(cy);
    true
}

// 4) `untraced-rays` (11 CS): reflection upscales, temporal resolves, and water blur check
//    `ray != 0xFFFFFFFF` before reading the ray color texel but omit bit 29 (`NOT_TRACED`,
//    `0x2000_0000`), causing untraced pixels to read stale radiance from earlier frames (white/cyan
//    streaks on moving objects, glass, and water). Require `(ray & 0x2000_0000) == 0` at each
//    shader's unguarded `v_cmpx_ne_u32 exec, -1, vRay`.
const UNTRACED_RAYS: &[(u64, usize)] = &[
    (0x5bd8_c98d_531f_1ffb, 0x01170),
    (0xc2e7_9432_ea3a_a5fe, 0x034cc),
    (0xb1ef_93ea_4cf2_4e66, 0x01328),
    (0xc6e2_5bcb_f786_246b, 0x0369c),
    (0xefa0_8e9c_39dd_660b, 0x01394),
    (0x70b2_05a9_bd63_b9f0, 0x01254),
    (0xcdaa_46da_629c_a631, 0x00268),
    (0x1069_ceb5_74bc_92ca, 0x003d4),
    (0x3499_2f2b_65a7_89a5, 0x00350),
    (0x441c_0b39_40dd_fa2d, 0x003cc),
    (0xa1e3_9804_6e06_4c21, 0x00398),
];

pub(super) fn untraced_ray_check(hash: u64, offset: usize) -> bool {
    UNTRACED_RAYS.iter().any(|&(h, at)| h == hash && at == offset)
}

fn feed_untraced_rays(f: &mut Feed, hash: u64) -> bool {
    let Some(&(_, at)) = UNTRACED_RAYS.iter().find(|&&(h, _)| h == hash) else {
        return false;
    };
    f.u64(24);
    f.usize(at);
    true
}

// Stage 5C visual correction adapted from SavageCore/EngineHook
// `enginehook-shader-tuning/src/corrections/lamp_tiles.rs` (GPL-3.0-or-later).
//
// 5) `lamp-tiles` (5 RT local-lamp shadow CS): when a low-variance tile skips atlas allocation and
//    stores a single scalar light value for all 64 pixels, the title writes only the writing lane's
//    pixel light (turning mostly-lit tiles dark/flickering). Replace that fallback arm in the
//    `+256` tile select with `round(saturate(mean) * (half ? 15.0 : 255.0))`, reusing the tile mean
//    already computed by the variance test and the entry-block half-bit check.
//    Tuple: (hash, half_cmp_offset, mean_mul_offset, light_select_offset).
const LAMP_TILES: &[(u64, usize, usize, usize)] = &[
    (0x96cc_b14e_f981_fd85, 0x0005c, 0x0cb9c, 0x0cdd4),
    (0x0e64_f14f_ae06_0d04, 0x0005c, 0x0ac0c, 0x0ae44),
    (0x002e_93a6_cc2a_a355, 0x00064, 0x09cbc, 0x09f40),
    (0x07c9_3bfb_77fe_cebb, 0x00064, 0x08a38, 0x08cc0),
    (0xdbdb_f362_9872_7135, 0x00064, 0x11524, 0x117a4),
];

pub(super) fn lamp_tiles_half(hash: u64, offset: usize) -> bool {
    LAMP_TILES.iter().any(|&(h, half, _, _)| h == hash && half == offset)
}

pub(super) fn lamp_tiles_mean(hash: u64, offset: usize) -> bool {
    LAMP_TILES.iter().any(|&(h, _, mean, _)| h == hash && mean == offset)
}

pub(super) fn lamp_tiles_select(hash: u64, offset: usize) -> bool {
    LAMP_TILES.iter().any(|&(h, _, _, sel)| h == hash && sel == offset)
}

fn feed_lamp_tiles(f: &mut Feed, hash: u64) -> bool {
    let Some(&(_, half, mean, sel)) = LAMP_TILES.iter().find(|&&(h, _, _, _)| h == hash) else {
        return false;
    };
    f.u64(25);
    f.usize(half);
    f.usize(mean);
    f.usize(sel);
    true
}

fn feed_water_fallback(f: &mut Feed, hash: u64) -> bool {
    if hash != WATER_RESOLVE {
        return false;
    }
    f.u64(11);
    f.u32(WATER_REJECT_BIT);
    for (slot, dword) in [WATER_RADIANCE, WATER_RAY_ID] {
        f.u8(slot);
        f.u32(dword);
    }
    f.list(WATER_FALLBACK_LOADS, |f, &offset| f.usize(offset));
    true
}

/// [`rules_for`] of a program no table names.
pub const NO_RULES: [u8; 32] = [0; 32];

/// The rules by hash that apply to the program in `container`, as one digest of their values
/// (not of their source text, so that a comment or the order of a table's entries changes
/// nothing): what each lookup above gives for it, the same lookups [`super::translate`]
/// consults, and the [`super::sites`] entry ([`super::sites::feed`]), each in a canonical
/// encoding behind a tag of its own; [`NO_RULES`] when none applies. The shader cache keys
/// each translation on it (`larp-gpu` `shader_cache`), and the tables' data files
/// (`by_hash/`, `sites/`) are not among the translator's sources ([`crate::sources`]): an
/// entry edited, added or removed changes the key of the programs it applies to and of no
/// other. What an entry's fields mean is this file's and the lowering's code, which are.
pub fn rules_for(container: &[u8]) -> [u8; 32] {
    let Ok(c) = Container::parse(container) else {
        return NO_RULES;
    };
    let h = hash(&c);
    let mut f = Feed(blake3::Hasher::new());
    // Hash the stored code once for both the replacements and their LDS allocation.
    let program = super::translated_program(&c);
    let mut any = program
        .as_ref()
        .is_ok_and(|p| feed_code(&mut f, p.code.len(), code_key(&p.code)));
    // Cache tag when `LARP_PROMOTED_ROW_ZERO=0` disables VODKA #3894 promoted-CBV row hiding.
    if !super::lower::promoted_row_zero() && program.is_ok_and(|p| super::lower::user_zero_wanted(p.stage)) {
        f.u64(0x6e61_6d65_645f_726f);
        any = true;
    }
    // [`TABLE`], by the code's key
    let r = rules(&c);
    if r != Rules::default() {
        let Rules { swizzle_exec, unread } = r;
        f.u64(2);
        f.bool(swizzle_exec);
        f.list(unread, |f, u| {
            let Unread { join, from, regs } = u;
            f.usize(*join);
            f.usize(*from);
            f.list(regs, |f, &r| f.reg(r));
        });
        any = true;
    }
    // [`WHOLE`]
    if let Some(rule) = rule_of(h) {
        f.u64(3);
        f.u64(match rule {
            Rule::WaveWide => 0,
            Rule::LanePairs => 1,
            Rule::ConsoleBranches => 2,
            Rule::WaveWideMade => 3,
            Rule::LocalWaves => 4,
        });
        any = true;
    }
    // the lowering lists
    let l = lowering_of(h);
    if l != Lowering::default() {
        let Lowering {
            alike, halves, batch, counted, chosen_samplers, own_barriers, ordered_views, exchanged_adds,
            bounded_scalar_reads, rounded_points, local_wave_body, uint_buffer, shadow_atlas, finite_products, finite_decal,
            water_columns,
        } = l;
        f.u64(4);
        for on in [alike, halves, batch, counted, chosen_samplers] {
            f.bool(on);
        }
        match own_barriers {
            None => f.u64(0),
            Some(dwords) => {
                f.u64(1);
                f.u32(dwords);
            }
        }
        f.bool(ordered_views);
        f.bool(exchanged_adds);
        if let Some((user_data, dword)) = uint_buffer {
            f.u64(8);
            f.u64(u64::from(user_data));
            f.u32(dword);
        }
        // Only when on, so that the digest of every program the list does not name stays
        // as it was.
        if bounded_scalar_reads {
            f.u64(9);
        }
        // (only when on, as above; its own marker)
        if rounded_points {
            f.u64(13);
        }
        if let Some((from, to)) = local_wave_body {
            f.u64(11);
            f.usize(from);
            f.usize(to);
        }
        if shadow_atlas {
            f.u64(19);
        }
        if finite_products {
            f.u64(20);
        }
        if let Some(which) = finite_decal {
            f.u64(21);
            f.bool(which == FiniteDecal::RootsAndReciprocals);
        }
        if water_columns {
            f.u64(22);
        }
        any = true;
    }
    if idle_lds_reads_of(h) {
        f.u64(5);
        any = true;
    }
    if stripped_gone_of(h) {
        f.u64(6);
        any = true;
    }
    any |= feed_water_fallback(&mut f, h);
    any |= feed_one_level_fog(&mut f, h);
    any |= feed_one_texel_depth(&mut f, h);
    any |= feed_lamp_filter_ninth(&mut f, h);
    any |= feed_skin_tiles(&mut f, h);
    any |= feed_untraced_rays(&mut f, h);
    any |= feed_lamp_tiles(&mut f, h);
    // (tag 7)
    let sited = super::sites::feed(h, &mut f);
    if sited {
        f.u64(RT_PROCEDURAL_TAG);
        f.bool(super::sites::skip_procedural());
        if super::sites::committed_guard() {
            f.u64(RT_COMMITTED_GUARD_TAG);
        }
        if super::sites::nvapi_op98() && super::sites::has_vertex_consumers(h) {
            f.u64(0x4e56_4f50_3938);
        }
    }
    any |= sited;
    // (tag 12) per-shader optimization profile (`PROFILES` / `LARP_SHADER_PROFILES`)
    let prof = opt_profile_of(h);
    if prof != OptProfile::Auto {
        f.u64(12);
        f.u64(prof.tag());
        any = true;
    }
    // (tag 14) [`ROUNDS`]
    if let Some(rounds) = rounds(h) {
        f.u64(14);
        f.u32(rounds);
        any = true;
    }
    if any { *f.0.finalize().as_bytes() } else { NO_RULES }
}

/// Compute programs whose loops are left after fewer rounds than the general limit (4,096, `lower::LOOP_LIMIT`), and after how many. From
/// DropItLikeItsHot 1.5-playtest-rc5 (GPL-3.0-or-later; RicerBoy and contributors), by way of `prior-base` (`LARP_FIRE_FIX`, `LARP_EMIT_FIX`).
///
/// Fire on a burning car, thing or person: for every pixel of a tile the programs walk a list of fire volumes. The walk ends at record 0xFFFF, or
/// once the pixel is as bright as it gets, and nothing else bounds it. A list without an end (its nodes are not written yet, or are zeros: node 0
/// names itself) is walked by every pixel up to the limit, each round giving what the first gave. That were tens of ms on the card, in every frame,
/// for as long as something burned.
///
/// Particles that begin on a model's surface: the programs take work from counters in group memory until all of the wave say that none is left. 1 to
/// 7 % of the walks ran to the limit, with a dozen barriers a round.
///
/// shortcut: this bounds what the walks cost. Why they do not end is not known.
const ROUNDS: &[(u64, u32)] = &[
    (0x2e92491c2ae5472b, 64),
    (0xf8b9b39e20d59780, 64),
    (0xda903250b26c2b55, 64),
    (0xe9067a02d77c7de4, 64),
    (0xff8fe948b132510f, 64),
    (0xe5ac0f572b96838e, 64),
    (0xe99d19aac5b0bcb4, 64), // two walks
    (0x18d957e62926ed3e, 256),
    (0x407eca669212d400, 256),
    (0x57f1b81de55c2842, 256),
    (0x5e3dd99e0f067aee, 256),
    (0x9fe711566bec0d0a, 256),
    (0xae0deeafe219c15c, 256),
];

/// After how many rounds the loops of the compute program with this hash are left ([`ROUNDS`]); none: after as many as any program's.
pub(super) fn rounds(hash: u64) -> Option<u32> {
    ROUNDS.iter().find(|r| r.0 == hash).map(|r| r.1)
}

fn feed_code(f: &mut Feed, len: usize, fnv: u64) -> bool {
    let mut any = feed_replacements(f, code_rules_for(len, fnv));
    // [`LDS_BYTES`], by the same code
    if let Some(bytes) = lds_rule(len, fnv) {
        f.u64(10);
        f.u32(bytes);
        any = true;
    }
    any
}

fn feed_replacements(f: &mut Feed, rules: impl Iterator<Item = &'static Code>) -> bool {
    let mut any = false;
    for rule in rules {
        let Code { len, fnv, from, to, words, every_host } = rule;
        f.u64(1);
        f.usize(*len);
        f.u64(*fnv);
        f.usize(*from);
        f.usize(*to);
        f.list(words, |f, &w| f.u32(w));
        f.bool(*every_host);
        any = true;
    }
    any
}

/// The encoding [`rules_for`] digests: every number as 8 bytes little-endian, a list with its
/// length first, a choice by a number of its own.
pub(super) struct Feed(blake3::Hasher);

impl Feed {
    pub(super) fn u64(&mut self, v: u64) {
        self.0.update(&v.to_le_bytes());
    }

    pub(super) fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    pub(super) fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }

    pub(super) fn u8(&mut self, v: u8) {
        self.u64(u64::from(v));
    }

    pub(super) fn bool(&mut self, v: bool) {
        self.u64(u64::from(v));
    }

    pub(super) fn reg(&mut self, r: Reg) {
        match r {
            Reg::S(n) => {
                self.u64(0);
                self.u8(n);
            }
            Reg::Scc => self.u64(1),
            Reg::V(n) => {
                self.u64(2);
                self.u8(n);
            }
        }
    }

    pub(super) fn list<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        self.usize(items.len());
        for item in items {
            each(self, item);
        }
    }
}

#[cfg(test)]
mod floor_grain_tests;

#[cfg(test)]
mod reflection_tests;

#[cfg(test)]
mod sun_tile_tests;

#[cfg(test)]
mod water_fallback_tests {
    use super::*;
    use crate::{ResourceType, RootType, UsedResource};

    #[test]
    fn only_two_five_tap_searches_are_guarded_and_keyed() {
        let mut expected = Feed(blake3::Hasher::new());
        expected.u64(11);
        expected.u32(0x2000_0000);
        for dword in [104, 48] {
            expected.u8(1);
            expected.u32(dword);
        }
        expected.usize(10);
        for base in [0x12244, 0x1246c] {
            for delta in [0, 0x50, 0x8c, 0xd0, 0x128] {
                let offset = base + delta;
                assert!(water_fallback_load(0x9a33_a94e_2820_9a2f, offset));
                assert!(!water_fallback_load(WATER_RESOLVE ^ 1, offset));
                expected.usize(offset);
            }
        }
        assert!(!water_fallback_load(WATER_RESOLVE, 0x112bc)); // depth-guided tap
        assert!(!water_fallback_load(WATER_RESOLVE, 0x127b8)); // history input
        let mut actual = Feed(blake3::Hasher::new());
        assert!(!feed_water_fallback(&mut actual, WATER_RESOLVE ^ 1));
        assert!(feed_water_fallback(&mut actual, WATER_RESOLVE));
        assert_eq!(actual.0.finalize(), expected.0.finalize());
    }

    #[test]
    fn ray_id_requires_the_matching_table_and_texture_view() {
        let id = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 48,
            lower_bound: 6,
            stride: 0,
            dwords: 8,
            user_data: 4,
            slot: 1,
        };
        let color = Some((1, 104));
        assert!(water_ray_load(WATER_RESOLVE, Some((1, 48))));
        assert!(!water_ray_load(WATER_RESOLVE ^ 1, Some((1, 48))));
        for wrong in [None, Some((2, 48)), Some((1, 40)), color] {
            assert!(!water_ray_load(WATER_RESOLVE, wrong));
        }
        assert_eq!(water_ray_view(color, 4, &[id]), Some((1, 48)));
        for wrong in [None, Some((2, 104)), Some((1, 96))] {
            assert_eq!(water_ray_view(wrong, 4, &[id]), None);
        }
        assert_eq!(water_ray_view(color, 4, &[]), None);
        for wrong in [
            UsedResource { slot: 2, ..id },
            UsedResource { user_data: 5, ..id },
            UsedResource { table_offset_dwords: 56, ..id },
            UsedResource { root: RootType::Descriptor, ..id },
            UsedResource { kind: ResourceType::Uav, ..id },
            UsedResource { dwords: 4, ..id },
        ] {
            assert_eq!(water_ray_view(color, 4, &[wrong]), None);
        }
    }
}

#[cfg(test)]
mod loops_open_tests {
    use super::*;

    /// The nine tiled shadow programs that leave the cautious stall guard out.
    const SHADOWS: [u64; 9] = [
        0xd7db57731ada919b,
        0xb4b0427232707598,
        0xabd7a22106898c66,
        0xf133e35efed2a48a,
        0x20b78ee12ecdb57d,
        0xce79e9eba7ae0348,
        0xfa0bd10a35bfef3c,
        0x922e1d0ee1e19a85,
        0xbe6ce5d849d51127,
    ];

    /// CS_TV_Tiled, the water program the cautious guard was written for.
    const WATER: u64 = 0x5dc3b25986622949;

    #[test]
    fn the_table_holds_the_nine_shadow_programs_and_nothing_else() {
        let mut table = LOOPS_OPEN.to_vec();
        table.sort_unstable();
        let mut shadows = SHADOWS.to_vec();
        shadows.sort_unstable();
        assert_eq!(table, shadows);
    }

    #[test]
    fn every_shadow_program_is_also_stripped_gone() {
        // The table only narrows STRIPPED_GONE: a program outside it never reaches the guard.
        for h in SHADOWS {
            assert!(stripped_gone_of(h), "{h:#018x}");
        }
    }

    #[test]
    fn the_water_program_keeps_the_cautious_guard() {
        // It is stripped like the shadows, so only this table keeps the guard on for it.
        assert!(stripped_gone_of(WATER));
        assert!(!LOOPS_OPEN.contains(&WATER));
    }

    #[test]
    fn tables_name_each_program_once() {
        let tables: [(&str, Vec<u64>); 20] = [
            ("TABLE", TABLE.iter().map(|e| e.0).collect()),
            ("WHOLE", WHOLE.iter().map(|e| e.0).collect()),
            ("PROFILES", PROFILES.iter().map(|e| e.0).collect()),
            ("OWN_BARRIERS", OWN_BARRIERS.iter().map(|e| e.0).collect()),
            ("IDLE_LDS_READS", IDLE_LDS_READS.to_vec()),
            ("ALIKE", ALIKE.to_vec()),
            ("HALF_WAVE_LDS", HALF_WAVE_LDS.to_vec()),
            ("BATCHED_LANE_READS", BATCHED_LANE_READS.to_vec()),
            ("COUNTED_VIEWS", COUNTED_VIEWS.to_vec()),
            ("CHOSEN_SAMPLERS", CHOSEN_SAMPLERS.to_vec()),
            ("ORDERED_VIEWS", ORDERED_VIEWS.to_vec()),
            ("EXCHANGED_ADDS", EXCHANGED_ADDS.to_vec()),
            ("BOUNDED_SCALAR_READS", BOUNDED_SCALAR_READS.to_vec()),
            ("ROUNDED_POINT_SAMPLES", ROUNDED_POINT_SAMPLES.to_vec()),
            ("LOCAL_WAVE_BODY", LOCAL_WAVE_BODY.iter().map(|e| e.0).collect()),
            ("STRIPPED_GONE", STRIPPED_GONE.to_vec()),
            ("LOOPS_OPEN", LOOPS_OPEN.to_vec()),
            ("SHADOW_ATLAS_LAYOUT", SHADOW_ATLAS_LAYOUT.to_vec()),
            ("FINITE_PRODUCTS", FINITE_PRODUCTS.to_vec()),
            ("ROUNDS", ROUNDS.iter().map(|e| e.0).collect()),
        ];
        for (name, table) in tables {
            let mut seen = std::collections::HashSet::new();
            let twice: Vec<String> = table
                .iter()
                .filter(|&&h| !seen.insert(h))
                .map(|h| format!("{h:016x}"))
                .collect();
            assert!(twice.is_empty(), "{name} names {twice:?} more than once");
        }
    }

    /// The seven programs of the local shadows' atlas that the tests of `tests/shadow_atlas.rs` name, and no other, get its layout.
    #[test]
    fn the_shadow_atlas_has_one_layout() {
        assert_eq!(SHADOW_ATLAS_LAYOUT.len(), 7);
        for &h in SHADOW_ATLAS_LAYOUT {
            assert!(lowering_of(h).shadow_atlas, "{h:016x}");
        }
        // These two have it from their entries in `CODE`.
        for h in [0xeb9a_057a_81d1_8c42, 0xe6ac_855a_4cdd_b16d] {
            assert!(!lowering_of(h).shadow_atlas, "{h:016x}");
        }
    }

    /// The decoration blur's two programs, and no other, read their table's SRV with bounds.
    #[test]
    fn bounded_scalar_reads_name_the_decoration_blur_only() {
        for h in [0xfd67_a8f1_ed9d_bd52, 0x99c7_7b68_6a2d_332c] {
            let on = Lowering { bounded_scalar_reads: true, ..Lowering::default() };
            assert_eq!(lowering_of(h), on, "{h:016x}");
        }
        assert!(!lowering_of(0xfd67_a8f1_ed9d_bd53).bounded_scalar_reads);
        assert_eq!(BOUNDED_SCALAR_READS.len(), 2);
    }

    /// Each program [`ROUNDED_POINT_SAMPLES`] names gets the move in its lowering details, and no
    /// other does.
    #[test]
    fn rounded_point_samples_reach_the_lowering() {
        assert!(!ROUNDED_POINT_SAMPLES.is_empty());
        for &h in ROUNDED_POINT_SAMPLES {
            assert!(lowering_of(h).rounded_points, "{h:016x}");
        }
        assert!(!lowering_of(0).rounded_points);
    }

    /// The three `CS_GenerateShadowMasks*` `WaveWide` programs keep their shadow-sampling body
    /// wave-local on Wave32 while preserving full 64-lane `WaveWide` epilogues.
    #[test]
    fn local_wave_body_names_the_three_shadow_mask_programs_only() {
        let expected = [
            (0x0a5ecfee6b79e13b, 0x10b0, 0x7048),
            (0xbc76_c37f_9fa3_672b, 0x1080, 0x7018),
            (0x12b0_005a_30bc_18a9, 0x1250, 0x6fb8),
        ];
        assert_eq!(LOCAL_WAVE_BODY.len(), expected.len());
        for (h, from, to) in expected {
            assert!(from < to && from % 4 == 0 && to % 4 == 0, "{h:016x}");
            assert_eq!(rule_of(h), Some(Rule::WaveWide), "{h:016x}");
            let on = Lowering { local_wave_body: Some((from, to)), finite_products: h == 0x0a5ecfee6b79e13b, ..Lowering::default() };
            assert_eq!(lowering_of(h), on, "{h:016x}");
        }
        assert_eq!(lowering_of(0x0a5ecfee6b79e13c).local_wave_body, None);
    }
}

#[cfg(test)]
mod tiled_shadow_tests {
    use super::stripped_gone_of;

    #[test]
    fn tiled_shadows_keep_distinct_routes_and_guarded_fallbacks() {
        let paired = [
            0x65de113e23fa4fdd, 0x466ec41d3f9d24c0, 0x56f3bf2d9388e5a7,
            0x240cb516c1af0bc3, 0xb4b0427232707598, 0xabd7a22106898c66,
            0xd7db57731ada919b, 0x804b342cb4b9d1e9, // existing MiscCB route
            0x922e1d0ee1e19a85, 0xbe6ce5d849d51127, // two #432 routes, paired by default
            0x191ecaed66eea3b1, // CS_ShadowRenderTiledCascades (P1A LanePairs)
        ];
        for h in paired {
            assert_eq!(super::rule_of(h), Some(super::Rule::LanePairs), "{h:016x}");
            assert!(stripped_gone_of(h), "missing guarded fallback: {h:016x}");
        }
        assert_eq!(
            super::rule_of(0x2620_6188_6907_2a85),
            Some(super::Rule::LanePairs),
            "constant-cost RT local shadow classifier paired by default"
        );
        // The four other #432 routes.
        for h in [0xf133e35efed2a48a, 0x20b78ee12ecdb57d, 0xce79e9eba7ae0348,
                  0xfa0bd10a35bfef3c,
                  // three that took lane pairs before (`stripped_gone.rs`)
                  0xab5455fc6abb804f, 0x31d703207b51549a, 0x1d44a723bdebbf27] {
            assert_eq!(super::rule_of(h), None, "{h:016x}");
            assert!(stripped_gone_of(h), "missing guarded form: {h:016x}");
        }
    }

    #[test]
    fn parses_profile_specs() {
        use super::{OptProfile, parse_profile_spec};
        let spec = "# comment\n922e1d0ee1e19a85=BalancedSinkRemat\n0xbba90b2f00000001 = agg, *=Standard\n";
        let parsed = parse_profile_spec(spec);
        assert_eq!(
            parsed.map.get(&0x922e1d0ee1e19a85),
            Some(&OptProfile::BalancedSinkRemat)
        );
        assert_eq!(
            parsed.map.get(&0xbba90b2f00000001),
            Some(&OptProfile::Aggressive)
        );
        assert_eq!(parsed.wildcard, Some(OptProfile::Standard));
    }
}
