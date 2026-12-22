// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Headless precompile (`larp precompile`): translates shader containers and
//! builds every listed pipeline on all CPU cores directly into the PackStore
//! (`zstd-1` + `.amri`) / blob cache before launching the game.
//!
//! Uses `created::read_listed` streaming directly from `listed-pipelines` /
//! `listed-shaders` (mmap-backed, zero duplicate container copy).

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use super::make::Pending;

const STAMP: &str = "precompiled.txt";

pub struct Done {
    pub pipelines: usize,
    pub compiled: u64,
    pub cached: u64,
    pub seconds: f64,
    pub up_to_date: bool,
}

/// The translator's key and the host's blob folder (made with the host
/// device, which both depend on); `None` without a host device or cache.
pub fn key() -> Option<(String, String)> {
    crate::host::host()?;
    let folder = super::blobs::folder()?;
    Some((
        crate::shader_cache::key_hex(),
        folder.file_name()?.to_string_lossy().into_owned(),
    ))
}

/// Translates the shader containers `containers` into the cache on `jobs`
/// threads, with a progress bar; returns how many translated.
pub fn translate(containers: &[Vec<u8>], jobs: usize) -> usize {
    let next = AtomicUsize::new(0);
    let ok = AtomicUsize::new(0);
    let finished = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            bar(
                "shaders",
                containers.len(),
                || next.load(Relaxed).min(containers.len()),
                &finished,
                String::new,
            )
        });
        let workers: Vec<_> = (0..jobs)
            .map(|_| {
                s.spawn(|| {
                    while let Some(c) = containers.get(next.fetch_add(1, Relaxed)) {
                        if crate::shader_cache::translate_into_cache(c) {
                            ok.fetch_add(1, Relaxed);
                        }
                    }
                })
            })
            .collect();
        workers.into_iter().for_each(|w| drop(w.join()));
        finished.store(true, Relaxed);
    });
    ok.into_inner()
}

/// Makes the listed pipelines on `jobs` threads: compute first, then graphics
/// (or compute only with `used_only`). With `if_needed`, returns immediately
/// when `STAMP` matches this translator key, host blob folder, and mode.
pub fn pipelines(
    used_only: bool,
    if_needed: bool,
    jobs: usize,
    first: impl FnOnce(),
) -> Result<Done, String> {
    let began = Instant::now();
    super::blobs::wait_for_room();
    let (key, folder) = key().ok_or("no host device or no cache folder")?;
    let dir = super::blobs::dir().ok_or("no cache folder")?;
    let with_variant = super::created::quads();

    let mut compute_todo: Vec<Arc<Pending>> = Vec::new();
    let mut graphics_todo: Vec<Arc<Pending>> = Vec::new();
    let read = super::created::read_listed(dir, |pending| {
        let p = Arc::new(pending);
        if p.is_compute() {
            compute_todo.push(p.clone());
        } else if !used_only {
            if p.has_graphics() && with_variant.contains(p.key()) {
                graphics_todo.push(Arc::new(Pending::quad_of(&p)));
            }
            graphics_todo.push(p.clone());
        }
        p
    });
    let listed_total = match read {
        Ok(r) => {
            super::created::seed(r);
            compute_todo.len() + graphics_todo.len()
        }
        Err(e) => {
            eprintln!("precompile: could not read listed pipelines ({e}); only shader translations will run");
            0
        }
    };

    let stamp = format!(
        "translation {key}\nblobs {folder}\nlisted {listed_total}\nmode {}\n",
        if used_only { "used" } else { "all" }
    );
    eprintln!(
        "precompile: translation key {key}\nprecompile: blobs into {}",
        dir.join(&folder).display()
    );
    if if_needed
        && std::fs::read_to_string(dir.join(STAMP))
            .is_ok_and(|s| s == stamp || s.replace("mode all", "mode used") == stamp)
    {
        return Ok(Done {
            pipelines: 0,
            compiled: 0,
            cached: 0,
            seconds: 0.0,
            up_to_date: true,
        });
    }

    first();

    let mut todo = compute_todo;
    todo.append(&mut graphics_todo);
    if todo.is_empty() {
        eprintln!("precompile: no pipeline list yet (written by the first run of the game); only translations were made");
    }

    let [made0, loaded0, passed0] = counts();
    let next = AtomicUsize::new(0);
    let finished = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            bar(
                "pipelines",
                todo.len(),
                || next.load(Relaxed).min(todo.len()),
                &finished,
                || {
                    let [m, l, p] = counts();
                    format!(
                        "  compiled {}, from cache {}",
                        m - made0,
                        l - loaded0 + p - passed0
                    )
                },
            )
        });
        let workers: Vec<_> = (0..jobs)
            .map(|_| {
                s.spawn(|| {
                    while let Some(p) = todo.get(next.fetch_add(1, Relaxed)) {
                        p.make();
                    }
                })
            })
            .collect();
        workers.into_iter().for_each(|w| drop(w.join()));
        finished.store(true, Relaxed);
    });
    super::blobs::flush();
    super::shed_dxil();
    let [made, loaded, passed] = counts();
    if let Err(e) = std::fs::write(dir.join(STAMP), stamp) {
        eprintln!("precompile: {STAMP} not written: {e}");
    }
    Ok(Done {
        pipelines: todo.len(),
        compiled: made - made0,
        cached: loaded - loaded0 + passed - passed0,
        seconds: began.elapsed().as_secs_f64(),
        up_to_date: false,
    })
}

fn counts() -> [u64; 3] {
    use super::blobs::{LOADED, MADE, PASSED_OVER};
    [MADE.load(Relaxed), LOADED.load(Relaxed), PASSED_OVER.load(Relaxed)]
}

fn bar(
    what: &str,
    total: usize,
    done: impl Fn() -> usize,
    finished: &AtomicBool,
    extra: impl Fn() -> String,
) {
    let began = Instant::now();
    loop {
        let end = finished.load(Relaxed);
        let n = if end { total } else { done() };
        let secs = began.elapsed().as_secs_f64().max(0.001);
        let rate = n as f64 / secs;
        let left = if rate > 0.0 && total > n {
            (total - n) as f64 / rate
        } else {
            0.0
        };
        eprint!("\r{}", line(what, n, total, rate, left, &extra()));
        let _ = std::io::stderr().flush();
        if let Some(path) = std::env::var_os("LARP_PRECOMPILE_PROGRESS") {
            let _ = std::fs::write(
                path,
                format!("{what}\t{n}\t{total}\t{rate:.0}\t{}\t{}\n", left as u64, u8::from(end)),
            );
        }
        if end {
            eprintln!("");
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn line(what: &str, n: usize, total: usize, rate: f64, left: f64, extra: &str) -> String {
    const WIDTH: usize = 30;
    let filled = (n * WIDTH).checked_div(total).unwrap_or(WIDTH);
    let left = left as u64;
    format!(
        "{what:<9} [{}{}] {n}/{total}  {rate:.0}/s  ETA {}:{:02}:{:02}{extra}   ",
        "#".repeat(filled),
        ".".repeat(WIDTH - filled),
        left / 3600,
        left / 60 % 60,
        left % 60
    )
}

#[cfg(test)]
mod tests {
    use super::line;

    #[test]
    fn the_bar_reads() {
        assert_eq!(
            line("pipelines", 50, 200, 12.4, 3725.0, ", x"),
            "pipelines [#######.......................] 50/200  12/s  ETA 1:02:05, x   "
        );
        assert!(
            line("shaders", 0, 0, 0.0, 0.0, "")
                .contains("[##############################] 0/0")
        );
    }
}
