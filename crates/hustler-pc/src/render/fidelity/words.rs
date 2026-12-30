//! Words of our own that some of Fidelity's programs read beside the title's (`docs/FIDELITY.md`, "Programs").
//!
//! The game cleans its ray-traced reflections and its sun's shadow of noise before it lights the picture with them. Ray Reconstruction cleans the
//! finished picture, and wants the rays as they are. So the programs that trace, filter and blend them read one word more than the game's own do: 0
//! leaves them what the game's do; the word they get while Ray Reconstruction takes the frames has them leave the cleaning to it. The word stands
//! where the game hands over root constants none of its programs reads (its root parameter 2), or below a program's first word.
//!
//! Whoever hands frames to the upscaler says so here once a frame ([`upscaled`], [`reflections`]); until somebody does, every word is 0.
//!
//! (Fidelity's `crates/larp-gpu/src/rr/raw.rs`, `rays.rs` and `sun.rs`, which say of each program why.)
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

/// One of our words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Word {
    /// How far to shift the weight of what is not the frame's own: 31 leaves nothing of it. While Ray Reconstruction takes the frames.
    Raw,
    /// The same, only where each pixel's reflection is its own ([`reflections`]). Where one stands for 2 x 2 pixels the game's blend stays.
    RawAlone,
    /// Always 0: the game's own root constant is not for the rule to read, and Fidelity gives it nothing any more.
    Never,
    /// A new number each frame for the places of the opaque reflections' rays, without and with steps on the screen: under the terms of [`Self::RawAlone`].
    Opaque,
    OpaqueSteps,
    /// The same for the water's, under those of [`Self::Raw`], whatever the reflections' size. (`LARP_RR_RAW_REFLECTIONS` leaves these be.)
    Water,
    WaterSteps,
    /// The sun's shadow: this mark while Ray Reconstruction takes the frames, and with it a new number each frame.
    Sun,
    SunSeed,
    /// The probes' light over time: this mark while Ray Reconstruction takes the frames.
    Probes,
}

impl Word {
    /// (A program that is kept names its words by their place here.)
    pub(super) const ALL: [Word; 10] = [
        Word::Raw,
        Word::RawAlone,
        Word::Never,
        Word::Opaque,
        Word::OpaqueSteps,
        Word::Water,
        Word::WaterSteps,
        Word::Sun,
        Word::SunSeed,
        Word::Probes,
    ];

    /// What it says now. (If the player turns DLSS off while the game runs, nobody takes the frames any more, and nobody says so: the game cleans them
    /// itself again.)
    #[inline]
    pub(crate) fn now(self) -> u32 {
        let takes = TAKES.load(Relaxed) && crate::engine::upscaler::ours();
        self.value(takes, ALONE.load(Relaxed), raw_reflections(), FRAMES.load(Relaxed))
    }

    /// `takes`: Ray Reconstruction took the last frame, frame `frame`; `alone`: each pixel has a reflection of its own; `raw`: those are to be raw.
    fn value(self, takes: bool, alone: bool, raw: bool, frame: u32) -> u32 {
        /// (`rr/raw.rs` `ON`, `rr/sun.rs` `ON`, `rr/raw.rs` `PROBE_HISTORY`: numbers the programs know.)
        const ON: u32 = 31;
        const SUN: u32 = 0x5252_3173;
        const PROBES: u32 = 0x5252_5048;
        // (Bit 31 says that there is a number, also for frame 0; two bits tell the four apart.)
        let seed = |which: u32| 0x8000_0000 | (frame & 0x1fff_ffff) << 2 | which;
        match self {
            _ if !takes => 0,
            Word::Raw if raw => ON,
            Word::RawAlone if raw && alone => ON,
            Word::Opaque if raw && alone => seed(0),
            Word::OpaqueSteps if raw && alone => seed(1),
            Word::Raw | Word::RawAlone | Word::Opaque | Word::OpaqueSteps | Word::Never => 0,
            Word::Water => seed(2),
            Word::WaterSteps => seed(3),
            Word::Sun => SUN,
            Word::SunSeed => frame,
            Word::Probes => PROBES,
        }
    }
}

static TAKES: AtomicBool = AtomicBool::new(false);
static ALONE: AtomicBool = AtomicBool::new(false);
static FRAMES: AtomicU32 = AtomicU32::new(0);

/// A frame was handed to the upscaler: to Ray Reconstruction, or to another in its place.
pub(crate) fn upscaled(by_ray_reconstruction: bool) {
    TAKES.store(by_ray_reconstruction, Relaxed);
    FRAMES.fetch_add(1, Relaxed);
}

/// Whether each pixel's reflection reaches the light as its own: the game traces them at the size of the picture (its
/// `global_illumination_quality` at ultra), and resolves them without its own enlarging by two.
pub(crate) fn reflections(each_its_own: bool) {
    ALONE.store(each_its_own, Relaxed);
}

static EXPECTED: AtomicBool = AtomicBool::new(false);

/// Ray Reconstruction may take frames in this run: the programs that ask for it are wanted ([`super::list`]). Before anything is compiled.
pub(crate) fn expect() {
    EXPECTED.store(true, Relaxed);
}

/// The same for the process that compiles before play, in its environment.
pub(crate) const EXPECTS: &str = "LARP_PC_RENDER_COMPILE_RR";

pub(crate) fn expected() -> bool {
    static TOLD: OnceLock<bool> = OnceLock::new();
    EXPECTED.load(Relaxed) || *TOLD.get_or_init(|| std::env::var_os(EXPECTS).is_some())
}

/// `LARP_RR_RAW_REFLECTIONS=off` leaves the game's own cleaning of the reflections in, to compare.
fn raw_reflections() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_RR_RAW_REFLECTIONS").is_ok_and(|v| matches!(v.trim(), "0" | "off")))
}

/// Our words by program: the number of the word in its constants, and which it is. By rising hash.
const OF: &[(u64, &[(u32, Word)])] = &[
    (0x03e3_e267_83a5_799b, &[(7, Word::RawAlone)]),
    (0x0494_59e0_c78e_0d50, &[(7, Word::Water)]),
    (0x1069_ceb5_74bc_92ca, &[(7, Word::RawAlone)]),
    (0x1127_6d0c_8bbe_180a, &[(7, Word::WaterSteps)]),
    (0x1250_dc06_56b3_c091, SUN),
    (0x34fb_51b8_a031_2e82, &[(0, Word::Probes)]),
    (0x4031_c6c0_5fa7_ec48, &[(7, Word::RawAlone)]),
    (0x43ce_3255_529b_200a, SUN),
    (0x441c_0b39_40dd_fa2d, &[(7, Word::RawAlone)]),
    (0x534b_3645_dd34_4ab2, SUN),
    (0x6338_1c32_50b2_87fa, &[(6, Word::Raw)]),
    (0x7168_dd78_1ca7_efb9, &[(7, Word::OpaqueSteps)]),
    (0x7188_3e40_620a_567a, &[(6, Word::RawAlone)]),
    (0x8137_8347_8ebb_80e6, SUN),
    (0x8816_46f6_29ed_5b13, SUN),
    (0xa41f_0b55_3a07_e79d, SUN),
    (0xb1e1_f8b5_8b12_a8bb, SUN),
    (0xdce0_85c0_7b94_14b6, &[(6, Word::Raw)]),
    (0xe9c3_9e7e_fe3c_508d, SUN),
    (0xf0c9_1b4d_2578_f5bf, &[(7, Word::Never)]),
    (0xfb51_5ca9_5d69_4c18, SUN),
    (0xfd83_93c7_f4e0_e3da, &[(7, Word::Opaque)]),
    (0xff6f_df23_ce0b_9048, &[(6, Word::Raw)]),
    (0xffd9_788b_a9fe_c033, SUN),
];
const SUN: &[(u32, Word)] = &[(0, Word::Sun), (1, Word::SunSeed)];

/// Those of program `hash`.
pub(super) fn of(hash: u64) -> &'static [(u32, Word)] {
    OF.binary_search_by_key(&hash, |o| o.0).map_or(&[], |i| OF[i].1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_programs_stand_in_order_and_every_word_is_known() {
        assert!(OF.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(OF.iter().flat_map(|o| o.1).all(|w| Word::ALL.contains(&w.1) && w.0 < 64));
        assert_eq!((of(OF[3].0), of(1)), (OF[3].1, &[][..]));
        assert_eq!(OF.iter().filter(|o| o.1 == SUN).count(), 10);
    }

    #[test]
    fn without_ray_reconstruction_every_word_is_nought() {
        for w in Word::ALL {
            assert_eq!([w.value(false, true, true, 9), w.value(false, false, false, 9)], [0, 0], "{w:?}");
        }
        // And where one reflection stands for four pixels only the two filters and the blur are raw.
        let now = |w: Word, alone, raw| w.value(true, alone, raw, 5);
        assert_eq!([now(Word::Raw, false, true), now(Word::RawAlone, false, true), now(Word::RawAlone, true, true)], [31, 0, 31]);
        assert_eq!([now(Word::Raw, true, false), now(Word::Opaque, true, false), now(Word::Never, true, true)], [0, 0, 0]);
        assert_eq!([now(Word::Opaque, true, true), now(Word::OpaqueSteps, true, true)], [0x8000_0014, 0x8000_0015]);
        assert_eq!([now(Word::Water, false, false), now(Word::WaterSteps, false, false)], [0x8000_0016, 0x8000_0017]);
        assert_eq!([now(Word::Sun, false, false), now(Word::SunSeed, false, false), now(Word::Probes, false, false)], [0x5252_3173, 5, 0x5252_5048]);
        assert_eq!(Word::Water.value(true, false, true, 1 << 29), 0x8000_0002);
    }
}
