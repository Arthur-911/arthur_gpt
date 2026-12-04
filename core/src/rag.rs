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
            let chunks = chunk_text(&text, CHUNK_MAX_CHARS, CHUNK_OVERLAP_CHARS);
            if chunks.is_empty() {
                continue;
            }

            let mut chunk_embeddings: Vec<Option<Vec<u8>>> = vec![None; chunks.len()];
            if embeddings_available {
                for (batch_idx, batch) in chunks.chunks(EMBED_BATCH_SIZE).enumerate() {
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
                for (idx, (chunk_text_val, emb_blob)) in
                    chunks.iter().zip(chunk_embeddings.iter()).enumerate()
                {
                    let model_label = emb_blob.as_ref().map(|_| self.embed_model.as_str());
                    tx.execute(
                        "INSERT INTO knowledge_chunks (file_path, chunk_index, content, embedding, embed_model)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            &path_key,
                            idx as i64,
                            chunk_text_val,
                            emb_blob.as_deref(),
                            model_label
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
                "INSERT INTO knowledge_chunks (file_path, chunk_index, content, embedding, embed_model)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![&key, idx as i64, chunk, emb.as_deref(), model_label],
            )?;
        }
        tx.commit()?;

        Ok(embedded)
    }

    /// Retrieve top-K matching chunks using cosine similarity (or lexical fallback).
    pub async fn search(&self, query: &str, top_k: usize) -> Result<Vec<SearchHit>> {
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

        let rows: Vec<(String, usize, String, Option<Vec<u8>>)> = {
            let conn = self
                .memory
                .conn()
                .lock()
                .map_err(|e| anyhow::anyhow!("Database mutex poisoned: {}", e))?;
            let mut stmt = conn.prepare(
                "SELECT file_path, chunk_index, content, embedding FROM knowledge_chunks",
            )?;
            let mapped = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? as usize,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<Vec<u8>>>(3)?,
                ))
            })?;
            mapped.filter_map(|r| r.ok()).collect()
        };

        let mut hits: Vec<SearchHit> = rows
            .into_iter()
            .filter_map(|(file_path, chunk_index, content, emb_blob)| {
                let lex = lexical_score(trimmed, &content);
                if let (Some(ref qv), Some(ref blob)) = (&query_vec, &emb_blob) {
                    let dv = decode_embedding(blob);
                    let cos = cosine_similarity(qv, &dv);
                    // Hybrid score favors semantic similarity with a small exact-term boost
                    let combined = cos * 0.85 + lex * 0.15;
                    Some(SearchHit {
                        file_path,
                        chunk_index,
                        content,
                        score: combined,
                        used_semantic: true,
                    })
                } else if lex > 0.0 {
                    Some(SearchHit {
                        file_path,
                        chunk_index,
                        content,
                        score: lex,
                        used_semantic: false,
                    })
                } else {
                    None
                }
            })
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
}
