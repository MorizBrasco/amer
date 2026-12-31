// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! How much of the card's memory the game may take, and what goes beside it when that is not enough (`docs/PC_RENDER.md`, "A limit for the card's
//! memory").
//!
//! Windows says what it gives us of the card. When the card stays over its budget for [`LASTS`], file textures spill into ordinary memory (`L0`)
//! a few at a time so render targets, depth buffers, and raytracing structures stay on local VRAM instead of letting WDDM evict them.
//! Adapted from Clancy `limit.rs` (GPL-3.0-or-later) and calibrated for 6 GB cards (`<= 6 GiB` WDDM budget).
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

/// Explicit opt-in for spilling file textures beside the card (`LARP_CARD_BESIDE=1` or tests).
static BESIDE: AtomicBool = AtomicBool::new(false);
/// So much stays free under the limit at the least (explicit beside mode).
const FREE: u64 = 512 << 20;
/// So much of the PC's memory, and of what Windows can promise of it, is left to others.
const OTHERS: u64 = 2 << 30;
/// On 16 GB laptops (`<= 18 GiB` RAM), physical RAM often hovers at `1.0–1.8 GiB` free while pagefile headroom is `20+ GiB`.
/// Requiring `768 MiB` physical + `2 GiB` commit prevents false L0 spill paralysis while keeping Windows/game safe.
const OTHERS_PHYS_16GB: u64 = 768 << 20;
const SMALL_RAM_TOTAL: u64 = 18 << 30;
/// Cards at or below this local budget use 6 GB-calibrated hysteresis and margin.
const TIGHT_ROOM: u64 = 6 << 30;

/// The game has more on the card than there is room for, and that does not pass: textures go beside it unasked, as many as it takes.
static OVER: AtomicBool = AtomicBool::new(false);
/// It has to stay so for this long. (Every scene that begins goes over for a moment.)
const LASTS: Duration = Duration::from_secs(3);
/// On 4 GB cards (`<= 4,200 MiB` WDDM budget) or severe overshoot (`> +256 MiB`), engage L0 spill in 1 s
/// so spawn bursts do not land hundreds of MiB into local VRAM before moving back out.
const LASTS_URGENT: Duration = Duration::from_secs(1);
const URGENT_OVER: u64 = 256 << 20;
const ROOM_4GB: u64 = 4_200 << 20;
/// It is over when there has been so much room for a while.
const ROOMY: u64 = 1 << 30;
const ROOMY_TIGHT: u64 = 160 << 20;
const ROOMY_LASTS: Duration = Duration::from_secs(20);
const ROOMY_LASTS_TIGHT: Duration = Duration::from_secs(12);
/// So much is left free under the limit meanwhile: less than with explicit beside, for every texture out there costs time too.
const CLOSE: u64 = 256 << 20;
const CLOSE_TIGHT: u64 = 64 << 20;

fn asked_by_env() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("LARP_CARD_BESIDE").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")))
}

fn asked() -> bool {
    BESIDE.load(Relaxed) || asked_by_env()
}

#[cfg(test)]
pub(super) fn set_beside(on: bool) {
    BESIDE.store(on, Relaxed);
}

pub(crate) fn beside() -> bool {
    asked() || OVER.load(Relaxed)
}

fn roomy_for(room: u64) -> (u64, Duration) {
    if room > 0 && room <= TIGHT_ROOM { (ROOMY_TIGHT, ROOMY_LASTS_TIGHT) } else { (ROOMY, ROOMY_LASTS) }
}

fn close_for(room: u64) -> u64 {
    if room > 0 && room <= TIGHT_ROOM { CLOSE_TIGHT } else { CLOSE }
}

/// Since when the card has been too full, or roomy again.
#[derive(Clone, Copy, Default)]
pub(super) struct Fullness {
    over: bool,
    since: Option<Instant>,
}

impl Fullness {
    /// `used` bytes of a limit of `room`, now. Whether textures are to go beside the card.
    fn step(&mut self, [used, room]: [u64; 2], now: Instant) -> bool {
        let (roomy, roomy_lasts) = roomy_for(room);
        let enter_lasts = if (room > 0 && room <= ROOM_4GB) || used > room.saturating_add(URGENT_OVER) {
            LASTS_URGENT
        } else {
            LASTS
        };
        let (turns, lasts) = if self.over { (used.saturating_add(roomy) <= room, roomy_lasts) } else { (used > room, enter_lasts) };
        if !turns {
            self.since = None;
        } else if now.saturating_duration_since(*self.since.get_or_insert(now)) >= lasts {
            *self = Fullness { over: !self.over, since: None };
        }
        self.over
    }

    /// The same for the whole game. (`LARP_CARD_RELIEF=0` or `CLANCY_CARD_RELIEF=0`: never.)
    pub(super) fn look(&mut self, memory: [u64; 2]) {
        static ON: OnceLock<bool> = OnceLock::new();
        let enabled = *ON.get_or_init(|| {
            let off = |name| std::env::var(name).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
            !off("LARP_CARD_RELIEF") && !off("CLANCY_CARD_RELIEF")
        });
        if !enabled {
            return;
        }
        let over = self.step(memory, Instant::now());
        if OVER.swap(over, Relaxed) != over {
            let [used, room] = memory.map(|bytes| bytes >> 20);
            tracing::info!(
                "PC renderer: the card is {} ({used} of {room} MiB): the files' textures {}",
                if over { "too full" } else { "roomy again" },
                if over { "go beside it, a few at a time, until the rest fits" } else { "stay on it" }
            );
        }
    }
}

/// What is left until textures go beside the card (below nought: what is over), with `used` bytes of a limit of `room`.
pub(super) fn left([used, room]: [u64; 2]) -> i64 {
    let line = room.saturating_sub((room / 10).max(FREE));
    line as i64 - used as i64
}

/// The same for the files' textures, which go by a nearer line where nobody asked for that ([`OVER`]).
pub(super) fn left_for_files(memory: [u64; 2]) -> i64 {
    left_by(memory, asked(), OVER.load(Relaxed))
}

fn left_by([used, room]: [u64; 2], asked: bool, _over: bool) -> i64 {
    // Unless the user explicitly asked for `LARP_CARD_BESIDE=1`, keep the unasked close margin
    // even after `OVER` clears so any previously spilled L0 heaps can return to local VRAM
    // instead of remaining stranded by the 512 MiB explicit-beside reserve.
    if !asked {
        room.saturating_sub(close_for(room)) as i64 - used as i64
    } else {
        left([used, room])
    }
}

/// Memory of the PC's own that only the card uses.
pub(super) fn ordinary() -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_CUSTOM,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE,
        MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
        ..Default::default()
    }
}

fn ordinary_fits(total_phys: u64, avail_phys: u64, avail_page: u64, bytes: u64) -> bool {
    let min_phys = if total_phys > 0 && total_phys <= SMALL_RAM_TOTAL { OTHERS_PHYS_16GB } else { OTHERS };
    avail_phys >= bytes.saturating_add(min_phys) && avail_page >= bytes.saturating_add(OTHERS)
}

/// Whether the PC has so many bytes of its memory for the card, with enough left for everybody else.
pub(super) fn ordinary_has(bytes: u64) -> bool {
    // SAFETY: a plain question with a structure that says how large it is.
    let said = unsafe {
        let mut all: MEMORYSTATUSEX = std::mem::zeroed();
        all.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut all) != 0).then_some(all)
    };
    said.is_some_and(|all| ordinary_fits(all.ullTotalPhys, all.ullAvailPhys, all.ullAvailPageFile, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_that_stays_too_full_sends_textures_beside_it_until_there_is_room() {
        const MIB: u64 = 1 << 20;
        let (mut card, begins) = (Fullness::default(), Instant::now());
        let mut at = |used: u64, second: u64| card.step([used * MIB, 7219 * MIB], begins + Duration::from_secs(second));
        assert!(!at(7219, 0) && !at(7219, 60), "full is not too full");
        assert!(!at(7394, 61) && !at(7394, 63));
        assert!(!at(7000, 64) && !at(7394, 65) && !at(7394, 67), "it passed: anew");
        assert!(at(7394, 68));
        assert!(at(6900, 100) && at(6900, 200), "it only just fits");
        assert!(at(6000, 201) && at(6000, 220));
        assert!(!at(6000, 221));
    }

    #[test]
    fn six_gb_card_recovers_at_160_mib_headroom_and_spills_with_64_mib_close() {
        const MIB: u64 = 1 << 20;
        let (mut card, begins) = (Fullness::default(), Instant::now());
        let room = 5152 * MIB;
        let mut at = |used: u64, second: u64| card.step([used * MIB, room], begins + Duration::from_secs(second));
        assert!(!at(5152, 0));
        assert!(!at(5300, 1) && !at(5300, 3));
        assert!(at(5300, 4), "3s over 5152 MiB engages spill-guard");
        // 5000 MiB leaves 152 MiB (< 160 MiB): still active.
        assert!(at(5000, 10) && at(5000, 30));
        // 4992 MiB leaves exactly 160 MiB: recovers after 12s steady.
        assert!(at(4992, 31) && at(4992, 42));
        assert!(!at(4992, 43));
        // Unasked close margin on 6 GB is 64 MiB (5088 MiB line):
        // - 5300 MiB -> -212 MiB (spills to L0)
        // - 4960 MiB -> +128 MiB (stays in local VRAM holes, does not spill)
        // - Even after OVER clears (`over=false`), 4944 MiB leaves +144 MiB so L0 heaps can return.
        assert_eq!(left_by([5300 * MIB, room], false, true) / MIB as i64, -212);
        assert_eq!(left_by([4960 * MIB, room], false, true) / MIB as i64, 128);
        assert_eq!(left_by([4944 * MIB, room], false, false) / MIB as i64, 144);
    }

    #[test]
    fn unasked_no_more_goes_than_has_to() {
        const MIB: i64 = 1 << 20;
        let memory = [7394 << 20, 7219 << 20];
        assert_eq!(left_by(memory, false, true) / MIB, -431);
        assert!(left_by(memory, true, true) < left_by(memory, false, true), "who asks for it gets more room");
        assert_eq!(left_by(memory, false, false), left_by(memory, false, true));
        assert_eq!(left_by(memory, true, false), left(memory));
    }

    #[test]
    fn a_tenth_stays_free_and_half_a_gigabyte_at_the_least() {
        const GIB: u64 = 1 << 30;
        assert_eq!(left([4 * GIB, 10 * GIB]), 5 * GIB as i64);
        assert_eq!(left([4 * GIB, 4 * GIB]), -(FREE as i64));
        assert_eq!(left([GIB, 0]), -(GIB as i64));
    }

    #[test]
    fn ordinary_fits_uses_768_mib_phys_floor_on_16gb_pcs_with_2gb_commit_guard() {
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;
        // 16 GB laptop with 1.2 GiB free RAM and 18 GiB free pagefile: allows 16 MiB L0 spill heap.
        assert!(ordinary_fits(16 * GIB, 1200 * MIB, 18 * GIB, 16 * MIB));
        // Still refuses if physical RAM falls below 768 MiB + bytes or commit falls below 2 GiB + bytes.
        assert!(!ordinary_fits(16 * GIB, 760 * MIB, 18 * GIB, 16 * MIB));
        assert!(!ordinary_fits(16 * GIB, 1200 * MIB, 2 * GIB, 16 * MIB));
        // 32 GB PC keeps strict 2 GiB physical floor.
        assert!(!ordinary_fits(32 * GIB, 1500 * MIB, 18 * GIB, 16 * MIB));
        assert!(ordinary_fits(32 * GIB, 3 * GIB, 18 * GIB, 16 * MIB));
    }

    #[test]
    fn four_gb_or_severe_overshoot_engages_spill_in_one_second() {
        const MIB: u64 = 1 << 20;
        let begins = Instant::now();
        // 4 GB card (`3,367 MiB` WDDM budget) engages L0 spill after 1 s instead of waiting 3 s.
        let mut card4 = Fullness::default();
        assert!(!card4.step([3500 * MIB, 3367 * MIB], begins));
        assert!(card4.step([3500 * MIB, 3367 * MIB], begins + Duration::from_secs(1)));

        // Severe spawn overshoot (> +256 MiB) on 6 GB engages in 1 s, while mild +148 MiB still waits 3 s.
        let mut severe = Fullness::default();
        assert!(!severe.step([5500 * MIB, 5152 * MIB], begins));
        assert!(severe.step([5500 * MIB, 5152 * MIB], begins + Duration::from_secs(1)));

        let mut mild = Fullness::default();
        assert!(!mild.step([5300 * MIB, 5152 * MIB], begins));
        assert!(!mild.step([5300 * MIB, 5152 * MIB], begins + Duration::from_secs(2)));
        assert!(mild.step([5300 * MIB, 5152 * MIB], begins + Duration::from_secs(3)));
    }
}
