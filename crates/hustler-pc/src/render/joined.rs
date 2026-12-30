//! Which of the pack's joined mesh programs belong to which mesh program.
//!
//! A mesh program may hand on 32 rows of values and 32 KB in all. Fifty of the game's hand on more than that on the console. Their usual
//! form hands on the position alone, which is what the depth passes want; for a pixel program behind them the pack has a joined form with
//! the values that program takes, and one joined form can serve several pixel programs. ([`super::pack`] has the two halves.)
//!
//! The pack's key of such a form is the mesh program's hash xor a digest of what is handed on (the first eight bytes, little endian, of
//! the BLAKE3 of one row a value of the console's program: its number as a word and a byte with the components the pixel program takes).
//! That digest needs the console's program, which nobody has at hand here, so the keys stand in a list. Of a mesh program's forms that fit a
//! pixel program, the one that hands on the fewest values is its own: so it is for all 85 pairs of the game that need one.

/// (Mesh program, key of a joined form of it), sorted.
const FORMS: [(u64, u64); 66] = [
    (0x052e_365c_a656_d85f, 0x6396_95e6_d644_92ab),
    (0x052e_365c_a656_d85f, 0x8863_6339_0e2f_eae0),
    (0x0591_d784_4449_76c4, 0x6329_743e_345b_3c30),
    (0x0591_d784_4449_76c4, 0x88dc_82e1_ec30_447b),
    (0x1984_6035_83c2_7a2f, 0x8670_1122_bfa6_4374),
    (0x1c43_4152_5e0d_fa4a, 0x910e_1437_f674_c8f5),
    (0x23dd_6a37_7547_7825, 0x4565_c98d_0555_32d1),
    (0x23dd_6a37_7547_7825, 0xae90_3f52_dd3e_4a9a),
    (0x2475_023f_b551_7763, 0xe0c5_8922_8062_af77),
    (0x25c0_1e81_f9b3_b09d, 0x30b6_6e3f_7962_a736),
    (0x2e8d_acd5_67af_2024, 0x3bfb_dc6b_e77e_378f),
    (0x3121_e67b_bd71_dbb6, 0x5799_45c1_cd63_9142),
    (0x3121_e67b_bd71_dbb6, 0xbc6c_b31e_1508_e909),
    (0x3186_26cf_6ab5_38e6, 0xae72_57d8_56d1_01bd),
    (0x3c24_964d_207c_a74f, 0xb169_c328_8805_95f0),
    (0x3c2a_9ba9_910a_d06f, 0x5222_15fd_8580_5acc),
    (0x43b0_a93b_0ee4_bdbb, 0x2db8_276f_1a6e_3718),
    (0x47f4_4a8f_2a05_65db, 0x214c_e935_5a17_2f2f),
    (0x47f4_4a8f_2a05_65db, 0xcab9_1fea_827c_5764),
    (0x495c_54f1_77c3_b1f8, 0x8dec_dfec_42f0_69ec),
    (0x4a2e_bf94_d963_6f16, 0x39e0_194b_6a28_e4ac),
    (0x4a2e_bf94_d963_6f16, 0x5d33_0847_aec4_d4c3),
    (0x4df2_5852_54cc_aa8e, 0x23fa_d606_4046_202d),
    (0x5fd6_ab06_53f0_f0b7, 0xd29b_fe63_fb89_c208),
    (0x60f9_7463_72f4_ad2d, 0xedb4_2106_da8d_9f92),
    (0x6890_0e4f_1f02_4c35, 0x0e28_adf5_6f10_06c1),
    (0x6890_0e4f_1f02_4c35, 0xe5dd_5b2a_b77b_7e8a),
    (0x6a24_59f2_65aa_e582, 0xe769_0c97_cdd3_d73d),
    (0x72da_0ba1_efae_c1e0, 0x0114_ad7e_5ce5_4a5a),
    (0x72da_0ba1_efae_c1e0, 0x65c7_bc72_9809_7a35),
    (0x7809_71ba_c43b_b9b8, 0x6d7f_0104_44ea_ae13),
    (0x785f_a27c_8858_8b16, 0x6d29_d2c2_0889_9cbd),
    (0x7984_977f_257b_22a1, 0x21d9_3800_9c1f_74ca),
    (0x7e85_8049_2e7a_51fe, 0x183d_23f3_5e68_1b0a),
    (0x7e85_8049_2e7a_51fe, 0xf3c8_d52c_8603_6341),
    (0x8a62_1a22_0947_67f3, 0x072f_4f47_a13e_554c),
    (0x9080_bc6a_ad10_62a8, 0x1dcd_e90f_0569_5017),
    (0x9277_5547_a2df_d4e7, 0x8701_25f9_220e_c34c),
    (0xa136_9fee_01bf_5c0a, 0xb440_ef50_816e_4ba1),
    (0xa238_5475_e4e9_db47, 0xb525_e3a6_934e_6092),
    (0xa238_5475_e4e9_db47, 0xd1f6_f2aa_57a2_50fd),
    (0xa2ff_7e78_37e7_739e, 0x2fb2_2b1d_9f9e_4121),
    (0xa2ff_7e78_37e7_739e, 0xc447_ddc2_47f5_396a),
    (0xa7e6_f56e_963a_e8d6, 0x6356_7e73_a309_30c2),
    (0xafd3_e046_50b4_4596, 0xb8ce_5795_2713_fe43),
    (0xafd3_e046_50b4_4596, 0xdc1d_4699_e3ff_ce2c),
    (0xb5a6_06a5_2727_0bd4, 0xa0d0_761b_a7f6_1c7f),
    (0xb76a_0e6a_2437_533b, 0xa077_b9b9_5390_e8ee),
    (0xb76a_0e6a_2437_533b, 0xc4a4_a8b5_977c_d881),
    (0xb903_c805_595a_3f9b, 0xac75_b8bb_d98b_2830),
    (0xba7d_59cb_dc72_8d60, 0x2589_28dc_e016_b43b),
    (0xbe7c_b028_c31b_0895, 0xab0a_c096_43ca_1f3e),
    (0xc53c_6911_6e9f_28fc, 0xd04a_19af_ee4e_3f57),
    (0xc614_008f_566c_b2a4, 0x9e49_aff0_ef08_e4cf),
    (0xcae2_477d_493c_3988, 0x47af_1218_e145_0b37),
    (0xcae2_477d_493c_3988, 0xac5a_e4c7_392e_737c),
    (0xcc98_1766_061e_37b2, 0x41d5_4203_ae67_050d),
    (0xcc98_1766_061e_37b2, 0xaa20_b4dc_760c_7d46),
    (0xd3d6_790d_d880_471a, 0xc6a0_09b3_5851_50b1),
    (0xdf08_16d7_d5f1_f1a2, 0x5245_43b2_7d88_c31d),
    (0xdf08_16d7_d5f1_f1a2, 0xb9b0_b56d_a5e3_bb56),
    (0xe7f6_ba5d_1754_ea8c, 0x6abb_ef38_bf2d_d833),
    (0xf28a_b481_2b4d_0595, 0x7fc7_e1e4_8334_372a),
    (0xf438_03eb_bb7e_0681, 0xac65_ac94_021a_50ea),
    (0xf67b_0467_ab30_66e0, 0x7b36_5102_0349_545f),
    (0xfd78_eb72_b8fa_4641, 0x7035_be17_1083_74fe),
];

/// The keys of the joined forms of mesh program `hash`.
pub fn forms(hash: u64) -> impl Iterator<Item = u64> {
    let first = FORMS.partition_point(|f| f.0 < hash);
    FORMS[first..].iter().take_while(move |f| f.0 == hash).map(|f| f.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_forms_of_a_mesh_program_are_found() {
        assert!(FORMS.windows(2).all(|p| p[0] < p[1]), "sorted, each once");
        let all: usize = FORMS.iter().map(|f| f.0).collect::<std::collections::BTreeSet<_>>().into_iter().map(|m| forms(m).count()).sum();
        assert_eq!(all, FORMS.len());
        assert!([FORMS[0], FORMS[FORMS.len() - 1]].into_iter().all(|f| forms(f.0).any(|k| k == f.1)));
        assert_eq!((forms(0).count(), forms(u64::MAX).count()), (0, 0));
    }

    /// The list is the pack's: a key without a row here would leave its pairs without a pipeline.
    #[test]
    #[ignore = "needs the pack of the game's programs"]
    fn every_joined_mesh_program_of_the_pack_is_listed() {
        use super::super::desc::Stage;
        use super::super::pack::{Pack, tests::real};
        let pack = Pack::open(&real()).unwrap();
        let mut there: Vec<u64> = pack.joined_keys(Stage::Mesh).collect();
        let mut listed: Vec<u64> = FORMS.iter().map(|f| f.1).collect();
        there.sort_unstable();
        listed.sort_unstable();
        assert_eq!(listed, there);
        assert!(FORMS.iter().all(|f| pack.find(f.0, Stage::Mesh).is_some()));
    }
}
