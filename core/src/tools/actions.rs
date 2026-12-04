use crate::permissions::PermissionLevel;
use crate::sandbox::Sandbox;
use crate::tools::Tool;
use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use schemars::{schema_for, JsonSchema};
use serde::Deserialize;
use std::fs;
use std::path::Path;
use std::sync::Arc;

const ALLOWED_APP_NAMES: &[&str] = &[
    "notepad",
    "notepad.exe",
    "calc",
    "calc.exe",
    "calculator",
    "mspaint",
    "mspaint.exe",
    "explorer",
    "explorer.exe",
    "snippingtool",
    "snippingtool.exe",
    "code",
    "chrome",
    "msedge",
    "firefox",
    "vlc",
    "spotify",
];

const BLOCKED_OPEN_EXTENSIONS: &[&str] = &[
    "exe", "bat", "cmd", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "msi", "scr", "com",
    "hta", "cpl", "reg", "lnk",
];

// ---------------------------------------------------------------------------
// 1. open_app
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OpenAppArgs {
    #[schemars(description = "Allowlisted application name, http/https URL, or sandboxed document path to open")]
    target: String,
}

pub struct OpenAppTool {
    sandbox: Arc<Sandbox>,
}

impl OpenAppTool {
    pub fn new(sandbox: Arc<Sandbox>) -> Self {
        Self { sandbox }
    }
}

fn validate_open_target(target: &str, sandbox: &Sandbox) -> Result<String> {
    let trimmed = target.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        bail!("Invalid empty or control-character target");
    }

    // Block UNC / network share paths (prevents NTLM credential leaks on Windows)
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        bail!("UNC/network paths are not permitted in open_app: '{}'", trimmed);
    }

    // If it looks like a URI scheme, only allow http:// or https://
    if let Some(idx) = trimmed.find("://") {
        let scheme = trimmed[..idx].to_lowercase();
        if scheme == "http" || scheme == "https" {
            return Ok(trimmed.to_string());
        }
        bail!("Unsupported URI scheme '{}://' in open_app", scheme);
    }

    // Block other Windows URI schemes like ms-msdt:, mailto:, etc.
    if trimmed.contains(':') && !trimmed.chars().nth(1).is_some_and(|c| c == ':') {
        bail!("Unsupported URI scheme in open_app: '{}'", trimmed);
    }

    // Allowlisted benign GUI application names
    let lower = trimmed.to_lowercase();
    if ALLOWED_APP_NAMES.contains(&lower.as_str()) {
        return Ok(lower);
    }

    // Otherwise, must be a sandboxed non-executable document/folder path
    let path = Path::new(trimmed);
    let verified = sandbox.check_path(path)?;
    if let Some(ext) = verified.extension().and_then(|e| e.to_str()) {
        if BLOCKED_OPEN_EXTENSIONS.contains(&ext.to_lowercase().as_str()) {
            bail!(
                "Opening executable or script files ('.{}') is blocked for safety",
                ext
            );
        }
    }

    Ok(verified.to_string_lossy().to_string())
}

#[async_trait]
impl Tool for OpenAppTool {
    fn name(&self) -> &str {
        "open_app"
    }

    fn description(&self) -> &str {
        "Open an allowlisted application, http/https URL, or sandboxed document on the host PC (requires user confirmation)."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(OpenAppArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Confirm
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        let args: OpenAppArgs = serde_json::from_value(args)
            .context("Invalid arguments for open_app")?;

        let validated_target = validate_open_target(&args.target, &self.sandbox)?;

        match open::that_detached(&validated_target) {
            Ok(()) => Ok(format!("Successfully launched '{}'", validated_target)),
            Err(e) => Ok(format!("Failed to launch '{}': {}", validated_target, e)),
        }
    }
}

// ---------------------------------------------------------------------------
// 2. move_file
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MoveFileArgs {
    #[schemars(description = "Source file path")]
    source: String,
    #[schemars(description = "Destination file or directory path")]
    destination: String,
}

pub struct MoveFileTool {
    sandbox: Arc<Sandbox>,
}

impl MoveFileTool {
    pub fn new(sandbox: Arc<Sandbox>) -> Self {
        Self { sandbox }
    }
}

#[async_trait]
impl Tool for MoveFileTool {
    fn name(&self) -> &str {
        "move_file"
    }

    fn description(&self) -> &str {
        "Move or rename a file from source to destination (requires user confirmation)."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(MoveFileArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Confirm
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        let args: MoveFileArgs = serde_json::from_value(args)
            .context("Invalid arguments for move_file")?;

        let verified_source = self.sandbox.check_path(Path::new(&args.source))?;
        let verified_dest = self.sandbox.check_destination_path(Path::new(&args.destination))?;

        // If destination is an existing directory, append the source filename
        let final_dest = if verified_dest.is_dir() {
            let filename = verified_source
                .file_name()
                .context("Source path must have a file name")?;
            verified_dest.join(filename)
        } else {
            verified_dest
        };

        if final_dest.exists() {
            bail!(
                "Destination {:?} already exists. Refusing to overwrite existing file.",
                final_dest
            );
        }

        // Re-verify source immediately before rename to reduce TOCTOU window
        let verified_source = self.sandbox.check_path(&verified_source)?;
        fs::rename(&verified_source, &final_dest)
            .with_context(|| format!("Failed to move {:?} to {:?}", verified_source, final_dest))?;

        Ok(format!(
            "Successfully moved {:?} to {:?}",
            verified_source, final_dest
        ))
    }
}

// ---------------------------------------------------------------------------
// 3. delete_file
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteFileArgs {
    #[schemars(description = "Path of the file to move to the Recycle Bin")]
    path: String,
}

pub struct DeleteFileTool {
    sandbox: Arc<Sandbox>,
}

impl DeleteFileTool {
    pub fn new(sandbox: Arc<Sandbox>) -> Self {
        Self { sandbox }
    }
}

#[async_trait]
impl Tool for DeleteFileTool {
    fn name(&self) -> &str {
        "delete_file"
    }

    fn description(&self) -> &str {
        "Safely move a file to the system Recycle Bin (requires user confirmation, never permanent)."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(DeleteFileArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Confirm
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        let args: DeleteFileArgs = serde_json::from_value(args)
            .context("Invalid arguments for delete_file")?;

        let verified_path = self.sandbox.check_path(Path::new(&args.path))?;

        // Safety: ONLY send to trash/recycle bin, NEVER permanent fs::remove_file
        let verified_path = self.sandbox.check_path(&verified_path)?;
        trash::delete(&verified_path)
            .with_context(|| format!("Failed to move {:?} to the Recycle Bin", verified_path))?;

        Ok(format!(
            "File {:?} has been safely moved to the Recycle Bin.",
            verified_path
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_validate_open_target_blocks_unsafe_targets() {
        let dir = tempdir().expect("tempdir");
        let doc = dir.path().join("notes.txt");
        let exe = dir.path().join("evil.exe");
        fs::write(&doc, "hello").expect("write doc");
        fs::write(&exe, "mz").expect("write exe");

        let sandbox = Sandbox::new(&[dir.path().to_path_buf()]).expect("sandbox");

        assert!(validate_open_target("notepad", &sandbox).is_ok());
        assert!(validate_open_target("https://example.com", &sandbox).is_ok());
        assert!(validate_open_target(&doc.to_string_lossy(), &sandbox).is_ok());

        assert!(validate_open_target("cmd.exe", &sandbox).is_err());
        assert!(validate_open_target("powershell", &sandbox).is_err());
        assert!(validate_open_target("\\\\attacker\\share\\file", &sandbox).is_err());
        assert!(validate_open_target("file:///C:/Windows/System32/cmd.exe", &sandbox).is_err());
        assert!(validate_open_target(&exe.to_string_lossy(), &sandbox).is_err());
    }

    #[tokio::test]
    async fn test_move_file_refuses_overwrite() {
        let dir = tempdir().expect("tempdir");
        let src = dir.path().join("src.txt");
        let dst = dir.path().join("dst.txt");
        fs::write(&src, "new").expect("write src");
        fs::write(&dst, "existing").expect("write dst");

        let sandbox = Arc::new(Sandbox::new(&[dir.path().to_path_buf()]).expect("sandbox"));
        let tool = MoveFileTool::new(sandbox);
        let res = tool
            .run(serde_json::json!({
                "source": src.to_string_lossy(),
                "destination": dst.to_string_lossy()
            }))
            .await;

        assert!(res.is_err(), "move_file must refuse to overwrite existing file");
        assert_eq!(fs::read_to_string(&dst).expect("read dst"), "existing");
    }

    #[tokio::test]
    async fn test_delete_file_moves_to_recycle_bin_and_recovers() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("recoverable_test_file.txt");
        fs::write(&file_path, "important data").expect("write file");

        let sandbox = Arc::new(Sandbox::new(&[dir.path().to_path_buf()]).expect("sandbox"));
        let tool = DeleteFileTool::new(Arc::clone(&sandbox));

        let res = tool
            .run(serde_json::json!({ "path": file_path.to_string_lossy() }))
            .await
            .expect("delete_file should succeed");

        assert!(res.contains("Recycle Bin"));
        assert!(!file_path.exists(), "Deleted file must no longer exist at original path");

        // Recover the trashed item from the Recycle Bin when OS shell enumeration is available
        let parent_name = dir
            .path()
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        if let Ok(items) = trash::os_limited::list() {
            let matching: Vec<_> = items
                .into_iter()
                .filter(|item| {
                    item.name
                        .to_string_lossy()
                        .to_lowercase()
                        .starts_with("recoverable_test_file")
                        && item
                            .original_parent
                            .to_string_lossy()
                            .to_lowercase()
                            .contains(&parent_name)
                })
                .collect();
            if !matching.is_empty() {
                trash::os_limited::restore_all(matching).expect("restore from recycle bin");
                assert!(file_path.exists(), "Recovered file must exist at original path");
                assert_eq!(
                    fs::read_to_string(&file_path).expect("read recovered"),
                    "important data"
                );
            }
        }
    }

    #[tokio::test]
    async fn test_move_file_backup_and_recovery() {
        let dir = tempdir().expect("tempdir");
        let original = dir.path().join("important.txt");
        let backup_dir = dir.path().join("backup");
        fs::create_dir(&backup_dir).expect("mkdir");
        fs::write(&original, "critical state").expect("write original");

        let sandbox = Arc::new(Sandbox::new(&[dir.path().to_path_buf()]).expect("sandbox"));
        let move_tool = MoveFileTool::new(sandbox);

        // Move to backup directory
        move_tool
            .run(serde_json::json!({
                "source": original.to_string_lossy(),
                "destination": backup_dir.to_string_lossy()
            }))
            .await
            .expect("move to backup");
        let backed_up = backup_dir.join("important.txt");
        assert!(!original.exists());
        assert!(backed_up.exists());

        // Recover back to original path
        move_tool
            .run(serde_json::json!({
                "source": backed_up.to_string_lossy(),
                "destination": original.to_string_lossy()
            }))
            .await
            .expect("recover from backup");
        assert!(original.exists());
        assert_eq!(fs::read_to_string(&original).expect("read"), "critical state");
    }

    #[tokio::test]
    async fn test_delete_file_rejects_unauthorized_directory() {
        let allowed_dir = tempdir().expect("allowed");
        let outside_dir = tempdir().expect("outside");
        let outside_file = outside_dir.path().join("secret.txt");
        fs::write(&outside_file, "do not delete").expect("write outside");

        let sandbox = Arc::new(Sandbox::new(&[allowed_dir.path().to_path_buf()]).expect("sandbox"));
        let tool = DeleteFileTool::new(sandbox);

        let res = tool
            .run(serde_json::json!({ "path": outside_file.to_string_lossy() }))
            .await;

        assert!(res.is_err(), "delete_file must reject unauthorized directory");
        assert!(outside_file.exists(), "Unauthorized file must remain untouched");
    }
}
