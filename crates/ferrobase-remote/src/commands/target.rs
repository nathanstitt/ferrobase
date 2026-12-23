//! Where `file download` and `route --output` write an answer body (spec 2c; security checklist, "Descriptors and
//! temp files"): a temp file beside the target, made new with mode 0600 and no link followed, renamed over the target at
//! the end, and removed on each failure. A target that exists is replaced only with `--force` (`file_exists`, exit 1).
//! A name that the server gives is only a default: each path part of it is removed.

use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Seek as _, SeekFrom, Write},
    path::{Path, PathBuf},
};

use crate::{
    error::RemoteError,
    exit::Exit,
    http::{BodySink, file_write},
    ids,
    output::terminal_safe,
};

/// The `file_exists` error (exit 1) of `target`.
#[must_use]
pub fn file_exists(target: &Path) -> RemoteError {
    let shown = terminal_safe(&target.display().to_string());
    RemoteError::new("file_exists", format!("the file {shown} exists"), Exit::Failure)
        .with_hint("give --force to replace it, or another --output")
}

/// Refuses a `target` that exists (also a link, which is not followed) when `force` is not given.
///
/// # Errors
///
/// `file_exists` when the target exists and `force` is false.
pub fn check_free(target: &Path, force: bool) -> Result<(), RemoteError> {
    if !force && std::fs::symlink_metadata(target).is_ok() {
        return Err(file_exists(target));
    }
    Ok(())
}

/// The name of a local file for the name that the server gives (`served`), with each path part removed: the last part
/// after a `/` or a `\`, with each control character as `_`. A name that is then empty, `.` or `..` gives `fallback`.
#[must_use]
pub fn local_name(served: &str, fallback: &str) -> String {
    let last = served.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = last.chars().map(|character| if character.is_control() { '_' } else { character }).collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." { fallback.to_owned() } else { cleaned.to_owned() }
}

/// A temp file beside a target. The drop removes it, unless [`PartFile::finish`] renamed it.
pub struct PartFile {
    temp: PathBuf,
    file: Option<File>,
    written: u64,
}

impl PartFile {
    /// A new temp file in the directory `dir` (the directory of the target), named `.<hint>.part-<ULID>`, made with
    /// mode 0600; an existing path (also a link) is never opened.
    ///
    /// # Errors
    ///
    /// `file_write` when the file cannot be made; `no_random` when no ULID can be made.
    pub fn new_in(dir: &Path, hint: &str) -> Result<PartFile, RemoteError> {
        let temp = dir.join(format!(".{hint}.part-{}", ids::new_ulid()?));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options.open(&temp).map_err(|error| file_write(&error))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // The mode of `open` is cut by the umask; the file gets exactly 0600.
            if let Err(error) = file.set_permissions(std::fs::Permissions::from_mode(0o600)) {
                let _ = std::fs::remove_file(&temp);
                return Err(file_write(&error));
            }
        }
        Ok(PartFile { temp, file: Some(file), written: 0 })
    }

    /// The bytes written in the last try.
    #[must_use]
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Puts the bytes on the disk and renames the temp file to `target`. With no `force`, an existing target is never
    /// replaced: a hard link makes the target only when no file has its name; on a file system with no hard links the
    /// client checks the target and then renames.
    ///
    /// # Errors
    ///
    /// `file_exists` when the target exists and `force` is false; `file_write` when the bytes cannot be kept. The temp
    /// file is then removed.
    pub fn finish(mut self, target: &Path, force: bool) -> Result<(), RemoteError> {
        let file = self.file.take().ok_or_else(|| file_write(&std::io::Error::other("the file is closed")))?;
        file.sync_all().map_err(|error| file_write(&error))?;
        drop(file);
        if force {
            return std::fs::rename(&self.temp, target).map_err(|error| file_write(&error));
        }
        match std::fs::hard_link(&self.temp, target) {
            Ok(()) => {
                // The target holds the bytes; the drop removes the temp name.
                Ok(())
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Err(file_exists(target)),
            Err(_) => {
                check_free(target, false)?;
                std::fs::rename(&self.temp, target).map_err(|error| file_write(&error))
            }
        }
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        // After a rename the temp name is gone; a remove that fails leaves a name that no command reads.
        let _ = std::fs::remove_file(&self.temp);
    }
}

impl BodySink for PartFile {
    fn restart(&mut self) -> std::io::Result<bool> {
        let file = self.file.as_mut().ok_or_else(|| std::io::Error::other("the file is closed"))?;
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        self.written = 0;
        Ok(true)
    }

    fn write(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        let file = self.file.as_mut().ok_or_else(|| std::io::Error::other("the file is closed"))?;
        file.write_all(chunk)?;
        self.written += chunk.len() as u64;
        Ok(())
    }
}

/// The body of an answer on stdout (`--output -`). It cannot start again after the first byte.
pub struct StdoutSink<'a> {
    out: &'a mut (dyn Write + Send),
    written: u64,
}

impl<'a> StdoutSink<'a> {
    /// The sink on `out`.
    pub fn new(out: &'a mut (dyn Write + Send)) -> StdoutSink<'a> {
        StdoutSink { out, written: 0 }
    }
}

impl BodySink for StdoutSink<'_> {
    fn restart(&mut self) -> std::io::Result<bool> {
        Ok(self.written == 0)
    }

    fn write(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        self.out.write_all(chunk)?;
        self.written += chunk.len() as u64;
        if chunk.is_empty() { Ok(()) } else { self.out.flush() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name of the server keeps only its last part; a name that is then no name gives the fallback.
    #[test]
    fn a_served_name_loses_its_path_parts() {
        let cases = [
            ("report.pdf", "report.pdf"),
            ("../../x", "x"),
            ("/etc/passwd", "passwd"),
            ("a\\b\\c.txt", "c.txt"),
            ("..", "id1"),
            ("a/..", "id1"),
            ("a/.", "id1"),
            ("dir/", "id1"),
            ("", "id1"),
            ("a\nb", "a_b"),
        ];
        for (served, local) in cases {
            assert_eq!(local_name(served, "id1"), local, "{served:?}");
        }
    }
}
