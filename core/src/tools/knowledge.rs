use crate::permissions::PermissionLevel;
use crate::rag::RagEngine;
use crate::sandbox::Sandbox;
use crate::tools::Tool;
use anyhow::{Context, Result};
use async_trait::async_trait;
use schemars::{schema_for, JsonSchema};
use serde::Deserialize;
use std::path::Path;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// 1. index_notes
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct IndexNotesArgs {
    #[schemars(description = "Directory path containing notes or text/code files to index")]
    path: String,
}

pub struct IndexNotesTool {
    sandbox: Arc<Sandbox>,
    rag: Arc<RagEngine>,
}

impl IndexNotesTool {
    pub fn new(sandbox: Arc<Sandbox>, rag: Arc<RagEngine>) -> Self {
        Self { sandbox, rag }
    }
}

#[async_trait]
impl Tool for IndexNotesTool {
    fn name(&self) -> &str {
        "index_notes"
    }

    fn description(&self) -> &str {
        "Index text, markdown, and code files in a folder into local RAG vector memory for semantic search."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(IndexNotesArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Safe
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        let args: IndexNotesArgs =
            serde_json::from_value(args).context("Invalid arguments for index_notes")?;

        let report = self
            .rag
            .index_directory(&self.sandbox, Path::new(&args.path))
            .await?;

        let (total_files, total_chunks) = self.rag.stats().unwrap_or((0, 0));
        let mut summary = format!(
            "Indexed directory {:?}:\n  - Scanned: {} eligible files\n  - Newly indexed/updated: {} files ({} chunks)\n  - Skipped unchanged: {} files\n  - Total knowledge base: {} files, {} chunks",
            args.path,
            report.files_scanned,
            report.files_indexed,
            report.chunks_stored,
            report.files_skipped_unchanged,
            total_files,
            total_chunks
        );

        if let Some(note) = report.embedding_note {
            summary.push_str(&format!("\n  - Note: {}", note));
        }

        Ok(summary)
    }
}

// ---------------------------------------------------------------------------
// 2. search_notes
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchNotesArgs {
    #[schemars(description = "Natural language query or keywords to search in indexed notes and memory")]
    query: String,
    #[schemars(description = "Optional max number of matching excerpts to return (default 5, max 10)")]
    limit: Option<usize>,
}

pub struct SearchNotesTool {
    rag: Arc<RagEngine>,
}

impl SearchNotesTool {
    pub fn new(rag: Arc<RagEngine>) -> Self {
        Self { rag }
    }
}

#[async_trait]
impl Tool for SearchNotesTool {
    fn name(&self) -> &str {
        "search_notes"
    }

    fn description(&self) -> &str {
        "Search indexed local documents and remembered personal notes using semantic vector similarity."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(SearchNotesArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Safe
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        let args: SearchNotesArgs =
            serde_json::from_value(args).context("Invalid arguments for search_notes")?;
        let top_k = args.limit.unwrap_or(5).clamp(1, 10);

        let hits = self.rag.search(&args.query, top_k).await?;
        if hits.is_empty() {
            let (total_files, total_chunks) = self.rag.stats().unwrap_or((0, 0));
            return Ok(format!(
                "No matching notes found for '{}'. (Knowledge base currently has {} files and {} chunks; use index_notes on a folder first if needed.)",
                args.query, total_files, total_chunks
            ));
        }

        let mode = if hits[0].used_semantic {
            "semantic+hybrid"
        } else {
            "lexical fallback"
        };

        let mut lines = vec![format!("Top {} note matches ({}):", hits.len(), mode)];
        for (idx, hit) in hits.iter().enumerate() {
            lines.push(format!(
                "[{}] {} (chunk #{}, score: {:.3}):\n{}",
                idx + 1,
                hit.file_path,
                hit.chunk_index,
                hit.score,
                hit.content
            ));
        }

        Ok(lines.join("\n\n"))
    }
}

// ---------------------------------------------------------------------------
// 3. remember_fact
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RememberFactArgs {
    #[schemars(description = "Short topic or label for the memory (e.g. 'wifi_password', 'project_deadline')")]
    topic: String,
    #[schemars(description = "Fact, note, or preference to remember")]
    content: String,
}

pub struct RememberFactTool {
    rag: Arc<RagEngine>,
}

impl RememberFactTool {
    pub fn new(rag: Arc<RagEngine>) -> Self {
        Self { rag }
    }
}

#[async_trait]
impl Tool for RememberFactTool {
    fn name(&self) -> &str {
        "remember_fact"
    }

    fn description(&self) -> &str {
        "Save a personal fact, note, or preference into persistent local memory for later recall."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(RememberFactArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Safe
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        let args: RememberFactArgs =
            serde_json::from_value(args).context("Invalid arguments for remember_fact")?;

        let embedded = self.rag.remember_fact(&args.topic, &args.content).await?;
        let mode = if embedded {
            "with vector embedding"
        } else {
            "as text chunk (pull embedding model for vector search)"
        };

        Ok(format!(
            "Saved memory under topic '{}' {}.",
            args.topic.trim(),
            mode
        ))
    }
}
