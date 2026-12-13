//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Convolution runs on a worker shared among streams, with each
//! stream's jobs dispatched to the same worker in submission order.
//!
//! Mono 1024-sample convolution streams are computed on the CPU using
//! partitioned frequency-domain convolution ([`convolution`]) with a 1024-point
//! real-to-complex and complex-to-real FFT ([`fft`]). Unsupported stream kinds,
//! channel counts, or block sizes output silence.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};

mod convolution;
mod fft;

use convolution::ConvolutionState;

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

const BLOCK_SIZE: usize = 1024;

/// Whether the CPU convolution reverb is enabled. Read once so the audio
/// command path does not query the process environment for every block.
fn reverb_enabled_value(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn reverb_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let enabled = reverb_enabled_value(std::env::var("LARP_DSP_REVERB").ok().as_deref());
        if !enabled {
            tracing::info!("audio DSP: CPU convolution reverb disabled; passing dry input through");
        }
        enabled
    })
}

/// Dry bypass for a convolution stream, preserving the DSP command's gain ramp.
fn dry_passthrough(input: &[f32], output: &mut [f32], gains: [f32; 2]) {
    let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
    for i in 0..BLOCK_SIZE {
        output[i] = input[i] * (gains[0] + gain_step * i as f32);
    }
}

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: AtomicU32,
    completed: AtomicU32,
    reserved: u32,
    result: AtomicI32,
}

pub struct Stream {
    dsp: *mut Dsp,
    work: Arc<ConvolutionWork>,
    worker: Option<Sender<WorkerCommand>>,
    submission: Mutex<()>,
}

type Block = [f32; BLOCK_SIZE];

struct ConvolutionWork {
    status: Status,
    samples: usize,
    has_convolution: bool,
    convolution: Mutex<Option<ConvolutionState>>,
    spare: Mutex<Option<Box<Block>>>,
}

struct Job {
    work: Arc<ConvolutionWork>,
    input: Option<Box<Block>>,
    output: *mut f32,
    gains: [f32; 2],
    ticket: u32,
}

// SAFETY: the job owns its snapshot of the input. The title keeps the output
// until the ticket completes, and deactivation drains the stream's worker.
unsafe impl Send for Job {}

enum WorkerCommand {
    Process(Job),
    Drain(Sender<()>),
}

fn worker_for_stream() -> Option<Sender<WorkerCommand>> {
    static WORKERS: OnceLock<Vec<Sender<WorkerCommand>>> = OnceLock::new();
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let workers = WORKERS.get_or_init(|| {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        let workers: Vec<_> = (0..(cpus / 8).clamp(1, 2))
            .filter_map(|index| {
                let (tx, rx) = mpsc::channel();
                let worker = std::thread::Builder::new()
                    .name(format!("larp-dsp-{index}"))
                    .spawn(move || {
                        super::audio_thread::configure_worker();
                        while let Ok(command) = rx.recv() {
                            match command {
                                WorkerCommand::Process(job) => job.run(),
                                WorkerCommand::Drain(done) => {
                                    let _ = done.send(());
                                }
                            }
                        }
                    });
                match worker {
                    Ok(_) => Some(tx),
                    Err(error) => {
                        tracing::warn!(%error, "audio DSP worker could not start");
                        None
                    }
                }
            })
            .collect();
        tracing::info!(workers = workers.len(), "audio DSP: convolution workers ready");
        workers
    });
    if workers.is_empty() {
        return None;
    }
    let index = NEXT.fetch_add(1, Ordering::Relaxed) % workers.len();
    Some(workers[index].clone())
}

impl Job {
    fn run(self) {
        if !self.output.is_null() {
            if let Some(input) = self.input.as_deref() {
                let mut convolution = self.work.convolution.lock().unwrap_or_else(|e| e.into_inner());
                // SAFETY: for a supported stream the title supplies a whole output block.
                // Input was copied on submission, so it may alias the output buffer.
                let output = unsafe { std::slice::from_raw_parts_mut(self.output, BLOCK_SIZE) };
                if let Some(convolution) = convolution.as_mut()
                    && reverb_enabled()
                {
                    convolution.process(input, output, self.gains);
                } else {
                    dry_passthrough(input, output, self.gains);
                }
            } else {
                // SAFETY: the title supplies a whole output block for this stream.
                unsafe { std::ptr::write_bytes(self.output, 0, self.work.samples) };
            }
        }
        if let Some(input) = self.input {
            *self.work.spare.lock().unwrap_or_else(|e| e.into_inner()) = Some(input);
        }
        self.work.status.result.store(S_OK, Ordering::Relaxed);
        self.work.status.completed.store(self.ticket, Ordering::Release);
    }
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected
    // once, after its streams.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    let convolution = ConvolutionState::from_desc(desc);
    let worker = if convolution.is_some() && reverb_enabled() && super::apu::asynchronous() {
        worker_for_stream()
    } else {
        None
    };
    tracing::debug!(asynchronous = worker.is_some(), "audio DSP stream scheduling");
    let new = Box::new(Stream {
        dsp,
        work: Arc::new(ConvolutionWork {
            status: Status {
                submitted: AtomicU32::new(0),
                completed: AtomicU32::new(0),
                reserved: 0,
                result: AtomicI32::new(S_OK),
            },
            samples: (desc.frames * desc.channels) as usize,
            has_convolution: convolution.is_some(),
            convolution: Mutex::new(convolution),
            spare: Mutex::new(None),
        }),
        worker,
        submission: Mutex::new(()),
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(&new.work.status);
        stream.write(Box::into_raw(new));
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    if let Some(worker) = &stream.worker {
        let (done, drained) = mpsc::channel();
        if worker.send(WorkerCommand::Drain(done)).is_ok() {
            let _ = drained.recv();
        }
    }
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// Queues mono convolution and publishes its ticket once the worker produces
/// output. Modes without convolution complete in the calling thread.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; both objects live throughout submission.
    let (stream, command) = unsafe { (&*stream, &*command) };
    let _submission = stream.submission.lock().unwrap_or_else(|e| e.into_inner());
    let status = &stream.work.status;
    let next = status.submitted.load(Ordering::Relaxed).wrapping_add(1);

    let input = if !command.input.is_null() && !command.output.is_null() && stream.work.has_convolution {
        let mut input = stream.work.spare.lock().unwrap_or_else(|e| e.into_inner())
            .take().unwrap_or_else(|| Box::new([0.0; BLOCK_SIZE]));
        // SAFETY: supported mono convolution input contains BLOCK_SIZE samples.
        unsafe { std::ptr::copy_nonoverlapping(command.input, input.as_mut_ptr(), BLOCK_SIZE) };
        Some(input)
    } else {
        None
    };
    let job = Job {
        work: Arc::clone(&stream.work),
        input,
        output: command.output,
        gains: command.gains,
        ticket: next,
    };
    status.submitted.store(next, Ordering::Release);
    if let Some(worker) = &stream.worker {
        if worker.send(WorkerCommand::Process(job)).is_err() {
            status.result.store(E_FAIL, Ordering::Relaxed);
            status.completed.store(next, Ordering::Release);
            return E_FAIL;
        }
    } else {
        job.run();
    }
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
pub(super) fn test_desc(kind: u32, frames: u32, channels: u32, ir: &[f32]) -> StreamDesc {
    StreamDesc {
        kind,
        options: 0,
        frames,
        channels,
        ir_floats: ir.len() as u32,
        ir: if ir.is_empty() {
            std::ptr::null()
        } else {
            ir.as_ptr()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::fft::{FFT_SIZE, IFFT_SCALE};
    use super::*;

    #[test]
    fn reverb_switch_defaults_on_and_accepts_off_values() {
        assert!(reverb_enabled_value(None));
        assert!(reverb_enabled_value(Some("1")));
        assert!(reverb_enabled_value(Some("true")));
        assert!(!reverb_enabled_value(Some("0")));
        assert!(!reverb_enabled_value(Some("off")));
        assert!(!reverb_enabled_value(Some(" false ")));
    }

    #[test]
    fn dry_bypass_preserves_input_and_gain_ramp() {
        let input = vec![1.0f32; BLOCK_SIZE];
        let mut output = vec![0.0f32; BLOCK_SIZE];
        dry_passthrough(&input, &mut output, [0.25, 0.75]);
        assert!((output[0] - 0.25).abs() < 1e-6);
        assert!((output[BLOCK_SIZE - 1] - (0.25 + 0.5 * 1023.0 / 1024.0)).abs() < 1e-6);
    }

    #[test]
    fn unsupported_modes_output_silence_and_publish_completion() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        let hr = XDspConnectWithMaximumStreamLimit(
            dsp_mem.as_mut_ptr().cast(),
            dsp_mem.len() as u32,
            1,
            4,
            2,
            &mut dsp,
        );
        assert_eq!(hr, S_OK);
        assert!(!dsp.is_null());

        let dummy_ir = vec![1.0f32; FFT_SIZE];
        for (kind, frames, channels, ir) in [
            (CONVOLUTION, BLOCK_SIZE as u32, 2, &[][..]),
            (CONVOLUTION, 0x200, 1, dummy_ir.as_slice()),
            (2, BLOCK_SIZE as u32, 1, &[][..]),
        ] {
            let desc = test_desc(kind, frames, channels, ir);
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);
            assert!(!status_ptr.is_null());
            assert!(!stream.is_null());

            let samples = (frames * channels) as usize;
            let input = vec![1.0f32; samples];
            let mut output = vec![1.0f32; samples + 16];
            let cmd = Command {
                gains: [1.0, 1.0],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0u32;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, 1);
            assert!(output[..samples].iter().all(|&s| s == 0.0));
            assert!(output[samples..].iter().all(|&s| s == 1.0));

            // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
            let status = unsafe { &*status_ptr };
            assert_eq!(status.submitted.load(Ordering::Relaxed), 1);
            assert_eq!(status.completed.load(Ordering::Acquire), 1);
            assert_eq!(status.result.load(Ordering::Relaxed), S_OK);

            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn active_mono_convolution_runs_through_submit_command() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                dsp_mem.as_mut_ptr().cast(),
                dsp_mem.len() as u32,
                1,
                4,
                2,
                &mut dsp,
            ),
            S_OK
        );

        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut status_ptr = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        let mut output = vec![0.0f32; BLOCK_SIZE];
        let cmd = Command {
            gains: [0.25, 0.75],
            input: input.as_ptr(),
            output: output.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0u32;
        assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
        assert_eq!(ticket, 1);

        // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
        let status = unsafe { &*status_ptr };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while status.completed.load(Ordering::Acquire) != ticket {
            assert!(std::time::Instant::now() < deadline, "DSP ticket did not complete");
            std::thread::yield_now();
        }
        assert_eq!(status.submitted.load(Ordering::Relaxed), ticket);
        assert_eq!(status.result.load(Ordering::Relaxed), S_OK);

        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let gain = 0.25 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
            let expected = 2.0
                * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos()
                * IFFT_SCALE
                * gain;
            assert!(
                (sample - expected).abs() < 1e-5,
                "sample {i}: {sample} vs {expected}"
            );
        }

        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }
}

/// Sizes and offsets matching GDK `xdspaudio.h`.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(StreamDesc, 28, {
            kind: 0,
            options: 4,
            frames: 8,
            channels: 12,
            ir_floats: 16,
            ir: 20,
        });
        assert_layout!(Status, 16, {
            submitted: 0,
            completed: 4,
            reserved: 8,
            result: 12,
        });
        assert_layout!(Command, 32, {
            gains: 0,
            input: 8,
            output: 16,
            reserved: 24,
        });
    }
}
