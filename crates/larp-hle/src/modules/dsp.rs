// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Commands complete when submitted here.
//!
//! Mono 1024-sample convolution streams are computed on the CPU using
//! partitioned frequency-domain convolution ([`convolution`]) with a 1024-point
//! real-to-complex and complex-to-real FFT ([`fft`]). Unsupported stream kinds,
//! channel counts, or block sizes output silence.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

mod convolution;
mod fft;

use convolution::ConvolutionState;

use super::apu::workers::{Pool, Workers};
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
    submitted: u32,
    completed: u32,
    reserved: u32,
    result: HRESULT,
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<UnsafeCell<Status>>,
    id: u32,
    asynchronous: bool,
    blocks: Blocks,
    convolution: Mutex<Option<ConvolutionState>>,
}

const MAX_IN_FLIGHT: u32 = 2;
static LATE: AtomicU64 = AtomicU64::new(0);
static FULL: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct Blocks {
    state: Mutex<BlockState>,
    completed: Condvar,
}

#[derive(Default)]
struct BlockState {
    in_flight: u32,
    waiters: u32,
    spare: Option<Vec<f32>>,
}

impl Blocks {
    fn reserve(&self, copy: bool, ticket: u32) -> Option<Vec<f32>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let full = state.in_flight >= MAX_IN_FLIGHT;
        if full {
            state.waiters += 1;
            state = self
                .completed
                .wait_while(state, |s| s.in_flight >= MAX_IN_FLIGHT)
                .unwrap_or_else(|e| e.into_inner());
            state.waiters -= 1;
        }
        let late = state.in_flight != 0;
        state.in_flight += 1;
        let input = copy.then(|| state.spare.take().unwrap_or_default());
        drop(state);
        if full && FULL.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::warn!(
                "audio DSP: a block waited for room, {MAX_IN_FLIGHT} of its stream's blocks still in flight (said once)"
            );
        }
        if late && LATE.fetch_add(1, Ordering::Relaxed) < 5 {
            tracing::debug!(
                ticket,
                "audio DSP: block reserved while previous block still running"
            );
        }
        input
    }

    fn complete(&self, input: Option<Vec<f32>>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.spare.is_none() {
            state.spare = input;
        }
        state.in_flight -= 1;
        if state.waiters != 0 {
            self.completed.notify_all();
        }
    }

    fn drain(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.in_flight == 0 {
            return;
        }
        state.waiters += 1;
        let (mut state, timeout) = self
            .completed
            .wait_timeout_while(state, Duration::from_secs(5), |s| s.in_flight != 0)
            .unwrap_or_else(|e| e.into_inner());
        if timeout.timed_out() {
            let left = state.in_flight;
            drop(state);
            tracing::error!(
                left,
                "audio DSP: deactivate still waiting after 5 s for worker threads to drain"
            );
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state = self
                .completed
                .wait_while(guard, |s| s.in_flight != 0)
                .unwrap_or_else(|e| e.into_inner());
        }
        state.waiters -= 1;
    }
}

pub(crate) fn wait_until_none(count: &AtomicU32, what: &str) {
    let since = std::time::Instant::now();
    let mut said = false;
    while count.load(Ordering::Acquire) != 0 {
        if !said && since.elapsed() > Duration::from_secs(5) {
            said = true;
            tracing::error!(what, left = count.load(Ordering::Relaxed), "audio: still waiting after 5 s for worker threads to drain");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

struct Job {
    stream: *const Stream,
    input: Option<Vec<f32>>,
    title_input: *const f32,
    gains: [f32; 2],
    output: *mut f32,
    ticket: u32,
}

// SAFETY: stream outlives its blocks (deactivation drains `in_flight`), and
// `output` is the title's buffer for this block.
unsafe impl Send for Job {}

fn workers() -> &'static Workers<Job> {
    static WORKERS: OnceLock<Workers<Job>> = OnceLock::new();
    WORKERS.get_or_init(|| Workers::new(Pool::Dsp, run))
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
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`.
    let active = *unsafe { &*dsp }.active.lock().unwrap_or_else(|e| e.into_inner());
    if active != 0 {
        tracing::warn!(active, "audio DSP: disconnected with streams still active; keeping connection alive for them");
        return S_OK;
    }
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
    static IDS: AtomicU32 = AtomicU32::new(0);
    let async_mode = convolution.is_some() && reverb_enabled() && super::apu::asynchronous();
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(UnsafeCell::new(Status {
            submitted: 0,
            completed: 0,
            reserved: 0,
            result: S_OK,
        })),
        id: IDS.fetch_add(1, Ordering::Relaxed),
        asynchronous: async_mode,
        blocks: Blocks::default(),
        convolution: Mutex::new(convolution),
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(new.status.get().cast_const());
        stream.write(Box::into_raw(new));
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // Wait for any in-flight worker block before freeing the stream.
    // SAFETY: made by `XDspActivate`, not yet deactivated.
    unsafe { &(*stream).blocks }.drain();
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// Processes one block: mono 1024-sample convolution runs asynchronously on
/// high-priority DSP workers (`LARP_AUDIO_ASYNC`, default on) off the title's
/// mixer thread; unsupported modes write silence immediately.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (s, command) = unsafe { (&*stream, &*command) };
    let status = s.status.get();
    // SAFETY: only the submitting thread writes `submitted`.
    let next = unsafe { std::ptr::read_volatile(&raw const (*status).submitted) }.wrapping_add(1);
    let input = if s.asynchronous {
        let copy = !command.output.is_null() && !command.input.is_null();
        s.blocks.reserve(copy, next).map(|mut block| {
            // SAFETY: mono 1024-frame convolution input block.
            let raw = unsafe { std::slice::from_raw_parts(command.input, BLOCK_SIZE) };
            block.clear();
            block.extend_from_slice(raw);
            block
        })
    } else {
        None
    };
    let job = Job {
        stream: s,
        input,
        title_input: command.input,
        gains: command.gains,
        output: command.output,
        ticket: next,
    };
    // SAFETY: the status block is read by title code on other threads.
    unsafe { std::ptr::write_volatile(&raw mut (*status).submitted, next) };
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    if s.asynchronous {
        if let Err(job) = workers().send(s.id as usize, job) {
            run(job);
        }
    } else {
        run(job);
    }
    S_OK
}

fn run(job: Job) {
    let Job { stream, input, title_input, gains, output, ticket } = job;
    // SAFETY: stream outlives its blocks (deactivation drains `in_flight`).
    let s = unsafe { &*stream };
    let mut result = S_OK;
    if !output.is_null() {
        let mut conv = s.convolution.lock().unwrap_or_else(|e| e.into_inner());
        let inline;
        let given: Option<&[f32]> = match input.as_deref() {
            Some(copied) => Some(copied),
            None if !title_input.is_null() && conv.is_some() => {
                // Synchronous submission keeps the full input block live; copy before
                // borrowing `output` in case the title convolves in place.
                inline = unsafe { title_input.cast::<[f32; BLOCK_SIZE]>().read_unaligned() };
                Some(&inline)
            }
            None => None,
        };
        match (conv.as_mut(), given) {
            (Some(c), Some(in_slice)) => {
                // SAFETY: output holds one block and input is a private copy.
                let out_slice = unsafe { std::slice::from_raw_parts_mut(output, BLOCK_SIZE) };
                if reverb_enabled() {
                    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        c.process(in_slice, out_slice, gains);
                    }));
                    if ran.is_err() {
                        tracing::error!("audio DSP: convolution panicked; outputting silence and disabling stream reverb");
                        out_slice.fill(0.0);
                        *conv = None;
                        result = E_FAIL;
                    }
                } else {
                    dry_passthrough(in_slice, out_slice, gains);
                }
            }
            _ => {
                let samples = (s.frames * s.channels) as usize;
                // SAFETY: title's output buffer holds one block of the stream.
                unsafe { std::ptr::write_bytes(output, 0, samples) };
            }
        }
    }
    let status = s.status.get();
    // SAFETY: release fence ensures output samples are visible before `completed`.
    unsafe {
        std::ptr::write_volatile(&raw mut (*status).result, result);
        fence(Ordering::Release);
        std::ptr::write_volatile(&raw mut (*status).completed, ticket);
    }
    if s.asynchronous {
        s.blocks.complete(input);
    }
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
            assert_eq!(status.submitted, 1);
            assert_eq!(status.completed, 1);
            assert_eq!(status.result, S_OK);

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
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let completed = loop {
            // SAFETY: volatile poll matching the title's status block protocol.
            let c = unsafe { std::ptr::read_volatile(&raw const (*status_ptr).completed) };
            if c == ticket {
                fence(Ordering::Acquire);
                break c;
            }
            assert!(std::time::Instant::now() < deadline, "DSP ticket did not complete");
            std::thread::yield_now();
        };
        let status = unsafe { &*status_ptr };
        assert_eq!(
            (status.submitted, completed, status.result),
            (1, 1, S_OK)
        );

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
