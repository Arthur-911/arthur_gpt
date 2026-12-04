use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "default_embed_model")]
    pub embed_model: String,
    #[serde(default = "default_ollama_url")]
    pub ollama_url: String,
    #[serde(default = "default_allowed_roots")]
    pub allowed_roots: Vec<PathBuf>,
    #[serde(default = "default_max_tool_output_bytes")]
    pub max_tool_output_bytes: usize,
    #[serde(default = "default_db_path")]
    pub db_path: PathBuf,
    #[serde(default = "default_whisper_model_path")]
    pub whisper_model_path: PathBuf,
    #[serde(default = "default_voice_language")]
    pub voice_language: String,
    #[serde(default = "default_piper_exe_path")]
    pub piper_exe_path: PathBuf,
    #[serde(default = "default_piper_model_path")]
    pub piper_model_path: PathBuf,
    #[serde(default = "default_wake_words")]
    pub wake_words: Vec<String>,
    #[serde(default = "default_vad_threshold")]
    pub vad_threshold: f32,
    #[serde(default = "default_vad_silence_ms")]
    pub vad_silence_ms: u64,
    #[serde(default = "default_watcher_enabled")]
    pub watcher_enabled: bool,
    #[serde(default = "default_watcher_interval_secs")]
    pub watcher_interval_secs: u64,
    #[serde(default = "default_watcher_battery_threshold")]
    pub watcher_battery_threshold: f32,
    #[serde(default = "default_watcher_disk_min_gb")]
    pub watcher_disk_min_gb: u64,
    #[serde(default = "default_plugins_dir")]
    pub plugins_dir: PathBuf,
}

fn default_model() -> String {
    "qwen2.5:3b".to_string()
}

fn default_embed_model() -> String {
    "nomic-embed-text".to_string()
}

fn default_ollama_url() -> String {
    "http://127.0.0.1:11434".to_string()
}

fn default_max_tool_output_bytes() -> usize {
    4096
}

fn default_db_path() -> PathBuf {
    PathBuf::from("arthur_memory.db")
}

fn default_whisper_model_path() -> PathBuf {
    PathBuf::from("C:\\arthur_antigravity_shi\\ai\\voice\\whisper\\ggml-base.en.bin")
}

fn default_voice_language() -> String {
    "en".to_string()
}

fn default_piper_exe_path() -> PathBuf {
    PathBuf::from("C:\\arthur_antigravity_shi\\ai\\voice\\piper\\piper\\piper.exe")
}

fn default_piper_model_path() -> PathBuf {
    PathBuf::from("C:\\arthur_antigravity_shi\\ai\\voice\\piper\\en_US-lessac-medium.onnx")
}

fn default_wake_words() -> Vec<String> {
    vec![
        "hey arthur".to_string(),
        "ok arthur".to_string(),
        "arthur".to_string(),
        "hey author".to_string(),
    ]
}

fn default_vad_threshold() -> f32 {
    0.55
}

fn default_vad_silence_ms() -> u64 {
    900
}

fn default_watcher_enabled() -> bool {
    true
}

fn default_watcher_interval_secs() -> u64 {
    30
}

fn default_watcher_battery_threshold() -> f32 {
    20.0
}

fn default_watcher_disk_min_gb() -> u64 {
    10
}

fn default_plugins_dir() -> PathBuf {
    PathBuf::from("plugins")
}

fn default_allowed_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(profile);
        let onedrive_docs = p.join("OneDrive").join("Documents");
        if onedrive_docs.exists() {
            roots.push(onedrive_docs);
        }
        roots.push(p.join("Documents"));
        roots.push(p.join("Downloads"));
    }
    if roots.is_empty() {
        roots.push(PathBuf::from("."));
    }
    roots
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: default_model(),
            embed_model: default_embed_model(),
            ollama_url: default_ollama_url(),
            allowed_roots: default_allowed_roots(),
            max_tool_output_bytes: default_max_tool_output_bytes(),
            db_path: default_db_path(),
            whisper_model_path: default_whisper_model_path(),
            voice_language: default_voice_language(),
            piper_exe_path: default_piper_exe_path(),
            piper_model_path: default_piper_model_path(),
            wake_words: default_wake_words(),
            vad_threshold: default_vad_threshold(),
            vad_silence_ms: default_vad_silence_ms(),
            watcher_enabled: default_watcher_enabled(),
            watcher_interval_secs: default_watcher_interval_secs(),
            watcher_battery_threshold: default_watcher_battery_threshold(),
            watcher_disk_min_gb: default_watcher_disk_min_gb(),
            plugins_dir: default_plugins_dir(),
        }
    }
}

impl Config {
    pub fn load_from_file(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file at {:?}", path))?;
        let config: Config = toml::from_str(&content)
            .with_context(|| format!("Failed to parse config file at {:?}", path))?;
        Ok(config)
    }

    pub fn save_to_file(&self, path: &Path) -> Result<()> {
        let serialized = toml::to_string_pretty(self)
            .context("Failed to serialize config to TOML")?;
        std::fs::write(path, serialized)
            .with_context(|| format!("Failed to write config file at {:?}", path))?;
        Ok(())
    }

    pub fn load_or_default(path: &Path) -> Self {
        match Self::load_from_file(path) {
            Ok(cfg) => cfg,
            Err(e) => {
                if path.exists() {
                    tracing::warn!(
                        "Failed to parse config at {:?} ({}). Falling back to safe defaults.",
                        path,
                        e
                    );
                }
                Self::default()
            }
        }
    }
}
