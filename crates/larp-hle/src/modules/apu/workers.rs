// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Dedicated Opus and convolution workers (`VODKA v0.7.1`).
//! `LARP_AUDIO_LOGICAL_CAP` limits pool sizing; `LARP_AUDIO_TIMING=1` instruments queue/work latency.

use std::sync::mpsc::{Sender, SyncSender, channel, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

fn timing_flag(value: Option<&str>) -> bool {
    value.is_some_and(|s| s.trim() == "1")
}

pub(crate) fn timing_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| timing_flag(std::env::var("LARP_AUDIO_TIMING").ok().as_deref()))
}

#[derive(Clone, Copy)]
pub(crate) enum Pool {
    Apu,
    Dsp,
}

impl Pool {
    fn count(self, logical: usize) -> usize {
        match self {
            Self::Apu => (logical / 4).clamp(1, 4),
            Self::Dsp => (logical / 8).clamp(1, 2),
        }
    }
}

struct Config {
    logical: usize,
    timing: bool,
}

impl Config {
    fn parse(available: usize, cap: Option<&str>, timing: bool) -> Self {
        let cap = cap
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|&n| n > 0);
        Self {
            logical: available.min(cap.unwrap_or(available)),
            timing,
        }
    }

    fn get() -> &'static Self {
        static CONFIG: OnceLock<Config> = OnceLock::new();
        CONFIG.get_or_init(|| {
            let available = std::thread::available_parallelism().map_or(4, |n| n.get());
            let cap = std::env::var("LARP_AUDIO_LOGICAL_CAP").ok();
            let config = Self::parse(available, cap.as_deref(), timing_enabled());
            if config.timing || cap.is_some() {
                tracing::info!(
                    available,
                    logical = config.logical,
                    apu = Pool::Apu.count(config.logical),
                    dsp = Pool::Dsp.count(config.logical),
                    timing = config.timing,
                    "audio: worker pool sizing"
                );
            }
            config
        })
    }
}

type Queues<J> = Vec<Mutex<Sender<J>>>;

pub(crate) enum Workers<J> {
    Plain(Queues<J>),
    Timed(Queues<(Instant, J)>),
}

impl<J: Send + 'static> Workers<J> {
    pub(crate) fn new(pool: Pool, run: impl Fn(J) + Copy + Send + 'static) -> Self {
        let config = Config::get();
        let count = pool.count(config.logical);
        let name = match pool {
            Pool::Apu => "apu",
            Pool::Dsp => "dsp",
        };
        if config.timing
            && let Some(tx) = reporter()
        {
            return Self::Timed(spawn(name, count, |worker| {
                let mut window = Window::default();
                move |(sent, job)| {
                    let start = Instant::now();
                    run(job);
                    if let Some(stats) = window.record(sent, start, Instant::now()) {
                        let _ = tx.try_send(Report::Worker(name, worker, stats));
                    }
                }
            }));
        }
        Self::Plain(spawn(name, count, |_| run))
    }

    /// Each stream maps consistently to one FIFO worker so its commands never reorder.
    pub(crate) fn send(&self, stream: usize, job: J) -> Result<(), J> {
        fn sender<J>(queues: &Queues<J>, stream: usize) -> std::sync::MutexGuard<'_, Sender<J>> {
            queues[stream % queues.len()]
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        }
        match self {
            Self::Plain(q) => sender(q, stream).send(job).map_err(|e| e.0),
            Self::Timed(q) => {
                let queue = sender(q, stream);
                let sent = Instant::now();
                queue.send((sent, job)).map_err(|e| e.0.1)
            }
        }
    }
}

fn spawn<J, F>(name: &'static str, count: usize, init: impl Fn(usize) -> F) -> Queues<J>
where
    J: Send + 'static,
    F: FnMut(J) + Send + 'static,
{
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    (0..count)
        .map(|i| {
            let (tx, rx) = channel();
            let mut run = init(i);
            std::thread::Builder::new()
                .name(format!("larp-{name}-{i}"))
                .spawn(move || {
                    crate::modules::placement::console_float_mode();
                    // SAFETY: this thread's own pseudo handle.
                    let raised =
                        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
                    if raised == 0 && Config::get().timing {
                        tracing::warn!(
                            pool = name,
                            worker = i,
                            "audio: could not raise worker priority"
                        );
                    }
                    while let Ok(job) = rx.recv() {
                        run(job);
                    }
                })
                .expect("audio worker thread");
            Mutex::new(tx)
        })
        .collect()
}

const INTERVAL: Duration = Duration::from_secs(5);
const REPORTS_PER_WORKER: usize = 60;
const SLOW: Duration = Duration::from_millis(5);

#[derive(Default)]
struct Stats {
    jobs: u64,
    elapsed: Duration,
    max_queue: Duration,
    max_work: Duration,
    max_total: Duration,
    slow_queue: u64,
    slow_work: u64,
}

#[derive(Default)]
struct Window {
    since: Option<Instant>,
    reports: usize,
    stats: Stats,
}

impl Window {
    fn record(&mut self, sent: Instant, start: Instant, done: Instant) -> Option<Stats> {
        if self.reports >= REPORTS_PER_WORKER {
            return None;
        }
        let queue = start.duration_since(sent);
        let work = done.duration_since(start);
        let s = &mut self.stats;
        s.jobs += 1;
        s.max_queue = s.max_queue.max(queue);
        s.max_work = s.max_work.max(work);
        s.max_total = s.max_total.max(done.duration_since(sent));
        s.slow_queue += u64::from(queue >= SLOW);
        s.slow_work += u64::from(work >= SLOW);
        let elapsed = done.duration_since(*self.since.get_or_insert(sent));
        if elapsed < INTERVAL {
            return None;
        }
        s.elapsed = elapsed;
        self.since = Some(done);
        self.reports += 1;
        Some(std::mem::take(s))
    }
}

enum Report {
    Worker(&'static str, usize, Stats),
}

fn reporter() -> Option<&'static SyncSender<Report>> {
    static REPORTER: OnceLock<Option<SyncSender<Report>>> = OnceLock::new();
    REPORTER
        .get_or_init(|| {
            let (tx, rx) = sync_channel::<Report>(4 * REPORTS_PER_WORKER);
            let started = std::thread::Builder::new()
                .name("larp-audio-timing".into())
                .spawn(move || {
                    while let Ok(Report::Worker(pool, worker, s)) = rx.recv() {
                        tracing::info!(
                            pool,
                            worker,
                            window_ms = s.elapsed.as_millis() as u64,
                            jobs = s.jobs,
                            max_queue_us = s.max_queue.as_micros() as u64,
                            max_work_us = s.max_work.as_micros() as u64,
                            max_total_us = s.max_total.as_micros() as u64,
                            queue_ge_5ms = s.slow_queue,
                            work_ge_5ms = s.slow_work,
                            "audio: worker timing since last report"
                        );
                    }
                });
            if let Err(error) = started {
                tracing::warn!(%error, "audio: timing reporter unavailable");
                return None;
            }
            Some(tx)
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_sizes_follow_host_unless_capped() {
        let sizes = |available, cap| {
            let n = Config::parse(available, cap, false).logical;
            (Pool::Apu.count(n), Pool::Dsp.count(n))
        };
        for (logical, expected) in [
            (1, (1, 1)),
            (7, (1, 1)),
            (8, (2, 1)),
            (12, (3, 1)),
            (15, (3, 1)),
            (16, (4, 2)),
            (64, (4, 2)),
        ] {
            assert_eq!(sizes(logical, None), expected);
        }
        assert_eq!(sizes(16, Some(" 8 ")), (2, 1));
        assert_eq!(sizes(8, Some("16")), (2, 1));
        for invalid in ["", "0", "-1", "bad"] {
            assert_eq!(sizes(16, Some(invalid)), (4, 2));
        }
    }

    #[test]
    fn both_modes_route_by_stream_and_return_unsent_job() {
        let (a, first) = channel();
        let (b, second) = channel();
        let plain = Workers::Plain(vec![Mutex::new(a), Mutex::new(b)]);
        let (a, timed_first) = channel();
        let (b, timed_second) = channel();
        let timed = Workers::Timed(vec![Mutex::new(a), Mutex::new(b)]);
        for pool in [&plain, &timed] {
            pool.send(3, 1).unwrap();
            pool.send(2, 2).unwrap();
            pool.send(3, 3).unwrap();
        }
        assert_eq!(first.try_recv().unwrap(), 2);
        assert_eq!(timed_first.try_recv().unwrap().1, 2);
        for expected in [1, 3] {
            assert_eq!(second.try_recv().unwrap(), expected);
            assert_eq!(timed_second.try_recv().unwrap().1, expected);
        }
        drop((first, timed_first));
        assert_eq!(plain.send(2, 4), Err(4));
        assert_eq!(timed.send(2, 4), Err(4));
    }
}
