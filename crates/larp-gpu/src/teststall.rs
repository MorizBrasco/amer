//! `LARP_TEST_STALL=<ms>,<every>[,<where>]`: a test-only stall injector.
//!
//! A driver shader compile stalls a CPU thread for a while, and a one-frame
//! flash shows under such stalls. This reproduces them on demand: every
//! `<every>`-th unit of work at a chosen place sleeps `<ms>` milliseconds.
//! `<where>` is `all` (the default), or one of `translate` (a deferred
//! translation worker, before it translates a chunk), `pipeline` (a host
//! pipeline made for a draw that asked for it) or `submit` (the submit-ahead
//! worker, before it runs an item); `+` joins several (`translate+submit`).
//! Unset (or `ms` or `every` zero or unparsable) it is off: one cached check.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The places a stall can be injected at.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    Translate = 0,
    Pipeline = 1,
    Submit = 2,
}

const PLACES: usize = 3;
const NAMES: [&str; PLACES] = ["translate", "pipeline", "submit"];

struct Setting {
    ms: u64,
    every: u64,
    /// Which places are on, by `Place` index.
    at: [bool; PLACES],
}

/// Units of work seen, and stalls injected since the last interval line, by place.
static SEEN: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];
static STALLS: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];

fn parse(text: &str) -> Option<Setting> {
    let mut fields = text.split(',').map(str::trim);
    let ms = fields.next()?.parse::<u64>().ok().filter(|&n| n > 0)?;
    let every = fields.next()?.parse::<u64>().ok().filter(|&n| n > 0)?;
    let mut at = [false; PLACES];
    match fields.next().filter(|w| !w.is_empty()) {
        None | Some("all") => at = [true; PLACES],
        Some(list) => {
            for name in list.split('+').map(str::trim) {
                if name == "all" {
                    at = [true; PLACES];
                } else if let Some(i) = NAMES.iter().position(|n| *n == name) {
                    at[i] = true;
                }
            }
        }
    }
    at.contains(&true).then_some(Setting { ms, every, at })
}

/// The setting, read and logged once; `None` when off.
fn setting() -> Option<&'static Setting> {
    static SETTING: OnceLock<Option<Setting>> = OnceLock::new();
    SETTING
        .get_or_init(|| {
            let text = std::env::var("LARP_TEST_STALL").ok()?;
            let Some(s) = parse(&text) else {
                tracing::warn!("test stall (LARP_TEST_STALL): {text:?} is not <ms>,<every>[,<where>]; off");
                return None;
            };
            let on: Vec<&str> = (0..PLACES).filter(|&i| s.at[i]).map(|i| NAMES[i]).collect();
            tracing::warn!(
                "test stall (LARP_TEST_STALL): on, sleeping {} ms every {} units of work at: {}",
                s.ms,
                s.every,
                on.join(", ")
            );
            Some(s)
        })
        .as_ref()
}

/// Called before a unit of work at `place`: sleeps if it is the chosen
/// every-th one. Does nothing when the switch is off.
pub(crate) fn maybe(place: Place) {
    let Some(s) = setting() else { return };
    let i = place as usize;
    if !s.at[i] {
        return;
    }
    if (SEEN[i].fetch_add(1, Relaxed) + 1) % s.every == 0 {
        STALLS[i].fetch_add(1, Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(s.ms));
    }
}

/// Logs the stalls injected since the last line, with the periodic frame line.
pub(crate) fn line() {
    let Some(s) = setting() else { return };
    let n: [u64; PLACES] = std::array::from_fn(|i| STALLS[i].swap(0, Relaxed));
    tracing::info!(
        "test stall (LARP_TEST_STALL), over the last interval: {} stalls of {} ms in translation workers, {} making host pipelines, {} in the submit-ahead worker",
        n[Place::Translate as usize],
        s.ms,
        n[Place::Pipeline as usize],
        n[Place::Submit as usize]
    );
}
