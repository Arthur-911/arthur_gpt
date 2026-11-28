use crate::voice::{to_mono_and_resample_16k, WHISPER_SAMPLE_RATE};
use anyhow::{bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{InputCallbackInfo, Sample, SampleFormat, SizedSample, StreamConfig};
use earshot::Detector;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

const VAD_FRAME_SAMPLES: usize = 256; // 16 ms at 16,000 Hz
const VAD_FRAME_MS: u64 = 16;
const PRE_ROLL_FRAMES: usize = 25; // ~400 ms pre-roll so wake words aren't clipped
const ONSET_CONSECUTIVE_FRAMES: usize = 3; // ~48 ms speech required to trigger onset
const MAX_UTTERANCE_SECONDS: usize = 15;

/// Result of matching a transcribed utterance against configured wake words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeMatch {
    /// Transcript did not begin with any configured wake word.
    None,
    /// User spoke only the wake word (e.g. "Hey Arthur") with no command yet.
    WakeOnly,
    /// User combined the wake word and a command in one utterance.
    Command(String),
}

/// Configuration for Voice Activity Detection (VAD) utterance capture.
#[derive(Debug, Clone)]
pub struct VadConfig {
    pub threshold: f32,
    pub silence_ms: u64,
    pub max_utterance_secs: usize,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            threshold: 0.55,
            silence_ms: 900,
            max_utterance_secs: MAX_UTTERANCE_SECONDS,
        }
    }
}

/// Check if `transcript` starts with one of `wake_words` (case/punctuation-insensitive),
/// returning either `None`, `WakeOnly`, or `Command(remainder)`.
pub fn extract_wake_command(transcript: &str, wake_words: &[String]) -> WakeMatch {
    let trimmed = transcript.trim();
    if trimmed.is_empty() || wake_words.is_empty() {
        return WakeMatch::None;
    }

    // Build a normalized lowercase string where punctuation becomes spaces, while tracking
    // original byte offsets of each alphanumeric word so we can slice out the clean command.
    let mut word_spans: Vec<(String, usize, usize)> = Vec::new();
    let mut current = String::new();
    let mut start_byte = 0usize;

    for (idx, ch) in trimmed.char_indices() {
        if ch.is_alphanumeric() || ch == '\'' {
            if current.is_empty() {
                start_byte = idx;
            }
            for lc in ch.to_lowercase() {
                current.push(lc);
            }
        } else if !current.is_empty() {
            word_spans.push((std::mem::take(&mut current), start_byte, idx));
        }
    }
    if !current.is_empty() {
        word_spans.push((current, start_byte, trimmed.len()));
    }

    if word_spans.is_empty() {
        return WakeMatch::None;
    }

    // Sort wake phrases longest-first so "hey arthur" takes priority over "arthur".
    let mut candidates: Vec<Vec<String>> = wake_words
        .iter()
        .map(|w| {
            w.split_whitespace()
                .map(|part| {
                    part.chars()
                        .filter(|c| c.is_alphanumeric() || *c == '\'')
                        .flat_map(|c| c.to_lowercase())
                        .collect::<String>()
                })
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|parts| !parts.is_empty())
        .collect();

    candidates.sort_by_key(|b| std::cmp::Reverse(b.len()));

    // Ignore brief filler words at the start if present
    let start_word_idx = if matches!(word_spans[0].0.as_str(), "uh" | "um" | "er")
        && word_spans.len() > 1
    {
        1
    } else {
        0
    };

    for wake_parts in candidates {
        let end_idx = start_word_idx + wake_parts.len();
        if word_spans.len() < end_idx {
            continue;
        }

        let matched = word_spans[start_word_idx..end_idx]
            .iter()
            .zip(wake_parts.iter())
            .all(|((spoken, _, _), target)| spoken == target);

        if matched {
            let cut_byte = word_spans[end_idx - 1].2;
            let remainder = trimmed[cut_byte..]
                .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ':' | ';'))
                .trim();

            return if remainder.is_empty() {
                WakeMatch::WakeOnly
            } else {
                WakeMatch::Command(remainder.to_string())
            };
        }
    }

    WakeMatch::None
}

/// Listen on the default microphone using `earshot` neural VAD until a complete
/// speech utterance is detected and followed by trailing silence, then return
/// 16 kHz mono f32 samples ready for Whisper. Returns empty `Vec` if cancelled.
pub async fn capture_vad_utterance(
    vad_config: VadConfig,
    cancel_flag: Arc<AtomicBool>,
) -> Result<Vec<f32>> {
    tokio::task::spawn_blocking(move || capture_vad_utterance_blocking(&vad_config, &cancel_flag))
        .await
        .context("VAD capture worker task failed")?
}

fn capture_vad_utterance_blocking(
    vad_config: &VadConfig,
    cancel_flag: &AtomicBool,
) -> Result<Vec<f32>> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .context("No microphone / audio input device detected on this system")?;

    let supported_config = device
        .default_input_config()
        .context("Failed to query default microphone configuration")?;

    let sample_format = supported_config.sample_format();
    let config: StreamConfig = supported_config.into();
    let src_rate = config.sample_rate;
    let src_channels = config.channels;

    let (tx, rx) = mpsc::channel::<Vec<f32>>();

    let stream = match sample_format {
        SampleFormat::F32 => build_vad_stream::<f32>(&device, config, tx)?,
        SampleFormat::I16 => build_vad_stream::<i16>(&device, config, tx)?,
        SampleFormat::U16 => build_vad_stream::<u16>(&device, config, tx)?,
        other => bail!("Unsupported microphone sample format: {:?}", other),
    };

    stream
        .play()
        .context("Failed to start microphone stream for VAD")?;

    let mut detector = Detector::default();
    let mut pre_roll: VecDeque<[f32; VAD_FRAME_SAMPLES]> = VecDeque::with_capacity(PRE_ROLL_FRAMES);
    let mut pending_16k: Vec<f32> = Vec::new();
    let mut captured: Vec<f32> = Vec::new();

    let mut in_speech = false;
    let mut consecutive_speech = 0usize;
    let mut consecutive_silence = 0usize;

    let silence_frames_needed = (vad_config.silence_ms / VAD_FRAME_MS).max(10) as usize;
    let max_samples = vad_config.max_utterance_secs * WHISPER_SAMPLE_RATE as usize;

    loop {
        if cancel_flag.load(Ordering::Relaxed) {
            drop(stream);
            return Ok(Vec::new());
        }

        let raw_chunk = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(c) => c,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                bail!("Microphone audio stream disconnected unexpectedly");
            }
        };

        let chunk_16k = to_mono_and_resample_16k(&raw_chunk, src_channels, src_rate);
        if chunk_16k.is_empty() {
            continue;
        }
        pending_16k.extend_from_slice(&chunk_16k);

        while pending_16k.len() >= VAD_FRAME_SAMPLES {
            let mut frame = [0.0_f32; VAD_FRAME_SAMPLES];
            frame.copy_from_slice(&pending_16k[..VAD_FRAME_SAMPLES]);
            pending_16k.drain(..VAD_FRAME_SAMPLES);

            let score = detector.predict(frame.as_slice()).as_f32();
            let is_voice = score >= vad_config.threshold;

            if !in_speech {
                if pre_roll.len() == PRE_ROLL_FRAMES {
                    pre_roll.pop_front();
                }
                pre_roll.push_back(frame);

                if is_voice {
                    consecutive_speech += 1;
                    if consecutive_speech >= ONSET_CONSECUTIVE_FRAMES {
                        in_speech = true;
                        consecutive_silence = 0;
                        for old_frame in pre_roll.drain(..) {
                            captured.extend_from_slice(&old_frame);
                        }
                    }
                } else {
                    consecutive_speech = 0;
                }
            } else {
                captured.extend_from_slice(&frame);
                if is_voice {
                    consecutive_silence = 0;
                } else {
                    consecutive_silence += 1;
                }

                if consecutive_silence >= silence_frames_needed || captured.len() >= max_samples {
                    drop(stream);
                    return Ok(captured);
                }
            }
        }
    }
}

fn build_vad_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    tx: mpsc::Sender<Vec<f32>>,
) -> Result<cpal::Stream>
where
    T: Sample + SizedSample + 'static,
    f32: cpal::FromSample<T>,
{
    let err_fn = |err| {
        tracing::warn!("VAD microphone stream error: {}", err);
    };

    let stream = device
        .build_input_stream(
            config,
            move |data: &[T], _: &InputCallbackInfo| {
                let samples: Vec<f32> = data.iter().map(|s| f32::from_sample(*s)).collect();
                let _ = tx.send(samples);
            },
            err_fn,
            None,
        )
        .context("Failed to build VAD microphone input stream")?;

    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_test_wake_words() -> Vec<String> {
        vec![
            "hey arthur".to_string(),
            "ok arthur".to_string(),
            "arthur".to_string(),
        ]
    }

    #[test]
    fn test_wake_word_combined_command() {
        let words = default_test_wake_words();
        assert_eq!(
            extract_wake_command("Hey, Arthur! What is my battery status?", &words),
            WakeMatch::Command("What is my battery status?".to_string())
        );
        assert_eq!(
            extract_wake_command("Arthur check disk usage", &words),
            WakeMatch::Command("check disk usage".to_string())
        );
    }

    #[test]
    fn test_wake_word_only() {
        let words = default_test_wake_words();
        assert_eq!(extract_wake_command("Hey Arthur.", &words), WakeMatch::WakeOnly);
        assert_eq!(extract_wake_command("  uh, ok arthur! ", &words), WakeMatch::WakeOnly);
    }

    #[test]
    fn test_wake_word_no_match_and_boundary() {
        let words = default_test_wake_words();
        assert_eq!(
            extract_wake_command("How is the weather today?", &words),
            WakeMatch::None
        );
        assert_eq!(
            extract_wake_command("Arthurian legends are interesting", &words),
            WakeMatch::None
        );
    }

    #[test]
    fn test_earshot_detector_silent_frame() {
        let mut detector = Detector::default();
        let silence = [0.0_f32; VAD_FRAME_SAMPLES];
        let score = detector.predict(silence.as_slice()).as_f32();
        assert!(score < 0.5, "Silence frame should score below 0.5, got {}", score);
    }
}
