use anyhow::{bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{InputCallbackInfo, Sample, SampleFormat, SizedSample, StreamConfig};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

pub const WHISPER_SAMPLE_RATE: u32 = 16_000;
const MIN_RECORDING_SAMPLES: usize = (WHISPER_SAMPLE_RATE as usize) / 5; // 200ms minimum

/// Convert interleaved multi-channel PCM samples into mono and resample to 16 kHz for Whisper.
pub fn to_mono_and_resample_16k(
    samples: &[f32],
    channels: u16,
    source_rate: u32,
) -> Vec<f32> {
    if samples.is_empty() || channels == 0 || source_rate == 0 {
        return Vec::new();
    }

    let ch = channels as usize;
    let mono: Vec<f32> = if ch == 1 {
        samples.to_vec()
    } else {
        samples
            .chunks_exact(ch)
            .map(|frame| frame.iter().sum::<f32>() / ch as f32)
            .collect()
    };

    if mono.is_empty() || source_rate == WHISPER_SAMPLE_RATE {
        return mono;
    }

    // Linear interpolation resampling to 16 kHz.
    // Simple and dependency-free; speech intelligibility for Whisper is preserved cleanly.
    let ratio = source_rate as f64 / WHISPER_SAMPLE_RATE as f64;
    let target_len = ((mono.len() as f64) / ratio).floor() as usize;
    if target_len == 0 {
        return Vec::new();
    }

    let mut resampled = Vec::with_capacity(target_len);
    for i in 0..target_len {
        let src_pos = (i as f64) * ratio;
        let idx = src_pos.floor() as usize;
        let frac = (src_pos - idx as f64) as f32;
        let s0 = mono[idx];
        let s1 = if idx + 1 < mono.len() {
            mono[idx + 1]
        } else {
            s0
        };
        resampled.push(s0 + (s1 - s0) * frac);
    }

    resampled
}

/// Compute root-mean-square amplitude of normalized f32 audio samples.
pub fn calculate_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
    (sum_sq / samples.len() as f32).sqrt()
}

/// Strip Whisper non-speech placeholder tags and normalize surrounding whitespace.
pub fn clean_transcript(raw: &str) -> String {
    let mut cleaned = raw.trim().to_string();
    let artifacts = [
        "[BLANK_AUDIO]",
        "[Silence]",
        "[silence]",
        "(silence)",
        "[inaudible]",
        "(inaudible)",
    ];
    for marker in artifacts {
        cleaned = cleaned.replace(marker, "");
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct CapturedAudio {
    samples: Vec<f32>,
    sample_rate: u32,
    channels: u16,
}

/// Active microphone recording session running on a dedicated OS thread.
/// Owning `cpal::Stream` on its own thread keeps this handle `Send + Sync` across `.await`.
pub struct RecordingHandle {
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<Result<CapturedAudio>>>,
}

impl RecordingHandle {
    /// Start capturing audio from the system's default microphone.
    pub fn start() -> Result<Self> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();

        let join_handle = std::thread::spawn(move || -> Result<CapturedAudio> {
            let host = cpal::default_host();
            let device = host
                .default_input_device()
                .context("No microphone / audio input device detected on this system")?;

            let supported_config = device
                .default_input_config()
                .context("Failed to query default microphone configuration")?;

            let sample_format = supported_config.sample_format();
            let config: StreamConfig = supported_config.into();
            let sample_rate = config.sample_rate;
            let channels = config.channels;

            let buffer = Arc::new(Mutex::new(Vec::<f32>::new()));
            let stream_res = match sample_format {
                SampleFormat::F32 => build_capture_stream::<f32>(&device, config, Arc::clone(&buffer)),
                SampleFormat::I16 => build_capture_stream::<i16>(&device, config, Arc::clone(&buffer)),
                SampleFormat::U16 => build_capture_stream::<u16>(&device, config, Arc::clone(&buffer)),
                other => Err(anyhow::anyhow!("Unsupported microphone sample format: {:?}", other)),
            };

            let stream = match stream_res {
                Ok(s) => s,
                Err(e) => {
                    let msg = format!("{}", e);
                    let _ = ready_tx.send(Err(anyhow::anyhow!("{}", msg)));
                    bail!("{}", msg);
                }
            };

            if let Err(e) = stream.play() {
                let msg = format!("Failed to start microphone stream: {}", e);
                let _ = ready_tx.send(Err(anyhow::anyhow!("{}", msg)));
                bail!("{}", msg);
            }

            let _ = ready_tx.send(Ok(()));

            while !stop_clone.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }

            drop(stream);

            let samples = buffer
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_default();

            Ok(CapturedAudio {
                samples,
                sample_rate,
                channels,
            })
        });

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop_flag,
                join_handle: Some(join_handle),
            }),
            Ok(Err(e)) => {
                let _ = join_handle.join();
                Err(e)
            }
            Err(_) => {
                let _ = join_handle.join();
                bail!("Audio recording thread terminated unexpectedly during startup")
            }
        }
    }

    /// Stop recording and return 16 kHz mono f32 samples ready for Whisper.
    pub fn stop(mut self) -> Result<Vec<f32>> {
        self.stop_flag.store(true, Ordering::Relaxed);
        let handle = self
            .join_handle
            .take()
            .context("Recording already stopped")?;

        let captured = handle
            .join()
            .map_err(|_| anyhow::anyhow!("Audio capture thread panicked"))??;

        Ok(to_mono_and_resample_16k(
            &captured.samples,
            captured.channels,
            captured.sample_rate,
        ))
    }
}

fn build_capture_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    buffer: Arc<Mutex<Vec<f32>>>,
) -> Result<cpal::Stream>
where
    T: Sample + SizedSample + 'static,
    f32: cpal::FromSample<T>,
{
    let err_fn = |err| {
        tracing::warn!("Microphone stream error: {}", err);
    };

    let stream = device
        .build_input_stream(
            config,
            move |data: &[T], _: &InputCallbackInfo| {
                if let Ok(mut guard) = buffer.lock() {
                    guard.extend(data.iter().map(|s| f32::from_sample(*s)));
                }
            },
            err_fn,
            None,
        )
        .context("Failed to build microphone input stream")?;

    Ok(stream)
}

/// Local offline Speech-to-Text engine backed by `whisper-rs`.
#[derive(Clone)]
pub struct WhisperTranscriber {
    ctx: Arc<WhisperContext>,
    language: String,
}

impl WhisperTranscriber {
    /// Load a GGML Whisper model file into memory once for low-latency transcription.
    pub fn new(model_path: &Path, language: impl Into<String>) -> Result<Self> {
        if !model_path.exists() {
            bail!(
                "Whisper model file not found at {:?}. Place a ggml Whisper model there (e.g. ggml-base.en.bin).",
                model_path
            );
        }

        let path_str = model_path
            .to_str()
            .context("Whisper model path is not valid UTF-8")?;

        let ctx = WhisperContext::new_with_params(path_str, WhisperContextParameters::default())
            .with_context(|| format!("Failed to load Whisper model from {:?}", model_path))?;

        Ok(Self {
            ctx: Arc::new(ctx),
            language: language.into(),
        })
    }

    /// Transcribe 16 kHz mono f32 audio into cleaned text.
    pub async fn transcribe(&self, audio_16k_mono: &[f32]) -> Result<String> {
        if audio_16k_mono.len() < MIN_RECORDING_SAMPLES {
            return Ok(String::new());
        }

        if calculate_rms(audio_16k_mono) < 0.001 {
            return Ok(String::new());
        }

        let ctx = Arc::clone(&self.ctx);
        let language = self.language.clone();
        let samples = audio_16k_mono.to_vec();

        tokio::task::spawn_blocking(move || -> Result<String> {
            let mut state = ctx
                .create_state()
                .context("Failed to create Whisper inference state")?;

            let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
            params.set_language(Some(&language));
            params.set_print_special(false);
            params.set_print_progress(false);
            params.set_print_realtime(false);
            params.set_print_timestamps(false);

            state
                .full(params, &samples)
                .context("Whisper transcription failed")?;

            let mut text = String::new();
            for segment in state.as_iter() {
                text.push_str(&segment.to_string());
            }

            Ok(clean_transcript(&text))
        })
        .await
        .context("Whisper worker task failed")?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_stereo_to_mono_and_resample_48k_to_16k() {
        // 1 second of 48 kHz stereo where left = 0.5, right = -0.5 -> mono = 0.0
        let mut stereo = Vec::with_capacity(48_000 * 2);
        for _ in 0..48_000 {
            stereo.push(0.5);
            stereo.push(-0.5);
        }

        let out = to_mono_and_resample_16k(&stereo, 2, 48_000);
        assert_eq!(out.len(), 16_000);
        assert!(out.iter().all(|v| v.abs() < 1e-6));
    }

    #[test]
    fn test_resample_preserves_dc_and_length() {
        let mono_44k = vec![0.25_f32; 44_100];
        let out = to_mono_and_resample_16k(&mono_44k, 1, 44_100);
        assert!((out.len() as isize - 16_000).abs() <= 1);
        assert!(out.iter().all(|v| (v - 0.25).abs() < 1e-5));
    }

    #[test]
    fn test_clean_transcript_removes_whisper_artifacts() {
        assert_eq!(clean_transcript("  [BLANK_AUDIO]  "), "");
        assert_eq!(
            clean_transcript("  Check   my battery   status (silence) "),
            "Check my battery status"
        );
    }
}
