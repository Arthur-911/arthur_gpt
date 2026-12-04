use anyhow::{bail, Context, Result};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Sandbox {
    allowed_roots: Vec<PathBuf>,
}

fn strip_verbatim(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

impl Sandbox {
    pub fn new(allowed_roots: &[PathBuf]) -> Result<Self> {
        if allowed_roots.is_empty() {
            bail!("Allowed roots cannot be empty");
        }
        let mut canonical_roots = Vec::new();
        for root in allowed_roots {
            if root.exists() {
                let canon = std::fs::canonicalize(root)
                    .with_context(|| format!("Failed to canonicalize root {:?}", root))?;
                canonical_roots.push(strip_verbatim(&canon));
            } else {
                canonical_roots.push(strip_verbatim(root));
            }
        }
        Ok(Self {
            allowed_roots: canonical_roots,
        })
    }

    pub fn allowed_roots(&self) -> &[PathBuf] {
        &self.allowed_roots
    }

    pub fn check_path(&self, raw_path: &Path) -> Result<PathBuf> {
        if let Ok(meta) = std::fs::symlink_metadata(raw_path) {
            if meta.file_type().is_symlink() {
                bail!("Symlinks are not permitted: {:?}", raw_path);
            }
        }

        let canonical = std::fs::canonicalize(raw_path)
            .with_context(|| format!("Path does not exist or cannot be accessed: {:?}", raw_path))?;
        let norm = strip_verbatim(&canonical);

        for root in &self.allowed_roots {
            if norm.starts_with(root) {
                return Ok(norm);
            }
        }

        bail!(
            "Access denied: path {:?} (canonical: {:?}) is outside allowed roots: {:?}",
            raw_path,
            norm,
            self.allowed_roots
        )
    }

    pub fn check_destination_path(&self, raw_path: &Path) -> Result<PathBuf> {
        if raw_path.exists() {
            return self.check_path(raw_path);
        }

        for comp in raw_path.components() {
            if matches!(comp, Component::ParentDir) {
                bail!("Path traversal ('..') is strictly rejected in destination path: {:?}", raw_path);
            }
        }

        let mut trailing_components = Vec::new();
        let mut current = raw_path;
        while let Some(parent) = current.parent() {
            let name = current
                .file_name()
                .context("Destination path must have a valid file name")?;
            trailing_components.push(name.to_os_string());

            if parent.exists() {
                let canonical_parent = self.check_path(parent)?;
                let mut resolved = canonical_parent;
                for comp in trailing_components.into_iter().rev() {
                    resolved.push(comp);
                }
                return Ok(resolved);
            }
            current = parent;
        }

        bail!("No valid ancestor directory exists for destination path: {:?}", raw_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_sandbox_allowed_root_access() {
        let dir = tempdir().expect("create temp dir");
        let file_path = dir.path().join("test.txt");
        std::fs::write(&file_path, "hello").expect("write test file");

        let sandbox = Sandbox::new(&[dir.path().to_path_buf()]).expect("create sandbox");
        let verified = sandbox.check_path(&file_path);
        assert!(verified.is_ok(), "Expected path to be inside allowed root");
    }

    #[test]
    fn test_sandbox_traversal_rejection() {
        let dir = tempdir().expect("create temp dir");
        let sub_dir = dir.path().join("sub");
        std::fs::create_dir_all(&sub_dir).expect("create sub dir");

        // Allowed root is strictly sub_dir
        let sandbox = Sandbox::new(std::slice::from_ref(&sub_dir)).expect("create sandbox");

        // Try escaping to parent via ..
        let traversal_path = sub_dir.join("..").join("secret.txt");
        let result = sandbox.check_destination_path(&traversal_path);
        assert!(result.is_err(), "Traversal .. must be rejected");

        // Also test check_path when the target outside sub_dir actually exists
        let parent_secret = dir.path().join("secret.txt");
        std::fs::write(&parent_secret, "top-secret").expect("write secret");
        let escaped_existing = sub_dir.join("..").join("secret.txt");
        assert!(
            sandbox.check_path(&escaped_existing).is_err(),
            "check_path must reject .. traversal to existing parent file"
        );

        // Multi-level traversal in destination path
        let deep_traversal = sub_dir.join("a").join("..").join("..").join("secret.txt");
        assert!(
            sandbox.check_destination_path(&deep_traversal).is_err(),
            "Multi-level .. traversal must be rejected"
        );
    }

    #[test]
    fn test_sandbox_nonexistent_destination_validation() {
        let dir = tempdir().expect("create temp dir");
        let sandbox = Sandbox::new(&[dir.path().to_path_buf()]).expect("create sandbox");

        let dest = dir.path().join("new_file.txt");
        let checked = sandbox.check_destination_path(&dest);
        assert!(checked.is_ok(), "Non-existent destination in allowed root must pass");

        let nested_dest = dir.path().join("nested").join("sub").join("new_file.txt");
        let checked_nested = sandbox
            .check_destination_path(&nested_dest)
            .expect("Nested non-existent destination must preserve subdirectories");
        assert!(checked_nested.ends_with(Path::new("nested").join("sub").join("new_file.txt")));
    }

    #[test]
    fn test_sandbox_disallowed_root_rejection() {
        let dir1 = tempdir().expect("create temp dir 1");
        let dir2 = tempdir().expect("create temp dir 2");
        let file2 = dir2.path().join("file2.txt");
        std::fs::write(&file2, "secret").expect("write file");

        let sandbox = Sandbox::new(&[dir1.path().to_path_buf()]).expect("create sandbox");
        let result = sandbox.check_path(&file2);
        assert!(result.is_err(), "Accessing outside allowed root must fail");
    }

    #[test]
    fn test_sandbox_symlink_or_junction_escape_rejection() {
        let allowed = tempdir().expect("allowed");
        let outside = tempdir().expect("outside");
        let outside_secret = outside.path().join("secret.txt");
        std::fs::write(&outside_secret, "sensitive").expect("write outside");

        let link_path = allowed.path().join("escape_link");

        #[cfg(windows)]
        let created = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link_path.to_string_lossy(),
                &outside.path().to_string_lossy(),
            ])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);

        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(outside.path(), &link_path).is_ok();

        if created {
            let sandbox = Sandbox::new(&[allowed.path().to_path_buf()]).expect("sandbox");
            assert!(
                sandbox.check_path(&link_path).is_err(),
                "Direct symlink/junction must be rejected"
            );
            assert!(
                sandbox.check_path(&link_path.join("secret.txt")).is_err(),
                "Traversing through symlink/junction to outside root must be rejected"
            );
        }
    }
}
