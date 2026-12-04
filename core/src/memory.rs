use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct AuditEvent {
    pub id: i64,
    pub session_id: String,
    pub event_type: String,
    pub tool_name: String,
    pub target: String,
    pub decision: String,
    pub details: String,
    pub timestamp: String,
}

#[derive(Debug, Clone)]
pub struct StoredMessage {
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub timestamp: String,
}

#[derive(Clone)]
pub struct Memory {
    conn: Arc<Mutex<Connection>>,
}

fn ensure_column(conn: &Connection, table: &str, column: &str, col_def: &str) -> Result<()> {
    let pragma = format!("PRAGMA table_info({})", table);
    let mut stmt = conn.prepare(&pragma)?;
    let existing: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    if !existing.iter().any(|c| c.eq_ignore_ascii_case(column)) {
        let alter = format!("ALTER TABLE {} ADD COLUMN {} {}", table, column, col_def);
        conn.execute(&alter, [])?;
    }
    Ok(())
}

impl Memory {
    pub fn new(db_path: &Path) -> Result<Self> {
        let conn = Connection::open(db_path)
            .with_context(|| format!("Failed to open SQLite database at {:?}", db_path))?;

        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                timestamp DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE IF NOT EXISTS tool_calls (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                args TEXT NOT NULL,
                result TEXT NOT NULL,
                timestamp DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE IF NOT EXISTS audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                event_type TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                target TEXT NOT NULL,
                decision TEXT NOT NULL,
                details TEXT NOT NULL,
                timestamp DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE IF NOT EXISTS knowledge_files (
                path TEXT PRIMARY KEY,
                modified_unix INTEGER NOT NULL,
                size_bytes INTEGER NOT NULL,
                indexed_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE IF NOT EXISTS knowledge_chunks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_path TEXT NOT NULL,
                chunk_index INTEGER NOT NULL,
                content TEXT NOT NULL,
                embedding BLOB,
                embed_model TEXT,
                extension TEXT NOT NULL DEFAULT '',
                file_name TEXT NOT NULL DEFAULT '',
                section_title TEXT NOT NULL DEFAULT '',
                start_line INTEGER NOT NULL DEFAULT 1,
                end_line INTEGER NOT NULL DEFAULT 1,
                modified_unix INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_knowledge_chunks_file ON knowledge_chunks(file_path);
            CREATE INDEX IF NOT EXISTS idx_audit_log_time ON audit_log(id DESC);
            ",
        )?;

        // Migrate existing databases seamlessly
        ensure_column(&conn, "knowledge_chunks", "extension", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(&conn, "knowledge_chunks", "file_name", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(&conn, "knowledge_chunks", "section_title", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(&conn, "knowledge_chunks", "start_line", "INTEGER NOT NULL DEFAULT 1")?;
        ensure_column(&conn, "knowledge_chunks", "end_line", "INTEGER NOT NULL DEFAULT 1")?;
        ensure_column(&conn, "knowledge_chunks", "modified_unix", "INTEGER NOT NULL DEFAULT 0")?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub(crate) fn conn(&self) -> &Arc<Mutex<Connection>> {
        &self.conn
    }

    pub fn log_message(&self, session_id: &str, role: &str, content: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Database mutex poisoned: {}", e))?;
        conn.execute(
            "INSERT INTO messages (session_id, role, content) VALUES (?1, ?2, ?3)",
            params![session_id, role, content],
        )?;
        Ok(())
    }

    pub fn log_tool_call(&self, session_id: &str, tool_name: &str, args: &str, result: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Database mutex poisoned: {}", e))?;
        conn.execute(
            "INSERT INTO tool_calls (session_id, tool_name, args, result) VALUES (?1, ?2, ?3, ?4)",
            params![session_id, tool_name, args, result],
        )?;
        Ok(())
    }

    pub fn log_audit(
        &self,
        session_id: &str,
        event_type: &str,
        tool_name: &str,
        target: &str,
        decision: &str,
        details: &str,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Database mutex poisoned: {}", e))?;
        conn.execute(
            "INSERT INTO audit_log (session_id, event_type, tool_name, target, decision, details)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![session_id, event_type, tool_name, target, decision, details],
        )?;
        Ok(())
    }

    pub fn recent_audit_events(&self, limit: usize) -> Result<Vec<AuditEvent>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Database mutex poisoned: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, event_type, tool_name, target, decision, details, COALESCE(timestamp, '')
             FROM audit_log ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                Ok(AuditEvent {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    event_type: row.get(2)?,
                    tool_name: row.get(3)?,
                    target: row.get(4)?,
                    decision: row.get(5)?,
                    details: row.get(6)?,
                    timestamp: row.get(7)?,
                })
            })?
            .filter_map(|r| r.ok())
            .collect();
        Ok(rows)
    }

    pub fn recent_messages(&self, limit: usize) -> Result<Vec<StoredMessage>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Database mutex poisoned: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT session_id, role, content, COALESCE(timestamp, '')
             FROM messages ORDER BY id DESC LIMIT ?1",
        )?;
        let mut rows: Vec<StoredMessage> = stmt
            .query_map(params![limit as i64], |row| {
                Ok(StoredMessage {
                    session_id: row.get(0)?,
                    role: row.get(1)?,
                    content: row.get(2)?,
                    timestamp: row.get(3)?,
                })
            })?
            .filter_map(|r| r.ok())
            .collect();
        rows.reverse();
        Ok(rows)
    }
}
