//! Microphone capture for aqelio (cpal → f32 mono at device rate).
//!
//! Two modes:
//! - [`record_until_enter`] — blocking CLI capture (M0).
//! - [`Recorder`] — persistent, gateable stream for the daemon: the stream
//!   stays warm (keepMicrophoneReady) and `begin()/end()` delimit a session.

use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

use aqelio_core::resample::resample;

/// Sample rate SenseVoice expects.
pub const TARGET_RATE: u32 = 16_000;
pub const MAX_RECORDING_DURATION: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub struct InputDeviceInfo {
    pub name: String,
    pub is_default: bool,
}

/// The cpal backend actually used (alsa / pipewire / …).
pub fn backend_name() -> String {
    cpal::default_host().id().name().to_string()
}

fn device_name(d: &cpal::Device) -> String {
    d.description()
        .map(|desc| desc.name().to_string())
        .unwrap_or_else(|_| "(unknown device)".to_string())
}

fn has_input(d: &cpal::Device) -> bool {
    d.supported_input_configs()
        .map(|mut i| i.next().is_some())
        .unwrap_or(false)
}

pub fn list_input_devices() -> Result<Vec<InputDeviceInfo>> {
    let host = cpal::default_host();
    let default_name = host.default_input_device().map(|d| device_name(&d));
    let mut out = Vec::new();
    for d in host.input_devices().context("enumerate input devices")? {
        if !has_input(&d) {
            continue;
        }
        let name = device_name(&d);
        let is_default = default_name.as_deref() == Some(name.as_str());
        out.push(InputDeviceInfo { name, is_default });
    }
    Ok(out)
}

fn pick_device(wanted: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    let Some(sub) = wanted else {
        return host
            .default_input_device()
            .context("no default input device — is PipeWire/ALSA running?");
    };
    let lower = sub.to_lowercase();
    let mut hits: Vec<cpal::Device> = host
        .input_devices()
        .context("enumerate input devices")?
        .filter(|d| has_input(d) && device_name(d).to_lowercase().contains(&lower))
        .collect();
    match hits.len() {
        0 => bail!("no input device matching '{sub}' (see `aqelio devices`)"),
        1 => Ok(hits.pop().unwrap()),
        n => {
            let chosen = hits.pop().unwrap();
            eprintln!(
                "[aqelio] {n} devices match '{sub}', using '{}' (others: {})",
                device_name(&chosen),
                hits.iter().map(device_name).collect::<Vec<_>>().join(", ")
            );
            Ok(chosen)
        }
    }
}

/// One capture result: mono f32 samples at the device's native rate.
pub struct Recording {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl Recording {
    pub fn duration_secs(&self) -> f32 {
        self.samples.len() as f32 / self.sample_rate.max(1) as f32
    }

    /// Resample to SenseVoice's expected 16 kHz mono.
    pub fn to_16k(&self) -> Vec<f32> {
        resample(&self.samples, self.sample_rate, TARGET_RATE)
    }
}

/// Shared state between the capture callback and the controlling thread.
/// The callback always feeds RMS; it only appends to `buf` while `gate` is set.
#[derive(Clone, Default)]
struct CapShared {
    gate: Arc<AtomicBool>,
    buf: Arc<Mutex<Vec<f32>>>,
    rms: Arc<AtomicU32>, // latest mono RMS as f32 bits
    fault: Arc<OnceLock<cpal::Error>>,
}

impl CapShared {
    fn push(&self, mono: impl Iterator<Item = f32>, max_samples: usize) {
        if !self.gate.load(Ordering::Relaxed) {
            return;
        }
        let mut sink = self.buf.lock().expect("capture mutex poisoned");
        if !self.gate.load(Ordering::Relaxed) {
            return;
        }
        let mut sumsq = 0f64;
        let mut n = 0usize;
        for s in mono.take(max_samples.saturating_sub(sink.len())) {
            let s = s.clamp(-1.0, 1.0);
            sumsq += (s as f64) * (s as f64);
            n += 1;
            sink.push(s);
        }
        if n > 0 {
            let rms = (sumsq / n as f64).sqrt() as f32;
            // smooth toward the new value so the glow doesn't flicker
            let prev = f32::from_bits(self.rms.load(Ordering::Relaxed));
            let next = prev * 0.6 + rms * 0.4;
            self.rms.store(next.to_bits(), Ordering::Relaxed);
        }
    }
}

fn attach<T>(device: &cpal::Device, config: &StreamConfig, shared: CapShared) -> Result<Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels.max(1));
    let max_samples = config.sample_rate as usize * MAX_RECORDING_DURATION.as_secs() as usize;
    let fault = shared.fault.clone();
    let owner = std::thread::current();
    let on_data = move |data: &[T], _info: &cpal::InputCallbackInfo| {
        if channels == 1 {
            shared.push(data.iter().map(|&s| s.to_sample::<f32>()), max_samples);
        } else {
            shared.push(data.chunks(channels).map(|frame| {
                let sum: f32 = frame.iter().map(|&s| s.to_sample::<f32>()).sum();
                sum / frame.len() as f32
            }), max_samples);
        }
    };
    device
        .build_input_stream(
            config.clone(),
            on_data,
            move |error| {
                use cpal::ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
                if !matches!(error.kind(), DeviceChanged | RealtimeDenied | Xrun)
                    && fault.set(error).is_ok()
                {
                    owner.unpark();
                }
            },
            None,
        )
        .map_err(Into::into)
}

/// Build and play a capture stream for the chosen device, returning it with
/// its name and rate. The caller must keep the [`Stream`] alive.
fn open_stream(wanted: Option<&str>, shared: CapShared) -> Result<(Stream, String, u32)> {
    let device = pick_device(wanted)?;
    let name = device_name(&device);
    let cfg = device
        .default_input_config()
        .context("query device default input config")?;
    let sample_rate = cfg.sample_rate();
    let stream_config = StreamConfig {
        channels: cfg.channels(),
        sample_rate: cfg.sample_rate(),
        buffer_size: cpal::BufferSize::Default,
    };
    let stream = match cfg.sample_format() {
        SampleFormat::I8 => attach::<i8>(&device, &stream_config, shared)?,
        SampleFormat::U8 => attach::<u8>(&device, &stream_config, shared)?,
        SampleFormat::I16 => attach::<i16>(&device, &stream_config, shared)?,
        SampleFormat::I32 => attach::<i32>(&device, &stream_config, shared)?,
        SampleFormat::F32 => attach::<f32>(&device, &stream_config, shared)?,
        SampleFormat::F64 => attach::<f64>(&device, &stream_config, shared)?,
        other => bail!("unsupported sample format {other:?}"),
    };
    stream.play().context("start capture stream")?;
    Ok((stream, name, sample_rate))
}

/// A persistent, warm capture stream for the daemon. The cpal stream lives on
/// a private thread; `begin`/`end`/`cancel` delimit a recording session
/// without tearing the stream down (keeps the mic warm → no clipped onsets).
pub struct Recorder {
    shared: CapShared,
    rate: u32,
    name: String,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Recorder {
    /// Open the device and keep the stream running. Errors if the device
    /// can't be opened (the caller can retry / fall back to the default).
    pub fn open(wanted: Option<&str>) -> Result<Recorder> {
        let shared = CapShared::default();
        let (tx, rx) = mpsc::channel::<Result<(String, u32)>>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let sh = shutdown.clone();
        let want = wanted.map(|s| s.to_string());
        let shared_in_thread = shared.clone();
        let thread = std::thread::spawn(move || {
            match open_stream(want.as_deref(), shared_in_thread.clone()) {
                Ok((stream, name, rate)) => {
                    let _ = tx.send(Ok((name, rate)));
                    while !sh.load(Ordering::Relaxed) && shared_in_thread.fault.get().is_none() {
                        std::thread::park();
                    }
                    drop(stream);
                    if let Some(error) = shared_in_thread.fault.get() {
                        eprintln!("[aqelio] capture stopped: {error}");
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            }
        });
        let (name, rate) = rx
            .recv()
            .map_err(|_| anyhow::anyhow!("capture thread died"))??;
        Ok(Self {
            shared,
            rate,
            name,
            shutdown,
            thread: Some(thread),
        })
    }

    pub fn device_name(&self) -> &str {
        &self.name
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn fault(&self) -> Option<cpal::Error> {
        self.shared.fault.get().cloned()
    }

    pub fn rms(&self) -> f32 {
        f32::from_bits(self.shared.rms.load(Ordering::Relaxed))
    }

    pub fn is_recording(&self) -> bool {
        self.shared.gate.load(Ordering::Relaxed)
    }

    /// Begin a session: drop any stale audio, start filling the buffer.
    pub fn begin(&self) {
        let mut buf = self.shared.buf.lock().expect("capture mutex poisoned");
        buf.clear();
        self.shared.rms.store(0, Ordering::Relaxed);
        self.shared.gate.store(true, Ordering::Relaxed);
    }

    /// End a session and return the captured audio (mono at the device rate).
    pub fn end(&self) -> Recording {
        self.shared.gate.store(false, Ordering::Relaxed);
        let samples = std::mem::take(&mut *self.shared.buf.lock().expect("capture mutex poisoned"));
        Recording {
            samples,
            sample_rate: self.rate,
        }
    }

    /// Abort a session, discarding audio (short-tap / cancel).
    pub fn cancel(&self) {
        self.shared.gate.store(false, Ordering::Relaxed);
        self.shared
            .buf
            .lock()
            .expect("capture mutex poisoned")
            .clear();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

/// Record from the (selected) default input device until Enter/EOF on stdin.
/// Downmixes to mono in the audio callback; caller picks the rate.
pub fn record_until_enter(wanted: Option<&str>) -> Result<Recording> {
    let recorder = Recorder::open(wanted)?;
    recorder.begin();
    eprintln!(
        "[aqelio] recording from '{}' @ {} Hz — press Enter to stop",
        recorder.device_name(),
        recorder.sample_rate()
    );

    let mut stdin = io::stdin().lock();
    // Poll before reading so a quiet terminal cannot hold the microphone open.
    let mut input = libc::pollfd { fd: stdin.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let deadline = Instant::now() + MAX_RECORDING_DURATION;
    let mut bytes = [0u8; 1024];
    loop {
        if let Some(error) = recorder.fault() {
            return Err(error).context("capture stopped before recording finished");
        }
        if Instant::now() >= deadline {
            eprintln!("[aqelio] reached the recording time limit");
            break;
        }
        // SAFETY: input is one initialized descriptor, written only by this call.
        match unsafe { libc::poll(&mut input, 1, 250) } {
            0 => continue,
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error).context("wait for stdin (Enter to stop)");
            }
            _ => {}
        }
        match stdin.read(&mut bytes) {
            Ok(0) => break,
            Ok(n) if bytes[..n].iter().any(|byte| matches!(byte, b'\n' | b'\r')) => break,
            Ok(_) => {}
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e).context("read stdin (Enter to stop)"),
        }
    }

    let recording = recorder.end();
    if let Some(error) = recorder.fault() {
        return Err(error).context("capture stopped before recording finished");
    }
    Ok(recording)
}
