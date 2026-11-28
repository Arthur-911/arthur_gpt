use anyhow::{bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, OutputCallbackInfo, Sample, SampleFormat, SizedSample, StreamConfig};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const DEFAULT_PIPER_SAMPLE_RATE: u32 = 22_050;

/// Read `audio.sample_rate` from a Piper `.onnx.json` sidecar file, or fall back to 22050 Hz.
pub fn read_piper_sample_rate(model_path: &Path) -> u32 {
    let json_path = PathBuf::from(format!("{}.json", model_path.display()));
    let Ok(content) = std::fs::read_to_string(&json_path) else {
        return DEFAULT_PIPER_SAMPLE_RATE;
    };
    parse_sample_rate_from_json(&content).unwrap_or(DEFAULT_PIPER_SAMPLE_RATE)
}

fn parse_sample_rate_from_json(json_str: &str) -> Option<u32> {
    let val: serde_json::Value = serde_json::from_str(json_str).ok()?;
    val.get("audio")?.get("sample_rate")?.as_u64().map(|r| r as u32)
}

/// Strip Markdown formatting so Piper speaks clean natural prose instead of symbols.
pub fn sanitize_for_speech(text: &str) -> String {
    let mut lines = Vec::new();
    let mut in_code_block = false;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_code_block = !in_code_block;
            continue;
        }
        if in_code_block || trimmed.is_empty() {
            continue;
        }

        // Remove heading hashes and leading bullet markers
        let mut line = trimmed.trim_start_matches('#').trim().to_string();
        if let Some(rest) = line.strip_prefix("- ") {
            line = rest.to_string();
        } else if let Some(rest) = line.strip_prefix("* ") {
            line = rest.to_string();
        }

        // Convert markdown links [label](url) -> label
        while let Some(open_br) = line.find('[') {
            if let Some(close_br) = line[open_br..].find("](") {
                let abs_close_br = open_br + close_br;
                if let Some(close_paren) = line[abs_close_br + 2..].find(')') {
                    let abs_close_paren = abs_close_br + 2 + close_paren;
                    let label = line[open_br + 1..abs_close_br].to_string();
                    line.replace_range(open_br..=abs_close_paren, &label);
                    continue;
                }
            }
            break;
        }

        // Remove inline formatting tokens
        let clean = line
            .replace("**", "")
            .replace("__", "")
            .replace(['`', '*'], "");

        let normalized = clean.split_whitespace().collect::<Vec<_>>().join(" ");
        if !normalized.is_empty() {
            lines.push(normalized);
        }
    }

    lines.join(". ")
}

/// Resample mono f32 audio to `dst_rate` and duplicate samples across `dst_channels`.
pub fn resample_and_expand_channels(
    mono: &[f32],
    src_rate: u32,
    dst_rate: u32,
    dst_channels: u16,
) -> Vec<f32> {
    if mono.is_empty() || src_rate == 0 || dst_rate == 0 || dst_channels == 0 {
        return Vec::new();
    }

    let ch = dst_channels as usize;
    let resampled_mono: Vec<f32> = if src_rate == dst_rate {
        mono.to_vec()
    } else {
        let ratio = src_rate as f64 / dst_rate as f64;
        let target_len = ((mono.len() as f64) / ratio).floor() as usize;
        if target_len == 0 {
            return Vec::new();
        }

        let mut out = Vec::with_capacity(target_len);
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
            out.push(s0 + (s1 - s0) * frac);
        }
        out
    };

    if ch == 1 {
        return resampled_mono;
    }

    let mut interleaved = Vec::with_capacity(resampled_mono.len() * ch);
    for sample in resampled_mono {
        for _ in 0..ch {
            interleaved.push(sample);
        }
    }
    interleaved
}

/// Local offline Text-to-Speech engine backed by Piper (`piper.exe` subprocess + ONNX voice).
#[derive(Clone)]
pub struct PiperTts {
    exe_path: PathBuf,
    model_path: PathBuf,
    sample_rate: u32,
}

impl PiperTts {
    /// Initialize Piper TTS after verifying that the binary and ONNX voice model exist.
    pub fn new(exe_path: &Path, model_path: &Path) -> Result<Self> {
        if !exe_path.exists() {
            bail!("Piper executable not found at {:?}", exe_path);
        }
        if !model_path.exists() {
            bail!("Piper ONNX voice model not found at {:?}", model_path);
        }

        let sample_rate = read_piper_sample_rate(model_path);

        Ok(Self {
            exe_path: exe_path.to_path_buf(),
            model_path: model_path.to_path_buf(),
            sample_rate,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Invoke `piper.exe --output_raw` to synthesize normalized mono f32 PCM samples.
    pub async fn synthesize_raw(&self, text: &str) -> Result<Vec<f32>> {
        let spoken = sanitize_for_speech(text);
        if spoken.is_empty() {
            return Ok(Vec::new());
        }

        let mut cmd = Command::new(&self.exe_path);
        cmd.arg("--model")
            .arg(&self.model_path)
            .arg("--output_raw")
            .arg("--quiet")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // Ensure Piper finds espeak-ng-data and adjacent ONNX runtime DLLs
        if let Some(parent) = self.exe_path.parent() {
            cmd.current_dir(parent);
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn Piper TTS at {:?}", self.exe_path))?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(spoken.as_bytes()).await?;
            stdin.shutdown().await?;
        }

        let output = child
            .wait_with_output()
            .await
            .context("Failed waiting for Piper TTS process")?;

        if !output.status.success() {
            let err_msg = String::from_utf8_lossy(&output.stderr);
            bail!("Piper TTS exited with {}: {}", output.status, err_msg.trim());
        }

        let samples: Vec<f32> = output
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| {
                let s = i16::from_le_bytes(pair);
                s as f32 / 32_768.0
            })
            .collect();

        Ok(samples)
    }

    /// Synthesize text and play it through the system's default audio output device.
    pub async fn speak(&self, text: &str) -> Result<()> {
        let mono_samples = self.synthesize_raw(text).await?;
        if mono_samples.is_empty() {
            return Ok(());
        }

        let src_rate = self.sample_rate;
        tokio::task::spawn_blocking(move || play_mono_samples(&mono_samples, src_rate))
            .await
            .context("Audio playback task failed")?
    }
}

fn play_mono_samples(mono: &[f32], src_rate: u32) -> Result<()> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .context("No audio output device (speakers/headphones) detected")?;

    let supported_config = device
        .default_output_config()
        .context("Failed to query default audio output configuration")?;

    let sample_format = supported_config.sample_format();
    let config: StreamConfig = supported_config.into();
    let dst_rate = config.sample_rate;
    let dst_channels = config.channels;

    let playback_samples = Arc::new(resample_and_expand_channels(
        mono,
        src_rate,
        dst_rate,
        dst_channels,
    ));
    if playback_samples.is_empty() {
        return Ok(());
    }

    let total_len = playback_samples.len();
    let cursor = Arc::new(AtomicUsize::new(0));

    let stream = match sample_format {
        SampleFormat::F32 => build_playback_stream::<f32>(
            &device,
            config,
            Arc::clone(&playback_samples),
            Arc::clone(&cursor),
        )?,
        SampleFormat::I16 => build_playback_stream::<i16>(
            &device,
            config,
            Arc::clone(&playback_samples),
            Arc::clone(&cursor),
        )?,
        SampleFormat::U16 => build_playback_stream::<u16>(
            &device,
            config,
            Arc::clone(&playback_samples),
            Arc::clone(&cursor),
        )?,
        other => bail!("Unsupported audio output sample format: {:?}", other),
    };

    stream.play().context("Failed to start audio playback stream")?;

    // Wait until all samples are pushed to the audio device, plus a brief hardware buffer drain.
    while cursor.load(Ordering::Acquire) < total_len {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    std::thread::sleep(std::time::Duration::from_millis(120));

    drop(stream);
    Ok(())
}

fn build_playback_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    samples: Arc<Vec<f32>>,
    cursor: Arc<AtomicUsize>,
) -> Result<cpal::Stream>
where
    T: Sample + SizedSample + FromSample<f32> + 'static,
{
    let err_fn = |err| {
        tracing::warn!("Audio playback stream error: {}", err);
    };

    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &OutputCallbackInfo| {
                let pos = cursor.load(Ordering::Acquire);
                if pos >= samples.len() {
                    data.fill(T::EQUILIBRIUM);
                    return;
                }

                let remaining = samples.len() - pos;
                let to_copy = data.len().min(remaining);
                for (dst, &src) in data[..to_copy].iter_mut().zip(&samples[pos..pos + to_copy]) {
                    *dst = T::from_sample(src);
                }
                if to_copy < data.len() {
                    data[to_copy..].fill(T::EQUILIBRIUM);
                }
                cursor.store(pos + to_copy, Ordering::Release);
            },
            err_fn,
            None,
        )
        .context("Failed to build audio output stream")?;

    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_for_speech_strips_markdown() {
        let md = "## Storage Summary\n- **Documents**: `5.25 MB`\nSee [notes](file:///tmp/notes.txt)\n```rust\nlet x = 1;\n```";
        let clean = sanitize_for_speech(md);
        assert_eq!(
            clean,
            "Storage Summary. Documents: 5.25 MB. See notes"
        );
    }

    #[test]
    fn test_resample_and_expand_channels_doubles_rate_and_stereo() {
        // 22050 Hz mono -> 44100 Hz stereo (2x samples * 2 channels = 4x len)
        let mono = vec![0.5_f32; 100];
        let out = resample_and_expand_channels(&mono, 22_050, 44_100, 2);
        assert_eq!(out.len(), 400);
        assert!(out.iter().all(|v| (v - 0.5).abs() < 1e-5));
    }

    #[test]
    fn test_parse_sample_rate_from_json() {
        let json = r#"{"audio":{"sample_rate":22050,"quality":"medium"}}"#;
        assert_eq!(parse_sample_rate_from_json(json), Some(22_050));
        assert_eq!(parse_sample_rate_from_json("{}"), None);
    }
}
