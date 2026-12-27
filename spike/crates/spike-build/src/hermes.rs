//! Q3: Hermes compilers embedded in the binary as helper executables, one for each bytecode version.
use std::{os::unix::fs::PermissionsExt, path::Path, process::Command};

macro_rules! helper {
    ($version:literal) => {
        ($version, include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../hermes/bin/hermesc-", stringify!($version))).as_slice())
    };
}

/// (bytecode version, executable). Built by `spike/hermes/build.sh`.
const COMPILERS: &[(u32, &[u8])] = &[helper!(98), helper!(99)];

pub fn versions() -> Vec<u32> {
    COMPILERS.iter().map(|(version, _)| *version).collect()
}

/// The bytecode version of a compiled bundle: the little-endian u32 at byte offset 8.
pub fn bytecode_version(file: &Path) -> anyhow::Result<u32> {
    let bytes = std::fs::read(file)?;
    anyhow::ensure!(bytes.len() >= 12, "{} is too short to be Hermes bytecode", file.display());
    Ok(u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]))
}

#[derive(Debug)]
pub struct UnknownVersion(pub u32);

impl std::fmt::Display for UnknownVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let available: Vec<String> = versions().iter().map(u32::to_string).collect();
        write!(f, "no Hermes compiler for bytecode version {}; available: {}", self.0, available.join(", "))
    }
}

impl std::error::Error for UnknownVersion {}

pub fn compile(data_dir: &Path, version: u32, input: &Path, output: &Path) -> anyhow::Result<()> {
    let (_, bytes) = COMPILERS.iter().find(|(v, _)| *v == version).ok_or(UnknownVersion(version))?;
    let dir = data_dir.join("hermes");
    std::fs::create_dir_all(&dir)?;
    let helper = dir.join(format!("hermesc-{version}"));
    // write the helper on first use, and again if the embedded one changed
    let is_current = std::fs::metadata(&helper).map(|m| m.len() == bytes.len() as u64).unwrap_or(false);
    if !is_current {
        std::fs::write(&helper, bytes)?;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755))?;
    }
    // Spike 2 (Q4): hermesc writes the input path into the bytecode, so the same bundle compiled from two directories
    // gave two different files. Compile from the input's directory with a bare file name.
    let output = std::path::absolute(output)?;
    let (cwd, name) =
        (input.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")), input.file_name().unwrap_or_default());
    let result = Command::new(&helper).current_dir(cwd).args(["-emit-binary", "-O", "-out"]).arg(&output).arg(name).output()?;
    anyhow::ensure!(
        result.status.success(),
        "hermesc-{version} failed ({}): {}",
        result.status,
        String::from_utf8_lossy(&result.stderr).chars().take(2000).collect::<String>()
    );
    let written = bytecode_version(&output)?;
    anyhow::ensure!(written == version, "hermesc-{version} wrote bytecode version {written}");
    Ok(())
}

/// Spike 2: the compiler executable for a bytecode version (an input of the bundle id).
pub fn compiler_bytes(version: u32) -> Option<&'static [u8]> {
    COMPILERS.iter().find(|(v, _)| *v == version).map(|(_, bytes)| *bytes)
}
