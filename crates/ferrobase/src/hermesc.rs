//! The Hermes compiler that the binary embeds (see `build.rs`), and its installation as an executable file
//! that the native build runs.
use std::{io::Write, path::Path};

use anyhow::Context;
use ferrobase_build::HermesCompiler;

#[cfg(hermesc_embedded)]
const EMBEDDED: Option<&[u8]> = Some(include_bytes!(concat!(env!("OUT_DIR"), "/hermesc")));

#[cfg(not(hermesc_embedded))]
const EMBEDDED: Option<&[u8]> = None;

/// The text of the refusal of `build-native` by a binary with no compiler.
pub const NO_COMPILER: &str =
    "this ferrobase binary has no Hermes compiler; run tools/build-hermesc.sh and build ferrobase again, or use --plain-js";

/// The bytes of the embedded compiler executable; none when the binary was built without one.
#[must_use]
pub fn embedded() -> Option<&'static [u8]> {
    EMBEDDED
}

/// Writes the embedded compiler to `<data_dir>/hermes/hermesc` with mode 0755, only when the file there
/// does not hold the same bytes, and gives it. None when the binary has no compiler.
///
/// # Errors
///
/// A directory or file that cannot be created, read or written.
pub fn install(data_dir: &Path) -> anyhow::Result<Option<HermesCompiler>> {
    embedded().map(|bytes| install_bytes(data_dir, bytes)).transpose()
}

/// [`install`] for the compiler `bytes`.
fn install_bytes(data_dir: &Path, bytes: &[u8]) -> anyhow::Result<HermesCompiler> {
    let dir = data_dir.join("hermes");
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let path = dir.join("hermesc");
    let current = std::fs::read(&path).is_ok_and(|existing| existing == bytes);
    if !current {
        // Each write has its own new file, then a rename: a run never starts a half-written file, and two
        // installs into one directory never write into one file.
        let mut partial = tempfile::NamedTempFile::new_in(&dir).with_context(|| format!("cannot create a file in {}", dir.display()))?;
        partial.write_all(bytes).with_context(|| format!("cannot write {}", partial.path().display()))?;
        set_executable(partial.path())?;
        partial.persist(&path).with_context(|| format!("cannot write {}", path.display()))?;
    }
    set_executable(&path)?;
    Ok(HermesCompiler { path })
}

#[cfg(unix)]
fn set_executable(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("cannot set the mode of {}", path.display()))
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> anyhow::Result<()> {
    Ok(())
}

// The guard of `build.rs`, here because Cargo runs no tests of a build script.
#[cfg(test)]
#[path = "../build_guard.rs"]
mod build_guard;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn install_writes_the_file_once_and_again_when_the_bytes_differ() {
        let data = ferrobase_testlog::private_tempdir();
        let compiler = install_bytes(data.path(), b"first").unwrap();
        assert_eq!(compiler.path, data.path().join("hermes/hermesc"));
        assert_eq!(std::fs::read(&compiler.path).unwrap(), b"first");
        assert_eq!(mode(&compiler.path), 0o755);

        // The same bytes: the file is not written again (its inode stays).
        use std::os::unix::fs::MetadataExt;
        let inode = std::fs::metadata(&compiler.path).unwrap().ino();
        install_bytes(data.path(), b"first").unwrap();
        assert_eq!(std::fs::metadata(&compiler.path).unwrap().ino(), inode);

        // Other bytes, or a lost mode: written again with mode 0755.
        std::fs::set_permissions(&compiler.path, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        install_bytes(data.path(), b"second").unwrap();
        assert_eq!(std::fs::read(&compiler.path).unwrap(), b"second");
        assert_eq!(mode(&compiler.path), 0o755);
        assert_eq!(std::fs::read_dir(data.path().join("hermes")).unwrap().count(), 1, "a partial file is left");
    }

    #[test]
    fn two_installs_into_one_directory_never_mix_their_bytes() {
        let data = ferrobase_testlog::private_tempdir();
        let inputs = [vec![b'a'; 1 << 20], vec![b'b'; 1 << 20]];
        std::thread::scope(|scope| {
            for bytes in &inputs {
                let (dir, inputs) = (data.path(), &inputs);
                ferrobase_log::spawn_scoped(scope, move || {
                    for _ in 0..100 {
                        let compiler = install_bytes(dir, bytes).unwrap();
                        let found = std::fs::read(&compiler.path).unwrap();
                        assert!(inputs.contains(&found), "the installed file mixes the two inputs");
                    }
                });
            }
        });
        let found = std::fs::read(data.path().join("hermes/hermesc")).unwrap();
        assert!(inputs.contains(&found), "the installed file mixes the two inputs");
        assert_eq!(std::fs::read_dir(data.path().join("hermes")).unwrap().count(), 1, "a partial file is left");
    }

    // `build.rs` sets `hermesc_embedded` exactly when it embeds a compiler, so each build states the
    // precondition of its own test: CI builds the compiler first, a plain checkout has none.
    #[cfg(hermesc_embedded)]
    #[test]
    fn install_gives_the_embedded_compiler() {
        let bytes = embedded().expect("hermesc_embedded is set, but no compiler is embedded");
        let data = ferrobase_testlog::private_tempdir();
        let compiler = install(data.path()).unwrap().expect("install gave no compiler, but one is embedded");
        assert_eq!(std::fs::read(compiler.path).unwrap(), bytes);
    }

    #[cfg(not(hermesc_embedded))]
    #[test]
    fn install_gives_no_compiler_when_none_is_embedded() {
        assert!(embedded().is_none());
        let data = ferrobase_testlog::private_tempdir();
        assert!(install(data.path()).unwrap().is_none());
        assert!(!data.path().join("hermes").exists(), "install wrote a file with no compiler");
    }
}
