use crate::permissions::PermissionLevel;
use crate::rag::{RagEngine, SearchFilter};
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
    #[schemars(description = "Optional file extension filter without dot (e.g. 'md', 'rs', 'txt')")]
    extension: Option<String>,
    #[schemars(description = "Optional folder or filename substring filter")]
    path_prefix: Option<String>,
    #[schemars(description = "Optional topic or section heading filter")]
    topic: Option<String>,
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
        let filter = SearchFilter {
            extension: args.extension,
            path_prefix: args.path_prefix,
            topic: args.topic,
            min_score: None,
        };

        let hits = self.rag.search_filtered(&args.query, top_k, &filter).await?;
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
                "[{}] Source: {} (chunk #{}, score: {:.3}):\n{}",
                idx + 1,
                hit.citation(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::OllamaClient;
    use crate::memory::Memory;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_knowledge_tools_remember_index_and_search() {
        let dir = tempdir().expect("tempdir");
        let notes_dir = dir.path().join("docs");
        std::fs::create_dir(&notes_dir).expect("mkdir");
        std::fs::write(notes_dir.join("guide.txt"), "Backup port is 9443 for local sync.")
            .expect("write");

        let sandbox = Arc::new(Sandbox::new(&[notes_dir.clone()]).expect("sandbox"));
        let memory = Memory::new(&dir.path().join("ktools.db")).expect("memory");
        let llm = OllamaClient::new("http://127.0.0.1:19999", "qwen2.5:3b");
        let rag = Arc::new(RagEngine::new(memory, llm, "nomic-embed-text"));

        let remember_tool = RememberFactTool::new(Arc::clone(&rag));
        let rem_res = remember_tool
            .run(serde_json::json!({
                "topic": "printer_ip",
                "content": "Office printer is at 192.168.1.42"
            }))
            .await
            .expect("remember_fact");
        assert!(rem_res.contains("printer_ip"));

        let index_tool = IndexNotesTool::new(sandbox, Arc::clone(&rag));
        let idx_res = index_tool
            .run(serde_json::json!({ "path": notes_dir.to_string_lossy() }))
            .await
            .expect("index_notes");
        assert!(idx_res.contains("Newly indexed/updated: 1 files"));

        let search_tool = SearchNotesTool::new(rag);
        let search_res = search_tool
            .run(serde_json::json!({ "query": "Office printer", "limit": 3 }))
            .await
            .expect("search_notes");
        assert!(search_res.contains("192.168.1.42"));
    }
}
