//! The files whose React Compiler compile runs now, and the report of a slow compile.
//!
//! The time of one compile grows very fast with the depth of nested closures (the crate's "Known limits of the
//! port"), and a thread cannot be stopped from outside. So the build says which file it waits for: a compile that
//! runs longer than [`SLOW_COMPILE`] gives one log line at `warn` while the build still runs, and the error of a
//! time limit names each file whose compile was still running.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use crate::diagnostic::printable;

/// The time after which a compile of one file is reported as slow: 10 s. The compiles of a large private app (about
/// 3,900 source files) take about 0.3 s in all.
pub const SLOW_COMPILE: Duration = Duration::from_secs(10);

/// The React Compiler compiles of a build that run now, and the report of a slow one. A clone is the same watch: the
/// caller keeps one and gives one to the build ([`crate::BuildOptions::watch`], [`crate::NativeOptions::watch`]).
#[derive(Debug, Clone)]
pub struct CompileWatch(Arc<State>);

#[derive(Debug)]
struct State {
    /// A compile that runs this long is reported.
    threshold: Duration,
    /// Each file whose compile runs now, with the number of such compiles (two bundle runs can compile one file at
    /// the same time).
    running: Mutex<BTreeMap<String, usize>>,
    /// Each file that was reported as slow.
    slow: Mutex<BTreeSet<String>>,
    /// The `server` of the compiled manifest of each package. The watch is the one value that every options type of a
    /// build shares, so the guard of server code reads it here and the dev session replaces it when a manifest changes.
    server_entries: Mutex<crate::ServerEntries>,
    /// The client parts of each package (ruling 2), set by the caller beside the server entries.
    client_packages: Mutex<crate::ClientPackages>,
    /// The map of the imports between packages by npm name (plan package-imports), set by the caller beside the
    /// client packages.
    package_imports: Mutex<crate::PackageImports>,
    /// The build identity of the app (G85 ruling 2), set by the caller at each load of the app. A build reads it once,
    /// for `ferrobase:packages` and `build.json`.
    build_identity: Mutex<ferrobase_data::BuildIdentity>,
}

impl Default for CompileWatch {
    fn default() -> Self {
        Self::slow_after(SLOW_COMPILE)
    }
}

impl CompileWatch {
    /// A watch that reports a compile after [`SLOW_COMPILE`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A watch that reports a compile after `threshold` (a test gives zero: each compile is then reported).
    #[must_use]
    pub fn slow_after(threshold: Duration) -> Self {
        Self(Arc::new(State {
            threshold,
            running: Mutex::default(),
            slow: Mutex::default(),
            server_entries: Mutex::default(),
            client_packages: Mutex::default(),
            package_imports: Mutex::default(),
            build_identity: Mutex::new(ferrobase_data::BuildIdentity::unknown()),
        }))
    }

    /// This watch, with the server entries `entries` (see [`CompileWatch::set_server_entries`]).
    #[must_use]
    pub fn with_server_entries(self, entries: crate::ServerEntries) -> Self {
        self.set_server_entries(entries);
        self
    }

    /// Replaces the `server` of the compiled manifest of each package that the guard of server code starts from. A
    /// package with no entry has `server/index.ts`. Every clone of the watch sees it; a build reads it when it starts.
    pub fn set_server_entries(&self, entries: crate::ServerEntries) {
        *self.0.server_entries.lock().unwrap_or_else(PoisonError::into_inner) = entries;
    }

    /// The server entries (see [`CompileWatch::set_server_entries`]).
    #[must_use]
    pub fn server_entries(&self) -> crate::ServerEntries {
        self.0.server_entries.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// This watch, with the client packages `packages` (see [`CompileWatch::set_client_packages`]).
    #[must_use]
    pub fn with_client_packages(self, packages: crate::ClientPackages) -> Self {
        self.set_client_packages(packages);
        self
    }

    /// Replaces the client parts of the packages. A build whose caller gives none mounts no package. Every clone of the
    /// watch sees it; a build reads it when it starts.
    pub fn set_client_packages(&self, packages: crate::ClientPackages) {
        *self.0.client_packages.lock().unwrap_or_else(PoisonError::into_inner) = packages;
    }

    /// The client packages (see [`CompileWatch::set_client_packages`]).
    #[must_use]
    pub fn client_packages(&self) -> crate::ClientPackages {
        self.0.client_packages.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// This watch, with the map of the imports between packages `imports` (see [`CompileWatch::set_package_imports`]).
    #[must_use]
    pub fn with_package_imports(self, imports: crate::PackageImports) -> Self {
        self.set_package_imports(imports);
        self
    }

    /// Replaces the map of the imports between packages. A build whose caller gives none knows no package by its npm
    /// name. Every clone of the watch sees it; a build reads it when it starts.
    pub fn set_package_imports(&self, imports: crate::PackageImports) {
        *self.0.package_imports.lock().unwrap_or_else(PoisonError::into_inner) = imports;
    }

    /// The map of the imports between packages (see [`CompileWatch::set_package_imports`]).
    #[must_use]
    pub fn package_imports(&self) -> crate::PackageImports {
        self.0.package_imports.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// This watch, with the build identity `identity` (see [`CompileWatch::set_build_identity`]).
    #[must_use]
    pub fn with_build_identity(self, identity: ferrobase_data::BuildIdentity) -> Self {
        self.set_build_identity(identity);
        self
    }

    /// Replaces the build identity. A build whose caller gives none has [`ferrobase_data::BuildIdentity::unknown`].
    /// Every clone of the watch sees it; a build reads it when it starts.
    pub fn set_build_identity(&self, identity: ferrobase_data::BuildIdentity) {
        *self.0.build_identity.lock().unwrap_or_else(PoisonError::into_inner) = identity;
    }

    /// The build identity (see [`CompileWatch::set_build_identity`]).
    #[must_use]
    pub fn build_identity(&self) -> ferrobase_data::BuildIdentity {
        self.0.build_identity.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The time after which a compile is reported.
    #[must_use]
    pub fn threshold(&self) -> Duration {
        self.0.threshold
    }

    /// The files whose compile runs now, sorted, each once.
    #[must_use]
    pub fn running(&self) -> Vec<String> {
        self.0.running.lock().unwrap_or_else(PoisonError::into_inner).keys().cloned().collect()
    }

    /// The files that were reported as slow, sorted.
    #[must_use]
    pub fn slow(&self) -> Vec<String> {
        self.0.slow.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect()
    }

    /// Marks the compile of `file` as running until the guard drops.
    pub(crate) fn begin(&self, file: &str) -> Running<'_> {
        *self.0.running.lock().unwrap_or_else(PoisonError::into_inner).entry(file.to_string()).or_default() += 1;
        Running { watch: self, file: file.to_string() }
    }

    /// Marks the compile of `file` as running until the guard drops, for a test of a caller that reads
    /// [`CompileWatch::running`].
    #[cfg(feature = "test-support")]
    pub fn begin_for_tests(&self, file: &str) -> Running<'_> {
        self.begin(file)
    }

    /// Waits for the result of the compile of `file`, which started at `started`, on `receiver`. When the compile
    /// reaches the threshold, the file is reported one time (a log line at `warn`, [`slow_line`]); the first
    /// report of a file is the only one. `None` when the compile thread ended with no result.
    pub(crate) fn wait<T>(&self, file: &str, started: Instant, receiver: &Receiver<T>) -> Option<T> {
        loop {
            let elapsed = started.elapsed();
            let Some(left) = self.0.threshold.checked_sub(elapsed).filter(|left| !left.is_zero()) else {
                self.report(file, elapsed);
                return receiver.recv().ok();
            };
            match receiver.recv_timeout(left) {
                Ok(result) => return Some(result),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    fn report(&self, file: &str, elapsed: Duration) {
        if self.0.slow.lock().unwrap_or_else(PoisonError::into_inner).insert(file.to_string()) {
            tracing::warn!("{}", slow_line(file, elapsed));
        }
    }
}

/// The compile of one file that runs: see [`CompileWatch::begin`].
#[derive(Debug)]
#[must_use = "the file is running only while the guard lives"]
pub struct Running<'a> {
    watch: &'a CompileWatch,
    file: String,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut running = self.watch.0.running.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = running.get_mut(&self.file) {
            *count -= 1;
            if *count == 0 {
                running.remove(&self.file);
            }
        }
    }
}

/// The line of a slow compile: `React Compiler: still compiling <file> after <n> s`, with the file [`printable`].
pub(crate) fn slow_line(file: &str, elapsed: Duration) -> String {
    format!("React Compiler: still compiling {} after {} s", printable(file), elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compile_past_the_threshold_is_reported_once_and_the_running_files_are_listed() {
        let watch = CompileWatch::slow_after(Duration::ZERO);
        let first = watch.begin("app/a.tsx");
        let second = watch.begin("app/b.tsx");
        let again = watch.begin("app/a.tsx");
        assert_eq!(watch.running(), vec!["app/a.tsx".to_string(), "app/b.tsx".to_string()]);
        drop(again);
        assert_eq!(watch.running(), vec!["app/a.tsx".to_string(), "app/b.tsx".to_string()]);
        drop((first, second));
        assert!(watch.running().is_empty());

        // Each wait reaches the threshold of zero before it reads the result, so it reports: once for each file.
        for _ in 0..2 {
            let (sender, receiver) = std::sync::mpsc::channel();
            sender.send(7).unwrap();
            assert_eq!(watch.wait("app/a.tsx", Instant::now(), &receiver), Some(7));
        }
        assert_eq!(watch.slow(), vec!["app/a.tsx".to_string()]);

        // A thread that ends with no result.
        let (sender, receiver) = std::sync::mpsc::channel::<u8>();
        drop(sender);
        assert_eq!(watch.wait("app/c.tsx", Instant::now(), &receiver), None);
    }

    #[test]
    fn a_compile_inside_the_threshold_is_not_reported() {
        let watch = CompileWatch::slow_after(Duration::MAX);
        let (sender, receiver) = std::sync::mpsc::channel();
        sender.send(1).unwrap();
        assert_eq!(watch.wait("app/a.tsx", Instant::now(), &receiver), Some(1));
        assert!(watch.slow().is_empty());
        assert_eq!(CompileWatch::default().threshold(), SLOW_COMPILE);
    }

    #[test]
    fn the_slow_line_names_the_file_with_its_characters_escaped() {
        assert_eq!(slow_line("app/deep.tsx", Duration::from_millis(10_400)), "React Compiler: still compiling app/deep.tsx after 10 s");
        assert_eq!(
            slow_line("app/x\u{1b}\u{202e}.tsx", Duration::ZERO),
            r"React Compiler: still compiling app/x\u{1b}\u{202e}.tsx after 0 s"
        );
    }
}
