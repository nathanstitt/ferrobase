//! The request of a package operation (plan 4c, rulings 3, 4, 6 and 24): what the operator asked, and its end.
use std::path::PathBuf;

use ferrobase_packages::{grants::GrantSpec, plan::ChangeKind, version::PackageVersion};

/// One package of a request, as the operator wrote it (ruling 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spec {
    /// A local operator package: a directory outside `packages/`, given by a path (a text that contains `/` or starts with
    /// `.`).
    Local(PathBuf),
    /// A bare name: an installed package, or a Rust package of the binary.
    Name(String),
    /// `<name>@<version>` with an exact version: the stored directory must hold exactly that version (ruling 6).
    NameAt(String, String),
}

impl Spec {
    /// Reads one spec of the command line (ruling 4).
    ///
    /// # Errors
    /// `package_source_later` for an npm name (`@scope/name`) or a range after `@` (`crm@^1.4`): sub-part 4g builds those
    /// sources; `invalid_spec` for an empty text or a name that is not a package name.
    pub fn parse(text: &str) -> Result<Spec, String> {
        let later = || {
            format!(
                "package_source_later: {text:?} names a package of a registry, which this version cannot install; give the path of a local package directory, or the name of a Rust package of the binary"
            )
        };
        if text.starts_with('@') {
            return Err(later());
        }
        if text.contains('/') || text.starts_with('.') {
            return Ok(Spec::Local(PathBuf::from(text)));
        }
        let name_of = |name: &str| match ferrobase_data::PackageName::parse(name) {
            Ok(_) => Ok(name.to_string()),
            Err(error) => Err(format!("invalid_spec: {text:?} is not a package name, a path or <name>@<version>: {error}")),
        };
        match text.split_once('@') {
            None => Ok(Spec::Name(name_of(text)?)),
            Some((name, version)) => {
                let name = name_of(name)?;
                // Only an exact version names a directory that is there; a range needs a registry.
                match PackageVersion::parse(version) {
                    Ok(parsed) if parsed.as_str() == version => Ok(Spec::NameAt(name, version.to_string())),
                    _ => Err(later()),
                }
            }
        }
    }
}

/// The kind of an operation (ruling 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    /// `ferrobase package install`.
    Install,
    /// `ferrobase package upgrade`.
    Upgrade,
    /// `ferrobase package downgrade`.
    Downgrade,
    /// `ferrobase package uninstall`.
    Uninstall,
    /// A start or a `SIGHUP` that finds another base set.
    BaseSet,
}

impl OpKind {
    /// The text of `_package_ops.kind`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            OpKind::Install => "install",
            OpKind::Upgrade => "upgrade",
            OpKind::Downgrade => "downgrade",
            OpKind::Uninstall => "uninstall",
            OpKind::BaseSet => "base_set",
        }
    }

    /// The kind of the planner.
    #[must_use]
    pub fn change_kind(self) -> ChangeKind {
        match self {
            OpKind::Install => ChangeKind::Install,
            OpKind::Upgrade => ChangeKind::Upgrade,
            OpKind::Downgrade => ChangeKind::Downgrade,
            OpKind::Uninstall => ChangeKind::Uninstall,
            OpKind::BaseSet => ChangeKind::BaseSet,
        }
    }
}

/// Who asked for an operation (ruling 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    /// A command of the operator with no server (the process holds the data directory).
    Cli,
    /// A command of the operator through the control socket of a running server, with the uid of the peer of the socket
    /// (M5 of the review of Task 12).
    CliPeer(u32),
    /// A start of `serve`.
    Start,
    /// A `SIGHUP` of `serve`.
    Sighup,
}

impl Actor {
    /// The text of `_package_ops.actor`: `cli`, `cli:<uid>`, `start` or `sighup`.
    #[must_use]
    pub fn text(self) -> String {
        match self {
            Actor::Cli => "cli".to_string(),
            Actor::CliPeer(uid) => format!("cli:{uid}"),
            Actor::Start => "start".to_string(),
            Actor::Sighup => "sighup".to_string(),
        }
    }
}

/// One operation that the operator asked for.
#[derive(Debug, Clone)]
pub struct OpRequest {
    /// The kind.
    pub kind: OpKind,
    /// The packages, in the order of the command line.
    pub specs: Vec<Spec>,
    /// `--dry-run`: the plan, and nothing written.
    pub dry_run: bool,
    /// `--allow-data-loss`: the permission of spec 8.4 for a down that loses data.
    pub allow_data_loss: bool,
    /// `--files-gone`: an uninstall of a package whose files are gone uses the stored row and the ledger only.
    pub files_gone: bool,
    /// `--skip-memory-check`.
    pub skip_memory_check: bool,
    /// `--keep-prebuilt-native`: on a `serve` with `--prebuilt-native`, an operation that changes the schema version goes
    /// on and ends `done_with_errors`; without it the plan refuses with `prebuilt_native_stale` (Task 14, I2).
    pub keep_prebuilt_native: bool,
    /// Each `--grant <package>:<capability>` (ruling 11 of plan 4f).
    pub grants: Vec<GrantSpec>,
    /// `--grant-all`: each capability that an operator package of the operation asks.
    pub grant_all: bool,
    /// Who asked.
    pub actor: Actor,
}

/// Reads each `--grant` of the command (ruling 11 of plan 4f), before any other step.
///
/// # Errors
/// `invalid_grant`, with one detail for each text that is not `<name>:<fetch|sql|listen>`.
pub fn parse_grants(texts: &[String]) -> Result<Vec<GrantSpec>, OpRefused> {
    let mut grants = Vec::with_capacity(texts.len());
    let mut invalid = Vec::new();
    for text in texts {
        match GrantSpec::parse(text) {
            Ok(spec) => grants.push(spec),
            Err(refusal) => invalid.extend(refusal.details),
        }
    }
    if invalid.is_empty() {
        return Ok(grants);
    }
    Err(OpRefused { code: "invalid_grant".to_string(), message: invalid.join("; "), details: invalid })
}

/// The end of an operation: its id (none for a dry run), its plan JSON and its row.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpOutcome {
    /// The id of the operation; `None` for a dry run.
    pub operation: Option<String>,
    /// The plan (ruling 24).
    pub plan: serde_json::Value,
    /// The state of the row: `done`, `done_with_errors` or `failed`; `planned` for a dry run.
    pub state: String,
    /// The error `{code, step, message}` of a `failed` or `done_with_errors` operation.
    pub error: Option<serde_json::Value>,
}

/// A refusal of an operation before any write (no row, no backup): its code, its text and each failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpRefused {
    /// The code.
    pub code: String,
    /// The text for the operator.
    pub message: String,
    /// One text for each failure (the planner lists each one).
    pub details: Vec<String>,
}

impl OpRefused {
    /// A refusal with `code` and `message` and no more details.
    #[must_use]
    pub fn new(code: &str, message: impl Into<String>) -> OpRefused {
        OpRefused { code: code.to_string(), message: message.into(), details: Vec::new() }
    }

    /// A refusal of a text that starts with its code (`code: message`), as the errors of a load give it; `fallback` when
    /// the text has no code.
    #[must_use]
    pub fn of_text(text: &str, fallback: &str) -> OpRefused {
        match text.split_once(": ") {
            Some((code, message)) if !code.is_empty() && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') => {
                OpRefused::new(code, message)
            }
            _ => OpRefused::new(fallback, text),
        }
    }
}

impl std::fmt::Display for OpRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)?;
        for detail in &self.details {
            write!(f, "\n  {detail}")?;
        }
        Ok(())
    }
}

impl std::error::Error for OpRefused {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_forms_of_a_spec() {
        assert_eq!(Spec::parse("./extra"), Ok(Spec::Local(PathBuf::from("./extra"))));
        assert_eq!(Spec::parse("/srv/extra"), Ok(Spec::Local(PathBuf::from("/srv/extra"))));
        assert_eq!(Spec::parse("extra"), Ok(Spec::Name("extra".into())));
        assert_eq!(Spec::parse("extra@1.0.0"), Ok(Spec::NameAt("extra".into(), "1.0.0".into())));
        for later in ["crm@^1.4", "@acme/crm", "crm@latest"] {
            let refused = Spec::parse(later).unwrap_err();
            assert!(refused.starts_with("package_source_later:"), "{later}: {refused}");
        }
        assert!(Spec::parse("Not A Name").unwrap_err().starts_with("invalid_spec:"));
    }
}
