//! The virtual modules of the native dev build. Part A has only the id of the native shell (phase 2, spec 9); the
//! stub of React Native's `HMRClient`, the native preamble and the shell itself come with later tasks.

/// The id of the native shell, phase 2: a virtual module that the native entry imports after React Native's set-up.
#[expect(dead_code, reason = "the native shell (plan Task 11) imports it; part A has no shell module")]
pub(crate) const SHELL: &str = "virtual:ferrobase-dev-native-shell";

/// The resolved id of [`SHELL`].
#[expect(dead_code, reason = "the native shell (plan Task 11) loads it; part A has no shell module")]
pub(crate) const SHELL_RESOLVED: &str = "\0virtual:ferrobase-dev-native-shell";
