#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::Result;
use arthur_core::brain::BrainEvent;
use arthur_core::config::Config;
use arthur_core::create_default_brain;
use arthur_core::memory::{AuditEvent, Memory};
use arthur_core::permissions::Confirmer;
use arthur_core::tts::PiperTts;
use arthur_core::voice::{RecordingHandle, WhisperTranscriber};
use async_trait::async_trait;
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

const CONFIG_PATH: &str = "config.toml";

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveTab {
    Chat,
    AuditAndTools,
    Settings,
}

#[derive(Debug, Clone)]
struct ChatEntry {
    role: String,
    content: String,
    timestamp: String,
}

#[derive(Debug, Clone)]
struct ToolActivity {
    tool_name: String,
    status: String,
    ok: Option<bool>,
}

struct PendingConfirmation {
    action: String,
    details: String,
    responder: oneshot::Sender<bool>,
}

enum WorkerCommand {
    SendPrompt {
        prompt: String,
        speak_reply: bool,
    },
    TranscribeAndSend {
        samples_16k: Vec<f32>,
        speak_reply: bool,
    },
    ReloadConfig(Config),
    RefreshAudit,
}

enum WorkerEvent {
    Brain(BrainEvent),
    AssistantReply(String),
    Error(String),
    VoiceTranscribed(String),
    ConfirmationNeeded(PendingConfirmation),
    MetadataUpdated {
        tools: Vec<String>,
        audits: Vec<AuditEvent>,
    },
    ConfigReloaded(Result<Vec<String>, String>),
}

struct GuiConfirmer {
    event_tx: mpsc::UnboundedSender<WorkerEvent>,
}

#[async_trait]
impl Confirmer for GuiConfirmer {
    async fn confirm(&self, action: &str, details: &str) -> Result<bool> {
        let (tx, rx) = oneshot::channel();
        self.event_tx
            .send(WorkerEvent::ConfirmationNeeded(PendingConfirmation {
                action: action.to_string(),
                details: details.to_string(),
                responder: tx,
            }))
            .map_err(|_| anyhow::anyhow!("GUI confirmation channel closed"))?;

        match rx.await {
            Ok(decision) => Ok(decision),
            Err(_) => Ok(false),
        }
    }
}

fn spawn_backend_worker(
    initial_config: Config,
    mut cmd_rx: mpsc::UnboundedReceiver<WorkerCommand>,
    event_tx: mpsc::UnboundedSender<WorkerEvent>,
) {
    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(r) => r,
            Err(e) => {
                let _ = event_tx.send(WorkerEvent::Error(format!(
                    "Failed to initialize runtime: {}",
                    e
                )));
                return;
            }
        };

        rt.block_on(async move {
            let mut config = initial_config;
            let mut brain = match create_default_brain(config.clone()) {
                Ok(b) => b,
                Err(e) => {
                    let _ = event_tx.send(WorkerEvent::Error(format!(
                        "Failed to initialize Arthur GPT core: {}",
                        e
                    )));
                    return;
                }
            };

            let mut transcriber = load_transcriber(&config);
            let mut tts = load_tts(&config);

            let _ = event_tx.send(WorkerEvent::MetadataUpdated {
                tools: brain.registered_tool_names(),
                audits: brain.memory().recent_audit_events(50).unwrap_or_default(),
            });

            let confirmer = GuiConfirmer {
                event_tx: event_tx.clone(),
            };

            let (brain_ev_tx, mut brain_ev_rx) = mpsc::unbounded_channel::<BrainEvent>();
            let fwd_tx = event_tx.clone();
            tokio::spawn(async move {
                while let Some(ev) = brain_ev_rx.recv().await {
                    let _ = fwd_tx.send(WorkerEvent::Brain(ev));
                }
            });

            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    WorkerCommand::SendPrompt { prompt, speak_reply } => {
                        match brain
                            .process_user_input_with_events(&prompt, &confirmer, Some(&brain_ev_tx))
                            .await
                        {
                            Ok(reply) => {
                                let _ = event_tx.send(WorkerEvent::AssistantReply(reply.clone()));
                                if speak_reply {
                                    if let Some(ref tts_engine) = tts {
                                        if let Err(e) = tts_engine.speak(&reply).await {
                                            let _ = event_tx.send(WorkerEvent::Error(format!(
                                                "TTS playback warning: {}",
                                                e
                                            )));
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                let _ = event_tx.send(WorkerEvent::Error(e.to_string()));
                            }
                        }

                        let _ = event_tx.send(WorkerEvent::MetadataUpdated {
                            tools: brain.registered_tool_names(),
                            audits: brain.memory().recent_audit_events(50).unwrap_or_default(),
                        });
                    }
                    WorkerCommand::TranscribeAndSend {
                        samples_16k,
                        speak_reply,
                    } => {
                        let Some(ref stt) = transcriber else {
                            let _ = event_tx.send(WorkerEvent::Error(
                                "Whisper STT model is not loaded (check Settings).".to_string(),
                            ));
                            continue;
                        };
                        match stt.transcribe(&samples_16k).await {
                            Ok(text) if !text.is_empty() => {
                                let _ = event_tx.send(WorkerEvent::VoiceTranscribed(text.clone()));
                                match brain
                                    .process_user_input_with_events(
                                        &text,
                                        &confirmer,
                                        Some(&brain_ev_tx),
                                    )
                                    .await
                                {
                                    Ok(reply) => {
                                        let _ = event_tx
                                            .send(WorkerEvent::AssistantReply(reply.clone()));
                                        if speak_reply {
                                            if let Some(ref tts_engine) = tts {
                                                let _ = tts_engine.speak(&reply).await;
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        let _ = event_tx.send(WorkerEvent::Error(e.to_string()));
                                    }
                                }
                            }
                            Ok(_) => {
                                let _ = event_tx.send(WorkerEvent::Error(
                                    "No speech detected in recording.".to_string(),
                                ));
                            }
                            Err(e) => {
                                let _ = event_tx.send(WorkerEvent::Error(format!(
                                    "Transcription failed: {}",
                                    e
                                )));
                            }
                        }

                        let _ = event_tx.send(WorkerEvent::MetadataUpdated {
                            tools: brain.registered_tool_names(),
                            audits: brain.memory().recent_audit_events(50).unwrap_or_default(),
                        });
                    }
                    WorkerCommand::ReloadConfig(new_cfg) => {
                        config = new_cfg;
                        match create_default_brain(config.clone()) {
                            Ok(new_brain) => {
                                brain = new_brain;
                                transcriber = load_transcriber(&config);
                                tts = load_tts(&config);
                                let tools = brain.registered_tool_names();
                                let audits =
                                    brain.memory().recent_audit_events(50).unwrap_or_default();
                                let _ = event_tx.send(WorkerEvent::ConfigReloaded(Ok(tools.clone())));
                                let _ = event_tx
                                    .send(WorkerEvent::MetadataUpdated { tools, audits });
                            }
                            Err(e) => {
                                let _ =
                                    event_tx.send(WorkerEvent::ConfigReloaded(Err(e.to_string())));
                            }
                        }
                    }
                    WorkerCommand::RefreshAudit => {
                        let _ = event_tx.send(WorkerEvent::MetadataUpdated {
                            tools: brain.registered_tool_names(),
                            audits: brain.memory().recent_audit_events(50).unwrap_or_default(),
                        });
                    }
                }
            }
        });
    });
}

fn load_transcriber(config: &Config) -> Option<Arc<WhisperTranscriber>> {
    if config.whisper_model_path.exists() {
        WhisperTranscriber::new(&config.whisper_model_path, &config.voice_language)
            .ok()
            .map(Arc::new)
    } else {
        None
    }
}

fn load_tts(config: &Config) -> Option<Arc<PiperTts>> {
    if config.piper_exe_path.exists() && config.piper_model_path.exists() {
        PiperTts::new(&config.piper_exe_path, &config.piper_model_path)
            .ok()
            .map(Arc::new)
    } else {
        None
    }
}

struct SettingsDraft {
    model: String,
    embed_model: String,
    ollama_url: String,
    plugins_dir: String,
    allowed_roots_text: String,
    whisper_model_path: String,
    piper_exe_path: String,
    piper_model_path: String,
    watcher_enabled: bool,
    watcher_battery_threshold: f32,
    watcher_disk_min_gb: u64,
    status_notice: Option<String>,
}

impl SettingsDraft {
    fn from_config(cfg: &Config) -> Self {
        let roots = cfg
            .allowed_roots
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        Self {
            model: cfg.model.clone(),
            embed_model: cfg.embed_model.clone(),
            ollama_url: cfg.ollama_url.clone(),
            plugins_dir: cfg.plugins_dir.to_string_lossy().to_string(),
            allowed_roots_text: roots,
            whisper_model_path: cfg.whisper_model_path.to_string_lossy().to_string(),
            piper_exe_path: cfg.piper_exe_path.to_string_lossy().to_string(),
            piper_model_path: cfg.piper_model_path.to_string_lossy().to_string(),
            watcher_enabled: cfg.watcher_enabled,
            watcher_battery_threshold: cfg.watcher_battery_threshold,
            watcher_disk_min_gb: cfg.watcher_disk_min_gb,
            status_notice: None,
        }
    }

    fn apply_to(&self, base: &Config) -> Config {
        let mut cfg = base.clone();
        cfg.model = self.model.trim().to_string();
        cfg.embed_model = self.embed_model.trim().to_string();
        cfg.ollama_url = self.ollama_url.trim().to_string();
        cfg.plugins_dir = PathBuf::from(self.plugins_dir.trim());
        cfg.allowed_roots = self
            .allowed_roots_text
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .map(PathBuf::from)
            .collect();
        cfg.whisper_model_path = PathBuf::from(self.whisper_model_path.trim());
        cfg.piper_exe_path = PathBuf::from(self.piper_exe_path.trim());
        cfg.piper_model_path = PathBuf::from(self.piper_model_path.trim());
        cfg.watcher_enabled = self.watcher_enabled;
        cfg.watcher_battery_threshold = self.watcher_battery_threshold;
        cfg.watcher_disk_min_gb = self.watcher_disk_min_gb;
        cfg
    }
}

struct ArthurDesktopApp {
    tab: ActiveTab,
    config: Config,
    settings: SettingsDraft,
    chat_history: Vec<ChatEntry>,
    input_text: String,
    is_busy: bool,
    status_line: String,
    tool_activities: Vec<ToolActivity>,
    registered_tools: Vec<String>,
    audit_events: Vec<AuditEvent>,
    speak_enabled: bool,
    recording: Arc<Mutex<Option<RecordingHandle>>>,
    is_recording: bool,
    pending_confirm: Option<PendingConfirmation>,
    cmd_tx: mpsc::UnboundedSender<WorkerCommand>,
    event_rx: mpsc::UnboundedReceiver<WorkerEvent>,
}

impl ArthurDesktopApp {
    fn new(config: Config) -> Self {
        let mut initial_history = Vec::new();
        if let Ok(mem) = Memory::new(&config.db_path) {
            if let Ok(msgs) = mem.recent_messages(40) {
                for m in msgs {
                    initial_history.push(ChatEntry {
                        role: m.role,
                        content: m.content,
                        timestamp: m.timestamp,
                    });
                }
            }
        }

        let settings = SettingsDraft::from_config(&config);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        spawn_backend_worker(config.clone(), cmd_rx, event_tx);

        Self {
            tab: ActiveTab::Chat,
            config,
            settings,
            chat_history: initial_history,
            input_text: String::new(),
            is_busy: false,
            status_line: "Ready".to_string(),
            tool_activities: Vec::new(),
            registered_tools: Vec::new(),
            audit_events: Vec::new(),
            speak_enabled: false,
            recording: Arc::new(Mutex::new(None)),
            is_recording: false,
            pending_confirm: None,
            cmd_tx,
            event_rx,
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.event_rx.try_recv() {
            match ev {
                WorkerEvent::Brain(bev) => match bev {
                    BrainEvent::Thinking => {
                        self.status_line = "Thinking (Ollama)...".to_string();
                    }
                    BrainEvent::ToolStarted { name, args } => {
                        self.status_line = format!("Running tool: {}", name);
                        self.tool_activities.push(ToolActivity {
                            tool_name: name,
                            status: format!("Running {}", args),
                            ok: None,
                        });
                    }
                    BrainEvent::AwaitingConfirmation { name } => {
                        self.status_line = format!("Awaiting confirmation for {}", name);
                    }
                    BrainEvent::ToolCompleted { name, ok, summary } => {
                        self.status_line = if ok {
                            format!("Completed {}", name)
                        } else {
                            format!("Tool {} failed/blocked", name)
                        };
                        self.tool_activities.push(ToolActivity {
                            tool_name: name,
                            status: summary,
                            ok: Some(ok),
                        });
                        if self.tool_activities.len() > 25 {
                            self.tool_activities.remove(0);
                        }
                    }
                },
                WorkerEvent::AssistantReply(reply) => {
                    self.is_busy = false;
                    self.status_line = "Ready".to_string();
                    self.chat_history.push(ChatEntry {
                        role: "assistant".to_string(),
                        content: reply,
                        timestamp: "now".to_string(),
                    });
                }
                WorkerEvent::Error(err) => {
                    self.is_busy = false;
                    self.status_line = "Error".to_string();
                    self.chat_history.push(ChatEntry {
                        role: "error".to_string(),
                        content: err,
                        timestamp: "now".to_string(),
                    });
                }
                WorkerEvent::VoiceTranscribed(text) => {
                    self.chat_history.push(ChatEntry {
                        role: "user".to_string(),
                        content: format!("[Voice] {}", text),
                        timestamp: "now".to_string(),
                    });
                }
                WorkerEvent::ConfirmationNeeded(pending) => {
                    self.pending_confirm = Some(pending);
                }
                WorkerEvent::MetadataUpdated { tools, audits } => {
                    self.registered_tools = tools;
                    self.audit_events = audits;
                }
                WorkerEvent::ConfigReloaded(Ok(tools)) => {
                    self.registered_tools = tools;
                    self.settings.status_notice =
                        Some("Saved config.toml and reloaded Arthur GPT.".to_string());
                }
                WorkerEvent::ConfigReloaded(Err(e)) => {
                    self.settings.status_notice = Some(format!("Reload failed: {}", e));
                }
            }
        }
    }

    fn send_current_prompt(&mut self) {
        let prompt = self.input_text.trim().to_string();
        if prompt.is_empty() || self.is_busy {
            return;
        }
        self.input_text.clear();
        self.is_busy = true;
        self.status_line = "Sending prompt...".to_string();
        self.chat_history.push(ChatEntry {
            role: "user".to_string(),
            content: prompt.clone(),
            timestamp: "now".to_string(),
        });
        let _ = self.cmd_tx.send(WorkerCommand::SendPrompt {
            prompt,
            speak_reply: self.speak_enabled,
        });
    }

    fn toggle_recording(&mut self) {
        if self.is_recording {
            let handle = self.recording.lock().ok().and_then(|mut g| g.take());
            self.is_recording = false;
            if let Some(rec) = handle {
                match rec.stop() {
                    Ok(samples_16k) => {
                        self.is_busy = true;
                        self.status_line = "Transcribing audio...".to_string();
                        let _ = self.cmd_tx.send(WorkerCommand::TranscribeAndSend {
                            samples_16k,
                            speak_reply: self.speak_enabled,
                        });
                    }
                    Err(e) => {
                        self.chat_history.push(ChatEntry {
                            role: "error".to_string(),
                            content: format!("Microphone stop failed: {}", e),
                            timestamp: "now".to_string(),
                        });
                    }
                }
            }
        } else {
            match RecordingHandle::start() {
                Ok(handle) => {
                    if let Ok(mut guard) = self.recording.lock() {
                        *guard = Some(handle);
                        self.is_recording = true;
                        self.status_line = "Recording voice... Click Stop when done".to_string();
                    }
                }
                Err(e) => {
                    self.chat_history.push(ChatEntry {
                        role: "error".to_string(),
                        content: format!("Could not access microphone: {}", e),
                        timestamp: "now".to_string(),
                    });
                }
            }
        }
    }
}

impl eframe::App for ArthurDesktopApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();
        if self.is_busy || self.is_recording {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }

        // Confirmation dialog modal for Confirm-level tools
        if self.pending_confirm.is_some() {
            let mut decision: Option<bool> = None;
            egui::Window::new("Action Confirmation Required")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    if let Some(ref req) = self.pending_confirm {
                        ui.heading(format!("Allow '{}'?", req.action));
                        ui.add_space(6.0);
                        ui.label(&req.details);
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui.button("Approve").clicked() {
                                decision = Some(true);
                            }
                            if ui.button("Deny").clicked() {
                                decision = Some(false);
                            }
                        });
                    }
                });
            if let Some(allow) = decision {
                if let Some(req) = self.pending_confirm.take() {
                    let _ = req.responder.send(allow);
                }
            }
        }

        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Arthur GPT");
                ui.separator();
                ui.selectable_value(&mut self.tab, ActiveTab::Chat, "Chat & Voice");
                ui.selectable_value(&mut self.tab, ActiveTab::AuditAndTools, "Tools & Audit Log");
                ui.selectable_value(&mut self.tab, ActiveTab::Settings, "Settings");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(format!("Status: {}", self.status_line));
                    ui.separator();
                    ui.label(format!("Model: {}", self.config.model));
                });
            });
        });

        match self.tab {
            ActiveTab::Chat => {
                egui::SidePanel::right("tool_status_panel")
                    .default_width(270.0)
                    .show(ctx, |ui| {
                        ui.heading("Tool Execution Status");
                        ui.separator();
                        if self.tool_activities.is_empty() {
                            ui.label("No tool calls yet in this session.");
                        } else {
                            egui::ScrollArea::vertical().show(ui, |ui| {
                                for act in self.tool_activities.iter().rev() {
                                    let badge = match act.ok {
                                        None => "[RUNNING]",
                                        Some(true) => "[OK]",
                                        Some(false) => "[BLOCKED/ERR]",
                                    };
                                    ui.group(|ui| {
                                        ui.strong(format!("{} {}", badge, act.tool_name));
                                        ui.label(&act.status);
                                    });
                                }
                            });
                        }
                    });

                egui::TopBottomPanel::bottom("chat_input").show(ctx, |ui| {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let resp = ui.add_sized(
                            [ui.available_width() - 250.0, 28.0],
                            egui::TextEdit::singleline(&mut self.input_text)
                                .hint_text("Ask Arthur GPT about files, notes, storage, or tools..."),
                        );
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            self.send_current_prompt();
                        }

                        if ui
                            .add_enabled(!self.is_busy, egui::Button::new("Send"))
                            .clicked()
                        {
                            self.send_current_prompt();
                        }

                        let mic_label = if self.is_recording {
                            "Stop Mic"
                        } else {
                            "Voice PTT"
                        };
                        if ui
                            .add_enabled(!self.is_busy, egui::Button::new(mic_label))
                            .clicked()
                        {
                            self.toggle_recording();
                        }

                        ui.checkbox(&mut self.speak_enabled, "Speak (TTS)");
                    });
                    ui.add_space(4.0);
                });

                egui::CentralPanel::default().show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if self.chat_history.is_empty() {
                                ui.label("Welcome to Arthur GPT. Ask a question below or use Voice PTT.");
                            }
                            for entry in &self.chat_history {
                                ui.group(|ui| {
                                    ui.horizontal(|ui| {
                                        ui.strong(entry.role.to_uppercase());
                                        ui.weak(&entry.timestamp);
                                    });
                                    ui.label(&entry.content);
                                });
                                ui.add_space(4.0);
                            }
                        });
                });
            }
            ActiveTab::AuditAndTools => {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.heading("Registered Tools & External Plugins");
                        if ui.button("Refresh").clicked() {
                            let _ = self.cmd_tx.send(WorkerCommand::RefreshAudit);
                        }
                    });
                    ui.label(self.registered_tools.join(", "));
                    ui.separator();
                    ui.heading("Security & Tool Audit Trail (Latest 50)");
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        for ev in &self.audit_events {
                            ui.group(|ui| {
                                ui.label(format!(
                                    "#{} [{}] {} | tool={} | decision={}",
                                    ev.id, ev.timestamp, ev.event_type, ev.tool_name, ev.decision
                                ));
                                ui.small(format!("target={} | {}", ev.target, ev.details));
                            });
                        }
                    });
                });
            }
            ActiveTab::Settings => {
                egui::CentralPanel::default().show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.heading("Assistant & Model Settings");
                        egui::Grid::new("settings_grid")
                            .num_columns(2)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Chat Model:");
                                ui.text_edit_singleline(&mut self.settings.model);
                                ui.end_row();

                                ui.label("Embedding Model:");
                                ui.text_edit_singleline(&mut self.settings.embed_model);
                                ui.end_row();

                                ui.label("Ollama URL:");
                                ui.text_edit_singleline(&mut self.settings.ollama_url);
                                ui.end_row();

                                ui.label("Plugins Directory:");
                                ui.text_edit_singleline(&mut self.settings.plugins_dir);
                                ui.end_row();

                                ui.label("Whisper Model Path:");
                                ui.text_edit_singleline(&mut self.settings.whisper_model_path);
                                ui.end_row();

                                ui.label("Piper EXE Path:");
                                ui.text_edit_singleline(&mut self.settings.piper_exe_path);
                                ui.end_row();

                                ui.label("Piper ONNX Model:");
                                ui.text_edit_singleline(&mut self.settings.piper_model_path);
                                ui.end_row();
                            });

                        ui.add_space(8.0);
                        ui.label("Allowed Sandbox Roots (one path per line):");
                        ui.add_sized(
                            [ui.available_width(), 80.0],
                            egui::TextEdit::multiline(&mut self.settings.allowed_roots_text),
                        );

                        ui.add_space(8.0);
                        ui.checkbox(&mut self.settings.watcher_enabled, "Enable Proactive Watchers");
                        ui.horizontal(|ui| {
                            ui.label("Battery alert threshold (%):");
                            ui.add(egui::DragValue::new(&mut self.settings.watcher_battery_threshold).range(5.0..=50.0));
                            ui.label("Min free disk (GB):");
                            ui.add(egui::DragValue::new(&mut self.settings.watcher_disk_min_gb).range(1..=100));
                        });

                        ui.add_space(10.0);
                        if ui.button("Save & Apply Settings").clicked() {
                            let updated = self.settings.apply_to(&self.config);
                            match updated.save_to_file(Path::new(CONFIG_PATH)) {
                                Ok(()) => {
                                    self.config = updated.clone();
                                    let _ = self.cmd_tx.send(WorkerCommand::ReloadConfig(updated));
                                }
                                Err(e) => {
                                    self.settings.status_notice =
                                        Some(format!("Failed to save config.toml: {}", e));
                                }
                            }
                        }

                        if let Some(ref notice) = self.settings.status_notice {
                            ui.add_space(6.0);
                            ui.strong(notice);
                        }
                    });
                });
            }
        }
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let config = Config::load_or_default(Path::new(CONFIG_PATH));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1020.0, 680.0])
            .with_title("Arthur GPT - Local Privacy-First Assistant"),
        ..Default::default()
    };

    eframe::run_native(
        "Arthur GPT",
        options,
        Box::new(move |_cc| Ok(Box::new(ArthurDesktopApp::new(config)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI error: {}", e))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_settings_draft_roundtrip() {
        let mut cfg = Config::default();
        cfg.model = "qwen2.5:7b".to_string();
        cfg.allowed_roots = vec![PathBuf::from("C:\\Notes"), PathBuf::from("C:\\Docs")];
        cfg.plugins_dir = PathBuf::from("custom_plugins");

        let mut draft = SettingsDraft::from_config(&cfg);
        draft.model = "llama3.2:3b".to_string();
        draft.allowed_roots_text = "C:\\Alpha\n\nC:\\Beta\n".to_string();

        let updated = draft.apply_to(&cfg);
        assert_eq!(updated.model, "llama3.2:3b");
        assert_eq!(updated.plugins_dir, PathBuf::from("custom_plugins"));
        assert_eq!(
            updated.allowed_roots,
            vec![PathBuf::from("C:\\Alpha"), PathBuf::from("C:\\Beta")]
        );
    }
}
