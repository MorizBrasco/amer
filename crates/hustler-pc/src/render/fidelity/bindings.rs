//! What Fidelity's translator says a program of its reads ([`HostShader`]), in this renderer's terms ([`Bindings`]).
//!
//! The two agree in all that a program can see: the registers and their spaces, the heap of views with the title's numbers, the tables of words in
//! t252 and what is in t253 and t255. They differ in how a few words of `b0` are told from each other, and in what this renderer has no use for:
//!
//! * a root view here begins at the title's own address, to the byte. The word with the rest behind a multiple of 16 is nought;
//! * constants of a table that a program reads as a constant buffer of its own begin on 256 bytes here, in a copy where they do not in the game's
//!   memory. The word with the rows between the two is nought;
//! * the word of a single entry of a table is [`Source::Entry`]. (The pack's numbers have something else at its place, [`Source::RawShifts`]: that
//!   is why a program of the translator's cannot be handed on as binding data of the pack's.)
//!
//! What cannot be served is refused by name, and the pack's program stays: the title's memory by address, root constant views of the title's.
use larp_shader::emit::sites::{RTAS_VIEWS, SLOT_RTAS, USER_RTAS};
use larp_shader::emit::{
    self, EVERY_ENTRY, HostShader, SLOT_DIRECT_BASE, SLOT_FAULTS, SLOT_MEMORY, USER_DIRECT_ROWS, USER_GROUP_BASE, USER_LIST_WORD, USER_MEMORY_BASE, USER_QUAD_MASK, USER_VIEW_ADDRESS,
    USER_VIEW_BIAS, USER_ZERO,
};
use larp_shader::{HwStage, RootType};

use super::super::bindings::{Bindings, Constants, FIRST_STRUCTURE, FIRST_SYSTEM, POOL, RawBuffer, StaticSampler, Structure};
use super::super::desc::Stage;
use super::super::plan::Source;
use super::words;
use super::written::Used;

/// A constant buffer has rows of four words, a root signature 64 words.
const MOST_WORDS: u32 = 64;
/// Words of a record in a table.
const RECORD: u32 = 8;

/// The bindings of a program the translator made. `used`: what the code itself names, for one written by hand to the translation's interface, which
/// as a rule has more than that.
pub(super) fn of(host: &HostShader, used: Option<&[Used]>) -> Result<Bindings, String> {
    let stage = match host.stage {
        HwStage::Vs => Stage::Vertex,
        HwStage::Ps => Stage::Pixel,
        HwStage::Cs => Stage::Compute,
        HwStage::Ms => Stage::Mesh,
        other => return Err(format!("a program of the console's stage {other:?}")),
    };
    let reads = |class: char, register: u8| used.is_none_or(|all| all.iter().any(|u| u.names(class, 1, register.into())));
    let of_space = |class: char, all: &[u8]| -> Vec<u8> { all.iter().copied().filter(|&r| reads(class, r)).collect() };
    let (root_cbvs, all_srvs, root_uavs) = (of_space('b', &host.root_cbvs), of_space('t', &host.root_srvs), of_space('u', &host.root_uavs));

    let by_address = all_srvs.contains(&SLOT_MEMORY) || root_uavs.contains(&SLOT_FAULTS);
    if by_address {
        return Err("a program that reads the title's memory by address".to_owned());
    }
    let mut words = Vec::with_capacity(host.user_data.len());
    let mut structures = Vec::new();
    for u in &host.user_data {
        let entry = |what: &str| if u.dword % RECORD == 0 { Ok(u.dword / RECORD) } else { Err(format!("{what} at word {} of a table", u.dword)) };
        let source = match u.root {
            RootType::Constants => Source::Constant { slot: u.slot, dword: u.dword },
            RootType::Table if u.dword == 0 => Source::Table { slot: u.slot, packed: false },
            RootType::Other(USER_ZERO | USER_VIEW_BIAS | USER_DIRECT_ROWS) => Source::Zero,
            RootType::Other(USER_QUAD_MASK) => Source::QuadMask,
            RootType::Other(USER_GROUP_BASE) => Source::FirstGroupX,
            // (Counted in entries already.)
            RootType::Other(USER_LIST_WORD) => Source::Entry { slot: u.slot, entry: u.dword },
            RootType::Other(kind) if kind == USER_VIEW_ADDRESS || kind == USER_VIEW_ADDRESS + 1 => {
                Source::Address { slot: u.slot, entry: entry("an address")?, high: kind != USER_VIEW_ADDRESS }
            }
            // The word itself nobody reads: it says where the structure at t<register> stands.
            RootType::Other(kind) if (USER_RTAS..USER_RTAS + u32::from(RTAS_VIEWS)).contains(&kind) => {
                let register = SLOT_RTAS + (kind - USER_RTAS) as u8;
                if all_srvs.contains(&register) {
                    structures.push(Structure { register, slot: u.slot, entry: entry("a structure for rays")?, places: root_uavs.contains(&register) });
                }
                Source::Zero
            }
            // (Only a program that reads by address has a use for it, and those are refused above.)
            RootType::Other(USER_MEMORY_BASE) => Source::Zero,
            kind => return Err(format!("word {} from {kind:?} at {}", u.index, u.dword)),
        };
        if u.index >= MOST_WORDS || words.iter().any(|w: &(u32, Source)| w.0 == u.index) {
            return Err(format!("word {} of the constants twice or out of reach", u.index));
        }
        words.push((u.index, source));
    }

    let (mut cbvs, mut raw_srvs) = (Vec::new(), Vec::new());
    for d in &host.direct_constants {
        if root_cbvs.contains(&d.root_slot) {
            cbvs.push(Constants { register: d.root_slot, slot: d.table_param, entry: d.entry });
        } else if reads('t', d.root_slot) {
            raw_srvs.push(RawBuffer { register: d.root_slot, slot: d.table_param, entry: d.entry, max_bytes: 0 });
        }
    }
    if let Some(r) = root_cbvs.iter().find(|&&r| !cbvs.iter().any(|c| c.register == r)) {
        return Err(format!("a constant view at root parameter {r}"));
    }
    let (mut root_srvs, mut system) = (Vec::new(), false);
    for &r in &all_srvs {
        match r {
            0..SLOT_DIRECT_BASE => root_srvs.push(r),
            FIRST_SYSTEM.. => system = true,
            FIRST_STRUCTURE.. if structures.iter().any(|s| s.register == r) => {}
            _ if raw_srvs.iter().any(|s| s.register == r) => {}
            _ => return Err(format!("t{r} of space 1, which nothing here stands for")),
        }
    }
    let places = structures.iter().any(|s| s.places);
    let mut own_uavs = Vec::new();
    for &r in &root_uavs {
        match r {
            0..SLOT_DIRECT_BASE => own_uavs.push(r),
            POOL if places => {}
            _ if structures.iter().any(|s| s.places && s.register == r) => {}
            _ => return Err(format!("u{r} of space 1, which nothing here stands for")),
        }
    }
    if places && !root_uavs.contains(&POOL) {
        return Err("places of triangles without their pool".to_owned());
    }

    let mut halves = host
        .half_views
        .iter()
        .map(|&(slot, dword)| if dword % RECORD == 0 { Ok((slot, dword / RECORD)) } else { Err(format!("a half view at word {dword} of a table")) })
        .collect::<Result<Vec<_>, String>>()?;
    let (every, mut slot_entries): (Vec<_>, Vec<_>) = host.slot_views.iter().partition(|v| v.1 == EVERY_ENTRY);
    let mut slot_tables: Vec<u8> = every.into_iter().map(|v: (u8, u32)| v.0).collect();
    halves.sort_unstable();
    halves.dedup();
    slot_entries.sort_unstable();
    slot_entries.dedup();
    slot_tables.sort_unstable();
    slot_tables.dedup();
    Ok(Bindings {
        stage,
        words,
        static_samplers: host.static_samplers.iter().map(sampler).collect(),
        root_cbvs: Vec::new(),
        root_srvs,
        root_uavs: own_uavs,
        system,
        cbvs,
        raw_srvs,
        structures,
        srvs: Vec::new(),
        bundle: 0,
        uavs: Vec::new(),
        samplers: Vec::new(),
        halves,
        slot_entries,
        slot_tables,
        by_words: true,
    })
}

/// Puts our own words among those of program `hash` ([`words`]). `by_hand`: it was written to read them. A translation reads one only where the rule for
/// it was applied, which it is not to another version's code.
pub(super) fn say(b: &mut Bindings, hash: u64, by_hand: bool) {
    for &(index, word) in words::of(hash) {
        match b.words.iter_mut().find(|w| w.0 == index) {
            Some(w) => w.1 = Source::Said(word),
            None if by_hand => b.words.push((index, Source::Said(word))),
            None => tracing::warn!("PC renderer: program {hash:016x} does not read word {index}, which would tell it of Ray Reconstruction: the game's own denoising stays"),
        }
    }
}

fn sampler(s: &emit::StaticSampler) -> StaticSampler {
    StaticSampler {
        filter: s.filter,
        address: s.address,
        lod_bias: s.mip_lod_bias,
        max_anisotropy: s.max_anisotropy,
        comparison: s.comparison,
        border: s.border,
        min_lod: s.min_lod,
        max_lod: s.max_lod,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_shader::emit::{DirectConstant, SLOT_TABLES, UserData};
    use super::words::Word;

    fn host(stage: HwStage, user: &[(u8, RootType, u32)]) -> HostShader {
        HostShader {
            stage,
            dxil: Vec::new(),
            user_data: (0..).zip(user).map(|(index, &(slot, root, dword))| UserData { index, slot, root, dword }).collect(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            direct_constants: Vec::new(),
        }
    }

    #[test]
    fn every_word_a_translation_asks_for_has_its_source() {
        let other = RootType::Other;
        let user = [
            (2, RootType::Constants, 5),
            (3, RootType::Table, 0),
            (0, other(USER_ZERO), 0),
            (4, other(USER_VIEW_BIAS), 0),
            (0, other(USER_DIRECT_ROWS), 1),
            (0, other(USER_QUAD_MASK), 0),
            (0, other(USER_GROUP_BASE), 0),
            (3, other(USER_LIST_WORD), 11),
            (3, other(USER_VIEW_ADDRESS), 24),
            (3, other(USER_VIEW_ADDRESS + 1), 24),
        ];
        let b = of(&host(HwStage::Cs, &user), None).unwrap();
        let sources: Vec<Source> = b.words.iter().map(|w| w.1).collect();
        assert_eq!(
            sources,
            [
                Source::Constant { slot: 2, dword: 5 },
                Source::Table { slot: 3, packed: false },
                Source::Zero,
                Source::Zero,
                Source::Zero,
                Source::QuadMask,
                Source::FirstGroupX,
                Source::Entry { slot: 3, entry: 11 },
                Source::Address { slot: 3, entry: 3, high: false },
                Source::Address { slot: 3, entry: 3, high: true },
            ]
        );
        assert_eq!((b.stage, b.word_count(), b.by_words), (Stage::Compute, 12, true));
        assert!(of(&host(HwStage::Cs, &[(3, RootType::Table, 1)]), None).is_err());
        assert!(of(&host(HwStage::Cs, &[(3, other(USER_VIEW_ADDRESS), 25)]), None).is_err());
        assert!(of(&host(HwStage::Cs, &[(3, other(0x7777), 0)]), None).is_err());
    }

    #[test]
    fn views_taken_out_of_tables_go_where_the_renderer_has_them() {
        let mut h = host(HwStage::Ps, &[(1, RootType::Table, 0)]);
        h.root_srvs = vec![4, SLOT_TABLES, SLOT_DIRECT_BASE + 1];
        h.root_uavs = vec![5];
        h.root_cbvs = vec![SLOT_DIRECT_BASE];
        h.direct_constants = [(0, 7), (1, 9)].map(|(k, entry)| DirectConstant { root_slot: SLOT_DIRECT_BASE + k, table_param: 1, entry, end: 64 }).to_vec();
        h.half_views = vec![(1, 16), (1, 8), (1, 16)];
        h.slot_views = vec![(1, 4), (0, EVERY_ENTRY), (1, 2)];
        let b = of(&h, None).unwrap();
        assert_eq!(b.cbvs, [Constants { register: 128, slot: 1, entry: 7 }]);
        assert_eq!(b.raw_srvs, [RawBuffer { register: 129, slot: 1, entry: 9, max_bytes: 0 }]);
        assert_eq!((&b.root_srvs[..], &b.root_uavs[..], b.system), (&[4][..], &[5][..], true));
        assert_eq!((&b.halves[..], &b.slot_entries[..], &b.slot_tables[..]), (&[(1, 1), (1, 2)][..], &[(1, 2), (1, 4)][..], &[0][..]));
        // A root signature can be made of it.
        let made = super::super::super::rootsig::build(&[(Stage::Mesh, &of(&host(HwStage::Ms, &[]), None).unwrap()), (Stage::Pixel, &b)], false).unwrap();
        assert_eq!((&made.plan.slot_tables[..], made.plan.by_words), (&[0][..], true));
        // The title's own constant views nobody serves.
        h.root_cbvs.push(3);
        assert!(of(&h, None).unwrap_err().contains("root parameter 3"));
    }

    #[test]
    fn our_own_words_stand_where_the_rules_read_them() {
        // CS_TemporalResolveOpaque_FrameStatistics: its rule reads the title's word 7.
        let (resolve, sun) = (0x4031_c6c0_5fa7_ec48, 0x43ce_3255_529b_200a);
        let mut h = host(HwStage::Cs, &[(1, RootType::Table, 0), (2, RootType::Constants, 0)]);
        for (u, index) in h.user_data.iter_mut().zip([5, 7]) {
            u.index = index;
        }
        let made = |hash, by_hand| {
            let mut b = of(&h, None).unwrap();
            say(&mut b, hash, by_hand);
            b.words
        };
        assert_eq!(made(resolve, false), [(5, Source::Table { slot: 1, packed: false }), (7, Source::Said(Word::RawAlone))]);
        assert_eq!(made(1, false)[1], (7, Source::Constant { slot: 2, dword: 0 }));
        // Written by hand to read two words the title leaves alone.
        assert_eq!(made(sun, true)[2..], [(0, Source::Said(Word::Sun)), (1, Source::Said(Word::SunSeed))]);
        assert_eq!(made(sun, false).len(), 2);
    }

    #[test]
    fn a_structure_for_rays_stands_where_its_word_says() {
        let ray = |k: u32| RootType::Other(USER_RTAS + k);
        let mut h = host(HwStage::Cs, &[(1, RootType::Table, 0), (1, ray(0), 24), (2, ray(1), 8)]);
        h.root_srvs = vec![SLOT_TABLES, 248, 249];
        h.root_uavs = vec![249, POOL];
        let b = of(&h, None).unwrap();
        assert_eq!(b.structures, [Structure { register: 248, slot: 1, entry: 3, places: false }, Structure { register: 249, slot: 2, entry: 1, places: true }]);
        assert_eq!((b.root_uavs.len(), b.words[1].1), (0, Source::Zero));
        // Without its word nobody knows it; a pool without places is none of ours.
        h.user_data.pop();
        assert!(of(&h, None).is_err());
        let mut h = host(HwStage::Cs, &[(1, ray(0), 24)]);
        (h.root_srvs, h.root_uavs) = (vec![248], vec![POOL]);
        assert!(of(&h, None).is_err());
    }

    #[test]
    fn a_program_that_reads_by_address_is_refused_unless_its_code_does_not() {
        let mut h = host(HwStage::Cs, &[(1, RootType::Table, 0), (0, RootType::Other(USER_MEMORY_BASE), 0)]);
        (h.root_srvs, h.root_uavs) = (vec![SLOT_TABLES, SLOT_MEMORY], vec![SLOT_FAULTS, 4]);
        assert!(of(&h, None).unwrap_err().contains("by address"));
        // Written by hand to the same interface, it may name less.
        let used = [Used::of(4, 1, 252, 252), Used::of(7, 1, 4, 4), Used::of(2, 0, 0, 0)];
        let b = of(&h, Some(&used)).unwrap();
        assert_eq!((b.system, &b.root_uavs[..], b.words[1].1), (true, &[4][..], Source::Zero));
    }
}
