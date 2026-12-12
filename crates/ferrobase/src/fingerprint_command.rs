//! `ferrobase fingerprint`: prints the runtime fingerprint of the app's binary for iOS or Android, for
//! the bytecode version of the Hermes compiler that this binary embeds (`ferrobase_build::fingerprint`).
//!
//! The output contract is that of `ferrobase build-native` (`crate::build_native_command`): stdout holds
//! only the result, the fingerprint or with `--json` one object `{"fingerprint", "platform",
//! "bytecodeVersion", "inputs", "packages"}`; a failure is `{"error": {code, message, ...}}` with `--json`
//! and an `error:` line on stderr. Exit 0: done. Exit 1: failed. Exit 2: a usage error (clap).
use std::path::PathBuf;

use ferrobase_build::{BYTECODE_VERSION, Diagnostic, Fingerprint, Platform};

use crate::build_command::{BuildFailure, render_failure};
use crate::migrate::Outcome;

/// The build configuration of the binary (`--configuration`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Configuration {
    /// A release binary: its iOS link set is the app's `ios/one-link-set.json` (`ferrobase_build::fingerprint`).
    Release,
    /// A debug binary: it links every iOS feature group (`ferrobase_build::debug_fingerprint`).
    Debug,
}

/// The arguments of `ferrobase fingerprint`.
#[derive(Debug, Clone)]
pub struct FingerprintArgs {
    /// The app directory.
    pub app: PathBuf,
    /// The platform of the binary.
    pub platform: Platform,
    /// The build configuration of the binary.
    pub configuration: Configuration,
    /// Print the result as one JSON object.
    pub json: bool,
}

/// Checks the launcher patch of the app's One, computes the fingerprint, and gives the text for stdout and stderr and
/// the exit code. An app whose installed One has no patch is refused (`ota_patch_missing`, spec section 10): no binary
/// is built without it. (The library function does not check: `serve` builds updates for any app.)
#[must_use]
pub fn run(args: &FingerprintArgs) -> Outcome {
    if let Err(error) = crate::ota::patch::check_installed(&args.app) {
        let errors = vec![Diagnostic::new(error.code(), error.to_string())];
        return render_failure(args.json, &BuildFailure { errors, ..BuildFailure::default() });
    }
    let found = match args.configuration {
        Configuration::Release => ferrobase_build::fingerprint(&args.app, args.platform, BYTECODE_VERSION),
        Configuration::Debug => ferrobase_build::debug_fingerprint(&args.app, args.platform, BYTECODE_VERSION),
    };
    match found {
        Ok(found) => render(args, &found),
        Err(error) => render_failure(args.json, &BuildFailure { errors: error.diagnostics(), ..BuildFailure::default() }),
    }
}

fn render(args: &FingerprintArgs, found: &Fingerprint) -> Outcome {
    let stdout = if args.json {
        let packages: Vec<_> = found
            .packages
            .iter()
            .map(|p| serde_json::json!({"name": p.name, "version": p.version, "nativeFiles": p.native_files}))
            .collect();
        let value = serde_json::json!({
            "fingerprint": found.value,
            "platform": args.platform.as_str(),
            "bytecodeVersion": BYTECODE_VERSION,
            "inputs": found.inputs,
            "packages": packages,
        });
        format!("{value}\n")
    } else {
        format!("{}\n", found.value)
    };
    Outcome { code: 0, stdout, stderr: String::new() }
}
