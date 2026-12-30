//! Hair in the sun with the lamps' ray-traced shadows on Low.
//!
//! Ported from Beer / Fidelity-Hustler (`LARP_HAIR_TILE_SHADOWS=0` leaves the engine as it is).

const SWITCH: &str = "LARP_HAIR_TILE_SHADOWS";
const AT: usize = 0x3B_10A5;
const ASKS: [u8; 45] = [
    0x80, 0x3D, 0x34, 0x9A, 0x9C, 0x08, 0x00, 0x74, 0x1A, 0x8A, 0x0D, 0x75, 0x8B, 0x9A, 0x08, 0x0A, 0x0D, 0x6E, 0x8B, 0x9A, 0x08, 0x8B, 0x45, 0xF0, 0x0F,
    0xB6, 0xC9, 0x83, 0xE1, 0x01, 0xC1, 0xE1, 0x1C, 0xEB, 0x05, 0x8B, 0x45, 0xF0, 0x31, 0xC9, 0x25, 0xFF, 0xFF, 0xFF, 0xEF,
];
const ALWAYS: [u8; 15] = [0x8B, 0x45, 0xF0, 0xB9, 0x00, 0x00, 0x00, 0x10, 0xEB, 0x1E, 0x0F, 0x1F, 0x44, 0x00, 0x00];

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    if std::env::var(SWITCH).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false")) {
        tracing::info!("the engine: hair tile shadows left stock ({SWITCH}=0)");
        return;
    }
    // SAFETY: by contract.
    if unsafe { std::slice::from_raw_parts((base + AT) as *const u8, ASKS.len()) } != ASKS {
        tracing::warn!("the engine: hair tile shadows skipped (bytes at +{AT:#x} differ)");
        return;
    }
    // SAFETY: by contract; whole instructions for whole ones.
    match unsafe { super::change(base, AT, &ASKS[..ALWAYS.len()], &ALWAYS, "hair tile shadows") } {
        Ok(()) => tracing::info!("the engine: hair tile shadows fix installed (LARP_HAIR_TILE_SHADOWS=0 disables)"),
        Err(why) => tracing::warn!("{why}"),
    }
}
