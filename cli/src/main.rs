use anyhow::Result;
use arthur_core::config::Config;
use arthur_core::create_default_brain;
use arthur_core::permissions::{Confirmer, InputSource, OutputSink};
use arthur_core::voice::{RecordingHandle, WhisperTranscriber};
use async_trait::async_trait;
use rustyline::error::ReadlineError;
use rustyline::DefaultEditor;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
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

pub struct CliInputSource {
    rl: Arc<Mutex<DefaultEditor>>,
    transcriber: Option<Arc<WhisperTranscriber>>,
    voice_mode: bool,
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
            let prompt = if self.voice_mode && self.transcriber.is_some() {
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
                        self.voice_mode = !self.voice_mode;
                        let state = if self.voice_mode { "ON (Push-to-Talk)" } else { "OFF (Text)" };
                        println!("Voice mode is now {}.", state);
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
                        if self.voice_mode && self.transcriber.is_some() {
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

pub struct CliOutputSink;

#[async_trait]
impl OutputSink for CliOutputSink {
    async fn write_output(&mut self, text: &str) -> Result<()> {
        println!("\nArthur GPT:\n{}", text);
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

    let start_in_voice_mode = std::env::args().any(|a| a == "--voice" || a == "-v");

    let config_path = Path::new("config.toml");
    let config = Config::load_or_default(config_path);

    println!("╔═══════════════════════════════════════════════════════════════════╗");
    println!("║                  ARTHUR GPT LOCAL PC ASSISTANT                    ║");
    println!("║       Phase 2: Local Terminal + Voice Push-to-Talk (Rust)         ║");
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
                println!("Voice STT   : Ready (type '/voice' to toggle Push-to-Talk, or '/talk' once)");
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

    println!("Type your message, '/talk' for voice, or 'exit' / 'quit' to close.");

    let mut brain = create_default_brain(config)?;
    let rl = Arc::new(Mutex::new(DefaultEditor::new()?));
    let mut input_source = CliInputSource {
        rl,
        transcriber,
        voice_mode: start_in_voice_mode,
    };
    let mut output_sink = CliOutputSink;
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
