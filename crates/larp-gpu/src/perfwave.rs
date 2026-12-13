//! AMER v5.2.5 performance candidates, each behind its own switch so a build
//! can be A/B tested in two runs (all off against all on).
//!
//! `LARP_PERF_525=1`, or a file `perf525.on` beside `larp.exe` when the
//! variable is unset, turns every item on. An item's own variable, when set
//! (to an on or off word, `larp_core::switch`), wins over the master switch:
//!
//! - `LARP_DEPTH_TWIN_DIRTY`: a depth plane's twin is not drawn into the plane
//!   again at the title's barrier out of unordered access when no shader of
//!   the list could have written the twin since the list took the texture
//!   into unordered access (`HostList::twin_out`).
//! - `LARP_RT_REUSE_INDICES`: upstream larp #6364. An update of a bottom level
//!   with packed indices (format 53) reuses the indices decoded for the build
//!   it updates instead of decoding them again, and an update of a structure
//!   that was already compacted writes no compacted size nobody reads
//!   (`crate::rt`).
//! - `LARP_SUBMIT_AHEAD`: upstream #5706 (`crate::submitahead`).
//!
//! All runtime only: no translation, shader replacement or pipeline blob
//! follows from them, so none needs a new preload (`pipeline::manifest`).

use std::sync::OnceLock;

/// The master switch.
pub(crate) const MASTER: &str = "LARP_PERF_525";

/// The file beside `larp.exe` that turns the master on as `LARP_PERF_525=1`
/// does, for a launcher that clears `LARP_*` variables: A/B by renaming it.
pub(crate) const MASTER_FILE: &str = "perf525.on";

/// Whether the master is on: `LARP_PERF_525` when set, else [`MASTER_FILE`].
fn master() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var_os(MASTER) {
        Some(v) if !v.to_string_lossy().trim().is_empty() => larp_core::switch::on(MASTER),
        _ => {
            let file = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.join(MASTER_FILE)))
                .is_some_and(|f| f.is_file());
            if file {
                tracing::info!("perf 5.2.5: on by the file {MASTER_FILE} beside larp.exe");
            }
            file
        }
    })
}

/// Whether item `name` is on: its own variable when set, else the master.
fn item(name: &str) -> bool {
    match std::env::var_os(name) {
        Some(v) if !v.to_string_lossy().trim().is_empty() => larp_core::switch::on(name),
        _ => master(),
    }
}

/// `LARP_DEPTH_TWIN_DIRTY` (or `LARP_PERF_525`).
pub(crate) fn depth_twin_dirty() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = item("LARP_DEPTH_TWIN_DIRTY");
        if on {
            tracing::info!(
                "perf 5.2.5: depth twin dirty flag on (LARP_DEPTH_TWIN_DIRTY): a depth plane is not drawn again from a twin no shader wrote"
            );
        }
        on
    })
}

/// `LARP_RT_REUSE_INDICES` (or `LARP_PERF_525`).
pub(crate) fn rt_reuse_indices() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = item("LARP_RT_REUSE_INDICES");
        if on {
            tracing::info!(
                "perf 5.2.5: ray-tracing updates reuse their build's decoded indices and skip unread compacted sizes (LARP_RT_REUSE_INDICES, upstream #6364)"
            );
        }
        on
    })
}

/// `LARP_SUBMIT_AHEAD` (or `LARP_PERF_525`): read by `crate::submitahead::on`.
pub(crate) fn submit_ahead() -> bool {
    item("LARP_SUBMIT_AHEAD")
}
