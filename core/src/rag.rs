use crate::llm::OllamaClient;
use crate::memory::Memory;
use crate::sandbox::Sandbox;
use anyhow::Result;
use rusqlite::params;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

const MAX_INDEXABLE_FILE_BYTES: u64 = 1_048_576; // 1 MB cap per text file
const CHUNK_MAX_CHARS: usize = 800;
const CHUNK_OVERLAP_CHARS: usize = 120;
const EMBED_BATCH_SIZE: usize = 16;

const INDEXABLE_EXTENSIONS: &[&str] = &[
    "txt", "md", "rs", "toml", "json", "csv", "py", "js", "ts", "html", "xml", "log", "yaml",
    "yml",
];

const IGNORED_DIRS: &[&str] = &["target", ".git", "node_modules", ".cargo", "__pycache__"];

#[derive(Debug, Clone)]
pub struct IndexReport {
    pub files_scanned: usize,
    pub files_indexed: usize,
    pub files_skipped_unchanged: usize,
    pub chunks_stored: usize,
    pub embeddings_generated: bool,
    pub embedding_note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub file_path: String,
    pub chunk_index: usize,
    pub content: String,
    pub score: f32,
    pub used_semantic: bool,
    pub section_title: String,
    pub start_line: usize,
    pub end_line: usize,
    pub extension: String,
}

impl SearchHit {
    /// Format a human-readable source citation (e.g. `notes.md:12-28 [Architecture]`).
    pub fn citation(&self) -> String {
        if self.file_path.starts_with("memory://") {
            self.file_path.clone()
        } else if self.section_title.is_empty() {
            format!("{}:{}-{}", self.file_path, self.start_line, self.end_line)
        } else {
            format!(
                "{}:{}-{} [{}]",
                self.file_path, self.start_line, self.end_line, self.section_title
            )
        }
    }
}

#[derive(Debug, Clone)]
pub struct DocumentChunk {
    pub content: String,
    pub section_title: String,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    pub extension: Option<String>,
    pub path_prefix: Option<String>,
    pub topic: Option<String>,
    pub min_score: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct RagEvalCase {
    pub query: String,
    pub expected_path_substr: String,
    pub filter: SearchFilter,
}

#[derive(Debug, Clone)]
pub struct RagEvalReport {
    pub total_cases: usize,
    pub hits_at_k: usize,
    pub recall_at_k: f32,
    pub precision_at_k: f32,
    pub mrr: f32,
}

/// Structure-aware document chunker that preserves Markdown headings and line ranges.
pub fn chunk_document(text: &str, max_chars: usize, overlap_chars: usize) -> Vec<DocumentChunk> {
    if text.trim().is_empty() || max_chars == 0 {
        return Vec::new();
    }

    let lines: Vec<&str> = text.lines().collect();
    let mut chunks = Vec::new();
    let mut current_section = String::new();
    let mut buf = String::new();
    let mut buf_start_line = 1usize;

    let flush_buf = |buf: &mut String,
                     start_line: usize,
                     end_line: usize,
                     section: &str,
                     out: &mut Vec<DocumentChunk>| {
        let trimmed = buf.trim();
        if trimmed.is_empty() {
            buf.clear();
            return;
        }
        if trimmed.chars().count() <= max_chars {
            out.push(DocumentChunk {
                content: trimmed.to_string(),
                section_title: section.to_string(),
                start_line,
                end_line: end_line.max(start_line),
            });
        } else {
            for piece in chunk_text(trimmed, max_chars, overlap_chars) {
                out.push(DocumentChunk {
                    content: piece,
                    section_title: section.to_string(),
                    start_line,
                    end_line: end_line.max(start_line),
                });
            }
        }
        buf.clear();
    };

    for (idx, line) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();

        if trimmed.starts_with('#') {
            let heading = trimmed.trim_start_matches('#').trim();
            if !heading.is_empty() {
                if !buf.trim().is_empty() {
                    flush_buf(&mut buf, buf_start_line, line_no.saturating_sub(1), &current_section, &mut chunks);
                }
                current_section = heading.to_string();
                buf_start_line = line_no;
            }
        }

        if buf.is_empty() {
            buf_start_line = line_no;
        }

        let projected = buf.chars().count() + line.chars().count() + 1;
        if projected > max_chars && !buf.trim().is_empty() {
            flush_buf(&mut buf, buf_start_line, line_no.saturating_sub(1), &current_section, &mut chunks);
            buf_start_line = line_no;
        }

        if !buf.is_empty() {
            buf.push('\n');
        }
        buf.push_str(line);

        // Prefer natural paragraph breaks once chunk is reasonably full
        if trimmed.is_empty() && buf.chars().count() >= (max_chars * 2) / 3 {
            flush_buf(&mut buf, buf_start_line, line_no, &current_section, &mut chunks);
            buf_start_line = line_no + 1;
        }
    }

    if !buf.trim().is_empty() {
        flush_buf(&mut buf, buf_start_line, lines.len().max(1), &current_section, &mut chunks);
    }

    chunks
}

/// Split text into overlapping character chunks aligned to whitespace boundaries where possible.
pub fn chunk_text(text: &str, max_chars: usize, overlap_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return Vec::new();
    }

    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= max_chars {
        return vec![trimmed.to_string()];
    }

    let step_back = overlap_chars.min(max_chars / 2);
    let mut chunks = Vec::new();
    let mut start = 0usize;

    while start < chars.len() {
        let mut end = (start + max_chars).min(chars.len());
        if end < chars.len() {
            // Prefer splitting on a newline or space near the end of the window
            let search_floor = start + (max_chars / 2);
            if let Some(split_pos) = (search_floor..end)
                .rev()
                .find(|&i| chars[i] == '\n' || chars[i].is_whitespace())
            {
                end = split_pos;
            }
        }

        let slice: String = chars[start..end].iter().collect();
        let cleaned = slice.trim();
        if !cleaned.is_empty() {
            chunks.push(cleaned.to_string());
        }

        if end >= chars.len() {
            break;
        }
        let next_start = end.saturating_sub(step_back);
        start = if next_start <= start { end } else { next_start };
    }

    chunks
}

pub fn encode_embedding(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes
}

pub fn decode_embedding(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&chunk| f32::from_le_bytes(chunk))
        .collect()
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }

    let mut dot = 0.0_f32;
    let mut norm_a = 0.0_f32;
    let mut norm_b = 0.0_f32;

    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }

    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= 1e-8 {
        0.0
    } else {
        dot / denom
    }
}

/// Lightweight lexical overlap score used as fallback or subtle hybrid boost.
pub fn lexical_score(query: &str, content: &str) -> f32 {
    let q_terms: HashSet<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .map(|s| s.to_lowercase())
        .filter(|s| s.len() >= 2)
        .collect();

    if q_terms.is_empty() {
        return 0.0;
    }

    let lower_content = content.to_lowercase();
    let hits = q_terms
        .iter()
        .filter(|term| lower_content.contains(term.as_str()))
        .count();

    hits as f32 / q_terms.len() as f32
}

fn is_indexable_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    INDEXABLE_EXTENSIONS.contains(&ext.to_lowercase().as_str())
}

/// Local RAG engine combining SQLite vector storage, Ollama embeddings, and lexical fallback.
#[derive(Clone)]
pub struct RagEngine {
    memory: Memory,
    llm: OllamaClient,
    embed_model: String,
}

impl RagEngine {
    pub fn new(memory: Memory, llm: OllamaClient, embed_model: impl Into<String>) -> Self {
        Self {
            memory,
            llm,
            embed_model: embed_model.into(),
        }
    }

    /// Incrementally index all eligible text/note/code files under a sandboxed directory.
    pub async fn index_directory(&self, sandbox: &Sandbox, raw_path: &Path) -> Result<IndexReport> {
        let verified_dir = sandbox.check_path(raw_path)?;

        let mut candidates = Vec::new();
        for entry in WalkDir::new(&verified_dir)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                if e.path_is_symlink() {
                    return false;
                }
                if e.file_type().is_dir() {
                    let name = e.file_name().to_string_lossy();
                    return !IGNORED_DIRS.contains(&name.as_ref());
                }
                true
            })
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if !is_indexable_file(path) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() == 0 || meta.len() > MAX_INDEXABLE_FILE_BYTES {
                continue;
            }
            let modified_unix = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);

            candidates.push((path.to_path_buf(), modified_unix, meta.len() as i64));
        }

        let files_scanned = candidates.len();
        let mut files_indexed = 0usize;
        let mut files_skipped_unchanged = 0usize;
        let mut chunks_stored = 0usize;
        let mut embeddings_available = true;
        let mut embedding_note = None;

        for (file_path, modified_unix, size_bytes) in candidates {
            let path_key = file_path.to_string_lossy().to_string();

            let unchanged = {
                let conn = self
                    .memory
                    .conn()
                    .lock()
                    .map_err(|e| anyhow::anyhow!("Database mutex poisoned: {}", e))?;
                let mut stmt = conn.prepare(
                    "SELECT modified_unix, size_bytes FROM knowledge_files WHERE path = ?1",
                )?;
                let existing: Option<(i64, i64)> = stmt
                    .query_row(params![&path_key], |row| Ok((row.get(0)?, row.get(1)?)))
                    .ok();
                existing == Some((modified_unix, size_bytes))
            };

            if unchanged {
                files_skipped_unchanged += 1;
                continue;
            }

            let Ok(raw_bytes) = fs::read(&file_path) else {
                continue;
            };
            let text = String::from_utf8_lossy(&raw_bytes);
            let chunks = chunk_document(&text, CHUNK_MAX_CHARS, CHUNK_OVERLAP_CHARS);
            if chunks.is_empty() {
                continue;
            }

            let ext = file_path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_lowercase())
                .unwrap_or_default();
            let file_name = file_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();

            let chunk_texts: Vec<String> = chunks.iter().map(|c| c.content.clone()).collect();
            let mut chunk_embeddings: Vec<Option<Vec<u8>>> = vec![None; chunks.len()];
            if embeddings_available {
                for (batch_idx, batch) in chunk_texts.chunks(EMBED_BATCH_SIZE).enumerate() {
                    let batch_vec = batch.to_vec();
                    match self.llm.embed(&self.embed_model, &batch_vec).await {
                        Ok(vecs) if vecs.len() == batch_vec.len() => {
                            let offset = batch_idx * EMBED_BATCH_SIZE;
                            for (i, vec) in vecs.into_iter().enumerate() {
                                chunk_embeddings[offset + i] = Some(encode_embedding(&vec));
                            }
                        }
                        Ok(_) => {
                            embeddings_available = false;
                            embedding_note = Some(
                                "Embedding response size mismatch; stored text chunks for lexical search."
                                    .to_string(),
                            );
                            break;
                        }
                        Err(e) => {
                            embeddings_available = false;
                            embedding_note = Some(format!(
                                "Stored text chunks without vectors ({}). Pull '{}' for semantic vector search.",
                                e, self.embed_model
                            ));
                            break;
                        }
                    }
                }
            }

            {
                let mut conn = self
                    .memory
                    .conn()
                    .lock()
                    .map_err(|e| anyhow::anyhow!("Database mutex poisoned: {}", e))?;
                let tx = conn.transaction()?;
                tx.execute(
                    "DELETE FROM knowledge_chunks WHERE file_path = ?1",
                    params![&path_key],
                )?;
                for (idx, (doc_chunk, emb_blob)) in
                    chunks.iter().zip(chunk_embeddings.iter()).enumerate()
                {
                    let model_label = emb_blob.as_ref().map(|_| self.embed_model.as_str());
                    tx.execute(
                        "INSERT INTO knowledge_chunks
                         (file_path, chunk_index, content, embedding, embed_model, extension, file_name, section_title, start_line, end_line, modified_unix)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                        params![
                            &path_key,
                            idx as i64,
                            &doc_chunk.content,
                            emb_blob.as_deref(),
                            model_label,
                            &ext,
                            &file_name,
                            &doc_chunk.section_title,
                            doc_chunk.start_line as i64,
                            doc_chunk.end_line as i64,
                            modified_unix
                        ],
                    )?;
                }
                tx.execute(
                    "INSERT INTO knowledge_files (path, modified_unix, size_bytes, indexed_at)
                     VALUES (?1, ?2, ?3, CURRENT_TIMESTAMP)
                     ON CONFLICT(path) DO UPDATE SET
                        modified_unix = excluded.modified_unix,
                        size_bytes = excluded.size_bytes,
                        indexed_at = CURRENT_TIMESTAMP",
                    params![&path_key, modified_unix, size_bytes],
                )?;
                tx.commit()?;
            }

            files_indexed += 1;
            chunks_stored += chunks.len();
        }

        Ok(IndexReport {
            files_scanned,
            files_indexed,
            files_skipped_unchanged,
            chunks_stored,
            embeddings_generated: embeddings_available && files_indexed > 0,
            embedding_note,
        })
    }

    /// Store a direct user fact/note inside the vector knowledge store.
    pub async fn remember_fact(&self, topic: &str, content: &str) -> Result<bool> {
        let key = format!("memory://{}", topic.trim());
        let formatted = format!("{}: {}", topic.trim(), content.trim());
        let chunks = chunk_text(&formatted, CHUNK_MAX_CHARS, CHUNK_OVERLAP_CHARS);
        if chunks.is_empty() {
            return Ok(false);
        }

        let mut embeddings: Vec<Option<Vec<u8>>> = vec![None; chunks.len()];
        let mut embedded = false;
        if let Ok(vecs) = self.llm.embed(&self.embed_model, &chunks).await {
            if vecs.len() == chunks.len() {
                embedded = true;
                for (i, v) in vecs.into_iter().enumerate() {
                    embeddings[i] = Some(encode_embedding(&v));
                }
            }
        }

        let mut conn = self
            .memory
            .conn()
            .lock()
            .map_err(|e| anyhow::anyhow!("Database mutex poisoned: {}", e))?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM knowledge_chunks WHERE file_path = ?1",
            params![&key],
        )?;
        for (idx, (chunk, emb)) in chunks.iter().zip(embeddings.iter()).enumerate() {
            let model_label = emb.as_ref().map(|_| self.embed_model.as_str());
            tx.execute(
                "INSERT INTO knowledge_chunks
                 (file_path, chunk_index, content, embedding, embed_model, extension, file_name, section_title, start_line, end_line, modified_unix)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'memory', ?6, ?7, 1, 1, 0)",
                params![
                    &key,
                    idx as i64,
                    chunk,
                    emb.as_deref(),
                    model_label,
                    topic.trim(),
                    topic.trim()
                ],
            )?;
        }
        tx.commit()?;

        Ok(embedded)
    }

    /// Retrieve top-K matching chunks using cosine similarity (or lexical fallback).
    pub async fn search(&self, query: &str, top_k: usize) -> Result<Vec<SearchHit>> {
        self.search_filtered(query, top_k, &SearchFilter::default()).await
    }

    /// Retrieve top-K matching chunks filtered by metadata (`extension`, `path_prefix`, `topic`, `min_score`).
    pub async fn search_filtered(
        &self,
        query: &str,
        top_k: usize,
        filter: &SearchFilter,
    ) -> Result<Vec<SearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }

        let query_vec: Option<Vec<f32>> = self
            .llm
            .embed(&self.embed_model, &[trimmed.to_string()])
            .await
            .ok()
            .and_then(|mut v| v.pop());

        let ext_filter = filter
            .extension
            .as_ref()
            .map(|e| e.trim().trim_start_matches('.').to_lowercase())
            .filter(|e| !e.is_empty());
        let path_filter = filter
            .path_prefix
            .as_ref()
            .map(|p| p.trim().to_lowercase())
            .filter(|p| !p.is_empty());
        let topic_filter = filter
            .topic
            .as_ref()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| !t.is_empty());

        let rows: Vec<(String, usize, String, Option<Vec<u8>>, String, usize, usize, String)> = {
            let conn = self
                .memory
                .conn()
                .lock()
                .map_err(|e| anyhow::anyhow!("Database mutex poisoned: {}", e))?;
            let mut stmt = conn.prepare(
                "SELECT file_path, chunk_index, content, embedding,
                        COALESCE(section_title, ''), COALESCE(start_line, 1), COALESCE(end_line, 1), COALESCE(extension, '')
                 FROM knowledge_chunks",
            )?;
            let mapped = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? as usize,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<Vec<u8>>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)? as usize,
                    row.get::<_, i64>(6)? as usize,
                    row.get::<_, String>(7)?,
                ))
            })?;
            mapped
                .filter_map(|r| r.ok())
                .filter(|(fp, _, _, _, sec, _, _, ext)| {
                    if let Some(ref want_ext) = ext_filter {
                        if ext.to_lowercase() != *want_ext {
                            return false;
                        }
                    }
                    if let Some(ref want_prefix) = path_filter {
                        if !fp.to_lowercase().contains(want_prefix) {
                            return false;
                        }
                    }
                    if let Some(ref want_topic) = topic_filter {
                        let topic_match = fp.to_lowercase().contains(want_topic)
                            || sec.to_lowercase().contains(want_topic);
                        if !topic_match {
                            return false;
                        }
                    }
                    true
                })
                .collect()
        };

        let min_score = filter.min_score.unwrap_or(0.0);
        let mut hits: Vec<SearchHit> = rows
            .into_iter()
            .filter_map(
                |(file_path, chunk_index, content, emb_blob, section_title, start_line, end_line, extension)| {
                    let lex = lexical_score(trimmed, &content);
                    let (score, used_semantic) = if let (Some(ref qv), Some(ref blob)) = (&query_vec, &emb_blob) {
                        let dv = decode_embedding(blob);
                        let cos = cosine_similarity(qv, &dv);
                        (cos * 0.85 + lex * 0.15, true)
                    } else if lex > 0.0 {
                        (lex, false)
                    } else {
                        return None;
                    };

                    if score < min_score {
                        return None;
                    }

                    Some(SearchHit {
                        file_path,
                        chunk_index,
                        content,
                        score,
                        used_semantic,
                        section_title,
                        start_line,
                        end_line,
                        extension,
                    })
                },
            )
            .collect();

        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(top_k);
        Ok(hits)
    }

    pub fn stats(&self) -> Result<(usize, usize)> {
        let conn = self
            .memory
            .conn()
            .lock()
            .map_err(|e| anyhow::anyhow!("Database mutex poisoned: {}", e))?;
        let files: i64 = conn.query_row("SELECT COUNT(*) FROM knowledge_files", [], |r| r.get(0))?;
        let chunks: i64 =
            conn.query_row("SELECT COUNT(*) FROM knowledge_chunks", [], |r| r.get(0))?;
        Ok((files as usize, chunks as usize))
    }
}

/// Evaluate RAG retrieval quality across labeled queries using Recall@K, Precision@K, and MRR.
pub async fn evaluate_rag(
    rag: &RagEngine,
    cases: &[RagEvalCase],
    top_k: usize,
) -> Result<RagEvalReport> {
    if cases.is_empty() || top_k == 0 {
        return Ok(RagEvalReport {
            total_cases: 0,
            hits_at_k: 0,
            recall_at_k: 0.0,
            precision_at_k: 0.0,
            mrr: 0.0,
        });
    }

    let mut hits_at_k = 0usize;
    let mut sum_precision = 0.0_f32;
    let mut sum_rr = 0.0_f32;

    for case in cases {
        let hits = rag.search_filtered(&case.query, top_k, &case.filter).await?;
        let needle = case.expected_path_substr.to_lowercase();

        let relevant_count = hits
            .iter()
            .filter(|h| h.file_path.to_lowercase().contains(&needle))
            .count();

        if relevant_count > 0 {
            hits_at_k += 1;
        }
        if !hits.is_empty() {
            sum_precision += relevant_count as f32 / hits.len() as f32;
        }

        if let Some(rank_idx) = hits
            .iter()
            .position(|h| h.file_path.to_lowercase().contains(&needle))
        {
            sum_rr += 1.0 / (rank_idx + 1) as f32;
        }
    }

    let total = cases.len() as f32;
    Ok(RagEvalReport {
        total_cases: cases.len(),
        hits_at_k,
        recall_at_k: hits_at_k as f32 / total,
        precision_at_k: sum_precision / total,
        mrr: sum_rr / total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_chunk_text_splits_with_overlap() {
        let text = "Paragraph one talks about Rust safety and sandboxing. ".repeat(30);
        let chunks = chunk_text(&text, 300, 50);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|c| c.chars().count() <= 300));
    }

    #[test]
    fn test_embedding_encode_decode_roundtrip_and_cosine() {
        let a = vec![1.0_f32, 0.0, 2.0, -1.5];
        let b = vec![1.0_f32, 0.0, 2.0, -1.5];
        let c = vec![-1.0_f32, 0.0, -2.0, 1.5];

        let encoded = encode_embedding(&a);
        let decoded = decode_embedding(&encoded);
        assert_eq!(a, decoded);
        assert!((cosine_similarity(&a, &b) - 1.0).abs() < 1e-6);
        assert!((cosine_similarity(&a, &c) + 1.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn test_rag_remember_and_lexical_fallback_search() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("test_rag.db");
        let memory = Memory::new(&db_path).expect("memory");
        // Unused port ensures embed falls back gracefully to lexical scoring
        let llm = OllamaClient::new("http://127.0.0.1:19999", "qwen2.5:3b");
        let rag = RagEngine::new(memory, llm, "nomic-embed-text");

        let _ = rag
            .remember_fact("wifi_backup", "Guest Wi-Fi password is ArthurLocal2026")
            .await
            .expect("remember");

        let hits = rag.search("What is the guest Wi-Fi password?", 3).await.expect("search");
        assert_eq!(hits.len(), 1);
        assert!(hits[0].content.contains("ArthurLocal2026"));
        assert!(!hits[0].used_semantic);
    }

    #[tokio::test]
    async fn test_rag_semantic_ranking_accuracy_and_top_k() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // Mock Ollama /api/embed returning deterministic 3D vectors based on input text
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);

                // Extract JSON body after \r\n\r\n
                let body_str = req_str.split("\r\n\r\n").nth(1).unwrap_or("{}");
                let parsed: serde_json::Value =
                    serde_json::from_str(body_str).unwrap_or_default();
                let inputs = parsed["input"].as_array().cloned().unwrap_or_default();

                let embeddings: Vec<Vec<f32>> = inputs
                    .iter()
                    .map(|val| {
                        let text = val.as_str().unwrap_or("").to_lowercase();
                        if text.contains("firewall") || text.contains("port 8443") {
                            vec![0.0, 0.0, 1.0]
                        } else if text.contains("pasta") || text.contains("recipe") {
                            vec![0.0, 1.0, 0.0]
                        } else {
                            vec![1.0, 0.0, 0.0]
                        }
                    })
                    .collect();

                let resp_body = serde_json::json!({ "embeddings": embeddings }).to_string();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = socket.write_all(http_resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        let dir = tempdir().expect("tempdir");
        let memory = Memory::new(&dir.path().join("semantic_rag.db")).expect("memory");
        let llm = OllamaClient::new(&format!("http://{}", addr), "qwen2.5:3b");
        let rag = RagEngine::new(memory, llm, "nomic-embed-text");

        assert!(rag.remember_fact("rust_note", "Ownership prevents data races").await.expect("mem1"));
        assert!(rag.remember_fact("cooking_note", "Boil pasta for 9 minutes").await.expect("mem2"));
        assert!(rag.remember_fact("firewall_note", "Allow HTTPS on port 8443").await.expect("mem3"));

        let hits = rag.search("firewall configuration", 2).await.expect("search");
        assert_eq!(hits.len(), 2, "search must respect top_k limit");
        assert!(hits[0].used_semantic, "must use semantic ranking when embedder is online");
        assert!(
            hits[0].content.contains("port 8443"),
            "most relevant semantic match must rank first, got: {}",
            hits[0].content
        );
        assert!(hits[0].score > hits[1].score, "top hit must outscore lower hits");
    }

    #[tokio::test]
    async fn test_rag_incremental_indexing_and_retrieval() {
        let dir = tempdir().expect("tempdir");
        let notes_dir = dir.path().join("notes");
        std::fs::create_dir(&notes_dir).expect("mkdir");
        std::fs::write(
            notes_dir.join("architecture.md"),
            "Arthur GPT uses SQLite and Rust sandboxing for local safety.",
        )
        .expect("write md");
        std::fs::write(
            notes_dir.join("shopping.txt"),
            "Buy coffee beans and oat milk.",
        )
        .expect("write txt");

        let sandbox = Sandbox::new(&[notes_dir.clone()]).expect("sandbox");
        let memory = Memory::new(&dir.path().join("idx_rag.db")).expect("memory");
        let llm = OllamaClient::new("http://127.0.0.1:19999", "qwen2.5:3b");
        let rag = RagEngine::new(memory, llm, "nomic-embed-text");

        let first = rag.index_directory(&sandbox, &notes_dir).await.expect("first index");
        assert_eq!(first.files_scanned, 2);
        assert_eq!(first.files_indexed, 2);

        let second = rag.index_directory(&sandbox, &notes_dir).await.expect("second index");
        assert_eq!(second.files_skipped_unchanged, 2);
        assert_eq!(second.files_indexed, 0);

        let hits = rag.search("SQLite sandboxing", 3).await.expect("search");
        assert!(!hits.is_empty());
        assert!(hits[0].file_path.ends_with("architecture.md"));
    }

    #[tokio::test]
    async fn test_rag_chunking_metadata_filtering_citations_and_eval() {
        let dir = tempdir().expect("tempdir");
        let notes_dir = dir.path().join("kb");
        std::fs::create_dir(&notes_dir).expect("mkdir");

        std::fs::write(
            notes_dir.join("security.md"),
            "# Sandbox\nPath traversal is blocked.\n\n# Audit\nEvery tool call is logged in SQLite.",
        )
        .expect("write md");
        std::fs::write(
            notes_dir.join("server.txt"),
            "Deployment port is 8443 and TLS is enabled.",
        )
        .expect("write txt");

        let sandbox = Sandbox::new(&[notes_dir.clone()]).expect("sandbox");
        let memory = Memory::new(&dir.path().join("eval_rag.db")).expect("memory");
        let llm = OllamaClient::new("http://127.0.0.1:19999", "qwen2.5:3b");
        let rag = RagEngine::new(memory, llm, "nomic-embed-text");

        rag.index_directory(&sandbox, &notes_dir)
            .await
            .expect("index");

        // Verify metadata filtering by extension (.md only)
        let md_hits = rag
            .search_filtered(
                "SQLite audit",
                5,
                &SearchFilter {
                    extension: Some("md".to_string()),
                    ..SearchFilter::default()
                },
            )
            .await
            .expect("filtered search");
        assert_eq!(md_hits.len(), 1);
        assert_eq!(md_hits[0].extension, "md");
        assert_eq!(md_hits[0].section_title, "Audit");
        assert!(md_hits[0].citation().contains("security.md:"));
        assert!(md_hits[0].citation().contains("[Audit]"));

        // Evaluate retrieval quality across benchmark cases
        let cases = vec![
            RagEvalCase {
                query: "SQLite audit logged".to_string(),
                expected_path_substr: "security.md".to_string(),
                filter: SearchFilter::default(),
            },
            RagEvalCase {
                query: "Deployment port 8443 TLS".to_string(),
                expected_path_substr: "server.txt".to_string(),
                filter: SearchFilter::default(),
            },
        ];

        let report = evaluate_rag(&rag, &cases, 2).await.expect("eval");
        assert_eq!(report.total_cases, 2);
        assert_eq!(report.hits_at_k, 2);
        assert!((report.recall_at_k - 1.0).abs() < 1e-6);
        assert!((report.mrr - 1.0).abs() < 1e-6);
    }
}
