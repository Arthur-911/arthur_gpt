use crate::permissions::PermissionLevel;
use crate::sandbox::Sandbox;
use crate::tools::Tool;
use anyhow::{Context, Result};
use async_trait::async_trait;
use schemars::{schema_for, JsonSchema};
use serde::Deserialize;
use std::fs;
use std::path::Path;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// 1. open_app
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OpenAppArgs {
    #[schemars(description = "Application name, executable, URL, or document path to open")]
    target: String,
}

pub struct OpenAppTool;

#[async_trait]
impl Tool for OpenAppTool {
    fn name(&self) -> &str {
        "open_app"
    }

    fn description(&self) -> &str {
        "Open an application, URL, or document on the host PC (requires user confirmation)."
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

        match open::that_detached(&args.target) {
            Ok(()) => Ok(format!("Successfully launched '{}'", args.target)),
            Err(e) => Ok(format!("Failed to launch '{}': {}", args.target, e)),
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
        trash::delete(&verified_path)
            .with_context(|| format!("Failed to move {:?} to the Recycle Bin", verified_path))?;

        Ok(format!(
            "File {:?} has been safely moved to the Recycle Bin.",
            verified_path
        ))
    }
}
