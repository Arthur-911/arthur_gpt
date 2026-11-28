use anyhow::Result;
use arthur_core::config::Config;
use arthur_core::create_default_brain;
use arthur_core::permissions::{Confirmer, InputSource, OutputSink};
use arthur_core::tts::PiperTts;
use arthur_core::vad::{capture_vad_utterance, extract_wake_command, VadConfig, WakeMatch};
use arthur_core::voice::{RecordingHandle, WhisperTranscriber};
use async_trait::async_trait;
use rustyline::error::ReadlineError;
use rustyline::DefaultEditor;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub struct CliConfirmer;

#[async_trait]
impl Confirmer for CliConfirmer {
    async fn confirm(&self, action: &str, details: &str) -> Result<bool> {
        println!("\n[ACTION REQUIRES CONFIRMATION]");
        println!("Action : {}", action);
        println!("Details:\n{}", details);
        print!("Proceed with this operation? [y/N]: ");
        io::stdout().flush()?;

        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        let trimmed = input.trim();
        let confirmed = trimmed.eq_ignore_ascii_case("y") || trimmed.eq_ignore_ascii_case("yes");

        if confirmed {
            println!("Operation confirmed by user.\n");
        } else {
            println!("Operation cancelled by user.\n");
        }

        Ok(confirmed)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputMode {
    Text,
    PushToTalk,
    WakeWord,
}

pub struct CliInputSource {
    rl: Arc<Mutex<DefaultEditor>>,
    transcriber: Option<Arc<WhisperTranscriber>>,
    mode: InputMode,
    speak_enabled: Arc<AtomicBool>,
    tts_available: bool,
    wake_words: Vec<String>,
    vad_config: VadConfig,
}

impl CliInputSource {
    async fn capture_voice_utterance(&self) -> Result<Option<String>> {
        let Some(ref transcriber) = self.transcriber else {
            println!("[Voice] Input is unavailable (Whisper model not loaded).");
            return Ok(None);
        };

        let recorder = match RecordingHandle::start() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[Audio Error] Could not start microphone: {}", e);
                return Ok(None);
            }
        };

        println!("[Recording] Speak now, then press ENTER to stop.");
        let _ = io::stdout().flush();

        // Wait for Enter on a blocking thread so the async runtime stays responsive
        let wait_res = tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            io::stdin().read_line(&mut line)
        })
        .await?;

        if let Err(e) = wait_res {
            let _ = recorder.stop();
            return Err(e.into());
        }

        print!("[Transcribing]...");
        let _ = io::stdout().flush();

        let audio_16k = recorder.stop()?;
        let duration_secs = audio_16k.len() as f32 / 16_000.0;
        let transcript = transcriber.transcribe(&audio_16k).await?;

        println!("\r                 \r");
        if transcript.is_empty() {
            println!("[Audio] No speech detected ({:.1}s recorded). Try again.", duration_secs);
            Ok(Some(String::new()))
        } else {
            println!("You said ({:.1}s): \"{}\"", duration_secs, transcript);
            Ok(Some(transcript))
        }
    }

    async fn capture_wake_word_command(&mut self) -> Result<Option<String>> {
        let Some(ref transcriber) = self.transcriber else {
            println!("[Wake-Word] Unavailable without Whisper STT model; returning to text mode.");
            self.mode = InputMode::Text;
            return Ok(Some(String::new()));
        };

        println!(
            "\n[Listening] Say \"{}\" followed by your request (or say \"stop listening\" / press Ctrl+C)...",
            self.wake_words.first().map(String::as_str).unwrap_or("Hey Arthur")
        );

        loop {
            let cancel_flag = Arc::new(AtomicBool::new(false));
            let cancel_clone = Arc::clone(&cancel_flag);
            let vad_cfg = self.vad_config.clone();

            let audio_16k = tokio::select! {
                res = capture_vad_utterance(vad_cfg, cancel_clone) => res?,
                _ = tokio::signal::ctrl_c() => {
                    cancel_flag.store(true, Ordering::Relaxed);
                    return Ok(None);
                }
            };

            if audio_16k.is_empty() {
                continue;
            }

            let transcript = transcriber.transcribe(&audio_16k).await?;
            if transcript.is_empty() {
                continue;
            }

            match extract_wake_command(&transcript, &self.wake_words) {
                WakeMatch::None => {
                    println!("[Ignored] Heard: \"{}\" (no wake word)", transcript);
                }
                WakeMatch::WakeOnly => {
                    println!("[Awake] Listening for your command...");
                    let cancel_cmd = Arc::new(AtomicBool::new(false));
                    let cancel_cmd_clone = Arc::clone(&cancel_cmd);
                    let vad_cfg_cmd = self.vad_config.clone();

                    let cmd_audio = tokio::select! {
                        res = capture_vad_utterance(vad_cfg_cmd, cancel_cmd_clone) => res?,
                        _ = tokio::signal::ctrl_c() => {
                            cancel_cmd.store(true, Ordering::Relaxed);
                            return Ok(None);
                        }
                    };

                    if cmd_audio.is_empty() {
                        continue;
                    }
                    let cmd_text = transcriber.transcribe(&cmd_audio).await?;
                    if cmd_text.is_empty() {
                        println!("[Awake] No command heard. Returning to wake-word standby.");
                        continue;
                    }

                    if cmd_text.eq_ignore_ascii_case("stop listening") {
                        self.mode = InputMode::Text;
                        println!("Switched back to Text mode.");
                        return Ok(Some(String::new()));
                    }

                    println!("You said: \"{}\"", cmd_text);
                    return Ok(Some(cmd_text));
                }
                WakeMatch::Command(cmd) => {
                    if cmd.eq_ignore_ascii_case("stop listening") {
                        self.mode = InputMode::Text;
                        println!("Switched back to Text mode.");
                        return Ok(Some(String::new()));
                    }

                    println!("You said: \"{}\"", cmd);
                    return Ok(Some(cmd));
                }
            }
        }
    }
}

#[async_trait]
impl InputSource for CliInputSource {
    async fn read_input(&mut self) -> Result<Option<String>> {
        if !io::stdin().is_terminal() {
            let mut line = String::new();
            let bytes_read = io::stdin().read_line(&mut line)?;
            return if bytes_read == 0 {
                Ok(None)
            } else {
                Ok(Some(line.trim().to_string()))
            };
        }

        loop {
            if self.mode == InputMode::WakeWord {
                match self.capture_wake_word_command().await? {
                    Some(text) if text.is_empty() => continue,
                    other => return Ok(other),
                }
            }

            let prompt = if self.mode == InputMode::PushToTalk && self.transcriber.is_some() {
                "\n[Voice Mode - Press ENTER to speak | or type /voice]: "
            } else {
                "\nArthur GPT> "
            };

            let read_result = {
                let mut editor = self.rl.lock().unwrap();
                editor.readline(prompt)
            };

            match read_result {
                Ok(line) => {
                    let trimmed = line.trim().to_string();

                    if trimmed.eq_ignore_ascii_case("/voice") {
                        if self.transcriber.is_none() {
                            println!("[Voice] Whisper model not available; staying in text mode.");
                            continue;
                        }
                        self.mode = if self.mode == InputMode::PushToTalk {
                            InputMode::Text
                        } else {
                            InputMode::PushToTalk
                        };
                        let state = if self.mode == InputMode::PushToTalk {
                            "ON (Push-to-Talk)"
                        } else {
                            "OFF (Text)"
                        };
                        println!("Voice mode is now {}.", state);
                        continue;
                    }

                    if trimmed.eq_ignore_ascii_case("/listen") {
                        if self.transcriber.is_none() {
                            println!("[Wake-Word] Whisper model not available; staying in text mode.");
                            continue;
                        }
                        self.mode = InputMode::WakeWord;
                        continue;
                    }

                    if trimmed.eq_ignore_ascii_case("/speak") {
                        if !self.tts_available {
                            println!("[TTS] Piper voice output is unavailable.");
                            continue;
                        }
                        let prev = self.speak_enabled.load(Ordering::Relaxed);
                        self.speak_enabled.store(!prev, Ordering::Relaxed);
                        let state = if !prev { "ON (Piper TTS)" } else { "OFF (Muted)" };
                        println!("Voice output is now {}.", state);
                        continue;
                    }

                    if trimmed.eq_ignore_ascii_case("/talk") {
                        if let Some(text) = self.capture_voice_utterance().await? {
                            if !text.is_empty() {
                                return Ok(Some(text));
                            }
                        }
                        continue;
                    }

                    if trimmed.is_empty() {
                        if self.mode == InputMode::PushToTalk && self.transcriber.is_some() {
                            if let Some(text) = self.capture_voice_utterance().await? {
                                if !text.is_empty() {
                                    return Ok(Some(text));
                                }
                            }
                        }
                        continue;
                    }

                    if let Ok(mut editor) = self.rl.lock() {
                        let _ = editor.add_history_entry(trimmed.as_str());
                    }
                    return Ok(Some(trimmed));
                }
                Err(ReadlineError::Interrupted) | Err(ReadlineError::Eof) => return Ok(None),
                Err(err) => return Err(anyhow::anyhow!("Readline error: {}", err)),
            }
        }
    }
}

pub struct CliOutputSink {
    tts: Option<Arc<PiperTts>>,
    speak_enabled: Arc<AtomicBool>,
}

#[async_trait]
impl OutputSink for CliOutputSink {
    async fn write_output(&mut self, text: &str) -> Result<()> {
        println!("\nArthur GPT:\n{}", text);

        if self.speak_enabled.load(Ordering::Relaxed) {
            if let Some(ref tts) = self.tts {
                if let Err(e) = tts.speak(text).await {
                    eprintln!("[TTS Warning] Could not play voice output: {}", e);
                }
            }
        }

        Ok(())
    }

    async fn write_error(&mut self, text: &str) -> Result<()> {
        eprintln!("\nError:\n{}", text);
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    let start_in_listen_mode = args.iter().any(|a| a == "--listen" || a == "-l");
    let start_in_voice_mode = !start_in_listen_mode && args.iter().any(|a| a == "--voice" || a == "-v");
    let start_with_tts = start_in_listen_mode
        || start_in_voice_mode
        || args.iter().any(|a| a == "--speak" || a == "-s");

    let config_path = Path::new("config.toml");
    let config = Config::load_or_default(config_path);

    println!("╔═══════════════════════════════════════════════════════════════════╗");
    println!("║                  ARTHUR GPT LOCAL PC ASSISTANT                    ║");
    println!("║       Phase 4: Wake-Word + VAD + Whisper STT + Piper TTS          ║");
    println!("╚═══════════════════════════════════════════════════════════════════╝");
    println!("Model       : {}", config.model);
    println!("Ollama URL  : {}", config.ollama_url);
    println!("Memory DB   : {:?}", config.db_path);
    println!("Allowed Roots:");
    for root in &config.allowed_roots {
        println!("  • {:?}", root);
    }

    let transcriber = if config.whisper_model_path.exists() {
        println!("Loading Whisper STT model ({:?})...", config.whisper_model_path);
        match WhisperTranscriber::new(&config.whisper_model_path, &config.voice_language) {
            Ok(t) => {
                println!("Voice STT   : Ready (Whisper + earshot neural VAD)");
                Some(Arc::new(t))
            }
            Err(e) => {
                eprintln!("Voice STT   : Failed to load ({}). Falling back to text mode.", e);
                None
            }
        }
    } else {
        println!(
            "Voice STT   : Disabled (model not found at {:?})",
            config.whisper_model_path
        );
        None
    };

    let tts = if config.piper_exe_path.exists() && config.piper_model_path.exists() {
        match PiperTts::new(&config.piper_exe_path, &config.piper_model_path) {
            Ok(p) => {
                let state_note = if start_with_tts { "ON" } else { "Ready (type '/speak' to toggle)" };
                println!("Voice TTS   : {} ({} Hz)", state_note, p.sample_rate());
                Some(Arc::new(p))
            }
            Err(e) => {
                eprintln!("Voice TTS   : Failed to initialize ({})", e);
                None
            }
        }
    } else {
        println!("Voice TTS   : Disabled (Piper executable or ONNX model not found)");
        None
    };

    println!("Commands    : '/talk' (1x mic), '/voice' (PTT), '/listen' (wake-word), '/speak' (TTS), 'exit'");

    let tts_available = tts.is_some();
    let speak_enabled = Arc::new(AtomicBool::new(start_with_tts && tts_available));

    let initial_mode = if start_in_listen_mode && transcriber.is_some() {
        InputMode::WakeWord
    } else if start_in_voice_mode && transcriber.is_some() {
        InputMode::PushToTalk
    } else {
        InputMode::Text
    };

    let wake_words = config.wake_words.clone();
    let vad_config = VadConfig {
        threshold: config.vad_threshold,
        silence_ms: config.vad_silence_ms,
        ..VadConfig::default()
    };

    let mut brain = create_default_brain(config)?;
    let rl = Arc::new(Mutex::new(DefaultEditor::new()?));
    let mut input_source = CliInputSource {
        rl,
        transcriber,
        mode: initial_mode,
        speak_enabled: Arc::clone(&speak_enabled),
        tts_available,
        wake_words,
        vad_config,
    };
    let mut output_sink = CliOutputSink {
        tts,
        speak_enabled,
    };
    let confirmer = CliConfirmer;

    loop {
        let input = match input_source.read_input().await? {
            Some(line) => line,
            None => {
                println!("\nGoodbye!");
                break;
            }
        };

        if input.is_empty() {
            continue;
        }

        if input.eq_ignore_ascii_case("exit") || input.eq_ignore_ascii_case("quit") {
            println!("Shutting down Arthur GPT. Goodbye!");
            break;
        }

        match brain.process_user_input(&input, &confirmer).await {
            Ok(response) => {
                output_sink.write_output(&response).await?;
            }
            Err(e) => {
                output_sink.write_error(&format!("{}", e)).await?;
            }
        }
    }

    Ok(())
}
