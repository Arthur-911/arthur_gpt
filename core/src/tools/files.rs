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
use walkdir::WalkDir;

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    const TB: u64 = 1024 * GB;

    if bytes >= TB {
        format!("{:.2} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

// ---------------------------------------------------------------------------
// 1. list_dir
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListDirArgs {
    #[schemars(description = "Directory path to inspect")]
    path: String,
}

pub struct ListDirTool {
    sandbox: Arc<Sandbox>,
}

impl ListDirTool {
    pub fn new(sandbox: Arc<Sandbox>) -> Self {
        Self { sandbox }
    }
}

#[async_trait]
impl Tool for ListDirTool {
    fn name(&self) -> &str {
        "list_dir"
    }

    fn description(&self) -> &str {
        "List direct files and directory names inside a folder (does not calculate folder storage sizes)."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(ListDirArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Safe
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        let args: ListDirArgs = serde_json::from_value(args)
            .context("Invalid arguments for list_dir. Expected { path: string }")?;
        let verified_path = self.sandbox.check_path(Path::new(&args.path))?;

        let mut entries = Vec::new();
        let read_dir = fs::read_dir(&verified_path)
            .with_context(|| format!("Failed to read directory {:?}", verified_path))?;

        for entry in read_dir {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            let file_name = entry.file_name().to_string_lossy().to_string();
            let file_type = entry.file_type().ok();
            let is_dir = file_type.as_ref().map(|ft| ft.is_dir()).unwrap_or(false);
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);

            if is_dir {
                entries.push(format!("[DIR]  {}", file_name));
            } else {
                entries.push(format!("[FILE] {} ({})", file_name, format_bytes(size)));
            }
        }

        entries.sort();
        if entries.is_empty() {
            Ok(format!("Directory {:?} is empty.", verified_path))
        } else {
            Ok(format!("Contents of {:?}:\n{}", verified_path, entries.join("\n")))
        }
    }
}

// ---------------------------------------------------------------------------
// 2. folder_sizes
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FolderSizesArgs {
    #[schemars(description = "Directory path whose subfolders should be measured")]
    path: String,
}

pub struct FolderSizesTool {
    sandbox: Arc<Sandbox>,
}

impl FolderSizesTool {
    pub fn new(sandbox: Arc<Sandbox>) -> Self {
        Self { sandbox }
    }

    pub fn calculate_folder_sizes(&self, target_dir: &Path) -> Result<Vec<(String, u64)>> {
        let mut results = Vec::new();
        let read_dir = fs::read_dir(target_dir)
            .with_context(|| format!("Failed to read directory {:?}", target_dir))?;

        for entry in read_dir {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };

            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };

            // Must not follow symlinks
            if file_type.is_symlink() {
                continue;
            }

            if file_type.is_dir() {
                let subfolder_path = entry.path();
                let subfolder_name = entry.file_name().to_string_lossy().to_string();
                let mut total_size = 0u64;

                // Walk directory skipping symlinks and skipping unreadable dirs
                for walk_entry in WalkDir::new(&subfolder_path)
                    .follow_links(false)
                    .into_iter()
                    .filter_entry(|e| !e.path_is_symlink())
                {
                    match walk_entry {
                        Ok(we) => {
                            if we.file_type().is_file() {
                                if let Ok(meta) = we.metadata() {
                                    total_size += meta.len();
                                }
                            }
                        }
                        Err(_) => continue, // Skip unreadable directories
                    }
                }

                results.push((subfolder_name, total_size));
            }
        }

        // Sort descending by size
        results.sort_by_key(|a| std::cmp::Reverse(a.1));
        Ok(results)
    }
}

#[async_trait]
impl Tool for FolderSizesTool {
    fn name(&self) -> &str {
        "folder_sizes"
    }

    fn description(&self) -> &str {
        "Calculate the storage size of each subfolder in a directory, sorted largest to smallest. Always use this tool when the user asks how much storage, disk space, or size folders use."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(FolderSizesArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Safe
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        let args: FolderSizesArgs = serde_json::from_value(args)
            .context("Invalid arguments for folder_sizes. Expected { path: string }")?;
        let verified_path = self.sandbox.check_path(Path::new(&args.path))?;

        let sizes = self.calculate_folder_sizes(&verified_path)?;
        if sizes.is_empty() {
            return Ok(format!("No subfolders found inside {:?}", verified_path));
        }

        let mut lines = Vec::new();
        lines.push(format!("Folder sizes in {:?}:", verified_path));
        for (name, size) in sizes {
            lines.push(format!("  - {}: {}", name, format_bytes(size)));
        }

        Ok(lines.join("\n"))
    }
}

// ---------------------------------------------------------------------------
// 3. find_files
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FindFilesArgs {
    #[schemars(description = "Directory to search within")]
    path: String,
    #[schemars(description = "Optional substring to search for in file name")]
    name_pattern: Option<String>,
    #[schemars(description = "Optional file extension filter without dot (e.g. 'txt', 'rs', 'pdf')")]
    extension: Option<String>,
    #[schemars(description = "Optional minimum file size in bytes")]
    min_size_bytes: Option<u64>,
}

pub struct FindFilesTool {
    sandbox: Arc<Sandbox>,
}

impl FindFilesTool {
    pub fn new(sandbox: Arc<Sandbox>) -> Self {
        Self { sandbox }
    }
}

#[async_trait]
impl Tool for FindFilesTool {
    fn name(&self) -> &str {
        "find_files"
    }

    fn description(&self) -> &str {
        "Search for files matching name, extension, or minimum size filters."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(FindFilesArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Safe
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        let args: FindFilesArgs = serde_json::from_value(args)
            .context("Invalid arguments for find_files")?;
        let verified_path = self.sandbox.check_path(Path::new(&args.path))?;

        let mut matches = Vec::new();
        let target_ext = args.extension.map(|ext| ext.to_lowercase());
        let target_pattern = args.name_pattern.map(|p| p.to_lowercase());

        for entry in WalkDir::new(&verified_path)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }

            let path = entry.path();
            let file_name = path.file_name().unwrap_or_default().to_string_lossy().to_string();

            if let Some(ref ext) = target_ext {
                let actual_ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
                if &actual_ext != ext {
                    continue;
                }
            }

            if let Some(ref pattern) = target_pattern {
                if !file_name.to_lowercase().contains(pattern) {
                    continue;
                }
            }

            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if let Some(min_size) = args.min_size_bytes {
                if size < min_size {
                    continue;
                }
            }

            matches.push(format!("{} ({})", path.display(), format_bytes(size)));
            if matches.len() >= 50 {
                matches.push("... [results capped at 50 files]".to_string());
                break;
            }
        }

        if matches.is_empty() {
            Ok(format!("No matching files found under {:?}", verified_path))
        } else {
            Ok(format!("Matching files found:\n{}", matches.join("\n")))
        }
    }
}

// ---------------------------------------------------------------------------
// 4. read_text_file
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadTextFileArgs {
    #[schemars(description = "Path to the text file to read")]
    path: String,
    #[schemars(description = "Optional maximum bytes to read (capped to 32 KB maximum)")]
    max_bytes: Option<usize>,
}

pub struct ReadTextFileTool {
    sandbox: Arc<Sandbox>,
}

impl ReadTextFileTool {
    pub fn new(sandbox: Arc<Sandbox>) -> Self {
        Self { sandbox }
    }
}

#[async_trait]
impl Tool for ReadTextFileTool {
    fn name(&self) -> &str {
        "read_text_file"
    }

    fn description(&self) -> &str {
        "Read contents of a text file (size-capped to prevent overflow)."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(ReadTextFileArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Safe
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        let args: ReadTextFileArgs = serde_json::from_value(args)
            .context("Invalid arguments for read_text_file")?;
        let verified_path = self.sandbox.check_path(Path::new(&args.path))?;

        let file_bytes = fs::read(&verified_path)
            .with_context(|| format!("Failed to read file {:?}", verified_path))?;

        let max_limit = args.max_bytes.unwrap_or(16384).min(32768);
        let truncated = file_bytes.len() > max_limit;
        let slice = if truncated {
            &file_bytes[..max_limit]
        } else {
            &file_bytes[..]
        };

        let content = String::from_utf8_lossy(slice);
        if truncated {
            Ok(format!(
                "{}\n\n[Note: Output truncated at {} bytes out of {} total bytes]",
                content,
                max_limit,
                file_bytes.len()
            ))
        } else {
            Ok(content.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_folder_sizes_calculation() {
        let dir = tempdir().expect("tempdir");
        let sub_a = dir.path().join("alpha");
        let sub_b = dir.path().join("beta");
        fs::create_dir(&sub_a).expect("create alpha");
        fs::create_dir(&sub_b).expect("create beta");

        // Put 1000 bytes in alpha, 5000 bytes in beta
        fs::write(sub_a.join("file1.txt"), vec![b'a'; 1000]).expect("write alpha");
        fs::write(sub_b.join("file2.txt"), vec![b'b'; 5000]).expect("write beta");

        let sandbox = Arc::new(Sandbox::new(&[dir.path().to_path_buf()]).expect("sandbox"));
        let tool = FolderSizesTool::new(sandbox);
        let sizes = tool.calculate_folder_sizes(dir.path()).expect("calc sizes");

        assert_eq!(sizes.len(), 2);
        // beta must be first because it is larger (5000 > 1000)
        assert_eq!(sizes[0].0, "beta");
        assert_eq!(sizes[0].1, 5000);
        assert_eq!(sizes[1].0, "alpha");
        assert_eq!(sizes[1].1, 1000);
    }

    #[tokio::test]
    async fn test_file_tools_reject_unauthorized_directory() {
        let allowed = tempdir().expect("allowed");
        let unauthorized = tempdir().expect("unauthorized");
        let secret_file = unauthorized.path().join("private.txt");
        fs::write(&secret_file, "confidential").expect("write secret");

        let sandbox = Arc::new(Sandbox::new(&[allowed.path().to_path_buf()]).expect("sandbox"));

        let list_tool = ListDirTool::new(Arc::clone(&sandbox));
        let list_res = list_tool
            .run(serde_json::json!({ "path": unauthorized.path().to_string_lossy() }))
            .await;
        assert!(list_res.is_err(), "list_dir must reject unauthorized directory");

        let read_tool = ReadTextFileTool::new(Arc::clone(&sandbox));
        let read_res = read_tool
            .run(serde_json::json!({ "path": secret_file.to_string_lossy() }))
            .await;
        assert!(read_res.is_err(), "read_text_file must reject unauthorized file");
    }

    #[tokio::test]
    async fn test_find_files_and_read_text_file_tools() {
        let dir = tempdir().expect("tempdir");
        let notes = dir.path().join("notes.md");
        let code = dir.path().join("app.rs");
        fs::write(&notes, "Line1: Arthur GPT safety test\nLine2: extra text").expect("write md");
        fs::write(&code, "fn main() {}").expect("write rs");

        let sandbox = Arc::new(Sandbox::new(&[dir.path().to_path_buf()]).expect("sandbox"));

        let find_tool = FindFilesTool::new(Arc::clone(&sandbox));
        let found = find_tool
            .run(serde_json::json!({
                "path": dir.path().to_string_lossy(),
                "extension": "md",
                "name_pattern": "note"
            }))
            .await
            .expect("find_files");
        assert!(found.contains("notes.md"));
        assert!(!found.contains("app.rs"));

        let read_tool = ReadTextFileTool::new(sandbox);
        let read_out = read_tool
            .run(serde_json::json!({
                "path": notes.to_string_lossy(),
                "max_bytes": 12
            }))
            .await
            .expect("read_text_file");
        assert!(read_out.starts_with("Line1: Arthu"));
        assert!(read_out.contains("Output truncated at 12 bytes"));
    }
}
