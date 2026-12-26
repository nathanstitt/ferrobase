//! The scratch directory of a spike run: mode 0700, outside every repository, deleted by a drop guard. The start of a
//! run also deletes a directory of the same name that a killed run left.
//!
//! The root is the system temporary directory, or `YJS_2D3_SCRATCH` when it is set (on a Linux machine whose `/tmp` is
//! a tmpfs, the disk measurements of S4 and S6 need a directory on the disk).
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

pub struct Scratch {
    path: PathBuf,
}

/// The root of the scratch directories.
pub fn root() -> PathBuf {
    std::env::var_os("YJS_2D3_SCRATCH").map_or_else(std::env::temp_dir, PathBuf::from)
}

/// Makes `path` and its missing parents with mode 0700.
pub fn private_dir(path: &Path) -> Result<(), String> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path).map_err(|e| format!("make a private directory: {}", e.kind()))
}

fn inside_git_tree(path: &Path) -> bool {
    path.ancestors().any(|dir| dir.join(".git").exists())
}

impl Scratch {
    /// `<root>/yjs-2d3-<name>`, made new (a left-over one is deleted first).
    pub fn new(name: &str) -> Result<Scratch, String> {
        let root = root();
        private_dir(&root)?;
        let root = root.canonicalize().map_err(|e| format!("the scratch root: {}", e.kind()))?;
        if inside_git_tree(&root) {
            return Err("the scratch root is inside a git work tree; database copies must stay outside every repository".into());
        }
        let path = root.join(format!("yjs-2d3-{name}"));
        if path.exists() {
            std::fs::remove_dir_all(&path).map_err(|e| format!("delete a left-over scratch directory: {}", e.kind()))?;
        }
        private_dir(&path)?;
        Ok(Scratch { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A new private subdirectory (a left-over one of the same name is deleted first).
    pub fn fresh(&self, name: &str) -> Result<PathBuf, String> {
        let path = self.path.join(name);
        if path.exists() {
            std::fs::remove_dir_all(&path).map_err(|e| format!("delete a scratch subdirectory: {}", e.kind()))?;
        }
        private_dir(&path)?;
        Ok(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Best effort: the directory is private and in the temporary directory.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
