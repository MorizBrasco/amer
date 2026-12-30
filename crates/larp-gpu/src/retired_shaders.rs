/// Replacements that shipped broken and are no longer shipped. A launcher
/// update only adds and overwrites files, so their `.dxil` can still be in
/// an installed folder; skipping them by name keeps the translation in use.
/// Take a name out of this list when a fixed replacement comes back.
/// (12-16: the plants, palms and hand-written graphics programs of issues #16,
/// #109, #123, #31, #63 and #80 are back: rebuilt from the original programs,
/// with the same added nought in their user data reads as the translation
/// (#2811), and checked against the originals for all inputs that take the
/// tested ways. An old folder must not be mixed with a new build.)
const RETIRED: &[&str] = &[
    "23f70fe3863757dc.vertex",
    // #663, #675: the 0.6.0 local light march leaves bright blocks in nightclub fog.
    "6697dff15287e544.compute",
];
