#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::Result;
use arthur_core::brain::Brain;
use arthur_core::config::Config;
use arthur_core::create_default_brain;
use arthur_core::permissions::Confirmer;
use arthur_core::tts::PiperTts;
use arthur_core::vad::{capture_vad_utterance, extract_wake_command, VadConfig, WakeMatch};
use arthur_core::voice::WhisperTranscriber;
use arthur_core::watchers::{default_downloads_dir, SystemWatcher, WatcherConfig};
use async_trait::async_trait;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

const ICON_SIZE: u32 = 32;

/// Native OS Yes/No confirmation dialog so modifying tools stay safe in headless tray mode.
struct TrayConfirmer;

#[async_trait]
impl Confirmer for TrayConfirmer {
    async fn confirm(&self, action: &str, details: &str) -> Result<bool> {
        let action_owned = action.to_string();
        let details_owned = details.to_string();

        let confirmed = tokio::task::spawn_blocking(move || {
            let result = MessageDialog::new()
                .set_title("Arthur GPT - Confirmation Required")
                .set_description(format!(
                    "Action: {}\n\n{}\n\nAllow Arthur GPT to proceed?",
                    action_owned, details_owned
                ))
                .set_level(MessageLevel::Warning)
                .set_buttons(MessageButtons::YesNo)
                .show();

            matches!(result, MessageDialogResult::Yes)
        })
        .await?;

        Ok(confirmed)
    }
}

#[derive(Debug, Clone)]
enum DaemonCommand {
    TriggerTalk,
    SetWakeWord(bool),
    SetTts(bool),
    SetWatchers(bool),
    Shutdown,
}

#[derive(Debug)]
enum TrayUserEvent {
    Menu(MenuEvent),
    Tray(TrayIconEvent),
    Hotkey(GlobalHotKeyEvent),
    StatusChanged(String),
}

struct DaemonState {
    brain: Brain,
    transcriber: Option<Arc<WhisperTranscriber>>,
    tts: Option<Arc<PiperTts>>,
    watcher: SystemWatcher,
    wake_words: Vec<String>,
    vad_config: VadConfig,
    tts_enabled: bool,
    wake_word_enabled: bool,
    watchers_enabled: bool,
}

impl DaemonState {
    fn set_status(&self, proxy: &EventLoopProxy<TrayUserEvent>, status: impl Into<String>) {
        let _ = proxy.send_event(TrayUserEvent::StatusChanged(status.into()));
    }

    async fn respond(&self, proxy: &EventLoopProxy<TrayUserEvent>, text: &str) {
        if self.tts_enabled {
            if let Some(ref tts) = self.tts {
                self.set_status(proxy, "Speaking...");
                if let Err(e) = tts.speak(text).await {
                    warn!("TTS playback failed: {}", e);
                }
                return;
            }
        }

        // Fallback dialog if TTS is unavailable or muted
        let body = text.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            MessageDialog::new()
                .set_title("Arthur GPT")
                .set_description(body)
                .set_level(MessageLevel::Info)
                .set_buttons(MessageButtons::Ok)
                .show();
        })
        .await;
    }

    async fn execute_query(&mut self, proxy: &EventLoopProxy<TrayUserEvent>, query: &str) {
        self.set_status(proxy, "Thinking...");
        let confirmer = TrayConfirmer;
        match self.brain.process_user_input(query, &confirmer).await {
            Ok(reply) => self.respond(proxy, &reply).await,
            Err(e) => {
                let err_msg = format!("Request failed: {}", e);
                error!("{}", err_msg);
                self.respond(proxy, &err_msg).await;
            }
        }
    }

    async fn handle_push_to_talk(&mut self, proxy: &EventLoopProxy<TrayUserEvent>) {
        let Some(transcriber) = self.transcriber.clone() else {
            self.respond(proxy, "Voice input is unavailable: Whisper model not loaded.")
                .await;
            return;
        };

        self.set_status(proxy, "Listening for speech...");
        let cancel = Arc::new(AtomicBool::new(false));
        let audio = match capture_vad_utterance(self.vad_config.clone(), cancel).await {
            Ok(a) if !a.is_empty() => a,
            Ok(_) => return,
            Err(e) => {
                warn!("Microphone capture failed: {}", e);
                self.respond(proxy, &format!("Microphone error: {}", e)).await;
                return;
            }
        };

        self.set_status(proxy, "Transcribing...");
        match transcriber.transcribe(&audio).await {
            Ok(text) if !text.is_empty() => {
                info!("Tray heard: {}", text);
                self.execute_query(proxy, &text).await;
            }
            Ok(_) => info!("No speech detected in utterance."),
            Err(e) => warn!("Whisper transcription error: {}", e),
        }
    }

    async fn check_watchers(&mut self, proxy: &EventLoopProxy<TrayUserEvent>) {
        if !self.watchers_enabled {
            return;
        }
        let alerts = self.watcher.poll();
        for alert in alerts {
            let short = alert.short_label();
            let msg = alert.message();
            info!("Proactive alert: {}", msg);
            self.set_status(proxy, format!("Alert: {}", short));
            self.respond(proxy, &msg).await;
        }
    }
}

fn spawn_daemon_worker(
    config: Config,
    mut cmd_rx: mpsc::UnboundedReceiver<DaemonCommand>,
    proxy: EventLoopProxy<TrayUserEvent>,
) {
    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(r) => r,
            Err(e) => {
                error!("Failed to build Tokio runtime for tray worker: {}", e);
                return;
            }
        };

        rt.block_on(async move {
            let transcriber = if config.whisper_model_path.exists() {
                match WhisperTranscriber::new(&config.whisper_model_path, &config.voice_language) {
                    Ok(t) => Some(Arc::new(t)),
                    Err(e) => {
                        warn!("Failed to load Whisper model: {}", e);
                        None
                    }
                }
            } else {
                None
            };

            let tts = if config.piper_exe_path.exists() && config.piper_model_path.exists() {
                PiperTts::new(&config.piper_exe_path, &config.piper_model_path)
                    .ok()
                    .map(Arc::new)
            } else {
                None
            };

            let brain = match create_default_brain(config.clone()) {
                Ok(b) => b,
                Err(e) => {
                    error!("Failed to initialize Arthur GPT brain: {}", e);
                    return;
                }
            };

            let watcher = SystemWatcher::new(WatcherConfig {
                battery_threshold_percent: config.watcher_battery_threshold,
                disk_min_free_gb: config.watcher_disk_min_gb,
                downloads_dir: default_downloads_dir(),
            });

            let mut watcher_interval =
                tokio::time::interval(Duration::from_secs(config.watcher_interval_secs.max(5)));
            watcher_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            watcher_interval.tick().await; // consume initial immediate tick after baseline snapshot

            let mut state = DaemonState {
                brain,
                transcriber,
                tts,
                watcher,
                wake_words: config.wake_words,
                vad_config: VadConfig {
                    threshold: config.vad_threshold,
                    silence_ms: config.vad_silence_ms,
                    ..VadConfig::default()
                },
                tts_enabled: true,
                wake_word_enabled: false,
                watchers_enabled: config.watcher_enabled,
            };

            state.set_status(&proxy, "Ready (Ctrl+Shift+Space)");

            loop {
                if state.wake_word_enabled {
                    if let Some(transcriber) = state.transcriber.clone() {
                        state.set_status(&proxy, "Standby (Say 'Hey Arthur')");
                        let cancel = Arc::new(AtomicBool::new(false));
                        let cancel_clone = Arc::clone(&cancel);
                        let vad_cfg = state.vad_config.clone();

                        tokio::select! {
                            biased;
                            cmd_opt = cmd_rx.recv() => {
                                cancel.store(true, Ordering::Relaxed);
                                match cmd_opt {
                                    Some(DaemonCommand::Shutdown) | None => break,
                                    Some(DaemonCommand::TriggerTalk) => {
                                        state.handle_push_to_talk(&proxy).await;
                                    }
                                    Some(DaemonCommand::SetWakeWord(enabled)) => {
                                        state.wake_word_enabled = enabled;
                                    }
                                    Some(DaemonCommand::SetTts(enabled)) => {
                                        state.tts_enabled = enabled;
                                    }
                                    Some(DaemonCommand::SetWatchers(enabled)) => {
                                        state.watchers_enabled = enabled;
                                    }
                                }
                            }
                            _ = watcher_interval.tick(), if state.watchers_enabled => {
                                cancel.store(true, Ordering::Relaxed);
                                state.check_watchers(&proxy).await;
                            }
                            vad_res = capture_vad_utterance(vad_cfg, cancel_clone) => {
                                if let Ok(audio) = vad_res {
                                    if !audio.is_empty() {
                                        if let Ok(transcript) = transcriber.transcribe(&audio).await {
                                            match extract_wake_command(&transcript, &state.wake_words) {
                                                WakeMatch::None => {}
                                                WakeMatch::WakeOnly => {
                                                    state.set_status(&proxy, "Awake - speak command...");
                                                    let cmd_cancel = Arc::new(AtomicBool::new(false));
                                                    if let Ok(cmd_audio) = capture_vad_utterance(state.vad_config.clone(), cmd_cancel).await {
                                                        if let Ok(cmd_text) = transcriber.transcribe(&cmd_audio).await {
                                                            if !cmd_text.is_empty() {
                                                                state.execute_query(&proxy, &cmd_text).await;
                                                            }
                                                        }
                                                    }
                                                }
                                                WakeMatch::Command(cmd) => {
                                                    state.execute_query(&proxy, &cmd).await;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    state.wake_word_enabled = false;
                }

                state.set_status(&proxy, "Ready (Ctrl+Shift+Space)");
                tokio::select! {
                    biased;
                    cmd_opt = cmd_rx.recv() => {
                        match cmd_opt {
                            Some(DaemonCommand::Shutdown) | None => break,
                            Some(DaemonCommand::TriggerTalk) => state.handle_push_to_talk(&proxy).await,
                            Some(DaemonCommand::SetWakeWord(enabled)) => state.wake_word_enabled = enabled,
                            Some(DaemonCommand::SetTts(enabled)) => state.tts_enabled = enabled,
                            Some(DaemonCommand::SetWatchers(enabled)) => state.watchers_enabled = enabled,
                        }
                    }
                    _ = watcher_interval.tick(), if state.watchers_enabled => {
                        state.check_watchers(&proxy).await;
                    }
                }
            }
        });
    });
}

/// Generate a crisp 32x32 procedural RGBA icon for the system tray (teal badge with dark 'A' glyph).
pub fn generate_tray_icon_rgba() -> Vec<u8> {
    let mut rgba = vec![0u8; (ICON_SIZE * ICON_SIZE * 4) as usize];
    let center = (ICON_SIZE as f32 - 1.0) / 2.0;
    let radius = 14.0_f32;

    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * ICON_SIZE + x) * 4) as usize;

            if dist <= radius {
                // Draw a stylized centered 'A' inside the circle
                let nx = dx / radius;
                let ny = dy / radius;
                let left_leg = (ny - (-0.55 + (nx.abs() * 1.9))).abs() < 0.20 && ny > -0.55 && ny < 0.55;
                let crossbar = (ny - 0.12).abs() < 0.13 && nx.abs() < 0.34;
                let is_letter = (left_leg && nx.abs() < 0.55) || crossbar;

                if is_letter {
                    rgba[idx] = 245;
                    rgba[idx + 1] = 250;
                    rgba[idx + 2] = 255;
                    rgba[idx + 3] = 255;
                } else {
                    rgba[idx] = 16;
                    rgba[idx + 1] = 135;
                    rgba[idx + 2] = 165;
                    rgba[idx + 3] = 255;
                }
            }
        }
    }

    rgba
}

struct TrayApp {
    _tray_icon: Option<TrayIcon>,
    _hotkey_manager: Option<GlobalHotKeyManager>,
    hotkey_id: u32,
    status_item: MenuItem,
    talk_item: MenuItem,
    wake_item: CheckMenuItem,
    tts_item: CheckMenuItem,
    watchers_item: CheckMenuItem,
    quit_item: MenuItem,
    cmd_tx: mpsc::UnboundedSender<DaemonCommand>,
}

impl ApplicationHandler<TrayUserEvent> for TrayApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        event_loop.set_control_flow(ControlFlow::Wait);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if let WindowEvent::CloseRequested = event {
            let _ = self.cmd_tx.send(DaemonCommand::Shutdown);
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: TrayUserEvent) {
        match event {
            TrayUserEvent::StatusChanged(status) => {
                self.status_item.set_text(format!("Status: {}", status));
                if let Some(ref tray) = self._tray_icon {
                    let _ = tray.set_tooltip(Some(format!("Arthur GPT - {}", status)));
                }
            }
            TrayUserEvent::Hotkey(hotkey_ev) => {
                if hotkey_ev.id == self.hotkey_id && hotkey_ev.state == HotKeyState::Pressed {
                    let _ = self.cmd_tx.send(DaemonCommand::TriggerTalk);
                }
            }
            TrayUserEvent::Tray(tray_ev) => {
                if matches!(tray_ev, TrayIconEvent::DoubleClick { .. }) {
                    let _ = self.cmd_tx.send(DaemonCommand::TriggerTalk);
                }
            }
            TrayUserEvent::Menu(menu_ev) => {
                if menu_ev.id == self.talk_item.id() {
                    let _ = self.cmd_tx.send(DaemonCommand::TriggerTalk);
                } else if menu_ev.id == self.wake_item.id() {
                    let checked = self.wake_item.is_checked();
                    let _ = self.cmd_tx.send(DaemonCommand::SetWakeWord(checked));
                } else if menu_ev.id == self.tts_item.id() {
                    let checked = self.tts_item.is_checked();
                    let _ = self.cmd_tx.send(DaemonCommand::SetTts(checked));
                } else if menu_ev.id == self.watchers_item.id() {
                    let checked = self.watchers_item.is_checked();
                    let _ = self.cmd_tx.send(DaemonCommand::SetWatchers(checked));
                } else if menu_ev.id == self.quit_item.id() {
                    let _ = self.cmd_tx.send(DaemonCommand::Shutdown);
                    event_loop.exit();
                }
            }
        }
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let config = Config::load_or_default(Path::new("config.toml"));
    let event_loop = EventLoop::<TrayUserEvent>::with_user_event().build()?;

    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(Arc::new(move |event| {
        let _ = menu_proxy.send_event(TrayUserEvent::Menu(event));
    })));

    let tray_proxy = event_loop.create_proxy();
    TrayIconEvent::set_event_handler(Some(move |event| {
        let _ = tray_proxy.send_event(TrayUserEvent::Tray(event));
    }));

    let hotkey_proxy = event_loop.create_proxy();
    GlobalHotKeyEvent::set_event_handler(Some(move |event| {
        let _ = hotkey_proxy.send_event(TrayUserEvent::Hotkey(event));
    }));

    let status_item = MenuItem::new("Status: Initializing...", false, None);
    let talk_item = MenuItem::new("Talk Now (Ctrl+Shift+Space)", true, None);
    let wake_item = CheckMenuItem::new("Hands-Free Wake-Word (Hey Arthur)", true, false, None);
    let tts_item = CheckMenuItem::new("Voice Output (Piper TTS)", true, true, None);
    let watchers_item = CheckMenuItem::new(
        "Proactive Watchers (Battery / Disk / Downloads)",
        true,
        config.watcher_enabled,
        None,
    );
    let quit_item = MenuItem::new("Quit Arthur GPT", true, None);

    let tray_menu = Menu::new();
    tray_menu.append_items(&[
        &status_item,
        &PredefinedMenuItem::separator(),
        &talk_item,
        &wake_item,
        &tts_item,
        &watchers_item,
        &PredefinedMenuItem::separator(),
        &quit_item,
    ])?;

    let icon = Icon::from_rgba(generate_tray_icon_rgba(), ICON_SIZE, ICON_SIZE)?;
    let tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_tooltip("Arthur GPT - Initializing")
        .with_icon(icon)
        .build()?;

    let hotkey_manager = GlobalHotKeyManager::new()?;
    let shortcut = HotKey::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::Space);
    if let Err(e) = hotkey_manager.register(shortcut) {
        warn!("Could not register global hotkey Ctrl+Shift+Space: {}", e);
    }

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    spawn_daemon_worker(config, cmd_rx, event_loop.create_proxy());

    let mut app = TrayApp {
        _tray_icon: Some(tray_icon),
        _hotkey_manager: Some(hotkey_manager),
        hotkey_id: shortcut.id(),
        status_item,
        talk_item,
        wake_item,
        tts_item,
        watchers_item,
        quit_item,
        cmd_tx,
    };

    event_loop.run_app(&mut app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_tray_icon_rgba_dimensions() {
        let rgba = generate_tray_icon_rgba();
        assert_eq!(rgba.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        // Center pixel should be opaque (part of the icon)
        let center_idx = ((16 * ICON_SIZE + 16) * 4) as usize;
        assert_eq!(rgba[center_idx + 3], 255);
    }
}
