use crate::permissions::PermissionLevel;
use crate::tools::Tool;
use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tracing::{info, warn};

const MAX_PLUGIN_OUTPUT_BYTES: usize = 32_768;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub name: String,
    pub description: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// `"safe"` or `"confirm"` (defaults to `"confirm"` for safety).
    #[serde(default = "default_permission")]
    pub permission: String,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_parameters_schema")]
    pub parameters_schema: serde_json::Value,
}

fn default_permission() -> String {
    "confirm".to_string()
}

fn default_timeout_secs() -> u64 {
    10
}

fn default_parameters_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {},
        "additionalProperties": true
    })
}

fn is_valid_plugin_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// External plugin tool executed as a JSON-over-stdio subprocess with strict timeouts and env sanitization.
pub struct PluginTool {
    manifest: PluginManifest,
    plugin_dir: PathBuf,
    permission_level: PermissionLevel,
}

impl PluginTool {
    pub fn from_manifest_file(manifest_path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(manifest_path)
            .with_context(|| format!("Failed to read plugin manifest {:?}", manifest_path))?;
        let manifest: PluginManifest = serde_json::from_str(&raw)
            .with_context(|| format!("Failed to parse plugin manifest {:?}", manifest_path))?;

        if !is_valid_plugin_name(&manifest.name) {
            bail!(
                "Invalid plugin name '{}': must be 1..=64 ASCII alphanumeric, '_' or '-' chars",
                manifest.name
            );
        }
        if manifest.command.trim().is_empty() {
            bail!("Plugin '{}' has an empty command", manifest.name);
        }

        let permission_level = match manifest.permission.trim().to_lowercase().as_str() {
            "safe" => PermissionLevel::Safe,
            _ => PermissionLevel::Confirm,
        };

        let plugin_dir = manifest_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();

        Ok(Self {
            manifest,
            plugin_dir,
            permission_level,
        })
    }

    fn resolve_command(&self) -> PathBuf {
        let cmd_path = Path::new(&self.manifest.command);
        if cmd_path.is_relative()
            && (self.manifest.command.contains('/') || self.manifest.command.contains('\\'))
        {
            self.plugin_dir.join(cmd_path)
        } else {
            cmd_path.to_path_buf()
        }
    }
}

#[async_trait]
impl Tool for PluginTool {
    fn name(&self) -> &str {
        &self.manifest.name
    }

    fn description(&self) -> &str {
        &self.manifest.description
    }

    fn schema(&self) -> serde_json::Value {
        self.manifest.parameters_schema.clone()
    }

    fn permission(&self) -> PermissionLevel {
        self.permission_level
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        if !args.is_object() {
            bail!("Plugin '{}' arguments must be a JSON object", self.manifest.name);
        }

        let resolved_cmd = self.resolve_command();
        let mut cmd = Command::new(&resolved_cmd);
        cmd.args(&self.manifest.args)
            .current_dir(&self.plugin_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        // Sanitize environment variables so secrets in parent env are not leaked to plugins
        cmd.env_clear();
        for key in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP", "PATHEXT", "COMSPEC"] {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "Failed to launch plugin '{}' ({:?})",
                self.manifest.name, resolved_cmd
            )
        })?;

        if let Some(mut stdin) = child.stdin.take() {
            let input_bytes = serde_json::to_vec(&args)?;
            stdin.write_all(&input_bytes).await?;
            stdin.shutdown().await?;
        }

        let timeout_secs = self.manifest.timeout_secs.clamp(1, 60);
        let output = match tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            child.wait_with_output(),
        )
        .await
        {
            Ok(res) => res.with_context(|| format!("Plugin '{}' wait failed", self.manifest.name))?,
            Err(_) => {
                bail!(
                    "Plugin '{}' timed out after {}s",
                    self.manifest.name,
                    timeout_secs
                );
            }
        };

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "Plugin '{}' failed ({}): {}",
                self.manifest.name,
                output.status,
                stderr.trim()
            );
        }

        let slice = if output.stdout.len() > MAX_PLUGIN_OUTPUT_BYTES {
            &output.stdout[..MAX_PLUGIN_OUTPUT_BYTES]
        } else {
            &output.stdout[..]
        };

        let text = String::from_utf8_lossy(slice).trim().to_string();
        if text.is_empty() {
            Ok(format!("Plugin '{}' completed with no output.", self.manifest.name))
        } else {
            Ok(text)
        }
    }
}

/// Discover and load `*/plugin.json` manifests from `plugins_dir` without modifying core code.
pub fn load_plugins_from_dir(plugins_dir: &Path) -> Vec<Arc<dyn Tool>> {
    let mut loaded = Vec::new();
    if !plugins_dir.exists() {
        return loaded;
    }

    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return loaded;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let manifest_path = path.join("plugin.json");
        if !manifest_path.exists() {
            continue;
        }

        match PluginTool::from_manifest_file(&manifest_path) {
            Ok(tool) => {
                info!(
                    "Loaded external plugin tool '{}' ({:?})",
                    tool.name(),
                    tool.permission()
                );
                loaded.push(Arc::new(tool) as Arc<dyn Tool>);
            }
            Err(e) => {
                warn!("Skipping invalid plugin at {:?}: {}", manifest_path, e);
            }
        }
    }

    loaded
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_plugin_discovery_and_execution() {
        let dir = tempdir().expect("tempdir");
        let plugin_sub = dir.path().join("echo_plugin");
        std::fs::create_dir(&plugin_sub).expect("mkdir");

        #[cfg(windows)]
        let manifest = serde_json::json!({
            "name": "echo_test_plugin",
            "description": "Echo stdin JSON in a subprocess",
            "command": "powershell",
            "args": ["-NoProfile", "-Command", "[Console]::In.ReadToEnd()"],
            "permission": "safe",
            "timeout_secs": 10,
            "parameters_schema": {
                "type": "object",
                "properties": { "msg": { "type": "string" } }
            }
        });

        #[cfg(unix)]
        let manifest = serde_json::json!({
            "name": "echo_test_plugin",
            "description": "Echo stdin JSON in a subprocess",
            "command": "cat",
            "args": [],
            "permission": "safe",
            "timeout_secs": 5,
            "parameters_schema": {
                "type": "object",
                "properties": { "msg": { "type": "string" } }
            }
        });

        std::fs::write(
            plugin_sub.join("plugin.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .expect("write manifest");

        let tools = load_plugins_from_dir(dir.path());
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name(), "echo_test_plugin");
        assert_eq!(tools[0].permission(), PermissionLevel::Safe);

        let out = tools[0]
            .run(serde_json::json!({ "msg": "hello_plugin" }))
            .await
            .expect("plugin run");
        assert!(out.contains("hello_plugin"));
    }

    #[tokio::test]
    async fn test_plugin_timeout_and_default_confirm_permission() {
        let dir = tempdir().expect("tempdir");
        let plugin_sub = dir.path().join("slow_plugin");
        std::fs::create_dir(&plugin_sub).expect("mkdir");

        #[cfg(windows)]
        let manifest = serde_json::json!({
            "name": "slow_test_plugin",
            "description": "Sleeps past timeout",
            "command": "powershell",
            "args": ["-NoProfile", "-Command", "Start-Sleep -Seconds 5"],
            "timeout_secs": 1
        });

        #[cfg(unix)]
        let manifest = serde_json::json!({
            "name": "slow_test_plugin",
            "description": "Sleeps past timeout",
            "command": "sleep",
            "args": ["5"],
            "timeout_secs": 1
        });

        std::fs::write(
            plugin_sub.join("plugin.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .expect("write manifest");

        let tools = load_plugins_from_dir(dir.path());
        assert_eq!(tools.len(), 1);
        // Omitted permission field must default to Confirm for safety
        assert_eq!(tools[0].permission(), PermissionLevel::Confirm);

        let err = tools[0]
            .run(serde_json::json!({}))
            .await
            .expect_err("slow plugin must time out");
        assert!(err.to_string().contains("timed out"));
    }
}
