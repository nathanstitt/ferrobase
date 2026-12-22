//! Test support: a child process that holds a copy of the descriptor of a file. A child that another thread spawns
//! holds such a copy until its exec; this child holds it as its stdout until the kill, so a test of a lock can make
//! that window explicit with no time bound.
use std::fs::File;
use std::process::{Child, Command, Stdio};

/// `/bin/cat` with a copy of the descriptor of a file as its stdout. Its stdin is an open pipe, so it waits with no
/// time bound. The drop kills and waits for it, also when the test panics.
#[derive(Debug)]
#[must_use = "the child holds the copy only while this value lives"]
pub struct ChildWithCopy(Child);

impl ChildWithCopy {
    /// Starts the child with a copy (`try_clone`) of the descriptor of `file`.
    ///
    /// # Panics
    /// When the descriptor cannot be copied or the child cannot start (a test helper).
    pub fn start(file: &File) -> ChildWithCopy {
        let copy = file.try_clone().expect("a copy of the descriptor");
        let child = Command::new("/bin/cat").stdin(Stdio::piped()).stdout(copy).stderr(Stdio::null()).spawn().expect("a child");
        ChildWithCopy(child)
    }
}

impl Drop for ChildWithCopy {
    fn drop(&mut self) {
        // The child can be gone already; the kill then fails, and the wait still reaps it.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
