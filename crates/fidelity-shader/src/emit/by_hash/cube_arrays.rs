// The entries of `by_hash::CUBE_ARRAYS` for the far point and capsule lights.
// Adapted from larp-more-better 0.8.0 (b72e757d), GPL-3.0-or-later.
// Each shader has one dim-5 image_sample_lz of the light profile array
// (26 BC7 cubes, 32x32). Its third input is face + 8 * profile.
// The lowerer splits this into a direction and an array index for DXIL.
&[
    // PSPointLight, PSCapsuleLight: on surfaces
    0x55e5_2a40_b5d7_9b20,
    0xa885_ba5d_98ce_46bf,
    // PSPointLightAtmosphericVolumetric, PSCapsuleLightAtmosphericVolumetric: in mist
    0x5d43_8990_2b7a_1230,
    0x84d6_9062_8d0f_4d29,
    // PSPointLightUnderwaterVolumetric, PSCapsuleLightUnderwaterVolumetric
    0x3418_d12b_aef0_2f3c,
    0x9ef4_880c_6edb_2123,
]
