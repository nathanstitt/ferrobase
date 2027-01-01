//! The org files (plan 9-2, rulings 7, 10, 11 and 53): `<root>/orgs/<slug>/runtime/set.json` and
//! `<root>/orgs/<slug>/runtime/operator.env`, which the build and the open of an org read.
//!
//! `set` holds the plan's `set`, `http.publicUrl` (the verified primary custom host name of the org, else the slug host;
//! plan 9-3, ruling 13), `supervisor.verifyName` (the slug host, plan 9-3 Q9), the S3 prefixes of the org, and each
//! process ceiling that is a key of the org ([`CEILINGS`]): the plan's value, else the default of the core with the
//! sizes of the shard, so that a file of the org cannot raise it (prep R-4). `operator.env` is `FERROBASE_AUTH_URLS_RESET` of the app's
//! `resetPath` on the origin of the org (when the app has one; ruling R-9-3), then `<root>/operator.env` (all orgs),
//! then `<root>/control/orgs/<slug>.env` (it wins; ruling 53), with the `FERROBASE_*` names only; the master key
//! `FERROBASE_SECRET_KEY` is refused in both. The core takes the last line of a name, so each source wins over the
//! reset link. No error text holds a value of a source.
use std::{
    collections::BTreeMap,
    fmt,
    io::{self, Read as _, Write as _},
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    time::Duration,
};

use sha2::{Digest as _, Sha256};

use crate::{
    fsat,
    settings::{PlanSettings, RouterSettings, Scheme, ShardsSettings},
    store::OrgRow,
};

/// The core key of the name that the DNS proof of a custom host name points to (plan 9-3, Q9). Only the router sets it.
pub const VERIFY_NAME_KEY: &str = "supervisor.verifyName";

/// The key of the URL template of a password reset link of the core.
pub const RESET_URL_KEY: &str = "auth.urls.reset";

/// The env name of [`RESET_URL_KEY`].
pub const RESET_URL_ENV: &str = "FERROBASE_AUTH_URLS_RESET";

/// The name of the file of `set` in `orgs/<slug>/runtime/`.
pub const SET_FILE: &str = "set.json";

/// The name of the env file of the org in `orgs/<slug>/runtime/`, and of the env source of all orgs in the root.
pub const ENV_FILE: &str = "operator.env";

/// The master key: each org makes its own `secret.key`, so no env source may give it (prep R-5).
pub const MASTER_KEY: &str = "FERROBASE_SECRET_KEY";

/// The prefix of each name that the env file keeps.
pub const ENV_PREFIX: &str = "FERROBASE_";

/// The largest env source that is read.
pub const MAX_SOURCE: u64 = 1 << 20;

/// The key of the S3 prefix of the backups of an org.
pub const BACKUP_PREFIX_KEY: &str = "backup.s3.prefix";

/// The key of the S3 prefix of the files of an org.
pub const FILES_PREFIX_KEY: &str = "files.s3.prefix";

/// The two S3 groups of an org (ruling 7, R-11-3): the key of the org's prefix, the key of the store with the value that
/// selects S3, and the start of the keys of the group, as a key of `set` and as an env name of `operator.env`.
const S3_GROUPS: [S3Group; 2] = [
    S3Group {
        prefix_key: BACKUP_PREFIX_KEY,
        store_key: "backup.target",
        store_env: "FERROBASE_BACKUP_TARGET",
        keys: "backup.s3.",
        env: "FERROBASE_BACKUP_S3_",
    },
    S3Group {
        prefix_key: FILES_PREFIX_KEY,
        store_key: "files.store",
        store_env: "FERROBASE_FILES_STORE",
        keys: "files.s3.",
        env: "FERROBASE_FILES_S3_",
    },
];

/// The value of a store key that selects S3.
const S3_STORE: &str = "s3";

/// One S3 group of [`S3_GROUPS`].
struct S3Group {
    prefix_key: &'static str,
    store_key: &'static str,
    store_env: &'static str,
    keys: &'static str,
    env: &'static str,
}

impl S3Group {
    /// True when the plan's `set` or the env sources of the router select S3 for the group or give a key of it. Only
    /// these sources can hold the operator's S3 keys, so an org that none of them names uses no key of the operator.
    fn used(&self, plan: &BTreeMap<String, String>, env: &BTreeMap<String, String>) -> bool {
        plan.get(self.store_key).is_some_and(|value| value == S3_STORE)
            || env.get(self.store_env).is_some_and(|value| value == S3_STORE)
            || plan.keys().any(|key| key.starts_with(self.keys))
            || env.keys().any(|name| name.starts_with(self.env))
    }
}

/// The default of a process ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ceiling {
    /// A fixed default of the core.
    Fixed(&'static str),
    /// `routes.calls`: half of the places of the shared threads, at least 1 (`server_code_settings.rs`).
    RouteCalls,
    /// `routes.streamCalls`: the core's default (16), at most the default of `routes.calls`.
    StreamCalls,
    /// `serverCode.afterHookConcurrency`: two for each shared thread, at most half of the places of the shared threads,
    /// at least 1.
    AfterHookConcurrency,
    /// `serverCode.jobConcurrency`: four for each shared thread, at least 1.
    JobConcurrency,
    /// `serverCode.sharedIdleRuntimes`: the core's default.
    IdleRuntimes,
    /// `serverCode.callWallLimitMs`: the core's default for the effective `serverCode.callLimitMs` of the set
    /// ([`ferrobase_data::call_backstop`], ruling 16 of g88).
    CallWall,
    /// `serverCode.hookWallLimitMs`: the core's default for the effective `serverCode.transactionHookLimitMs` of the set
    /// ([`ferrobase_data::hook_wall_default`], ruling 5 of lane hook-limit-cpu).
    HookWall,
    /// `serverCode.transactionWallLimitMs`: the core's default for the effective `serverCode.transactionLimitMs` of the
    /// set ([`ferrobase_data::transaction_wall_default`], G112).
    TransactionWall,
}

/// The core's rule of the default of a wall backstop for the effective value of its limit.
type BackstopRule = fn(Duration) -> Duration;

impl Ceiling {
    /// The key whose effective value a wall backstop follows, and the core's rule of its default: `None` for a ceiling
    /// that is no backstop.
    fn backstop(self) -> Option<(&'static str, BackstopRule)> {
        match self {
            Ceiling::CallWall => Some(("serverCode.callLimitMs", ferrobase_data::call_backstop)),
            Ceiling::HookWall => Some(("serverCode.transactionHookLimitMs", ferrobase_data::hook_wall_default)),
            Ceiling::TransactionWall => Some(("serverCode.transactionLimitMs", ferrobase_data::transaction_wall_default)),
            Ceiling::Fixed(_)
            | Ceiling::RouteCalls
            | Ceiling::StreamCalls
            | Ceiling::AfterHookConcurrency
            | Ceiling::JobConcurrency
            | Ceiling::IdleRuntimes => None,
        }
    }
}

/// The value of a backstop by the rule `rule` for the limit text `limit` (ms), as the core resolves it; `None` for a
/// text that is no count of ms (the core refuses that limit itself).
fn backstop_text(rule: BackstopRule, limit: &str) -> Option<String> {
    let limit = limit.parse::<u64>().ok()?;
    Some(u64::try_from(rule(Duration::from_millis(limit)).as_millis()).unwrap_or(u64::MAX).to_string())
}

/// The process ceilings that are keys of an org (prep R-4): each bounds the memory, the CPU time, the connections or
/// the work at one time that one org takes from the shared process. A file of the org could raise each of them, so the
/// router always gives each in `set`. `serverCode.sharedIdleRuntimes` is pinned to the core's default (ruling R-5-1,
/// g105): each app keeps its idle runtimes, and an org file cannot hold more runtimes in memory. Not here: `serverCode.serverSessions`
/// (the shard's `writeRuntimes` bounds it) and the keys of level `Shard` (the shard gives them itself). The fixed
/// defaults are those of the core (`ferrobase config show`; the test O2 compares them).
pub const CEILINGS: &[(&str, Ceiling)] = &[
    ("auth.argon2.iterations", Ceiling::Fixed("2")),
    ("auth.argon2.lanes", Ceiling::Fixed("1")),
    ("auth.argon2.memoryKiB", Ceiling::Fixed("19456")),
    ("auth.hashConcurrency", Ceiling::Fixed("2")),
    ("channels.maxMessageBytes", Ceiling::Fixed("16384")),
    ("channels.maxSubscriptions", Ceiling::Fixed("64")),
    ("channels.publishPerSecond", Ceiling::Fixed("10")),
    ("channels.queueMessages", Ceiling::Fixed("256")),
    ("fetch.calls", Ceiling::Fixed("8")),
    ("fetch.connections", Ceiling::Fixed("256")),
    ("files.maxUploadMb", Ceiling::Fixed("100")),
    ("files.uploads", Ceiling::Fixed("64")),
    ("files.uploadsPerUser", Ceiling::Fixed("8")),
    ("mail.maxAttachmentBytes", Ceiling::Fixed("10485760")),
    ("mail.maxAttachments", Ceiling::Fixed("10")),
    ("mail.maxMessageBytes", Ceiling::Fixed("20971520")),
    ("mail.maxRecipients", Ceiling::Fixed("50")),
    // The core derives it from `mail.sendsPerMinute` (half, at least 1); the router pins that key at 60, so 30.
    ("mail.packageSendsPerMinute", Ceiling::Fixed("30")),
    ("mail.sendsPerMinute", Ceiling::Fixed("60")),
    ("mail.smtp.pool", Ceiling::Fixed("2")),
    ("push.sendsPerMinute", Ceiling::Fixed("600")),
    ("routes.bodyLimitMb", Ceiling::Fixed("1")),
    ("routes.calls", Ceiling::RouteCalls),
    // A `stream` call holds its place while its body arrives: a file of the org could raise the cap.
    ("routes.streamCalls", Ceiling::StreamCalls),
    // A file of the org could lengthen the grace or lower the rate, and let a slow body hold a place longer.
    ("routes.streamGraceMs", Ceiling::Fixed("30000")),
    ("routes.streamLimitMb", Ceiling::Fixed("1024")),
    ("routes.streamLimitMs", Ceiling::Fixed("600000")),
    ("routes.streamMinBytesPerSecond", Ceiling::Fixed("16384")),
    ("routes.waitMs", Ceiling::Fixed("5000")),
    ("rpc.maxInFlight", Ceiling::Fixed("16")),
    ("serverCode.afterHookBacklog", Ceiling::Fixed("10000")),
    ("serverCode.afterHookConcurrency", Ceiling::AfterHookConcurrency),
    ("serverCode.beforeCommitLimitMs", Ceiling::Fixed("100")),
    ("serverCode.callLimitMs", Ceiling::Fixed("10000")),
    // The wall backstops: a file of the org could raise them to hold a place or the writer long. When the plan does not
    // give one, it follows the plan's limit, so that the core does not refuse the pair.
    ("serverCode.callWallLimitMs", Ceiling::CallWall),
    ("serverCode.guardLimitMs", Ceiling::Fixed("100")),
    ("serverCode.hookDepth", Ceiling::Fixed("8")),
    ("serverCode.hookLimitMs", Ceiling::Fixed("100")),
    ("serverCode.hookWallLimitMs", Ceiling::HookWall),
    ("serverCode.jobConcurrency", Ceiling::JobConcurrency),
    ("serverCode.migrationStepLimitMs", Ceiling::Fixed("600000")),
    ("serverCode.runtimeLoadLimitMs", Ceiling::Fixed("5000")),
    ("serverCode.runtimeQueueLimit", Ceiling::Fixed("1000")),
    ("serverCode.runtimeQueueWaitMs", Ceiling::Fixed("5000")),
    ("serverCode.sharedIdleRuntimes", Ceiling::IdleRuntimes),
    ("serverCode.sharedTurnLimitMs", Ceiling::Fixed("1000")),
    ("serverCode.transactionHookLimitMs", Ceiling::Fixed("5000")),
    ("serverCode.transactionLimitMs", Ceiling::Fixed("1000")),
    ("serverCode.transactionWallLimitMs", Ceiling::TransactionWall),
    ("sync.maxClosingSockets", Ceiling::Fixed("1024")),
    ("sync.maxConnections", Ceiling::Fixed("10000")),
    ("sync.maxConnectionsPerUser", Ceiling::Fixed("32")),
    ("writes.drainChunkRows", Ceiling::Fixed("1000")),
    ("writes.maxChangeBytes", Ceiling::Fixed("268435456")),
];

/// The default of the core of `shard.org.sharedThreads`. The derived ceilings and the memory of an org
/// (`ShardsSettings::org_memory_mb`) read it.
pub(crate) const CORE_SHARED_THREADS: u64 = 1;

/// The default of the core of `shard.org.sharedCallMemoryMb`.
pub(crate) const CORE_SHARED_CALL_MEMORY_MB: u64 = 16;

/// The default of the core of `shard.org.sharedThreadMemoryMb`.
pub(crate) const CORE_SHARED_THREAD_MEMORY_MB: u64 = 80;

/// The core's `DEFAULT_STREAM_CALLS` (`crates/ferrobase-js/src/pool.rs`): the default of `routes.streamCalls`, which the
/// core clamps to `routes.calls`; the test O2 compares it with the core's default.
const CORE_STREAM_CALLS: u64 = 16;

/// The bound of the core of `routes.calls` and `serverCode.afterHookConcurrency`.
const MOST_CALLS: u64 = 1_000_000;

/// The core's `DEFAULT_IDLE_RUNTIMES` (`crates/ferrobase-js/src/pool.rs`): the default of
/// `serverCode.sharedIdleRuntimes`. The pin of the ceiling and the memory of an org (`ShardsSettings::org_memory_mb`)
/// both read it, so the two follow one value; the test O2 compares it with the core's default.
pub(crate) const CORE_IDLE_RUNTIMES: u64 = 2;

/// The core's `AFTER_RUNS_PER_THREAD` (`crates/ferrobase-js/src/pool.rs`): the `after` runs at one time for
/// each shared thread in the default of `serverCode.afterHookConcurrency`.
const CORE_AFTER_RUNS_PER_THREAD: u64 = 2;

/// The bound of the core of `serverCode.jobConcurrency`.
const MOST_JOBS: u64 = 100_000;

/// A fault of a write of the org files (a test seam of O1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteFault {
    /// The write of `set.json` stops after the temp file is written and synced, before its rename: as a crash there.
    BeforeRename,
}

/// The hash of the org files: the lower hex SHA-256 of `set.json` and `operator.env`, each with its length.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OrgFilesHash(pub String);

/// The content of the org files. `Debug` shows the keys of `set` only.
#[derive(Clone, PartialEq, Eq)]
pub struct OrgFilesContents {
    /// The settings of the router for the org.
    pub set: BTreeMap<String, String>,
    /// The text of `operator.env`.
    pub env: String,
}

impl fmt::Debug for OrgFilesContents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrgFilesContents").field("set", &self.set.keys().collect::<Vec<_>>()).field("env", &"<hidden>").finish()
    }
}

/// An error of the org files. No variant holds a value of a source.
#[derive(Debug, thiserror::Error)]
pub enum OrgFilesError {
    /// Neither `<root>/operator.env` nor `<root>/control/orgs/<slug>.env` exists.
    #[error("no env source: neither {root} nor {org} exists")]
    NoSource {
        /// `<root>/operator.env`.
        root: PathBuf,
        /// `<root>/control/orgs/<slug>.env`.
        org: PathBuf,
    },
    /// An env source fails a check: a link, not a file, another owner, a mode other than 0600 or 0400, a hard link, too
    /// large, or not UTF-8.
    #[error("the env source {path}: {reason}")]
    Source {
        /// The source.
        path: PathBuf,
        /// The check that failed.
        reason: String,
    },
    /// A line of an env source is not `NAME=value`.
    #[error("the env source {path}: line {line} is not NAME=value")]
    Line {
        /// The source.
        path: PathBuf,
        /// The line number, from 1.
        line: usize,
    },
    /// An env source gives the master key (prep R-5).
    #[error("the env source {path} gives {MASTER_KEY}: each org makes its own master key, so remove it")]
    MasterKey {
        /// The source.
        path: PathBuf,
    },
    /// A directory of the org cannot be made, or is a link or not a directory.
    #[error("the directory {path}: {source}")]
    Dir {
        /// The directory.
        path: PathBuf,
        /// The error.
        source: io::Error,
    },
    /// A file of the org cannot be written.
    #[error("the file {path}: {source}")]
    Write {
        /// The file.
        path: PathBuf,
        /// The error.
        source: io::Error,
    },
}

/// The org files of the router.
#[derive(Debug, Clone, Copy)]
pub struct OrgFiles;

impl OrgFiles {
    /// The public URL of the org `row`: `<router.publicScheme>://<host>[:<router.publicPort>]`, where the host is its
    /// verified primary custom host name (plan 9-3, ruling 13), else `<slug>.<base>`.
    #[must_use]
    pub fn public_url(row: &OrgRow, settings: &RouterSettings) -> String {
        let scheme = match settings.public_scheme {
            Scheme::Http => "http",
            Scheme::Https => "https",
        };
        let port = settings.public_port.map_or_default(|port| format!(":{port}"));
        let host = row.primary_host.clone().unwrap_or_else(|| OrgFiles::verify_name(row, settings));
        format!("{scheme}://{host}{port}")
    }

    /// The slug host `<slug>.<base>` of the org `row`: the name that the DNS proof of each custom host name of the org
    /// points to, given to the org as the core key `supervisor.verifyName` (plan 9-3, Q9).
    #[must_use]
    pub fn verify_name(row: &OrgRow, settings: &RouterSettings) -> String {
        format!("{}.{}", row.slug, settings.base_domain)
    }

    /// The `set` of the org `row` of the plan `plan`, with the values `env` of its env sources (by env name).
    #[must_use]
    pub fn set_of(
        row: &OrgRow,
        plan: &PlanSettings,
        settings: &RouterSettings,
        env: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let mut set: BTreeMap<String, String> =
            ceiling_defaults(&settings.shards).into_iter().map(|(key, value)| (key.to_string(), value)).collect();
        set.extend(plan.set.iter().map(|(key, value)| (key.clone(), value.clone())));
        follow_backstops(&mut set, &plan.set);
        // Ruling 7 (prep D5): a plan's prefix is a base only, and each org that can use the operator's S3 keys gets its
        // own prefix, so that those keys never reach the objects of another org. R-11-3: a group that the plan and the
        // env sources do not name gets no prefix, so that the core does not warn that its S3 keys are unused.
        for group in &S3_GROUPS {
            if !group.used(&plan.set, env) {
                continue;
            }
            let base = plan.set.get(group.prefix_key).map_or_default(|base| base.trim_matches('/'));
            let prefix = if base.is_empty() { row.id.clone() } else { format!("{base}/{}", row.id) };
            set.insert(group.prefix_key.to_string(), prefix);
        }
        set.insert("http.publicUrl".to_string(), OrgFiles::public_url(row, settings));
        set.insert(VERIFY_NAME_KEY.to_string(), OrgFiles::verify_name(row, settings));
        set
    }

    /// The content of the org files of `row`: `set` and the text of `operator.env`.
    ///
    /// # Errors
    ///
    /// An [`OrgFilesError`] of the env sources.
    pub fn contents(row: &OrgRow, plan: &PlanSettings, settings: &RouterSettings) -> Result<OrgFilesContents, OrgFilesError> {
        let root_source = settings.root.join(ENV_FILE);
        let org_source = org_env_source(&settings.root, &row.slug);
        let mut values = BTreeMap::new();
        let mut found = false;
        for source in [&root_source, &org_source] {
            if let Some(read) = read_source(source)? {
                found = true;
                values.extend(read);
            }
        }
        if !found {
            return Err(OrgFilesError::NoSource { root: root_source, org: org_source });
        }
        // Ruling R-9-3: the reset link of the app on the origin of the org is the FIRST line. The core's env file takes
        // the last line of a name (`ferrobase_auth::envfile::read_with` inserts each line into a map), so a line of
        // `<root>/operator.env` or `control/orgs/<slug>.env` after it wins, and the plan's `set` (a flag) wins over both.
        let mut env = String::new();
        if let Some(path) = settings.app_reset_paths.get(&row.app) {
            env.push_str(&format!("{RESET_URL_ENV}={}{path}\n", OrgFiles::public_url(row, settings)));
        }
        env.extend(values.iter().map(|(name, value)| format!("{name}={value}\n")));
        Ok(OrgFilesContents { set: OrgFiles::set_of(row, plan, settings, &values), env })
    }

    /// The hash of the org files of `row`, with no write. The open compares the stamp of this hash (with the hash of the
    /// binary) with the stamp of the build of the org (R-11-1).
    ///
    /// # Errors
    ///
    /// As [`OrgFiles::contents`].
    pub fn hash(row: &OrgRow, plan: &PlanSettings, settings: &RouterSettings) -> Result<OrgFilesHash, OrgFilesError> {
        OrgFiles::contents(row, plan, settings).map(|contents| hash_of(&contents))
    }

    /// The hash of the org files with the content `contents`.
    #[must_use]
    pub fn hash_contents(contents: &OrgFilesContents) -> OrgFilesHash {
        hash_of(contents)
    }

    /// Writes the org files of `row` with the content `contents` as [`OrgFiles::write`] does, only when the files on
    /// disk are not those files: each directory is a directory (no link), and each file is a regular file of the
    /// router's uid with mode 0600 and the same bytes. An open of an org that nothing changed writes nothing. True when
    /// it wrote.
    ///
    /// # Errors
    ///
    /// An [`OrgFilesError`] of the write.
    pub fn write_if_changed(row: &OrgRow, settings: &RouterSettings, contents: &OrgFilesContents) -> Result<bool, OrgFilesError> {
        let org = settings.root.join("orgs").join(&row.slug);
        let runtime = runtime_dir(&settings.root, &row.slug);
        let dirs = [org.clone(), runtime.clone(), org.join("tmp"), org.join("data")];
        let set = set_text(&contents.set);
        let same = dirs.iter().all(|dir| std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()))
            && same_file(&runtime.join(SET_FILE), set.as_bytes())
            && same_file(&runtime.join(ENV_FILE), contents.env.as_bytes());
        if same {
            return empty_move_dir(&org);
        }
        for dir in &dirs {
            private_dir(dir)?;
        }
        write_atomic(&runtime.join(SET_FILE), set.as_bytes(), None)?;
        write_atomic(&runtime.join(ENV_FILE), contents.env.as_bytes(), None)?;
        empty_move_dir(&org)?;
        Ok(true)
    }

    /// Writes `orgs/<slug>/runtime/set.json` and `orgs/<slug>/runtime/operator.env` (0600; a temp file in the same
    /// directory, fsync, rename, fsync of the directory), and makes `orgs/<slug>/`, `runtime/`, `tmp/` and `data/` (0700)
    /// when they are absent. Gives the hash of the files.
    ///
    /// # Errors
    ///
    /// An [`OrgFilesError`].
    pub fn write(row: &OrgRow, plan: &PlanSettings, settings: &RouterSettings) -> Result<OrgFilesHash, OrgFilesError> {
        OrgFiles::write_files(row, plan, settings, None).map(|(hash, _)| hash)
    }

    /// [`OrgFiles::write`] that also gives the content that it wrote.
    ///
    /// # Errors
    ///
    /// As [`OrgFiles::write`].
    pub fn write_contents(
        row: &OrgRow,
        plan: &PlanSettings,
        settings: &RouterSettings,
    ) -> Result<(OrgFilesHash, OrgFilesContents), OrgFilesError> {
        OrgFiles::write_files(row, plan, settings, None)
    }

    /// [`OrgFiles::write`] with the fault `fault` (a test seam of O1).
    ///
    /// # Errors
    ///
    /// As [`OrgFiles::write`]; the fault gives [`OrgFilesError::Write`].
    #[cfg(feature = "test-support")]
    pub fn write_with_fault(
        row: &OrgRow,
        plan: &PlanSettings,
        settings: &RouterSettings,
        fault: WriteFault,
    ) -> Result<OrgFilesHash, OrgFilesError> {
        OrgFiles::write_files(row, plan, settings, Some(fault)).map(|(hash, _)| hash)
    }

    /// The write, with a fault or none.
    fn write_files(
        row: &OrgRow,
        plan: &PlanSettings,
        settings: &RouterSettings,
        fault: Option<WriteFault>,
    ) -> Result<(OrgFilesHash, OrgFilesContents), OrgFilesError> {
        let contents = OrgFiles::contents(row, plan, settings)?;
        let org = settings.root.join("orgs").join(&row.slug);
        let runtime = runtime_dir(&settings.root, &row.slug);
        for dir in [&org, &runtime, &org.join("tmp"), &org.join("data")] {
            private_dir(dir)?;
        }
        write_atomic(&runtime.join(SET_FILE), set_text(&contents.set).as_bytes(), fault)?;
        write_atomic(&runtime.join(ENV_FILE), contents.env.as_bytes(), fault)?;
        empty_move_dir(&org)?;
        Ok((hash_of(&contents), contents))
    }
}

/// The name of the directory of the snapshot of a move in `orgs/<slug>/tmp/` (9-3 ruling 24 (b)).
const MOVE_DIR: &str = "move";

/// Makes `<org>/tmp/move/` an empty directory of the router's uid with mode 0700, before the give of an open (9-3
/// ruling 24 (b)): the give takes it to the slot with the tree, and the snapshot of a move into it then passes the check
/// of the shard (`check_snapshot_dir`: an empty 0700 directory of the shard's uid). A `move/` that is not such a
/// directory (one that holds files, a link, a file) is removed first, by descriptor with no follow of a link. True
/// when it wrote.
///
/// # Errors
///
/// [`OrgFilesError::Dir`].
fn empty_move_dir(org: &Path) -> Result<bool, OrgFilesError> {
    let tmp = org.join("tmp");
    let bad = |source: io::Error| OrgFilesError::Dir { path: tmp.join(MOVE_DIR), source };
    let name = std::ffi::OsStr::new(MOVE_DIR);
    let parent = fsat::open_dir_path(&tmp).map_err(bad)?;
    let found = fsat::facts_at(&parent, name).map_err(bad)?;
    let euid = nix::unistd::geteuid().as_raw();
    if let Some(facts) = found
        && facts.kind == fsat::Kind::Dir
        && facts.mode & 0o7777 == 0o700
        && facts.uid == euid
        && fsat::names_first(&fsat::open_dir(&parent, name).map_err(bad)?, 1).map_err(bad)?.is_empty()
    {
        return Ok(false);
    }
    fsat::remove_tree(&parent, name).map_err(bad)?;
    fsat::mkdir_at(&parent, name, 0o700).map_err(bad)?;
    // `mkdir` takes the umask off; the mode is set again on the new directory, by its descriptor.
    fsat::chmod_fd(fsat::open_dir(&parent, name).map_err(bad)?, 0o700).map_err(bad)?;
    std::fs::File::from(parent).sync_all().map_err(bad)?;
    Ok(true)
}

/// The directory `orgs/<slug>/runtime/` of `root`.
#[must_use]
pub fn runtime_dir(root: &Path, slug: &str) -> PathBuf {
    root.join("orgs").join(slug).join("runtime")
}

/// The per-org env source of `slug`: `<root>/control/orgs/<slug>.env` (ruling 53).
#[must_use]
pub fn org_env_source(root: &Path, slug: &str) -> PathBuf {
    root.join("control").join("orgs").join(format!("{slug}.env"))
}

/// The places of a shared thread of `thread` MiB for calls of `call` MiB, by the rule of the core's
/// `ferrobase_js::places_in`: a place holds the call memory and the growth cap (a quarter of it), and a thread that
/// holds the memory of one call has at least 1 place.
pub(crate) fn places_of_a_thread(thread: u64, call: u64) -> u64 {
    if call == 0 || thread < call {
        return 0;
    }
    (thread.saturating_mul(4) / call.saturating_mul(5)).max(1)
}

/// The value of each ceiling for the shard sizes of `shards`, before the plan's values.
#[must_use]
pub fn ceiling_defaults(shards: &ShardsSettings) -> BTreeMap<&'static str, String> {
    let size = |key: &str, default: u64| shards.set.get(key).and_then(|value| value.parse::<u64>().ok()).unwrap_or(default);
    let threads = size("shard.org.sharedThreads", CORE_SHARED_THREADS);
    let call = size("shard.org.sharedCallMemoryMb", CORE_SHARED_CALL_MEMORY_MB).max(1);
    let places = places_of_a_thread(size("shard.org.sharedThreadMemoryMb", CORE_SHARED_THREAD_MEMORY_MB), call);
    let half_of_the_places = threads.saturating_mul(places) / 2;
    let calls = half_of_the_places.clamp(1, MOST_CALLS);
    let after = CORE_AFTER_RUNS_PER_THREAD.saturating_mul(threads).min(half_of_the_places).clamp(1, MOST_CALLS);
    let jobs = threads.saturating_mul(4).clamp(1, MOST_JOBS);
    let mut defaults: BTreeMap<&'static str, String> = CEILINGS
        .iter()
        .filter_map(|(key, ceiling)| {
            let value = match ceiling {
                Ceiling::Fixed(value) => (*value).to_string(),
                Ceiling::RouteCalls => calls.to_string(),
                Ceiling::StreamCalls => CORE_STREAM_CALLS.min(calls).to_string(),
                Ceiling::AfterHookConcurrency => after.to_string(),
                Ceiling::JobConcurrency => jobs.to_string(),
                Ceiling::IdleRuntimes => CORE_IDLE_RUNTIMES.to_string(),
                // A backstop follows the default of its limit, below.
                Ceiling::CallWall | Ceiling::HookWall | Ceiling::TransactionWall => return None,
            };
            Some((*key, value))
        })
        .collect();
    for (key, ceiling) in CEILINGS {
        if let Some((limit, rule)) = ceiling.backstop()
            && let Some(value) = defaults.get(limit).and_then(|limit| backstop_text(rule, limit))
        {
            defaults.insert(key, value);
        }
    }
    defaults
}

/// Sets in `set` each wall backstop that the plan `given` does not give from the effective value of its limit in `set`,
/// with the core's rule of its default: so a plan that raises a limit and not its backstop gets a pair that the core
/// takes, and a file of the org still cannot raise the backstop.
fn follow_backstops(set: &mut BTreeMap<String, String>, given: &BTreeMap<String, String>) {
    for (key, ceiling) in CEILINGS {
        if given.contains_key(*key) {
            continue;
        }
        if let Some((limit, rule)) = ceiling.backstop()
            && let Some(value) = set.get(limit).and_then(|limit| backstop_text(rule, limit))
        {
            set.insert((*key).to_string(), value);
        }
    }
}

/// The text of `set.json`.
#[must_use]
pub fn set_text(set: &BTreeMap<String, String>) -> String {
    serde_json::Value::Object(set.iter().map(|(key, value)| (key.clone(), serde_json::Value::String(value.clone()))).collect()).to_string()
}

/// The hash of `contents`.
fn hash_of(contents: &OrgFilesContents) -> OrgFilesHash {
    let mut hasher = Sha256::new();
    for part in [set_text(&contents.set).into_bytes(), contents.env.clone().into_bytes()] {
        hasher.update(u64::try_from(part.len()).unwrap_or(u64::MAX).to_be_bytes());
        hasher.update(&part);
    }
    OrgFilesHash(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Makes the directory `dir` with mode 0700 when it is absent. A link or a file at `dir` is refused: the router writes
/// only into a tree that it owns (a shard that owned the tree may have left a link in it).
fn private_dir(dir: &Path) -> Result<(), OrgFilesError> {
    let bad = |source: io::Error| OrgFilesError::Dir { path: dir.to_path_buf(), source };
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(bad(io::Error::new(io::ErrorKind::InvalidInput, "not a directory (a link or a file)"))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new().mode(0o700).create(dir).map_err(bad)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(bad)
        }
        Err(error) => Err(bad(error)),
    }
}

/// Writes `bytes` to `path` through a temp file of mode 0600 in the same directory: write, fsync, rename, fsync of the
/// directory. A reader sees the old file or the new one, never a part.
fn write_atomic(path: &Path, bytes: &[u8], fault: Option<WriteFault>) -> Result<(), OrgFilesError> {
    let bad = |source: io::Error| OrgFilesError::Write { path: path.to_path_buf(), source };
    let dir = path.parent().ok_or_else(|| bad(io::Error::new(io::ErrorKind::InvalidInput, "no directory")))?;
    let mut temp =
        tempfile::Builder::new().prefix(".write-").permissions(std::fs::Permissions::from_mode(0o600)).tempfile_in(dir).map_err(bad)?;
    temp.write_all(bytes).map_err(bad)?;
    temp.as_file().sync_all().map_err(bad)?;
    if fault == Some(WriteFault::BeforeRename) {
        return Err(bad(io::Error::other("the test fault before the rename")));
    }
    temp.persist(path).map_err(|error| bad(error.error))?;
    std::fs::File::open(dir).and_then(|handle| handle.sync_all()).map_err(bad)
}

/// True when `path` is a regular file of the router's uid, mode 0600, with the bytes `bytes` (no link is followed; a
/// FIFO does not block the open). Any other case, an error included, is false: the caller writes the file then.
fn same_file(path: &Path, bytes: &[u8]) -> bool {
    let flags = nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK;
    let Ok(file) = std::fs::OpenOptions::new().read(true).custom_flags(flags.bits()).open(path) else { return false };
    let Ok(meta) = file.metadata() else { return false };
    let Ok(length) = u64::try_from(bytes.len()) else { return false };
    if !meta.is_file() || meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o7777 != 0o600 || meta.len() != length {
        return false;
    }
    let mut found = Vec::with_capacity(bytes.len());
    // `take` bounds the read by the length that was checked: a file that grows is not read past it.
    file.take(length.saturating_add(1)).read_to_end(&mut found).is_ok_and(|_| found == bytes)
}

/// The `FERROBASE_*` values of the env source `path` (the rules of the core's env file: not a link, a regular file,
/// mode 0600 or 0400, the user of the process as its owner, one name, at most [`MAX_SOURCE`] bytes, UTF-8), with each
/// value as written. `None` when the file is absent.
fn read_source(path: &Path) -> Result<Option<BTreeMap<String, String>>, OrgFilesError> {
    let bad = |reason: String| OrgFilesError::Source { path: path.to_path_buf(), reason };
    let flags = nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK;
    let file = match std::fs::OpenOptions::new().read(true).custom_flags(flags.bits()).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(bad(format!("it cannot be opened (a link is refused): {error}"))),
    };
    let meta = file.metadata().map_err(|error| bad(error.to_string()))?;
    if !meta.is_file() {
        return Err(bad("it is not a file".into()));
    }
    let mode = meta.mode() & 0o777;
    if mode != 0o600 && mode != 0o400 {
        return Err(bad(format!("it has mode {mode:03o}; set its mode to 0600 or 0400")));
    }
    if meta.uid() != nix::unistd::geteuid().as_raw() {
        return Err(bad(format!("it belongs to the user {}, not to the router", meta.uid())));
    }
    if meta.nlink() != 1 {
        return Err(bad(format!("it has {} names (a hard link)", meta.nlink())));
    }
    let mut bytes = Vec::new();
    file.take(MAX_SOURCE + 1).read_to_end(&mut bytes).map_err(|error| bad(error.to_string()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_SOURCE {
        return Err(bad(format!("it is larger than {MAX_SOURCE} bytes")));
    }
    let text = String::from_utf8(bytes).map_err(|_| bad("it is not UTF-8 text".into()))?;
    let mut values = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            return Err(OrgFilesError::Line { path: path.to_path_buf(), line: index + 1 });
        };
        let name = name.trim();
        if !is_name(name) {
            return Err(OrgFilesError::Line { path: path.to_path_buf(), line: index + 1 });
        }
        if name == MASTER_KEY {
            return Err(OrgFilesError::MasterKey { path: path.to_path_buf() });
        }
        if name.starts_with(ENV_PREFIX) {
            values.insert(name.to_string(), value.trim().to_string());
        }
    }
    Ok(Some(values))
}

/// True for a name of the form `[A-Za-z_][A-Za-z0-9_]*` (the rule of the core's env file).
fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
