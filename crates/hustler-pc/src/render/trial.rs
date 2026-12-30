//! A trial of what is kept of pipelines (`docs/PC_RENDER.md`, "Pipelines before play"; `LARP_PC_RENDER_TRY=<folder>`).
//!
//! A pipeline that is on disk should take two thousandths of a second. In play some took the driver a hundred times that, and threads of its own
//! compiled on behind for minutes. A trial makes pipelines the game drew with, one after the other, and writes down what each took, how long the
//! driver goes on by itself afterwards, and what it then has to keep of them ([`KEPT`]); the next trial can begin with that (`LARP_PC_RENDER_TRY_FROM`).
//! The process ends behind it: the game does not run.
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12PipelineLibrary1;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::core::{HSTRING, Interface};

use super::ahead::{Wanted, in_order};
use super::compiled::Name;
use super::{created, driver};
use super::pipelines::{Pipelines, Trial, blob};

const FOLDER: &str = "LARP_PC_RENDER_TRY";
/// The file of another trial to take what is kept from.
const FROM: &str = "LARP_PC_RENDER_TRY_FROM";
/// The driver's own threads are waited for this long.
const PATIENCE: Duration = Duration::from_secs(1200);
/// So many pipelines, spread over all that were drawn with.
const MOST: &str = "LARP_PC_RENDER_TRY_MOST";
/// `<from>-<to>`: these of all pipelines, in the order they are compiled in before play, on all threads; not some of what was drawn with on one.
const PART: &str = "LARP_PC_RENDER_TRY_PART";
/// `0`: does not wait for the driver's own threads.
const WAITS: &str = "LARP_PC_RENDER_TRY_WAITS";
/// `write`: puts all of them into a library of Direct3D's as well; else the file of one to take them from.
const LIBRARY: &str = "LARP_PC_RENDER_TRY_LIBRARY";
const LIST: &str = "trial.csv";
/// Each: its name (16 bytes), its length (8) and what the driver has of it.
const KEPT: &str = "trial.kept";
/// What this process has in ordinary memory of its own, and all that is mapped for it now, in MiB.
fn memory() -> (u64, u64) {
    let mut of = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: a plain question into our own structure.
    let _ = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut of).cast::<PROCESS_MEMORY_COUNTERS>(), size) };
    (of.PrivateUsage as u64 >> 20, of.WorkingSetSize as u64 >> 20)
}

fn read(path: &Path) -> std::io::Result<HashMap<Name, Vec<u8>>> {
    let all = std::fs::read(path)?;
    let (mut rest, mut of) = (&all[..], HashMap::new());
    while let Some((head, behind)) = rest.split_at_checked(24) {
        let name = Name::from_le_bytes(head[..16].try_into().expect("sixteen bytes"));
        let len = u64::from_le_bytes(head[16..].try_into().expect("eight bytes")) as usize;
        let Some((bytes, behind)) = behind.split_at_checked(len) else { break };
        of.insert(name, bytes.to_vec());
        rest = behind;
    }
    Ok(of)
}

/// Whether this process is there for a trial; then it is over behind this.
pub(super) fn asked(pipelines: &Pipelines, drawn: &[Wanted], lists: &[PathBuf], threads: usize) -> Option<Result<(), String>> {
    let folder = std::env::var_os(FOLDER)?;
    let part = std::env::var(PART).ok().and_then(|part| {
        let (from, to) = part.split_once('-')?;
        Some(from.trim().parse::<usize>().ok()?..to.trim().parse::<usize>().ok()?)
    });
    let Some(part) = part else { return Some(run(pipelines, drawn, None, Path::new(&folder))) };
    let all = lists.iter().flat_map(|list| created::pipelines(list).unwrap_or_default()).collect();
    let order: Vec<Wanted> = in_order(all, drawn.to_vec()).into_iter().skip(part.start).take(part.len()).map(|(_, of)| of).collect();
    Some(run(pipelines, &order, Some(threads), Path::new(&folder)))
}

/// `threads`: many at the same time, and none of them stays (there may be too many for the memory).
fn run(pipelines: &Pipelines, drawn: &[Wanted], threads: Option<usize>, folder: &Path) -> Result<(), String> {
    let of = |e: std::io::Error| format!("{}: {e}", folder.display());
    let from = std::env::var_os(FROM).map(|file| read(Path::new(&file)).map_err(of)).transpose()?;
    let most = std::env::var(MOST).ok().and_then(|n| n.trim().parse::<usize>().ok()).unwrap_or(1000);
    let these: Vec<&Wanted> = drawn.iter().step_by(drawn.len().div_ceil(most.max(1)).max(1)).collect();
    let asked = std::env::var(LIBRARY).ok();
    let device = pipelines.device().cast::<windows::Win32::Graphics::Direct3D12::ID3D12Device1>().map_err(|e| e.to_string())?;
    let library = |bytes: &[u8]| {
        // SAFETY: the bytes live longer than what is made of them.
        unsafe { device.CreatePipelineLibrary::<ID3D12PipelineLibrary1>(bytes) }.map_err(|e| format!("a library: {e}"))
    };
    let bytes = asked.as_ref().filter(|file| *file != "write").map(|file| std::fs::read(file).map_err(of)).transpose()?;
    let opened = Instant::now();
    let given = bytes.as_deref().map(library).transpose()?;
    if let Some(bytes) = &bytes {
        tracing::info!("PC renderer: a trial: a library of {} MiB opened in {:.1} ms", bytes.len() >> 20, opened.elapsed().as_secs_f64() * 1000.0);
    }
    let first = memory();
    let (before, began) = (driver::behind(), Instant::now());
    let behind = || driver::behind().saturating_sub(before);
    let (made, next) = (Mutex::new(Vec::new()), AtomicUsize::new(0));
    let stay = threads.is_none();
    std::thread::scope(|scope| {
        for _ in 0..threads.unwrap_or(1).max(1) {
            scope.spawn(|| {
                loop {
                    let n = next.fetch_add(1, Relaxed);
                    let Some((p, quad)) = these.get(n) else { break };
                    match pipelines.trial(p, *quad, from.as_ref(), given.as_ref()) {
                        Ok(one) => {
                            let one = if stay { one } else { Trial { state: None, given: None, ..one } };
                            made.lock().unwrap_or_else(|e| e.into_inner()).push(one);
                        }
                        Err(why) => tracing::warn!(why, "a trial"),
                    }
                    if n % 10_000 == 9_999 {
                        let (now, first) = (behind().as_secs_f64(), began.elapsed().as_secs_f64());
                        tracing::info!("PC renderer: a trial: {} made after {first:.0} s, {now:.0} s of the driver's threads; {} MiB of its own", n + 1, memory().0);
                    }
                }
            });
        }
    });
    let made: Vec<Trial> = made.into_inner().unwrap_or_else(|e| e.into_inner());
    let front = began.elapsed();
    let meanwhile = behind();
    if std::env::var(WAITS).map_or(true, |v| v.trim() != "0") {
        driver::quiet(&mut |_| began.elapsed() < PATIENCE);
    }
    let whole = behind();
    let last = memory();
    tracing::info!("PC renderer: a trial: memory of its own {} MiB, {} before; mapped {}, {} before", last.0, first.0, last.1, first.1);
    tracing::info!(
        "PC renderer: a trial: {} pipelines in {:.1} s, {:.1} s of them making; the driver's own threads took {:.1} s meanwhile, {:.1} s until they \
         were done, {:.1} s after the beginning",
        made.len(),
        front.as_secs_f64(),
        made.iter().map(|t| t.took.as_secs_f64()).sum::<f64>(),
        meanwhile.as_secs_f64(),
        whole.as_secs_f64(),
        began.elapsed().as_secs_f64()
    );
    if asked.as_deref() == Some("write") {
        let all = library(&[])?;
        let began = Instant::now();
        let mut refused = 0;
        for t in &made {
            // SAFETY: a pipeline that lives.
            refused += usize::from(unsafe { all.StorePipeline(&HSTRING::from(format!("{:032x}", t.name)), t.state.as_ref()) }.is_err());
        }
        // SAFETY: room of the size it says.
        let bytes = unsafe {
            let mut bytes = vec![0; all.GetSerializedSize()];
            all.Serialize(&mut bytes).map_err(|e| format!("a library: {e}"))?;
            bytes
        };
        tracing::info!("PC renderer: a trial: a library of {} MiB in {:.1} s, {refused} refused", bytes.len() >> 20, began.elapsed().as_secs_f64());
        std::fs::write(folder.join("trial.library"), bytes).map_err(of)?;
    }
    tracing::info!("PC renderer: a trial: the driver and Windows keep things in: {}", driver::files().join("; "));
    let mut list = String::from("number,milliseconds,kept,keeps,same,programs\n");
    let mut kept = std::io::BufWriter::new(std::fs::File::create(folder.join(KEPT)).map_err(of)?);
    for (n, t) in made.iter().enumerate() {
        let now = t.state.as_ref().and_then(|state| blob(state).ok()).unwrap_or_default();
        let same = t.given.as_ref().is_some_and(|given| *given == now);
        let given = t.given.as_ref().map_or(0, Vec::len);
        let _ = writeln!(list, "{n},{:.2},{given},{},{same},{}", t.took.as_secs_f64() * 1000.0, now.len(), t.programs);
        [&t.name.to_le_bytes()[..], &(now.len() as u64).to_le_bytes(), &now].into_iter().try_for_each(|part| kept.write_all(part)).map_err(of)?;
    }
    kept.flush().map_err(of)?;
    std::fs::write(folder.join(LIST), list).map_err(of)
}
