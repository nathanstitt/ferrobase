//! The closed forms of a child (plan 9-2, rulings 10, 16, 20, 38 and 42): a shard, a build and a package job. The
//! process that starts the child builds its program, its arguments and its environment from the form with
//! [`child_spec`] (one function for both modes): the program is the `ferrobase` binary or a checked binary of `bin/` (plan 9-3, ruling 29), the paths are made from
//! checked names, and the environment holds only `HOME`, `TMPDIR`, `PATH` and the values that the form permits.
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    admin::PackageCommand,
    binaries::{BIN_DIR, BinaryHash},
    build_key::BUILD_OUT,
    cgroup::Limits,
    helper::checks::{MAX_ENV_NAMES, dsn_ok, env_name_ok, grant_ok, is_shard_name, is_slug, outside_root, set_key_ok, spec_ok, value_ok},
    privileged::{Code, PrivError},
    uids::UidMap,
};

/// The `PATH` of each child (ruling 38).
pub const CHILD_PATH: &str = "/usr/bin:/bin";

/// The `TZ` of each child (R-9-UTC): server JS runs on UTC. A `ferrobase` that already has `TZ=UTC` skips its re-exec
/// to UTC.
pub const CHILD_TZ: &str = "UTC";

/// A text that `Debug` does not show: a Sentry DSN or a value of the env of a child.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Hidden(pub String);

impl fmt::Debug for Hidden {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
    }
}

/// The closed form of a child (ruling 38). Each target is a name, never a path below the root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum SpawnForm {
    /// `ferrobase shard` (ruling 16).
    Shard {
        /// The shard name.
        name: String,
        /// The generation: the directory of its sockets.
        generation: u64,
        /// The slot of the range (required in `Helper` mode).
        slot: Option<u32>,
        /// The `--set` keys of ruling 16.
        set: BTreeMap<String, String>,
        /// `FERROBASE_LOG_SENTRY_DSN`.
        sentry_dsn: Option<Hidden>,
        /// The limits of its cgroup (required with a cgroup root, refused without).
        limits: Option<Limits>,
        /// The binary of `bin/` (plan 9-3, ruling 29); `None` is `--ferrobase-bin`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binary: Option<BinaryHash>,
    },
    /// `ferrobase build` (ruling 10).
    Build {
        /// The org.
        slug: String,
        /// The build number: the output `builds/tmp-<n>/out`.
        n: u32,
        /// The slot of the range (required in `Helper` mode).
        slot: Option<u32>,
        /// The app directory: absolute, outside the root.
        app: PathBuf,
        /// The `--set` keys of the org.
        set: BTreeMap<String, String>,
        /// `--max-memory`.
        memory_mb: u64,
        /// `--time-limit`.
        seconds: u64,
        /// The limits of its cgroup.
        limits: Option<Limits>,
        /// The binary of `bin/` (plan 9-3, ruling 29); `None` is `--ferrobase-bin`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binary: Option<BinaryHash>,
    },
    /// `ferrobase package <command>` (ruling 20).
    Package {
        /// The org.
        slug: String,
        /// The slot of the range (required in `Helper` mode).
        slot: Option<u32>,
        /// The app directory: absolute, outside the root.
        app: PathBuf,
        /// The command.
        command: PackageCommand,
        /// The specs (for `grant` and `revoke`: one `<package:capability>`).
        specs: Vec<String>,
        /// `--grant`.
        grants: Vec<String>,
        /// `--grant-all`.
        grant_all: bool,
        /// `--dry-run`.
        dry_run: bool,
        /// `--allow-data-loss`.
        allow_data_loss: bool,
        /// `--files-gone`.
        files_gone: bool,
        /// The `FERROBASE_*` env of the child.
        env: BTreeMap<String, Hidden>,
        /// The limits of its cgroup.
        limits: Option<Limits>,
        /// The binary of `bin/` (plan 9-3, ruling 29); `None` is `--ferrobase-bin`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binary: Option<BinaryHash>,
    },
}

impl SpawnForm {
    /// The slot of the form.
    #[must_use]
    pub fn slot(&self) -> Option<u32> {
        match self {
            SpawnForm::Shard { slot, .. } | SpawnForm::Build { slot, .. } | SpawnForm::Package { slot, .. } => *slot,
        }
    }

    /// The limits of the form.
    #[must_use]
    pub fn limits(&self) -> Option<Limits> {
        match self {
            SpawnForm::Shard { limits, .. } | SpawnForm::Build { limits, .. } | SpawnForm::Package { limits, .. } => *limits,
        }
    }

    /// The binary of `bin/` of the form; `None` is `--ferrobase-bin`.
    #[must_use]
    pub fn binary(&self) -> Option<&BinaryHash> {
        match self {
            SpawnForm::Shard { binary, .. } | SpawnForm::Build { binary, .. } | SpawnForm::Package { binary, .. } => binary.as_ref(),
        }
    }

    /// The form with the binary `binary` of `bin/` (`None` is `--ferrobase-bin`).
    #[must_use]
    pub fn with_binary(mut self, new: Option<BinaryHash>) -> SpawnForm {
        match &mut self {
            SpawnForm::Shard { binary, .. } | SpawnForm::Build { binary, .. } | SpawnForm::Package { binary, .. } => *binary = new,
        }
        self
    }

    /// The kind of the form, for a log line.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            SpawnForm::Shard { .. } => "shard",
            SpawnForm::Build { .. } => "build",
            SpawnForm::Package { .. } => "package",
        }
    }

    /// The checked name of the form, for a log line: the shard name or the slug.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            SpawnForm::Shard { name, .. } => name,
            SpawnForm::Build { slug, .. } | SpawnForm::Package { slug, .. } => slug,
        }
    }
}

/// The paths that a form needs: the root, the `ferrobase` binary, and whether a cgroup root is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// The root directory.
    pub root: PathBuf,
    /// The `ferrobase` binary: the program of each child.
    pub ferrobase_bin: PathBuf,
    /// True when children run in a cgroup: each form then needs its limits.
    pub has_cgroup: bool,
}

/// What a process starts for a form: the program, the arguments (in order), the whole environment, the uid and gid
/// (none in `Direct` mode and in the helper of a test), and the working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildSpec {
    /// The program: the `ferrobase` binary, or the binary `bin/ferrobase-<hex>` that the form names. For a binary of
    /// `bin/`, on Linux, it is the first argument (`argv[0]`) only: the child starts from the open file that passed its
    /// check. Elsewhere the child starts by this path.
    pub program: PathBuf,
    /// The arguments, in order.
    pub args: Vec<OsString>,
    /// The environment; the child gets no other variable.
    pub env: Vec<(OsString, OsString)>,
    /// The uid and the gid of the child.
    pub uid: Option<(u32, u32)>,
    /// The working directory.
    pub cwd: PathBuf,
}

/// The code of a refused form.
fn bad(code: Code) -> PrivError {
    PrivError::Code(code)
}

/// The `--set KEY=VALUE` arguments of `set`, each checked.
fn set_args(set: &BTreeMap<String, String>, shard_form: bool, args: &mut Vec<OsString>) -> Result<(), PrivError> {
    for (key, value) in set {
        if !set_key_ok(key, shard_form) || !value_ok(value) {
            return Err(bad(Code::BadName));
        }
        args.push("--set".into());
        args.push(format!("{key}={value}").into());
    }
    Ok(())
}

/// A path as an argument.
fn arg(path: &Path) -> OsString {
    path.as_os_str().to_owned()
}

/// The `ChildSpec` of `form` (ruling 38), for the paths of `layout` and the uids of `ids`. The shard form in `Helper`
/// mode (a uid range) adds `--supervisor-gid <router gid> --supervisor-uid <router uid>` (ruling 42).
///
/// # Errors
///
/// `bad_name` for a bad name, key, value, spec, grant, env name or limit; `bad_path` for an `app` or a path spec that
/// is relative, has `..` or is below the root; `bad_uid` for a missing slot in `Helper` mode or a slot outside the
/// range.
pub fn child_spec(form: &SpawnForm, layout: &Layout, ids: &UidMap) -> Result<ChildSpec, PrivError> {
    let root = &layout.root;
    match form.limits() {
        Some(limits) if !layout.has_cgroup || !limits.positive() => return Err(bad(Code::BadName)),
        None if layout.has_cgroup => return Err(bad(Code::BadName)),
        _ => {}
    }
    let uid = match (ids.range, form.slot()) {
        (None, _) => None,
        (Some(_), None) => return Err(bad(Code::BadUid)),
        (Some(_), Some(slot)) => Some(ids.slot_uid(slot)?),
    };
    let uid = if ids.own.is_some() { None } else { uid.map(|uid| (uid, uid)) };
    let mut args: Vec<OsString> = Vec::new();
    let mut env: Vec<(OsString, OsString)> = Vec::new();
    let cwd = match form {
        SpawnForm::Shard { name, generation, set, sentry_dsn, .. } => {
            if !is_shard_name(name) {
                return Err(bad(Code::BadName));
            }
            let run = root.join("run").join(name).join(generation.to_string());
            let home = root.join("shards").join(name).join("home");
            let tmp = root.join("shards").join(name).join("tmp");
            args.push("shard".into());
            for (flag, file) in [("--config-socket", "config.sock"), ("--http-socket", "http.sock"), ("--listen-socket", "listen.sock")] {
                args.push(flag.into());
                args.push(arg(&run.join(file)));
            }
            set_args(set, true, &mut args)?;
            if ids.range.is_some() {
                args.extend(["--supervisor-gid".into(), ids.router_gid.to_string().into()]);
                args.extend(["--supervisor-uid".into(), ids.router_uid.to_string().into()]);
            }
            env.push(("HOME".into(), arg(&home)));
            env.push(("TMPDIR".into(), arg(&tmp)));
            if let Some(dsn) = sentry_dsn {
                if !dsn_ok(&dsn.0) {
                    return Err(bad(Code::BadName));
                }
                env.push(("FERROBASE_LOG_SENTRY_DSN".into(), dsn.0.clone().into()));
            }
            home
        }
        SpawnForm::Build { slug, n, app, set, memory_mb, seconds, .. } => {
            if !is_slug(slug) || *memory_mb == 0 || *seconds == 0 {
                return Err(bad(Code::BadName));
            }
            if !outside_root(app, root) {
                return Err(bad(Code::BadPath));
            }
            let org = root.join("orgs").join(slug);
            args.extend(["build".into(), "--app".into(), arg(app), "--data".into(), arg(&org.join("data"))]);
            set_args(set, false, &mut args)?;
            args.extend(["--env-file".into(), arg(&org.join("runtime").join("operator.env"))]);
            args.extend(["--out".into(), arg(&root.join("builds").join(format!("tmp-{n}")).join(BUILD_OUT))]);
            args.extend(["--max-memory".into(), memory_mb.to_string().into(), "--time-limit".into(), seconds.to_string().into()]);
            args.push("--json".into());
            let tmp = org.join("tmp");
            env.push(("HOME".into(), arg(&tmp)));
            env.push(("TMPDIR".into(), arg(&tmp)));
            tmp
        }
        SpawnForm::Package { slug, app, command, specs, grants, grant_all, dry_run, allow_data_loss, files_gone, env: extra, .. } => {
            if !is_slug(slug) {
                return Err(bad(Code::BadName));
            }
            if !outside_root(app, root) {
                return Err(bad(Code::BadPath));
            }
            let org = root.join("orgs").join(slug);
            package_args(
                command,
                &org.join("data"),
                app,
                root,
                PackageFlags {
                    specs,
                    grants,
                    grant_all: *grant_all,
                    dry_run: *dry_run,
                    allow_data_loss: *allow_data_loss,
                    files_gone: *files_gone,
                },
                &mut args,
            )?;
            if extra.len() > MAX_ENV_NAMES {
                return Err(bad(Code::BadName));
            }
            let tmp = org.join("tmp");
            env.push(("HOME".into(), arg(&tmp)));
            env.push(("TMPDIR".into(), arg(&tmp)));
            for (name, value) in extra {
                if !env_name_ok(name) || !value_ok(&value.0) {
                    return Err(bad(Code::BadName));
                }
                env.push((name.into(), value.0.clone().into()));
            }
            tmp
        }
    };
    env.push(("PATH".into(), CHILD_PATH.into()));
    env.push(("TZ".into(), CHILD_TZ.into()));
    let program = match form.binary() {
        Some(hash) => root.join(BIN_DIR).join(hash.file_name()),
        None => layout.ferrobase_bin.clone(),
    };
    Ok(ChildSpec { program, args, env, uid, cwd })
}

/// The check of a package form in the router, before it goes to `Privileged::spawn` (ruling 20, G8): the same checks
/// as [`child_spec`] (the helper checks the form again). A form of another kind is `bad_name`.
///
/// # Errors
///
/// `bad_name` or `bad_path`, as [`child_spec`].
pub fn check_package(form: &SpawnForm, root: &Path) -> Result<(), PrivError> {
    if !matches!(form, SpawnForm::Package { .. }) {
        return Err(bad(Code::BadName));
    }
    let layout = Layout { root: root.to_path_buf(), ferrobase_bin: PathBuf::new(), has_cgroup: form.limits().is_some() };
    let ids = UidMap { root_uid: 0, router_uid: 0, router_gid: 0, range: None, own: None };
    child_spec(form, &layout, &ids).map(drop)
}

/// The flags of a package form.
struct PackageFlags<'a> {
    specs: &'a [String],
    grants: &'a [String],
    grant_all: bool,
    dry_run: bool,
    allow_data_loss: bool,
    files_gone: bool,
}

/// The arguments of `ferrobase package <command>` (ruling 20): the closed form of each command.
fn package_args(
    command: &PackageCommand,
    data: &Path,
    app: &Path,
    root: &Path,
    flags: PackageFlags<'_>,
    args: &mut Vec<OsString>,
) -> Result<(), PrivError> {
    let name = match command {
        PackageCommand::Install => "install",
        PackageCommand::Upgrade => "upgrade",
        PackageCommand::Downgrade => "downgrade",
        PackageCommand::Uninstall => "uninstall",
        PackageCommand::Grant => "grant",
        PackageCommand::Revoke => "revoke",
    };
    args.extend(["package".into(), name.into(), "--data".into(), arg(data)]);
    match command {
        PackageCommand::Grant | PackageCommand::Revoke => {
            let others = !flags.grants.is_empty() || flags.grant_all || flags.dry_run || flags.allow_data_loss || flags.files_gone;
            let [grant] = flags.specs else { return Err(bad(Code::BadName)) };
            if others || !grant_ok(grant) {
                return Err(bad(Code::BadName));
            }
            // `--` ends the options: a positional is never read as a flag (security review, item 7).
            args.extend(["--json".into(), "--".into(), grant.into()]);
            return Ok(());
        }
        PackageCommand::Uninstall if !flags.grants.is_empty() || flags.grant_all => return Err(bad(Code::BadName)),
        PackageCommand::Install | PackageCommand::Upgrade | PackageCommand::Downgrade if flags.files_gone => {
            return Err(bad(Code::BadName));
        }
        _ => {}
    }
    args.extend(["--app".into(), arg(app), "--json".into()]);
    if flags.dry_run {
        args.push("--dry-run".into());
    }
    if flags.allow_data_loss {
        args.push("--allow-data-loss".into());
    }
    if flags.files_gone {
        args.push("--files-gone".into());
    }
    for grant in flags.grants {
        if !grant_ok(grant) {
            return Err(bad(Code::BadName));
        }
        args.push("--grant".into());
        args.push(grant.into());
    }
    if flags.grant_all {
        args.push("--grant-all".into());
    }
    if flags.specs.is_empty() {
        return Err(bad(Code::BadName));
    }
    args.push("--".into());
    for spec in flags.specs {
        if !spec_ok(spec, root) {
            let is_path = spec.starts_with('/') || spec.starts_with('.');
            return Err(bad(if is_path && !spec.starts_with('-') { Code::BadPath } else { Code::BadName }));
        }
        args.push(spec.into());
    }
    Ok(())
}
