//! The request of a package operation (plan 4c, rulings 3, 4, 6 and 24): what the operator asked, and its end.
use std::{collections::BTreeMap, path::PathBuf};

use ferrobase_packages::{
    grants::GrantSpec,
    npm::{InstallSpec, Request, git::GitSpec},
    plan::ChangeKind,
};

/// One package of a request, as the operator wrote it (rulings 4 and 7 of plan 4g).
#[derive(Debug, Clone)]
pub enum Spec {
    /// A local operator package: a directory outside `packages/`, given by a path (a text that contains `/` or starts with
    /// `.`).
    Local(PathBuf),
    /// A bare name: an installed package, or a Rust package of the binary.
    Name(String),
    /// `<name>@<req>` of an `upgrade` or a `downgrade`: the installed package, and what follows the `@`. A local package
    /// needs an exact version in it (ruling 6 of plan 4c); an npm package takes a range or a tag (`downgrade`: an exact
    /// version).
    NameAt(String, String),
    /// An install from npm: `@scope/name[@<req>]`, `name@<req>` or `npm:name[@<req>]`.
    Npm(InstallSpec),
    /// An install from git: a text with a git prefix (`github:`, `gitlab:`, `bitbucket:`, `git+https://`, `git+http://`
    /// for a loopback host of `packages.gitHosts`).
    Git(GitSpec),
}

/// The text of a request: the range as written, or the tag.
fn request_text(request: &Request) -> &str {
    match request {
        Request::Range(range) => range.as_str(),
        Request::Tag(tag) => tag,
    }
}

impl PartialEq for Spec {
    fn eq(&self, other: &Spec) -> bool {
        match (self, other) {
            (Spec::Local(a), Spec::Local(b)) => a == b,
            (Spec::Name(a), Spec::Name(b)) => a == b,
            (Spec::NameAt(a, version), Spec::NameAt(b, other_version)) => a == b && version == other_version,
            (Spec::Npm(a), Spec::Npm(b)) => a.name == b.name && request_text(&a.request) == request_text(&b.request),
            (Spec::Git(a), Spec::Git(b)) => a.text() == b.text(),
            _ => false,
        }
    }
}

impl Eq for Spec {}

impl Spec {
    /// Reads one spec of the command line (ruling 7 of plan 4g, S3 of lane git), in this order: `npm:` is an npm install
    /// (`npm_spec` for another kind); a git prefix (`github:`, `gitlab:`, `bitbucket:`, `git+https://`, `git+http://`) is a
    /// git install, and the refused git forms (`git+ssh://`, `ssh://`, `git://`, `git@host:`, ...) are refused here; for an
    /// install, a text that starts with `@` is an npm install; a text that starts with `.` or `/`, or that has a `/`, is a
    /// local directory (so `owner/repo` is a path, D1); a text with an `@` after its first character is an npm install, and
    /// for the other kinds a name with `<req>` (`NameAt`); else a bare name.
    ///
    /// # Errors
    /// The text of a refusal that starts with its code: `npm_spec`, `npm_name`, `npm_range`, `npm_spec_unsupported`, a
    /// code of the git grammar (`git_spec`, `git_spec_unsupported`, `git_url_credentials`), or `invalid_spec` for an empty
    /// text, a name that is not a package name, or a git spec of a kind other than install.
    pub fn parse(kind: OpKind, text: &str) -> Result<Spec, String> {
        let install = kind == OpKind::Install;
        let npm = |text: &str| match InstallSpec::parse(text) {
            Ok(Some(spec)) => Ok(Spec::Npm(spec)),
            Ok(None) => Err(format!("invalid_spec: {text:?} is not an npm package, a path or a package name")),
            Err(error) => Err(error.to_string()),
        };
        if text.get(..4).is_some_and(|prefix| prefix.eq_ignore_ascii_case("npm:")) {
            if !install {
                return Err(format!(
                    "npm_spec: {text:?} names a package of npm, and only an install takes `npm:`; name the installed package by its package name"
                ));
            }
            return npm(text);
        }
        // S3: a git prefix comes before the paths, so `github:acme/crm` is no directory (`./github:acme/crm` is one).
        match GitSpec::parse_top(text) {
            Ok(Some(_)) if !install => {
                return Err(format!(
                    "invalid_spec: {text:?} is a git spec, and only an install takes one; an upgrade names the installed package by its package name"
                ));
            }
            Ok(Some(spec)) => return Ok(Spec::Git(spec)),
            Ok(None) => {}
            Err(error) => return Err(error.to_string()),
        }
        if text.starts_with('@') {
            if install {
                return npm(text);
            }
            return Err(format!(
                "invalid_spec: {text:?} is an npm name; an upgrade or a downgrade names the installed package by its package name, and a local directory that starts with `@` is written `./@…`"
            ));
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
            Some(_) if install => npm(text),
            Some((name, request)) => Ok(Spec::NameAt(name_of(name)?, request.to_string())),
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
    /// The server itself: an automatic upgrade.
    System,
}

impl Actor {
    /// The text of `_package_ops.actor`: `cli`, `cli:<uid>`, `start`, `sighup` or `system`.
    #[must_use]
    pub fn text(self) -> String {
        match self {
            Actor::Cli => "cli".to_string(),
            Actor::CliPeer(uid) => format!("cli:{uid}"),
            Actor::Start => "start".to_string(),
            Actor::Sighup => "sighup".to_string(),
            Actor::System => "system".to_string(),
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
    /// `--new-store-binary`: on a `serve` with `--native`, the operator ships a new store binary for a new set that needs
    /// a native module that the current release of an update line does not have. The operation goes on, and step 7 retires
    /// each such line; without it the plan refuses with `native_modules_changed` (ruling 19 of plan 4e).
    pub new_store_binary: bool,
    /// Each `--grant <package>:<capability>` (ruling 11 of plan 4f).
    pub grants: Vec<GrantSpec>,
    /// `--grant-all`: each capability that an operator package of the operation asks.
    pub grant_all: bool,
    /// An automatic upgrade and its way back: each asked npm package keeps its stored range, not the text of the request.
    /// No control-op argument and no CLI flag sets it.
    pub keep_range: bool,
    /// What each named package must be when the operation takes the one-run mutex, and what its plan must pick, else
    /// `set_changed`. No control-op argument and no CLI flag sets it.
    pub expect_from: BTreeMap<String, Expected>,
    /// Who asked.
    pub actor: Actor,
}

/// What an automatic upgrade expects of one package ([`OpRequest::expect_from`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    /// The installed version.
    pub version: String,
    /// The installed commit of a package from git: a move to another commit of the version is a change too.
    pub sha: Option<String>,
    /// The commit that the dry run picked for a package from git: the plan of the run must pick it (a tag can move
    /// between the two plans).
    pub to_sha: Option<String>,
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

    /// The forms that do not name npm (ruling 7 of plan 4g keeps those of plan 4c).
    #[test]
    fn the_local_forms_of_a_spec() {
        for kind in [OpKind::Install, OpKind::Upgrade, OpKind::Uninstall] {
            assert_eq!(Spec::parse(kind, "./extra"), Ok(Spec::Local(PathBuf::from("./extra"))));
            assert_eq!(Spec::parse(kind, "/srv/extra"), Ok(Spec::Local(PathBuf::from("/srv/extra"))));
            assert_eq!(Spec::parse(kind, "./@x"), Ok(Spec::Local(PathBuf::from("./@x"))));
            assert_eq!(Spec::parse(kind, "a/b"), Ok(Spec::Local(PathBuf::from("a/b"))));
            assert_eq!(Spec::parse(kind, "extra"), Ok(Spec::Name("extra".into())));
            assert!(Spec::parse(kind, "Not A Name").unwrap_err().starts_with("invalid_spec:"));
        }
        assert_eq!(Spec::parse(OpKind::Downgrade, "extra@1.0.0"), Ok(Spec::NameAt("extra".into(), "1.0.0".into())));
        assert_eq!(Spec::parse(OpKind::Upgrade, "extra@^2"), Ok(Spec::NameAt("extra".into(), "^2".into())));
    }

    fn npm(text: &str) -> Spec {
        let Ok(Some(spec)) = InstallSpec::parse(text) else { panic!("{text} is an npm form") };
        Spec::Npm(spec)
    }

    /// The forms of npm (ruling 7 of plan 4g): for an install, `npm:`, a scoped name and `name@req` are npm; for the other
    /// kinds `npm:` and a scoped name are refused, and `name@req` names the installed package.
    #[test]
    fn the_npm_forms_of_a_spec() {
        for text in ["npm:@acme/crm", "npm:crm@^1", "@acme/crm", "@acme/crm@^1.4", "crm@latest", "crm@^1.4"] {
            assert_eq!(Spec::parse(OpKind::Install, text), Ok(npm(text)), "{text}");
        }
        assert_ne!(npm("crm@^1"), npm("crm@^2"));
        assert_ne!(npm("crm@^1"), npm("other@^1"));
        for kind in [OpKind::Upgrade, OpKind::Downgrade, OpKind::Uninstall] {
            assert!(Spec::parse(kind, "npm:crm").unwrap_err().starts_with("npm_spec:"));
            assert!(Spec::parse(kind, "@acme/crm").unwrap_err().starts_with("invalid_spec:"));
        }
        assert!(Spec::parse(OpKind::Install, "npm:").unwrap_err().starts_with("npm_spec:"));
        assert!(Spec::parse(OpKind::Install, "npm:crm@file:../x").unwrap_err().starts_with("npm_spec_unsupported:"));
    }

    fn git(text: &str) -> Spec {
        let Ok(Some(spec)) = GitSpec::parse_top(text) else { panic!("{text} is a git form") };
        Spec::Git(spec)
    }

    /// The git forms (S3, D1): a git prefix comes after `npm:` and before every other form; `owner/repo` stays a path, and
    /// `./github:…` is a directory. Only an install takes a git spec.
    #[test]
    fn the_git_forms_of_a_spec() {
        for text in [
            "github:acme/crm",
            "github:acme/crm#v1.0.0",
            "gitlab:group/sub/repo",
            "bitbucket:acme/crm",
            "git+https://git.example/acme/crm.git#main",
        ] {
            assert_eq!(Spec::parse(OpKind::Install, text), Ok(git(text)), "{text}");
        }
        assert_ne!(git("github:acme/crm#v1"), git("github:acme/crm#v2"));
        assert_eq!(Spec::parse(OpKind::Install, "acme/crm"), Ok(Spec::Local(PathBuf::from("acme/crm"))));
        assert_eq!(Spec::parse(OpKind::Install, "./github:acme/crm"), Ok(Spec::Local(PathBuf::from("./github:acme/crm"))));
        assert_eq!(Spec::parse(OpKind::Install, "npm:github"), Ok(npm("npm:github")));
        assert_eq!(Spec::parse(OpKind::Install, "git@1.0.0"), Ok(npm("git@1.0.0")));
        for text in ["git@host:acme/crm", "git+ssh://host/acme/crm", "ssh://host/acme/crm", "git://host/acme/crm"] {
            let error = Spec::parse(OpKind::Install, text).unwrap_err();
            assert!(error.starts_with("git_spec_unsupported:"), "{text}: {error}");
        }
        let credentials = Spec::parse(OpKind::Install, "git+https://user:secret@git.example/acme/crm").unwrap_err();
        assert!(credentials.starts_with("git_url_credentials:") && !credentials.contains("secret"), "{credentials}");
        for kind in [OpKind::Upgrade, OpKind::Downgrade, OpKind::Uninstall] {
            let error = Spec::parse(kind, "github:acme/crm").unwrap_err();
            assert!(error.starts_with("invalid_spec:"), "{error}");
            assert!(error.contains("an upgrade names the installed package by its package name"), "{error}");
        }
    }
}
