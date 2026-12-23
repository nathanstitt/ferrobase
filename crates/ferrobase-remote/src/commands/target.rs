//! Where `file download` and `route --output` write an answer body (spec 2c; security checklist, "Descriptors and
//! temp files"): a temp file beside the target, made new with mode 0600 and no link followed, linked (or, with
//! `--force`, renamed) to the target at the end, and removed on each failure. A target that exists is replaced only with
//! `--force` (`file_exists`, exit 1).
//! A name that the server gives is only a default: each path part of it is removed, a name that starts with `.` gets a
//! `_` before it, and `--force` cannot be given without `--output` (a usage error).

use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Seek as _, SeekFrom, Write},
    path::{Component, Path, PathBuf},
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
/// after a `/` or a `\`, with each control character and each `:` (a Windows drive or stream) as `_`. A name that is
/// then not exactly one normal path part (empty, `.`, `..`) gives `fallback`. A name that starts with `.` (`.bashrc`) and
/// a Windows device name (`CON`, `NUL.txt`) get a `_` before them.
#[must_use]
pub fn local_name(served: &str, fallback: &str) -> String {
    let last = served.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = last.chars().map(|character| if character.is_control() || character == ':' { '_' } else { character }).collect();
    let cleaned = cleaned.trim();
    let mut parts = Path::new(cleaned).components();
    let one_part = matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None));
    if !one_part {
        return fallback.to_owned();
    }
    // The served name is chosen by the user who uploaded the file: a dot name (`.bashrc`) would make or replace a
    // config file of the shell or a tool.
    if cleaned.starts_with('.') || is_device_name(cleaned) { format!("_{cleaned}") } else { cleaned.to_owned() }
}

/// Whether `name` is a device name of Windows, with or without an extension (`CON`, `nul.txt`, `COM1.tar.gz`).
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|digit| digit.len() == 1 && digit.chars().all(|character| ('1'..='9').contains(&character)))
    };
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT")
}

/// A temp file beside a target. The drop removes it; after [`PartFile::finish`] the target holds the bytes.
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
    /// client makes the target new (`create_new`, mode 0600) and copies the bytes into it.
    ///
    /// # Errors
    ///
    /// `file_exists` when the target exists and `force` is false; `file_write` when the bytes cannot be kept. The temp
    /// file is then removed.
    pub fn finish(self, target: &Path, force: bool) -> Result<(), RemoteError> {
        if force {
            // The part lives until after the rename: its drop removes the temp name only when the rename failed.
            let part = self.synced()?;
            return std::fs::rename(&part.temp, target).map_err(|error| file_write(&error));
        }
        self.finish_with(target, |from, to| std::fs::hard_link(from, to))
    }

    /// [`PartFile::finish`] with no `force`, with `link` as the hard link step (a test gives a step that fails).
    fn finish_with(self, target: &Path, link: impl FnOnce(&Path, &Path) -> std::io::Result<()>) -> Result<(), RemoteError> {
        let temp = self.temp.clone();
        // The drop of `self` at the end of this function removes the temp name; after a link the target holds the bytes.
        let _part = self.synced()?;
        match link(&temp, target) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Err(file_exists(target)),
            Err(_) => copy_new(&temp, target),
        }
    }

    /// The part with its bytes on the disk and its file closed.
    fn synced(mut self) -> Result<PartFile, RemoteError> {
        let file = self.file.take().ok_or_else(|| file_write(&std::io::Error::other("the file is closed")))?;
        file.sync_all().map_err(|error| file_write(&error))?;
        Ok(self)
    }
}

/// Copies `temp` into a new file `target`, made with `create_new` and mode 0600, so that a file that has the name of the
/// target (also one made after the link step) is never replaced. A copy that fails removes the target that it made.
///
/// # Errors
///
/// `file_exists` when a file has the name; `file_write` when the copy fails.
fn copy_new(temp: &Path, target: &Path) -> Result<(), RemoteError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut made = match options.open(target) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Err(file_exists(target)),
        Err(error) => return Err(file_write(&error)),
    };
    let copied = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            made.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        std::io::copy(&mut File::open(temp)?, &mut made)?;
        made.sync_all()
    })();
    copied.map_err(|error| {
        // The target is the file that this copy made, so its remove takes no file of another process.
        let _ = std::fs::remove_file(target);
        file_write(&error)
    })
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
            ("C:x", "C_x"),
            ("a:b", "a_b"),
            ("C:", "C_"),
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("Com1.tar.gz", "_Com1.tar.gz"),
            ("console.txt", "console.txt"),
            (".bashrc", "_.bashrc"),
            ("../.profile", "_.profile"),
            ("a\\.envrc", "_.envrc"),
            (" .gitconfig", "_.gitconfig"),
            ("\n.npmrc", "_.npmrc"),
            ("...", "_..."),
            (".", "id1"),
            ("a.b", "a.b"),
        ];
        for (served, local) in cases {
            assert_eq!(local_name(served, "id1"), local, "{served:?}");
        }
    }

    /// A temp file with `bytes` in `dir`.
    fn part_with(dir: &Path, bytes: &[u8]) -> PartFile {
        let mut part = PartFile::new_in(dir, "t").unwrap();
        part.write(bytes).unwrap();
        part
    }

    /// The names in `dir`.
    fn names_in(dir: &Path) -> std::collections::BTreeSet<String> {
        std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
    }

    /// With no hard link, the fallback makes the target new: the bytes reach it with mode 0600, and no temp file is
    /// left. A target that a process made after the link step is kept as it is (`file_exists`), and no temp file is
    /// left.
    #[test]
    fn the_fallback_with_no_hard_link_never_replaces() {
        let dir = ferrobase_testlog::private_tempdir();
        let target = dir.path().join("got.bin");
        part_with(dir.path(), b"new bytes").finish_with(&target, |_, _| Err(std::io::Error::other("no hard links"))).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new bytes");
        assert_eq!(names_in(dir.path()), std::collections::BTreeSet::from(["got.bin".to_owned()]), "no temp file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
        }

        let late = dir.path().join("late.bin");
        let made_late = |_: &Path, to: &Path| {
            std::fs::write(to, b"theirs")?;
            Err(std::io::Error::other("no hard links"))
        };
        let refused = part_with(dir.path(), b"mine").finish_with(&late, made_late).unwrap_err();
        assert_eq!(refused.code, "file_exists");
        assert_eq!(std::fs::read(&late).unwrap(), b"theirs", "a file made after the link step is kept");
        let expected = std::collections::BTreeSet::from(["got.bin".to_owned(), "late.bin".to_owned()]);
        assert_eq!(names_in(dir.path()), expected, "no temp file");
    }
}
