//! The Hermes bytecode step of the native build. The compiler is a separate executable (`hermesc`, built
//! by `tools/build-hermesc.sh`); the caller gives its path. The build runs it as a child process, with the
//! directory of the plain JavaScript as its working directory and the bare file name as its input, so
//! the bytecode holds no absolute path (`hermesc` writes the input path into the file).
//!
//! The step waits on the child and on the build's [`Cancel`] at the same time: a cancel kills the child
//! and waits for it. A dropped build future kills the child too (`kill_on_drop`).
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::error::{BuildError, io};
use crate::output::Cancel;

/// The Hermes release whose compiler the build uses: `tools/build-hermesc.sh` builds this tag.
pub const HERMES_TAG: &str = "hermes-v260318099.0.4";

/// The commit of [`HERMES_TAG`]: the script refuses a clone whose tag points elsewhere (a moved tag).
pub const HERMES_COMMIT: &str = "d412d3bd851278712c20cca25d094e32641a0465";

/// The bytecode version that the compiler of [`HERMES_TAG`] writes: the last three digits of the release.
pub const BYTECODE_VERSION: u32 = 99;

/// The most bytes of the compiler's stderr that an error keeps; the rest is read and dropped.
const STDERR_LIMIT: usize = 4000;

/// A Hermes compiler executable of [`HERMES_TAG`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HermesCompiler {
    /// The path of the executable.
    pub path: PathBuf,
}

/// The bytecode version of a compiled file: the little-endian u32 at byte offset 8.
///
/// # Errors
///
/// `BuildError::Io` when the file cannot be read, `BuildError::Hermes` when it is shorter than 12 bytes.
pub fn bytecode_version(file: &Path) -> Result<u32, BuildError> {
    let bytes = std::fs::read(file).map_err(io("read", file))?;
    match bytes.get(8..12) {
        Some(&[a, b, c, d]) => Ok(u32::from_le_bytes([a, b, c, d])),
        _ => Err(BuildError::Hermes { reason: format!("{} has {} bytes, too few for Hermes bytecode", file.display(), bytes.len()) }),
    }
}

/// The first [`STDERR_LIMIT`] bytes of `stream`, and whether there were more. The rest is read to the
/// end and dropped, so the child never blocks on a full pipe.
async fn read_bounded(mut stream: impl AsyncRead + Unpin) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    // A read error ends the text: the exit status still decides the result.
    let _ = (&mut stream).take(STDERR_LIMIT as u64).read_to_end(&mut kept).await;
    let rest = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await.unwrap_or(0);
    (kept, rest > 0)
}

/// The error for a compiler that does not start.
fn start_error(compiler: &HermesCompiler, error: &std::io::Error) -> BuildError {
    let mut reason = format!("cannot run the Hermes compiler {}: {error}", compiler.path.display());
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        reason.push_str(
            "; the file may lack execute permission, or its directory may be on a file system mounted noexec: set TMPDIR to a directory that permits execution",
        );
    }
    BuildError::Hermes { reason }
}

/// Compiles the plain JavaScript `js` to Hermes bytecode at `out` with `-O`, and checks that the
/// compiler ran well and wrote [`BYTECODE_VERSION`]. A cancel of `cancel` kills the compiler.
///
/// `-w` (no warnings) and `-max-diagnostic-width=80` are the flags of React Native's Android task
/// (`BundleHermesCTask.kt` of `@react-native/gradle-plugin`). A bundle is strict code on few long
/// lines: each warning (an undeclared global) copies its line, and the warnings filled the kept
/// [`STDERR_LIMIT`] bytes before the error line. Warnings do not change the bytecode.
///
/// # Errors
///
/// `BuildError::Cancelled` after a cancel. `BuildError::Hermes`: the compiler does not start or fails
/// (the start of its stderr is in the reason), writes no file, or writes another bytecode version.
pub(crate) async fn compile(compiler: &HermesCompiler, js: &Path, out: &Path, cancel: &Cancel) -> Result<(), BuildError> {
    let hermes = |reason: String| BuildError::Hermes { reason };
    if cancel.is_cancelled() {
        return Err(BuildError::Cancelled);
    }
    let out = std::path::absolute(out).map_err(io("read", out))?;
    let dir = js.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = js.file_name().ok_or_else(|| hermes(format!("{} has no file name", js.display())))?;
    let mut child = tokio::process::Command::new(&compiler.path)
        .current_dir(dir)
        .args(["-w", "-emit-binary", "-max-diagnostic-width=80", "-O", "-out"])
        .arg(&out)
        .arg(name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| start_error(compiler, &error))?;
    let stderr = child.stderr.take().ok_or_else(|| hermes("the compiler has no stderr pipe".into()))?;
    let finished = tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        done = async { tokio::join!(child.wait(), read_bounded(stderr)) } => Some(done),
    };
    let Some((status, (stderr, cut))) = finished else {
        // `kill` also waits for the child, so no process is left.
        if let Err(error) = child.kill().await {
            tracing::warn!(%error, "cannot kill the Hermes compiler after a cancel");
        }
        return Err(BuildError::Cancelled);
    };
    let status = status.map_err(|error| hermes(format!("cannot wait for the Hermes compiler: {error}")))?;
    if !status.success() {
        let text = String::from_utf8_lossy(&stderr);
        let mut reason = format!("the Hermes compiler failed ({status}): {}", text.trim());
        if cut {
            reason.push_str(&format!(" [stderr cut after {STDERR_LIMIT} bytes]"));
        }
        return Err(hermes(reason));
    }
    let version = match bytecode_version(&out) {
        Ok(version) => version,
        Err(BuildError::Io { source, .. }) => return Err(hermes(format!("the Hermes compiler wrote no readable file: {source}"))),
        Err(error) => return Err(error),
    };
    if version != BYTECODE_VERSION {
        return Err(hermes(format!(
            "the Hermes compiler {} wrote bytecode version {version}, not {BYTECODE_VERSION}; build the compiler of {HERMES_TAG} with tools/build-hermesc.sh",
            compiler.path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_compiler_with_no_execute_permission_names_noexec_and_tmpdir() {
        let dir = ferrobase_testlog::private_tempdir();
        let path = dir.path().join("hermesc");
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        let js = dir.path().join("bundle.js");
        std::fs::write(&js, "var x = 1;").unwrap();
        let error = compile(&HermesCompiler { path }, &js, &dir.path().join("bundle.hbc"), &Cancel::new()).await.unwrap_err();
        let text = error.to_string();
        assert_eq!(error.code(), "hermes", "{text}");
        assert!(text.contains("noexec") && text.contains("TMPDIR"), "{text}");
    }
}
