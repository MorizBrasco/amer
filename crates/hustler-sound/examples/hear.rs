//! Records what one program plays, and nothing else of the computer's, for comparing two versions of the game's sound:
//! `hear <process id> <seconds> <file.wav>`. It ends early when the program does.
//!
//! Windows is asked for the numbers it mixes with (floats). Asked for 16 bits it now and then handed out 10 ms of floats that nobody had made
//! 16 bits of: loud noise in the file that nobody had heard.
use std::error::Error;
use std::io::{Seek, SeekFrom, Write};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{BLOB, COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{CreateEventW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{IUnknown, Interface, Ref, implement};

const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
/// `WAVE_FORMAT_IEEE_FLOAT`.
const FLOATS: u16 = 3;

/// Says that Windows is through with making the recorder.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Made(Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Made_Impl {
    fn ActivateCompleted(&self, _: Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

/// What the process and those it started play.
fn client(process: u32) -> Result<IAudioClient, Box<dyn Error>> {
    let mut wanted = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let blob = BLOB { cbSize: size_of_val(&wanted) as u32, pBlobData: (&raw mut wanted).cast() };
    // (It points at `wanted`: nothing of it is to be freed.)
    let value = std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 { vt: VT_BLOB, Anonymous: PROPVARIANT_0_0_0 { blob }, ..Default::default() }),
        },
    });
    let (made, is_made) = channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Made(made).into();
    let mut result = windows::core::HRESULT(0);
    let mut client: Option<IUnknown> = None;
    // SAFETY: descriptions that live until the operation is over.
    unsafe {
        let operation = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*value), &handler)?;
        is_made.recv_timeout(Duration::from_secs(10))?;
        operation.GetActivateResult(&mut result, &mut client)?;
    }
    result.ok()?;
    Ok(client.ok_or("no recorder")?.cast()?)
}

fn header(samples: u32) -> Vec<u8> {
    let bytes = samples * u32::from(CHANNELS) * 2;
    let mut h = Vec::new();
    h.extend(b"RIFF");
    h.extend((36 + bytes).to_le_bytes());
    h.extend(b"WAVEfmt ");
    h.extend(16u32.to_le_bytes());
    h.extend(1u16.to_le_bytes());
    h.extend(CHANNELS.to_le_bytes());
    h.extend(RATE.to_le_bytes());
    h.extend((RATE * u32::from(CHANNELS) * 2).to_le_bytes());
    h.extend((CHANNELS * 2).to_le_bytes());
    h.extend(16u16.to_le_bytes());
    h.extend(b"data");
    h.extend(bytes.to_le_bytes());
    h
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, process, seconds, file] = &args[..] else { return Err("hear <process id> <seconds> <file.wav>".into()) };
    let (process, seconds) = (process.parse::<u32>()?, seconds.parse::<u64>()?);
    let mut out = std::io::BufWriter::new(std::fs::File::create(file)?);
    out.write_all(&header(0))?;
    let format = WAVEFORMATEX {
        wFormatTag: FLOATS,
        nChannels: CHANNELS,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * u32::from(CHANNELS) * 4,
        nBlockAlign: CHANNELS * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let (mut samples, mut gaps) = (0u32, 0u32);
    // (Samples that are no numbers, and those louder than the loudest.)
    let (mut none, mut over) = (0u64, 0u64);
    // SAFETY: Windows' own interfaces, used as they say; each buffer is read before it is given back.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let runs: HANDLE = OpenProcess(PROCESS_SYNCHRONIZE, false, process)?;
        let client = client(process)?;
        let ready = CreateEventW(None, false, false, None)?;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 2_000_000, 0, &format, None)?;
        client.SetEventHandle(ready)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        println!("listening to process {process}");
        let until = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < until && WaitForSingleObject(runs, 0) == WAIT_TIMEOUT {
            WaitForSingleObject(ready, 100);
            while capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let n = frames as usize * usize::from(CHANNELS);
                gaps += u32::from(flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0);
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    out.write_all(&vec![0; 2 * n])?;
                } else {
                    for i in 0..n {
                        let sample = data.cast::<f32>().add(i).read_unaligned();
                        none += u64::from(!sample.is_finite());
                        over += u64::from(sample.abs() > 1.0);
                        out.write_all(&((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())?;
                    }
                }
                capture.ReleaseBuffer(frames)?;
                samples += frames;
            }
        }
        client.Stop()?;
        let _ = CloseHandle(runs);
    }
    out.flush()?;
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&header(samples))?;
    out.flush()?;
    println!("{:.1} s in {file}, {gaps} gaps, {over} samples too loud, {none} that are no numbers", f64::from(samples) / f64::from(RATE));
    Ok(())
}
