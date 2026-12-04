pub mod brain;
pub mod config;
pub mod eval;
pub mod llm;
pub mod memory;
pub mod permissions;
pub mod plugins;
pub mod rag;
pub mod sandbox;
pub mod tools;
pub mod tts;
pub mod vad;
pub mod voice;
pub mod watchers;

use crate::brain::Brain;
use crate::config::Config;
use crate::llm::OllamaClient;
use crate::memory::Memory;
use crate::rag::RagEngine;
use crate::sandbox::Sandbox;
use crate::tools::actions::{DeleteFileTool, MoveFileTool, OpenAppTool};
use crate::tools::files::{FindFilesTool, FolderSizesTool, ListDirTool, ReadTextFileTool};
use crate::tools::knowledge::{IndexNotesTool, RememberFactTool, SearchNotesTool};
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

    let rag = Arc::new(RagEngine::new(
        memory.clone(),
        OllamaClient::new(&config.ollama_url, &config.model),
        &config.embed_model,
    ));

    let mut registry = ToolRegistry::new();

    // Read-only (SAFE) tools
    registry.register(Arc::new(ListDirTool::new(Arc::clone(&sandbox))));
    registry.register(Arc::new(FolderSizesTool::new(Arc::clone(&sandbox))));
    registry.register(Arc::new(FindFilesTool::new(Arc::clone(&sandbox))));
    registry.register(Arc::new(ReadTextFileTool::new(Arc::clone(&sandbox))));
    registry.register(Arc::new(DiskUsageTool));
    registry.register(Arc::new(ListProcessesTool));
    registry.register(Arc::new(BatteryStatusTool));
    registry.register(Arc::new(IndexNotesTool::new(
        Arc::clone(&sandbox),
        Arc::clone(&rag),
    )));
    registry.register(Arc::new(SearchNotesTool::new(Arc::clone(&rag))));
    registry.register(Arc::new(RememberFactTool::new(Arc::clone(&rag))));

    // Modifying (CONFIRM) tools
    registry.register(Arc::new(OpenAppTool::new(Arc::clone(&sandbox))));
    registry.register(Arc::new(MoveFileTool::new(Arc::clone(&sandbox))));
    registry.register(Arc::new(DeleteFileTool::new(Arc::clone(&sandbox))));

    // Discover external plugins from config.plugins_dir without modifying core
    for plugin_tool in plugins::load_plugins_from_dir(&config.plugins_dir) {
        if registry.get(plugin_tool.name()).is_some() {
            tracing::warn!(
                "Skipping external plugin '{}': collides with existing built-in tool name",
                plugin_tool.name()
            );
            continue;
        }
        registry.register(plugin_tool);
    }

    Ok(Brain::new(config, registry, memory))
}
