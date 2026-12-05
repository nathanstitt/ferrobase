//! The Hermes bytecode step of the native build. The compiler is a separate executable (`hermesc`, built
//! by `tools/build-hermesc.sh`); the caller gives its path. The build runs it as a child process, with the
//! directory of the plain JavaScript as its working directory and the bare file name as its input, so
//! the bytecode holds no absolute path (`hermesc` writes the input path into the file).
use std::{
    path::{Path, PathBuf},
    process::Command,
};

use crate::error::{BuildError, io};

/// The Hermes release whose compiler the build uses: `tools/build-hermesc.sh` builds this tag.
pub const HERMES_TAG: &str = "hermes-v260318099.0.4";

/// The bytecode version that the compiler of [`HERMES_TAG`] writes: the last three digits of the release.
pub const BYTECODE_VERSION: u32 = 99;

/// The most bytes of the compiler's stderr that an error keeps.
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

/// Compiles the plain JavaScript `js` to Hermes bytecode at `out` with `-O`, and checks that the
/// compiler ran well and wrote [`BYTECODE_VERSION`].
///
/// # Errors
///
/// `BuildError::Hermes`: the compiler does not start or fails (its stderr is in the reason), writes no
/// file, or writes another bytecode version.
pub(crate) fn compile(compiler: &HermesCompiler, js: &Path, out: &Path) -> Result<(), BuildError> {
    let hermes = |reason: String| BuildError::Hermes { reason };
    let out = std::path::absolute(out).map_err(io("read", out))?;
    let dir = js.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = js.file_name().ok_or_else(|| hermes(format!("{} has no file name", js.display())))?;
    let result = Command::new(&compiler.path)
        .current_dir(dir)
        .args(["-emit-binary", "-O", "-out"])
        .arg(&out)
        .arg(name)
        .output()
        .map_err(|error| hermes(format!("cannot run the Hermes compiler {}: {error}", compiler.path.display())))?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        let stderr: String = stderr.trim().chars().take(STDERR_LIMIT).collect();
        return Err(hermes(format!("the Hermes compiler failed ({}): {stderr}", result.status)));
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
