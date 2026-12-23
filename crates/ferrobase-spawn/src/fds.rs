//! The close of the inherited descriptors (plan 9-2, checklist 41, ruling R-6-D1b).
//!
//! A process gets each descriptor of its parent that has no `FD_CLOEXEC`. Each descriptor that Rust and tokio open has
//! it; a descriptor that a parent (a CI runner, a shell, a supervisor) leaks can lack it, and then each child of the
//! process gets it too. With no `unsafe`, a process cannot set the flag on a descriptor that it does not own, so it
//! closes them all at its start, with [`close_inherited_fds`].
use std::{collections::BTreeSet, io, path::Path};

/// The directory that lists the open descriptors of the process.
#[cfg(target_os = "linux")]
const FD_DIR: &str = "/proc/self/fd";

/// The directory that lists the open descriptors of the process.
#[cfg(not(target_os = "linux"))]
const FD_DIR: &str = "/dev/fd";

/// The open descriptors of the process above 2. The list holds the descriptor of the read of the directory itself; it
/// is closed when the read ends.
fn open_fds() -> io::Result<BTreeSet<i32>> {
    let mut fds = BTreeSet::new();
    for entry in std::fs::read_dir(Path::new(FD_DIR))? {
        let name = entry?.file_name();
        if let Some(fd) = name.to_str().and_then(|text| text.parse::<i32>().ok())
            && fd > 2
        {
            fds.insert(fd);
        }
    }
    Ok(fds)
}

/// Closes each open descriptor above 2 of the process.
///
/// Call it at the start of the process, with one thread only: before a runtime, before each other open and each
/// thread. Then each descriptor above 2 was inherited, and none is in use. Called later, it closes descriptors that are
/// in use. The descriptor of the listing itself is closed when the listing ends, so its close here fails with `EBADF`,
/// which is no error.
///
/// The caller (`main`) must have no descriptor of its own above 2 open before the call, and no static constructor of a
/// linked crate may hold one: the close cannot tell such a descriptor from an inherited one, and closes it too
/// (fix round 2, M-4).
///
/// # Errors
///
/// The error of the read of the list (`/proc/self/fd` on Linux, `/dev/fd` on macOS), or of a close other than `EBADF`.
pub fn close_inherited_fds() -> io::Result<()> {
    for fd in open_fds()? {
        match nix::unistd::close(fd) {
            Ok(()) | Err(nix::errno::Errno::EBADF) => {}
            Err(error) => return Err(io::Error::from(error)),
        }
    }
    Ok(())
}
