pub mod brain;
pub mod config;
pub mod llm;
pub mod memory;
pub mod permissions;
pub mod sandbox;
pub mod tools;
pub mod tts;
pub mod vad;
pub mod voice;

use crate::brain::Brain;
use crate::config::Config;
use crate::memory::Memory;
use crate::sandbox::Sandbox;
use crate::tools::actions::{DeleteFileTool, MoveFileTool, OpenAppTool};
use crate::tools::files::{FindFilesTool, FolderSizesTool, ListDirTool, ReadTextFileTool};
use crate::tools::system::{BatteryStatusTool, DiskUsageTool, ListProcessesTool};
use crate::tools::ToolRegistry;
use anyhow::{Context, Result};
use std::sync::Arc;

pub fn create_default_brain(config: Config) -> Result<Brain> {
    let sandbox = Arc::new(
        Sandbox::new(&config.allowed_roots)
            .context("Failed to initialize sandbox with allowed roots")?,
    );

    let memory = Memory::new(&config.db_path)
        .context("Failed to initialize SQLite memory log")?;

    let mut registry = ToolRegistry::new();

    // Read-only (SAFE) tools
    registry.register(Arc::new(ListDirTool::new(Arc::clone(&sandbox))));
    registry.register(Arc::new(FolderSizesTool::new(Arc::clone(&sandbox))));
    registry.register(Arc::new(FindFilesTool::new(Arc::clone(&sandbox))));
    registry.register(Arc::new(ReadTextFileTool::new(Arc::clone(&sandbox))));
    registry.register(Arc::new(DiskUsageTool));
    registry.register(Arc::new(ListProcessesTool));
    registry.register(Arc::new(BatteryStatusTool));

    // Modifying (CONFIRM) tools
    registry.register(Arc::new(OpenAppTool));
    registry.register(Arc::new(MoveFileTool::new(Arc::clone(&sandbox))));
    registry.register(Arc::new(DeleteFileTool::new(Arc::clone(&sandbox))));

    Ok(Brain::new(config, registry, memory))
}
