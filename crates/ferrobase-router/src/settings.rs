//! The settings of the router: the file `<root>/router.toml` and the flag `--root` (plan 9-2, rulings 7, 17, 26, 49 and
//! 50).
//!
//! The file has the tables `[router]` (with `[router.http]`, and from plan 9-3 `[router.tls]`, `[router.mail]` with
//! `[[router.mail.ports]]`, `[router.hostnames]`, `[router.moves]` and `[router.dns]`), `[apps]`, `[plans.<name>]`,
//! `[shards]` and `[builds]`.
//! A key that the file format does not have is a start error, as is a plan key that the core does not have or that a
//! plan cannot set ([`crate::keys`]). The checks of the uids ([`RouterSettings::check_uids`]) read the system through a
//! [`SystemView`], so that a test can give each answer of the system.
use std::{
    collections::BTreeMap,
    fmt,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use ipnet::IpNet;
use serde::Deserialize;

use crate::{
    build_key::MAX_SEAL_MB,
    keys::{KEYS, refused},
    org_files,
};

/// The name of the settings file in the root directory.
pub const SETTINGS_FILE: &str = "router.toml";

/// The default of `idleMinutes` of a plan: the minutes with no activity before the router closes (parks) an org.
pub const DEFAULT_IDLE_MINUTES: u64 = 30;

/// The largest `shard.maxOrgs` of the core (`ferrobase_shard_protocol::MAX_ORGS`, the one value that the shard reads): a derived
/// `shards.cap` is never above it. With no `shards.cap` in the file, the cap is the largest that fits: the orgs that
/// `shard.memoryMb` holds (`ShardsSettings::most_orgs`; 40 orgs of 200 MiB in the default 8192 MiB, 36 in 90% of an
/// 8 GiB `shards.memoryMb`; the numbers follow the default sizes and idle runtimes), the orgs that `shards.pids` holds,
/// and this bound.
const CORE_MOST_ORGS: u64 = ferrobase_shard_protocol::MAX_ORGS;

/// The default of `shards.max`: the most shard processes at one time.
pub const DEFAULT_MAX_SHARDS: usize = 16;

/// The default of `shards.idleStopMinutes`: the minutes that a shard with no org runs before the router stops it.
pub const DEFAULT_IDLE_STOP_MINUTES: u64 = 10;

/// The default of `shards.maxOpens`: the most opens that run at one time (ruling 11).
pub const DEFAULT_MAX_OPENS: usize = 4;

/// The default of `router.http.maxConnections`: the most open connections of the front in all (checklist 26).
pub const DEFAULT_HTTP_MAX_CONNECTIONS: usize = 10_000;

/// The default of `router.http.maxConnectionsPerAddress`: the most open connections of one client address.
pub const DEFAULT_HTTP_MAX_PER_ADDRESS: usize = 256;

/// The shortest prefix of an IPv4 range of `router.http.trustedProxy` (ruling R-7-2).
pub const MIN_TRUSTED_PREFIX_V4: u8 = 8;

/// The shortest prefix of an IPv6 range of `router.http.trustedProxy` (ruling R-7-2).
pub const MIN_TRUSTED_PREFIX_V6: u8 = 16;

/// The default of `shards.poolPerShard`: the most idle connections to the HTTP socket of one shard (ruling 14).
pub const DEFAULT_POOL_PER_SHARD: usize = 32;

/// The default of `builds.memoryMb`: the soft memory limit of one build, in MiB (a large app needs about 165 MB).
pub const DEFAULT_BUILD_MEMORY_MB: u64 = 1024;

/// The default of `builds.seconds`: the time limit of one build.
pub const DEFAULT_BUILD_SECONDS: u64 = 600;

/// The default of `builds.keepDays`: the days that a build that no org names stays on the disk (ruling 10).
pub const DEFAULT_BUILD_KEEP_DAYS: u64 = 7;

/// The default of `builds.concurrency`: the most builds and package jobs at one time (rulings 10 and 55).
pub const DEFAULT_BUILD_CONCURRENCY: usize = 2;

/// The default of `builds.maxMb`: the largest sum of the file sizes of a build that the seal hashes, in MiB.
pub const DEFAULT_BUILD_MAX_MB: u64 = 2048;

/// The factor of `builds.maxMb` that gives the default of `builds.copyMaxMb` (B5).
pub const COPY_MAX_MB_FACTOR: u64 = 4;

/// The default of `shard.memoryMb` of the core, when `shards.memoryMb` and `shards.set` do not give it.
pub const CORE_SHARD_MEMORY_MB: u64 = 8192;

/// The key of the idle runtimes that an org keeps on each shared thread; a plan can set it.
const IDLE_RUNTIMES_KEY: &str = "serverCode.sharedIdleRuntimes";

/// The default of the core of `shard.org.writeRuntimes`.
const CORE_WRITE_RUNTIMES: u64 = 2;

/// The default of the core of `shard.org.runtimeMemoryMb`.
const CORE_RUNTIME_MEMORY_MB: u64 = 64;

/// The default of the core of `shard.org.loadedMemoryMaxMb`.
const CORE_LOADED_MEMORY_MAX_MB: u64 = 60;

/// The pids of a shard that do not depend on its orgs, and the pids of each org (ruling 17, prep D14).
const BASE_PIDS: u64 = 64;
/// The pids of each org of a shard.
const PIDS_PER_ORG: u64 = 12;

/// The longest value of a key of `set`, in bytes (ruling 38).
const MAX_VALUE_BYTES: usize = 4096;

/// The longest Sentry DSN of the shards, in bytes (ruling 38).
const MAX_DSN_BYTES: usize = 1024;

/// The keys of `shards.set` that are not of a family: the other values of the Sentry of a shard (ruling 16).
const SHARD_SET_KEYS: &[&str] = &["log.sentry.environment", "log.sentry.sampleRate"];

/// The families of `shards.set` (ruling 16).
const SHARD_SET_FAMILIES: &[&str] = &["shard.", "convert."];

/// The default of `router.tls.directory`: the production service of Let's Encrypt (9-3 ruling 3).
pub const LETSENCRYPT_DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";

/// The default of `router.tls.maxNames`: the most names in the TLS service of the router (9-3 ruling 5).
pub const DEFAULT_TLS_MAX_NAMES: usize = 20_000;

/// The default of `router.hostnames.perOrg`: the most custom host names of one org (9-3 ruling 9).
pub const DEFAULT_HOSTNAMES_PER_ORG: usize = 5;

/// The default of `router.mail.maxConnections`: the most open mail connections before an org is known (9-3 ruling
/// 21).
pub const DEFAULT_MAIL_MAX_CONNECTIONS: usize = 10_000;

/// The default of `router.mail.maxPerAddress`: the most open mail connections of one address (an IPv6 address counts
/// for its /64) before an org is known (9-3 ruling 21).
pub const DEFAULT_MAIL_MAX_PER_ADDRESS: usize = 20;

/// The default of `router.mail.maxMessageMb`: the largest message of the MX front, in MiB (9-3 ruling 22).
pub const DEFAULT_MAIL_MAX_MESSAGE_MB: u64 = 25;

/// The default of `router.mail.spoolMaxMb`: the largest sum of the open spool files of the MX front, in MiB (9-3
/// ruling 22).
pub const DEFAULT_MAIL_SPOOL_MAX_MB: u64 = 1024;

/// The default of `router.mail.domainsPerOrg`: the most mail domains of one org (9-3 ruling 16).
pub const DEFAULT_MAIL_DOMAINS_PER_ORG: usize = 50;

/// The default of `router.moves.concurrency`: the most moves at one time (9-3 ruling 27).
pub const DEFAULT_MOVES_CONCURRENCY: usize = 2;

/// The longest ACME account email, in bytes.
const MAX_EMAIL_BYTES: usize = 254;

/// Where the TLS certificates of the router come from (`router.tls.mode`, 9-3 ruling 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsMode {
    /// `none` (the default): no TLS in the router; a proxy in front of it ends the TLS (the 9-2 behaviour).
    None,
    /// `files`: one pair of files that the operator renews (a `*.<base>` wildcard and the apex).
    Files {
        /// `router.tls.certFile`: the absolute path of the certificate chain (PEM).
        cert: PathBuf,
        /// `router.tls.keyFile`: the absolute path of the private key (PEM).
        key: PathBuf,
    },
    /// `acme`: one certificate for each name, from an ACME service (9-3 ruling 4).
    Acme {
        /// `router.tls.directory`: the `https://` URL of the ACME directory.
        directory: String,
        /// `router.tls.email`: the contact of the ACME account.
        email: Option<String>,
        /// `router.tls.challenge`: `tls-alpn-01` (the default) or `http-01`.
        challenge: ferrobase_tls::acme::ChallengeKind,
    },
}

/// The table `[router.tls]` (9-3 rulings 3 and 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsSettings {
    /// `router.tls.mode` with the values of its mode.
    pub mode: TlsMode,
    /// `router.tls.httpBind`: the plain HTTP address that serves only HTTP-01 answers and a redirect to `https`.
    pub http_bind: Option<SocketAddr>,
    /// `router.tls.maxNames`: the most names in the TLS service.
    pub max_names: usize,
}

/// The kind of a mail port (9-3 ruling 17).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortKind {
    /// `implicit`: TLS from the first byte (993, 465).
    Implicit,
    /// `submission`: SMTP up to `STARTTLS` in the router, then TLS (587).
    Submission,
    /// `mx`: inbound SMTP that the router serves itself, store-and-forward (25).
    Mx,
}

/// One entry of `[[router.mail.ports]]` (9-3 ruling 17).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailPort {
    /// `bind`: the address of the port.
    pub bind: SocketAddr,
    /// `kind`.
    pub kind: PortKind,
    /// `listener`: the listener of the shard, `<package>.<listener>` (for example `mail.imaps`).
    pub listener: String,
}

/// The table `[router.mail]` (9-3 rulings 16, 17, 21 and 22).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailSettings {
    /// `router.mail.mxHostname`: the name of the router for mail (the greeting, and the MX of each mail domain).
    pub mx_hostname: Option<String>,
    /// `router.mail.ports`.
    pub ports: Vec<MailPort>,
    /// `router.mail.maxConnections`.
    pub max_connections: usize,
    /// `router.mail.maxPerAddress`.
    pub max_per_address: usize,
    /// `router.mail.maxMessageMb`.
    pub max_message_mb: u64,
    /// `router.mail.spoolMaxMb`.
    pub spool_max_mb: u64,
    /// `router.mail.domainsPerOrg`.
    pub domains_per_org: usize,
}

/// The table `[router.hostnames]` (9-3 ruling 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostnameSettings {
    /// `router.hostnames.perOrg`: the most custom host names of one org.
    pub per_org: usize,
}

/// The table `[router.moves]` (9-3 ruling 27).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovesSettings {
    /// `router.moves.concurrency`: the most moves at one time.
    pub concurrency: usize,
}

/// The table `[router.dns]`: the DNS of the proofs of names (9-3 ruling 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DnsSettings {
    /// `router.dns.resolver`: the `ip:port` of the resolver; `None` uses the resolver of the system.
    pub resolver: Option<SocketAddr>,
}

/// The scheme of the public URL of each org.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    /// `http`.
    Http,
    /// `https` (the default: a TLS proxy is in front of the router).
    Https,
}

/// How the router does the steps that need another uid (ruling 50): the result of the uid checks. Task 3b maps it to a
/// value of `Privileged`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivMode {
    /// No `shards.uidBase`: each child runs with the router's uid, and the router does each step itself.
    Direct,
    /// `shards.uidBase` is set and its checks pass: the root helper does each step that needs root.
    Helper,
}

/// The Sentry DSN of the shards. It is a secret, so `Debug` does not show it.
#[derive(Clone, PartialEq, Eq)]
pub struct SentryDsn(String);

impl SentryDsn {
    /// The DSN.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SentryDsn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SentryDsn(<hidden>)")
    }
}

/// A plan: the settings of each org that has it (ruling 7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSettings {
    /// True: the orgs of the plan share shards (up to `shards.cap`). False: each org has a shard of its own.
    pub shared: bool,
    /// The minutes with no activity before the router parks an org; 0 means "never park".
    pub idle_minutes: u64,
    /// The keys of the core that the router gives to each org of the plan, as text.
    pub set: BTreeMap<String, String>,
}

/// The settings of the shard processes (rulings 16, 17 and 26).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardsSettings {
    /// `shards.cap`: the most orgs of one shared shard; also `shard.maxOrgs` of each shard. With no value in the file,
    /// the largest cap that fits (`cap_derived`).
    pub cap: usize,
    /// True when the file gives no `shards.cap`, so `cap` is the largest that fits the memory and the pids of a shard.
    pub cap_derived: bool,
    /// `shards.max`: the most shard processes at one time.
    pub max: usize,
    /// `shards.memoryMb`: `memory.max` of the cgroup of a shard, in MiB.
    pub memory_mb: Option<u64>,
    /// `shards.pids`: `pids.max` of the cgroup of a shard.
    pub pids: Option<u64>,
    /// `shards.cpu`: `cpu.max` of the cgroup of a shard, in percent of one CPU (200 is two CPUs).
    pub cpu: Option<u32>,
    /// `shards.cgroupRoot`: the delegated cgroup v2 directory of the shards, builds and package jobs.
    pub cgroup_root: Option<PathBuf>,
    /// `shards.idleStopMinutes`: the minutes that a shard with no org runs before the router stops it; 0 means never.
    pub idle_stop_minutes: u64,
    /// `shards.maxOpens`: the most opens at one time.
    pub max_opens: usize,
    /// `shards.poolPerShard`: the most idle connections to one shard.
    pub pool_per_shard: usize,
    /// `shards.uidBase`: the first uid of the range of the shards and the jobs (Linux only).
    pub uid_base: Option<u32>,
    /// `shards.uidRange`: the count of uids of the range.
    pub uid_range: Option<u32>,
    /// `shards.set`: the keys `shard.*`, `convert.*`, `log.sentry.environment` and `log.sentry.sampleRate` that the
    /// router gives on the command line of each shard.
    pub set: BTreeMap<String, String>,
}

impl ShardsSettings {
    /// The `shard.memoryMb` in force: 90% of `shards.memoryMb` when it is set (ruling 17), else the value of
    /// `shards.set`, else the default of the core.
    #[must_use]
    pub fn shard_memory_mb(&self) -> u64 {
        match self.memory_mb {
            Some(limit) => limit.saturating_mul(9) / 10,
            None => self.set_number("shard.memoryMb").unwrap_or(CORE_SHARD_MEMORY_MB),
        }
    }

    /// The memory that one org counts in a shard, in MiB, with the `shard.org.*` sizes in force, by the rule of the
    /// core's `need_mb` (`crates/ferrobase/src/shard/mod.rs`): `writeRuntimes × writePlace + sharedThreads × ofAThread`.
    /// A place is `shard.org.loadedMemoryMaxMb`, the call memory and the growth cap, a quarter of the call memory.
    /// `ofAThread` is `kept × place`, at most `sharedThreadMemoryMb + loadedMemoryMaxMb` (one load in progress). `kept`
    /// is the idle runtimes of the router's pin (`CORE_IDLE_RUNTIMES`, the core's default), at least 1 and at most
    /// `floor(sharedThreadMemoryMb / place)`. The sum is rounded up to a whole MiB. With the defaults:
    /// 2 × (60 + 80) + 1 × 1 × (60 + 20) = 360 MiB. The count follows the idle default through `CORE_IDLE_RUNTIMES`.
    #[must_use]
    pub fn org_memory_mb(&self) -> u64 {
        self.org_memory_mb_with(org_files::CORE_IDLE_RUNTIMES)
    }

    /// The memory that an org of `plan` counts in a shard, in MiB: as [`ShardsSettings::org_memory_mb`], with the
    /// `serverCode.sharedIdleRuntimes` of the plan when it gives one. The plan's value is the one in the org's `set`
    /// (`OrgFiles::set_of` puts it over the pin), so the router counts what the shard counts at the open. A value that
    /// is not a number counts as the pin, as the shard reads it. The value parses as the core parses it (`core_number`).
    #[must_use]
    pub fn plan_org_memory_mb(&self, plan: &PlanSettings) -> u64 {
        let idle = plan.set.get(IDLE_RUNTIMES_KEY).and_then(|value| core_number(value)).unwrap_or(org_files::CORE_IDLE_RUNTIMES);
        self.org_memory_mb_with(idle)
    }

    /// The memory of one org with `idle` idle runtimes on each shared thread.
    fn org_memory_mb_with(&self, idle: u64) -> u64 {
        let size = |key: &str, default: u64| self.set_number(key).unwrap_or(default);
        let write = size("shard.org.writeRuntimes", CORE_WRITE_RUNTIMES);
        let runtime = size("shard.org.runtimeMemoryMb", CORE_RUNTIME_MEMORY_MB);
        let threads = size("shard.org.sharedThreads", org_files::CORE_SHARED_THREADS);
        let call = size("shard.org.sharedCallMemoryMb", org_files::CORE_SHARED_CALL_MEMORY_MB);
        let thread = size("shard.org.sharedThreadMemoryMb", org_files::CORE_SHARED_THREAD_MEMORY_MB);
        let loaded = size("shard.org.loadedMemoryMaxMb", CORE_LOADED_MEMORY_MAX_MB);
        // In quarters of a MiB, as the core counts in bytes.
        let place = |call_memory: u64| loaded.saturating_mul(4).saturating_add(call_memory.saturating_mul(5));
        let call_place = place(call);
        let places = thread.saturating_mul(4).checked_div(call_place).unwrap_or(0).max(1);
        let kept = idle.min(places).max(1);
        let of_a_thread = kept.saturating_mul(call_place).min(thread.saturating_add(loaded).saturating_mul(4));
        let quarters = write.saturating_mul(place(runtime)).saturating_add(threads.saturating_mul(of_a_thread));
        quarters.div_ceil(4)
    }

    /// The most orgs that `shard.memoryMb` holds: `floor(shard.memoryMb / org memory)`.
    #[must_use]
    pub fn most_orgs(&self) -> u64 {
        self.shard_memory_mb().checked_div(self.org_memory_mb()).unwrap_or(0)
    }

    /// The value of `key` of `set` as a number, when it is there and is one (`core_number`).
    fn set_number(&self, key: &str) -> Option<u64> {
        self.set.get(key).and_then(|value| core_number(value))
    }
}

/// A whole number as the core parses a setting (`whole` of `crates/ferrobase/src/serve_settings.rs`, and the idle
/// runtimes of the shard's memory check): the text with no space at its ends.
fn core_number(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

/// The settings of the builds and the package jobs (rulings 10, 49 and 55).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildsSettings {
    /// `builds.memoryMb`: the memory limit of one job, in MiB.
    pub memory_mb: u64,
    /// `builds.seconds`: the time limit of one build.
    pub seconds: u64,
    /// `builds.keepDays`: the days that a build that no org names stays.
    pub keep_days: u64,
    /// `builds.concurrency`: the most builds and package jobs at one time.
    pub concurrency: usize,
    /// `builds.maxMb`: the largest sum of the file sizes of a build, in MiB, at most `MAX_SEAL_MB`; the seal refuses a
    /// larger tree.
    pub max_mb: u64,
    /// `builds.copyMaxMb`: the largest sum of the file sizes of the copy of a data directory before a package
    /// operation, in MiB (B5); `builds.maxMb` × [`COPY_MAX_MB_FACTOR`] when absent. A larger directory refuses the
    /// operation.
    pub copy_max_mb: u64,
    /// `builds.pids`: `pids.max` of the cgroup of a job; `shards.pids` when absent.
    pub pids: Option<u64>,
    /// `builds.cpu`: `cpu.max` of the cgroup of a job, in percent of one CPU; `shards.cpu` when absent.
    pub cpu: Option<u32>,
}

/// The settings of the router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterSettings {
    /// The root directory (`--root`).
    pub root: PathBuf,
    /// `router.baseDomain`: each org is `<slug>.<base>`.
    pub base_domain: String,
    /// `router.publicScheme`: the scheme of the public URL of each org.
    pub public_scheme: Scheme,
    /// `router.publicPort`: the port of the public URL of each org, when it is not the default of the scheme.
    pub public_port: Option<u16>,
    /// `router.http.bind`: the address of the plain HTTP front.
    pub http_bind: SocketAddr,
    /// `router.http.trustedProxy`: the ranges of the TLS proxies in front of the router. Empty: only loopback.
    pub trusted_proxy: Vec<IpNet>,
    /// `router.http.maxConnections`: the most open connections of the front in all (checklist 26).
    pub http_max_connections: usize,
    /// `router.http.maxConnectionsPerAddress`: the most open connections of one client address (checklist 26). For a
    /// trusted proxy, the requests and sockets of each client address that it gives count, not its connections.
    pub http_max_per_address: usize,
    /// `router.apexRedirect`: the URL that the base domain itself redirects to.
    pub apex_redirect: Option<String>,
    /// `plans.<name>`: the plans.
    pub plans: BTreeMap<String, PlanSettings>,
    /// `shards`: the shard processes.
    pub shards: ShardsSettings,
    /// `builds`: the builds and package jobs.
    pub builds: BuildsSettings,
    /// `router.ferrobaseBin`: the absolute path of the `ferrobase` binary of the shards and the jobs.
    pub ferrobase_bin: PathBuf,
    /// `apps.<name>`: the absolute path of each app directory, by its name.
    pub app_dirs: BTreeMap<String, PathBuf>,
    /// `apps.<name>.resetPath`: the path template of the password reset link of each app that has one (ruling
    /// R-9-3). It holds `{token}` once; the router joins it with the public origin of each org as `auth.urls.reset`.
    pub app_reset_paths: BTreeMap<String, String>,
    /// `router.shardSentryDsn`: the Sentry DSN that each shard gets in its environment.
    pub shard_sentry_dsn: Option<SentryDsn>,
    /// `router.tls`: the TLS of the router (9-3 ruling 3).
    pub tls: TlsSettings,
    /// `router.http.tls`: true when `router.http.bind` serves TLS; by default true when `router.tls.mode` is not `none`.
    pub http_tls: bool,
    /// `router.mail`: the mail front (9-3 rulings 16-22).
    pub mail: MailSettings,
    /// `router.hostnames`: the custom host names (9-3 ruling 9).
    pub hostnames: HostnameSettings,
    /// `router.moves`: the moves of orgs between shards (9-3 ruling 27).
    pub moves: MovesSettings,
    /// `router.dns`: the DNS of the proofs of names (9-3 ruling 10).
    pub dns: DnsSettings,
}

/// A start error of the settings.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    /// The settings file could not be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// The path of the file.
        path: PathBuf,
        /// The error of the system.
        source: std::io::Error,
    },
    /// The file is not TOML, has a key that the format does not have, or a value of the wrong type.
    #[error("{SETTINGS_FILE}: {0}")]
    Parse(String),
    /// A key of a plan that the core does not have.
    #[error("plans.{plan}.set: the key {key} is not a key of the core")]
    UnknownKey {
        /// The plan.
        plan: String,
        /// The key.
        key: String,
    },
    /// A key of a plan that a plan cannot set (ruling 7).
    #[error("plans.{plan}.set: a plan cannot set the key {key} (a key of the shard or a secret)")]
    RefusedKey {
        /// The plan.
        plan: String,
        /// The key.
        key: String,
    },
    /// A key of `shards.set` that the shard command does not take, or that the router sets itself.
    #[error("shards.set: the key {key} is not permitted: {reason}")]
    ShardKey {
        /// The key.
        key: String,
        /// Why.
        reason: &'static str,
    },
    /// A value that is not valid.
    #[error("{key}: {reason}")]
    BadValue {
        /// The key.
        key: String,
        /// Why.
        reason: String,
    },
    /// `shards.cap` is above the orgs that `shard.memoryMb` holds (ruling 17).
    #[error(
        "shards.cap {cap} does not fit: shard.memoryMb {shard_memory_mb} MiB at {org_memory_mb} MiB for each org holds at most {most} orgs, so the largest cap that fits is {most}"
    )]
    CapAboveMemory {
        /// `shards.cap`.
        cap: usize,
        /// The most orgs.
        most: u64,
        /// The `shard.memoryMb` in force.
        shard_memory_mb: u64,
        /// The memory of one org.
        org_memory_mb: u64,
    },
    /// An org of a plan needs more memory than `shard.memoryMb`: no shard could ever open it.
    #[error(
        "plans.{plan}: an org of the plan counts {org_memory_mb} MiB, above shard.memoryMb {shard_memory_mb} MiB, so no shard can open it"
    )]
    PlanAboveShardMemory {
        /// The plan.
        plan: String,
        /// The memory of one org of the plan.
        org_memory_mb: u64,
        /// The `shard.memoryMb` in force.
        shard_memory_mb: u64,
    },
    /// No `shards.cap` is given, and not one org fits a shard: its memory or its pids are too small.
    #[error(
        "shards.cap is not set, and no org fits a shard: shard.memoryMb {shard_memory_mb} MiB at {org_memory_mb} MiB for each org, or shards.pids below 64 + 12 for one org"
    )]
    NoOrgFits {
        /// The `shard.memoryMb` in force.
        shard_memory_mb: u64,
        /// The memory of one org.
        org_memory_mb: u64,
    },
    /// `shards.pids` is below `64 + 12 × cap` (ruling 17).
    #[error("shards.pids {pids} is below {least} (64 + 12 for each org of shards.cap)")]
    PidsTooLow {
        /// `shards.pids`.
        pids: u64,
        /// The least value.
        least: u64,
    },
    /// The router runs as root (ruling 26).
    #[error("the router does not run as root: start it as its own user (only `ferrobase-router helper` runs as root)")]
    RunsAsRoot,
    /// A start error of the uid range (ruling 26).
    #[error("shards.uidBase: {0}")]
    Uids(String),
}

/// The answers of the system that the uid checks read (ruling 26). [`HostSystem`] asks the real system; a test gives
/// its own answers.
pub trait SystemView {
    /// The effective uid of the process.
    fn euid(&self) -> u32;
    /// True on Linux.
    fn is_linux(&self) -> bool;
    /// True when `uid` has a passwd entry.
    ///
    /// # Errors
    ///
    /// The error of the lookup.
    fn has_passwd_entry(&self, uid: u32) -> std::io::Result<bool>;
    /// The text of `/proc/sys/fs/protected_hardlinks`.
    ///
    /// # Errors
    ///
    /// The error of the read.
    fn protected_hardlinks(&self) -> std::io::Result<String>;
}

/// The real system.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostSystem;

impl SystemView for HostSystem {
    fn euid(&self) -> u32 {
        nix::unistd::geteuid().as_raw()
    }

    fn is_linux(&self) -> bool {
        cfg!(target_os = "linux")
    }

    fn has_passwd_entry(&self, uid: u32) -> std::io::Result<bool> {
        nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid)).map(|user| user.is_some()).map_err(std::io::Error::from)
    }

    fn protected_hardlinks(&self) -> std::io::Result<String> {
        std::fs::read_to_string("/proc/sys/fs/protected_hardlinks")
    }
}

impl RouterSettings {
    /// Reads and checks `<root>/router.toml`.
    ///
    /// # Errors
    ///
    /// [`SettingsError::Read`] when the file cannot be read, else each error of [`RouterSettings::parse`].
    pub fn load(root: &Path) -> Result<RouterSettings, SettingsError> {
        let path = root.join(SETTINGS_FILE);
        let text = std::fs::read_to_string(&path).map_err(|source| SettingsError::Read { path, source })?;
        RouterSettings::parse(root.to_path_buf(), &text)
    }

    /// Parses and checks the text of `router.toml` for the root `root`.
    ///
    /// # Errors
    ///
    /// A [`SettingsError`] for a text that is not TOML, an unknown key, a plan key that the core does not have or that
    /// a plan cannot set, a value that is not valid, or limits that do not fit (ruling 17).
    pub fn parse(root: PathBuf, text: &str) -> Result<RouterSettings, SettingsError> {
        let file: File = toml::from_str(text).map_err(|error| parse_error(text, &error))?;
        let router = file.router;
        check_domain("router.baseDomain", &router.base_domain)?;
        let trusted_proxy = router.http.trusted_proxy.iter().map(|text| parse_range(text)).collect::<Result<Vec<_>, _>>()?;
        if let Some(url) = &router.apex_redirect {
            check_url("router.apexRedirect", url)?;
        }
        check_absolute("router.ferrobaseBin", &router.ferrobase_bin)?;
        let mut app_dirs = BTreeMap::new();
        let mut app_reset_paths = BTreeMap::new();
        for (name, app) in file.apps {
            check_name("apps", &name)?;
            let (dir, reset_path) = match app {
                FileApp::Dir(dir) => (dir, None),
                FileApp::Table(table) => (table.dir, table.reset_path),
            };
            check_absolute(&format!("apps.{name}"), &dir)?;
            if let Some(path) = reset_path {
                check_reset_path(&format!("apps.{name}.resetPath"), &path)?;
                app_reset_paths.insert(name.clone(), path);
            }
            app_dirs.insert(name, dir);
        }
        let shard_sentry_dsn = router.shard_sentry_dsn.map(check_dsn).transpose()?;
        let plans = file
            .plans
            .into_iter()
            .map(|(name, plan)| {
                check_name("plans", &name)?;
                let set = plan_set(&name, plan.set)?;
                Ok((name, PlanSettings { shared: plan.shared, idle_minutes: plan.idle_minutes.unwrap_or(DEFAULT_IDLE_MINUTES), set }))
            })
            .collect::<Result<BTreeMap<_, _>, SettingsError>>()?;
        let shards = shards_settings(file.shards)?;
        // An org of a plan that needs more than `shard.memoryMb` could never open: a start error, not a refusal at each
        // open.
        let shard_memory_mb = shards.shard_memory_mb();
        for (name, plan) in &plans {
            let org_memory_mb = shards.plan_org_memory_mb(plan);
            if org_memory_mb > shard_memory_mb {
                return Err(SettingsError::PlanAboveShardMemory { plan: name.clone(), org_memory_mb, shard_memory_mb });
            }
        }
        let builds = builds_settings(file.builds, &shards)?;
        let http_max_connections =
            positive("router.http.maxConnections", router.http.max_connections.unwrap_or(DEFAULT_HTTP_MAX_CONNECTIONS))?;
        let http_max_per_address = positive(
            "router.http.maxConnectionsPerAddress",
            router.http.max_connections_per_address.unwrap_or(DEFAULT_HTTP_MAX_PER_ADDRESS),
        )?;
        if http_max_per_address > http_max_connections {
            return Err(SettingsError::BadValue {
                key: "router.http.maxConnectionsPerAddress".to_string(),
                reason: format!("it must be at most router.http.maxConnections ({http_max_connections})"),
            });
        }
        let tls = tls_settings(router.tls)?;
        let http_tls = router.http.tls.unwrap_or(tls.mode != TlsMode::None);
        if http_tls && tls.mode == TlsMode::None {
            return Err(SettingsError::BadValue {
                key: "router.http.tls".to_string(),
                reason: "it needs router.tls.mode \"files\" or \"acme\"".to_string(),
            });
        }
        // A TLS-ALPN-01 validation connects to the TLS port of `router.http.bind`: with no TLS there, no order passes.
        if !http_tls && matches!(tls.mode, TlsMode::Acme { challenge: ferrobase_tls::acme::ChallengeKind::TlsAlpn01, .. }) {
            return Err(SettingsError::BadValue {
                key: "router.http.tls".to_string(),
                reason: "false with router.tls.challenge \"tls-alpn-01\" lets no ACME order pass: set router.http.tls = true, \
                         or router.tls.challenge = \"http-01\" with router.tls.httpBind"
                    .to_string(),
            });
        }
        let mail = mail_settings(router.mail, &tls)?;
        check_binds(router.http.bind, &tls, &mail)?;
        Ok(RouterSettings {
            root,
            base_domain: router.base_domain,
            public_scheme: router.public_scheme.unwrap_or(Scheme::Https),
            public_port: router.public_port,
            http_bind: router.http.bind,
            trusted_proxy,
            http_max_connections,
            http_max_per_address,
            apex_redirect: router.apex_redirect,
            plans,
            shards,
            builds,
            ferrobase_bin: router.ferrobase_bin,
            app_dirs,
            app_reset_paths,
            shard_sentry_dsn,
            tls,
            http_tls,
            mail,
            hostnames: HostnameSettings {
                per_org: positive("router.hostnames.perOrg", router.hostnames.per_org.unwrap_or(DEFAULT_HOSTNAMES_PER_ORG))?,
            },
            moves: MovesSettings {
                concurrency: positive("router.moves.concurrency", router.moves.concurrency.unwrap_or(DEFAULT_MOVES_CONCURRENCY))?,
            },
            dns: DnsSettings { resolver: router.dns.resolver.as_deref().map(parse_resolver).transpose()? },
        })
    }

    /// The uid checks of the start (ruling 26), with the answers of `system`. The router never runs as root. With no
    /// `shards.uidBase`, each child runs with the router's uid: one `warn`, and [`PrivMode::Direct`]. With
    /// `shards.uidBase`: Linux only; `uidBase > 0`; `uidRange` is set and at least `shards.max + builds.concurrency`;
    /// the range does not hold the router's uid and does not pass the largest uid; no uid of the range has a passwd
    /// entry; `fs.protected_hardlinks` is 1; then [`PrivMode::Helper`]. A lookup that fails is a start error. The
    /// checks of the helper's `Hello` are done when the router connects to it (Task 3b).
    ///
    /// # Errors
    ///
    /// [`SettingsError::RunsAsRoot`], or [`SettingsError::Uids`] with the check that failed.
    pub fn check_uids(&self, system: &dyn SystemView) -> Result<PrivMode, SettingsError> {
        let router_uid = system.euid();
        if router_uid == 0 {
            return Err(SettingsError::RunsAsRoot);
        }
        let Some(base) = self.shards.uid_base else {
            if self.shards.uid_range.is_some() {
                return Err(SettingsError::Uids("shards.uidRange is set with no shards.uidBase".to_string()));
            }
            tracing::warn!(
                "per_shard_uids_off: shards.uidBase is not set, so each shard, build and package job runs with the uid of the router"
            );
            return Ok(PrivMode::Direct);
        };
        let fail = |text: String| Err(SettingsError::Uids(text));
        if !system.is_linux() {
            return fail("per-shard uids work on Linux only".to_string());
        }
        if base == 0 {
            return fail("the range must not hold uid 0".to_string());
        }
        let Some(range) = self.shards.uid_range else {
            return fail("shards.uidRange is not set".to_string());
        };
        if range > crate::uids::MAX_UID_RANGE {
            return fail(format!("shards.uidRange {range} is more than {} uids", crate::uids::MAX_UID_RANGE));
        }
        let least = self.shards.max.saturating_add(self.builds.concurrency);
        if usize::try_from(range).unwrap_or(usize::MAX) < least {
            return fail(format!(
                "shards.uidRange {range} is below {least} (shards.max {} + builds.concurrency {})",
                self.shards.max, self.builds.concurrency
            ));
        }
        // The uid 4294967295 is -1 for `chown`: "do not change the owner". The range must stop below it.
        let Some(last) = range.checked_sub(1).and_then(|span| base.checked_add(span)).filter(|last| *last < u32::MAX) else {
            return fail(format!("the range of {range} uids from {base} reaches the largest uid ({})", u32::MAX));
        };
        if (base..=last).contains(&router_uid) {
            return fail(format!("the range {base}..={last} holds the uid {router_uid} of the router"));
        }
        for uid in base..=last {
            match system.has_passwd_entry(uid) {
                Ok(false) => {}
                Ok(true) => return fail(format!("the uid {uid} of the range has a passwd entry")),
                Err(error) => return fail(format!("the passwd lookup of the uid {uid} failed: {error}")),
            }
        }
        match system.protected_hardlinks() {
            Ok(text) if text.trim() == "1" => Ok(PrivMode::Helper),
            Ok(text) => fail(format!("fs.protected_hardlinks is {}, not 1", text.trim())),
            Err(error) => fail(format!("cannot read fs.protected_hardlinks: {error}")),
        }
    }
}

/// The form of `router.toml`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    router: FileRouter,
    #[serde(default)]
    apps: BTreeMap<String, FileApp>,
    #[serde(default)]
    plans: BTreeMap<String, FilePlan>,
    #[serde(default)]
    shards: FileShards,
    #[serde(default)]
    builds: FileBuilds,
}

/// One entry of `[apps]`: the path of the app directory, or a table with that path (`dir`) and the other values of the
/// app.
#[derive(Deserialize)]
#[serde(untagged)]
enum FileApp {
    Dir(PathBuf),
    Table(FileAppTable),
}

/// The table form of an entry of `[apps]`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FileAppTable {
    dir: PathBuf,
    reset_path: Option<String>,
}

/// The table `[router]`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FileRouter {
    base_domain: String,
    public_scheme: Option<Scheme>,
    public_port: Option<u16>,
    apex_redirect: Option<String>,
    ferrobase_bin: PathBuf,
    shard_sentry_dsn: Option<String>,
    http: FileHttp,
    #[serde(default)]
    tls: FileTls,
    #[serde(default)]
    mail: FileMail,
    #[serde(default)]
    hostnames: FileHostnames,
    #[serde(default)]
    moves: FileMoves,
    #[serde(default)]
    dns: FileDns,
}

/// The table `[router.http]`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FileHttp {
    bind: SocketAddr,
    #[serde(default)]
    trusted_proxy: Vec<String>,
    max_connections: Option<usize>,
    max_connections_per_address: Option<usize>,
    tls: Option<bool>,
}

/// The values of `router.tls.mode`.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum FileTlsMode {
    #[serde(rename = "none")]
    Off,
    Files,
    Acme,
}

/// The values of `router.tls.challenge`.
#[derive(Deserialize, Clone, Copy)]
enum FileChallenge {
    #[serde(rename = "tls-alpn-01")]
    TlsAlpn01,
    #[serde(rename = "http-01")]
    Http01,
}

/// The table `[router.tls]`.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FileTls {
    mode: Option<FileTlsMode>,
    cert_file: Option<PathBuf>,
    key_file: Option<PathBuf>,
    directory: Option<String>,
    email: Option<String>,
    challenge: Option<FileChallenge>,
    http_bind: Option<SocketAddr>,
    max_names: Option<usize>,
}

/// The values of `kind` of a mail port.
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum FilePortKind {
    Implicit,
    Submission,
    Mx,
}

/// One entry of `[[router.mail.ports]]`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FilePort {
    bind: SocketAddr,
    kind: FilePortKind,
    listener: String,
}

/// The table `[router.mail]`.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FileMail {
    mx_hostname: Option<String>,
    #[serde(default)]
    ports: Vec<FilePort>,
    max_connections: Option<usize>,
    max_per_address: Option<usize>,
    max_message_mb: Option<u64>,
    spool_max_mb: Option<u64>,
    domains_per_org: Option<usize>,
}

/// The table `[router.hostnames]`.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FileHostnames {
    per_org: Option<usize>,
}

/// The table `[router.moves]`.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FileMoves {
    concurrency: Option<usize>,
}

/// The table `[router.dns]`. The resolver is text, so that its error names the key.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FileDns {
    resolver: Option<String>,
}

/// A table `[plans.<name>]`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FilePlan {
    #[serde(default)]
    shared: bool,
    idle_minutes: Option<u64>,
    #[serde(default)]
    set: BTreeMap<String, SetValue>,
}

/// The table `[shards]`.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FileShards {
    cap: Option<usize>,
    max: Option<usize>,
    memory_mb: Option<u64>,
    pids: Option<u64>,
    cpu: Option<u32>,
    cgroup_root: Option<PathBuf>,
    idle_stop_minutes: Option<u64>,
    max_opens: Option<usize>,
    pool_per_shard: Option<usize>,
    uid_base: Option<u32>,
    uid_range: Option<u32>,
    #[serde(default)]
    set: BTreeMap<String, SetValue>,
}

/// The table `[builds]`.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FileBuilds {
    memory_mb: Option<u64>,
    seconds: Option<u64>,
    keep_days: Option<u64>,
    concurrency: Option<usize>,
    max_mb: Option<u64>,
    copy_max_mb: Option<u64>,
    pids: Option<u64>,
    cpu: Option<u32>,
}

/// A value of a `set` table: the core takes each value as text, so a number or a bool is its text.
#[derive(Deserialize)]
#[serde(untagged)]
enum SetValue {
    Text(String),
    Integer(i64),
    Float(f64),
    Bool(bool),
}

impl SetValue {
    fn into_text(self) -> String {
        match self {
            SetValue::Text(text) => text,
            SetValue::Integer(number) => number.to_string(),
            SetValue::Float(number) => number.to_string(),
            SetValue::Bool(flag) => flag.to_string(),
        }
    }
}

/// A parse error as its line and message, with no text of the file: a line of the file can hold a secret.
fn parse_error(text: &str, error: &toml::de::Error) -> SettingsError {
    let line = error.span().map(|span| text.get(..span.start).map_or(0, |before| before.matches('\n').count()) + 1);
    match line {
        Some(line) => SettingsError::Parse(format!("line {line}: {}", error.message())),
        None => SettingsError::Parse(error.message().to_string()),
    }
}

/// The `set` of the plan `plan`: each key is a key of the core that a plan can set, and each value is valid.
fn plan_set(plan: &str, set: BTreeMap<String, SetValue>) -> Result<BTreeMap<String, String>, SettingsError> {
    set.into_iter()
        .map(|(key, value)| {
            if KEYS.get(&key).is_none() {
                return Err(SettingsError::UnknownKey { plan: plan.to_string(), key });
            }
            if refused(&key) {
                return Err(SettingsError::RefusedKey { plan: plan.to_string(), key });
            }
            let value = check_value(&format!("plans.{plan}.set.{key}"), value.into_text())?;
            Ok((key, value))
        })
        .collect()
}

/// The table `[shards]` with its defaults and its checks.
fn shards_settings(file: FileShards) -> Result<ShardsSettings, SettingsError> {
    let set = file
        .set
        .into_iter()
        .map(|(key, value)| {
            if KEYS.get(&key).is_none() {
                return Err(SettingsError::ShardKey { key, reason: "it is not a key of the core" });
            }
            let of_shard = SHARD_SET_KEYS.contains(&key.as_str()) || SHARD_SET_FAMILIES.iter().any(|family| key.starts_with(family));
            if !of_shard {
                return Err(SettingsError::ShardKey {
                    key,
                    reason: "the shard command takes only shard.*, convert.* and two log.sentry keys",
                });
            }
            if key == "shard.maxOrgs" {
                return Err(SettingsError::ShardKey { key, reason: "the router sets it from shards.cap" });
            }
            if key == "shard.memoryMb" && file.memory_mb.is_some() {
                return Err(SettingsError::ShardKey { key, reason: "the router sets it to 90% of shards.memoryMb" });
            }
            let value = check_value(&format!("shards.set.{key}"), value.into_text())?;
            if key.starts_with("shard.") && core_number(&value).is_none() {
                return Err(SettingsError::BadValue { key: format!("shards.set.{key}"), reason: "it is not a whole number".to_string() });
            }
            Ok((key, value))
        })
        .collect::<Result<BTreeMap<_, _>, SettingsError>>()?;
    let mut shards = ShardsSettings {
        // Set below when the file gives no value: the largest cap that fits.
        cap: file.cap.map(|cap| positive("shards.cap", cap)).transpose()?.unwrap_or(1),
        cap_derived: file.cap.is_none(),
        max: positive("shards.max", file.max.unwrap_or(DEFAULT_MAX_SHARDS))?,
        memory_mb: file.memory_mb.map(|value| positive("shards.memoryMb", value)).transpose()?,
        pids: file.pids.map(|value| positive("shards.pids", value)).transpose()?,
        cpu: file.cpu.map(|value| positive("shards.cpu", value)).transpose()?,
        cgroup_root: file.cgroup_root,
        idle_stop_minutes: file.idle_stop_minutes.unwrap_or(DEFAULT_IDLE_STOP_MINUTES),
        max_opens: positive("shards.maxOpens", file.max_opens.unwrap_or(DEFAULT_MAX_OPENS))?,
        pool_per_shard: positive("shards.poolPerShard", file.pool_per_shard.unwrap_or(DEFAULT_POOL_PER_SHARD))?,
        uid_base: file.uid_base,
        uid_range: file.uid_range,
        set,
    };
    if let Some(dir) = &shards.cgroup_root {
        check_absolute("shards.cgroupRoot", dir)?;
        // Each shard gets a cgroup with these limits (ruling 17): a cgroup root with no limit is a start error.
        let missing =
            [("shards.memoryMb", shards.memory_mb.is_none()), ("shards.pids", shards.pids.is_none()), ("shards.cpu", shards.cpu.is_none())];
        if let Some((key, _)) = missing.into_iter().find(|(_, absent)| *absent) {
            return Err(SettingsError::BadValue {
                key: key.to_string(),
                reason: "it is required when shards.cgroupRoot is set".to_string(),
            });
        }
    }
    let most = shards.most_orgs();
    if shards.cap_derived {
        let by_pids = shards.pids.map_or(u64::MAX, |pids| pids.saturating_sub(BASE_PIDS) / PIDS_PER_ORG);
        let fits = most.min(by_pids).min(CORE_MOST_ORGS);
        if fits == 0 {
            return Err(SettingsError::NoOrgFits { shard_memory_mb: shards.shard_memory_mb(), org_memory_mb: shards.org_memory_mb() });
        }
        shards.cap = usize::try_from(fits).unwrap_or(usize::MAX);
    }
    if u64::try_from(shards.cap).unwrap_or(u64::MAX) > most {
        return Err(SettingsError::CapAboveMemory {
            cap: shards.cap,
            most,
            shard_memory_mb: shards.shard_memory_mb(),
            org_memory_mb: shards.org_memory_mb(),
        });
    }
    if let Some(pids) = shards.pids {
        let least = u64::try_from(shards.cap).unwrap_or(u64::MAX).saturating_mul(PIDS_PER_ORG).saturating_add(BASE_PIDS);
        if pids < least {
            return Err(SettingsError::PidsTooLow { pids, least });
        }
    }
    Ok(shards)
}

/// The table `[builds]` with its defaults: `pids` and `cpu` take the values of the shards when absent (ruling 49).
fn builds_settings(file: FileBuilds, shards: &ShardsSettings) -> Result<BuildsSettings, SettingsError> {
    let max_mb = at_most("builds.maxMb", positive("builds.maxMb", file.max_mb.unwrap_or(DEFAULT_BUILD_MAX_MB))?, MAX_SEAL_MB)?;
    Ok(BuildsSettings {
        memory_mb: positive("builds.memoryMb", file.memory_mb.unwrap_or(DEFAULT_BUILD_MEMORY_MB))?,
        seconds: positive("builds.seconds", file.seconds.unwrap_or(DEFAULT_BUILD_SECONDS))?,
        keep_days: positive("builds.keepDays", file.keep_days.unwrap_or(DEFAULT_BUILD_KEEP_DAYS))?,
        concurrency: positive("builds.concurrency", file.concurrency.unwrap_or(DEFAULT_BUILD_CONCURRENCY))?,
        max_mb,
        copy_max_mb: positive("builds.copyMaxMb", file.copy_max_mb.unwrap_or(max_mb.saturating_mul(COPY_MAX_MB_FACTOR)))?,
        pids: file.pids.map(|value| positive("builds.pids", value)).transpose()?.or(shards.pids),
        cpu: file.cpu.map(|value| positive("builds.cpu", value)).transpose()?.or(shards.cpu),
    })
}

/// `value` when it is not above `most` (the root helper refuses more).
fn at_most(key: &str, value: u64, most: u64) -> Result<u64, SettingsError> {
    if value <= most {
        Ok(value)
    } else {
        Err(SettingsError::BadValue { key: key.to_string(), reason: format!("it must be at most {most}") })
    }
}

/// `value` when it is above 0.
fn positive<T: Default + PartialOrd>(key: &str, value: T) -> Result<T, SettingsError> {
    if value > T::default() {
        Ok(value)
    } else {
        Err(SettingsError::BadValue { key: key.to_string(), reason: "it must be above 0".to_string() })
    }
}

/// A value of a `set`: no NUL, no line end, at most 4 KiB (ruling 38).
fn check_value(key: &str, value: String) -> Result<String, SettingsError> {
    if value.len() > MAX_VALUE_BYTES {
        return Err(SettingsError::BadValue { key: key.to_string(), reason: format!("the value is longer than {MAX_VALUE_BYTES} bytes") });
    }
    if value.contains(['\0', '\n', '\r']) {
        return Err(SettingsError::BadValue { key: key.to_string(), reason: "the value has a NUL or a line end".to_string() });
    }
    Ok(value)
}

/// The name of a plan or an app: the org name rule (ruling 24).
fn check_name(table: &str, name: &str) -> Result<(), SettingsError> {
    if ferrobase_shard_protocol::is_org_name(name) {
        Ok(())
    } else {
        Err(SettingsError::BadValue {
            key: format!("{table}.{name}"),
            reason: "a name is 1 to 63 of a-z, 0-9 and -, and does not start with -".to_string(),
        })
    }
}

/// A domain of the key `key` (the base domain, the mail host name): dot-separated labels of `a-z`, `0-9` and `-`.
fn check_domain(key: &str, domain: &str) -> Result<(), SettingsError> {
    let labels_ok = domain.split('.').all(ferrobase_shard_protocol::is_org_name);
    if labels_ok && domain.len() <= 253 {
        Ok(())
    } else {
        Err(SettingsError::BadValue {
            key: key.to_string(),
            reason: "a domain is labels of a-z, 0-9 and -, with a dot between them".to_string(),
        })
    }
}

/// The error of a key of `[router.tls]` that the mode `mode` does not take.
fn not_in_mode(key: &str, modes: &str) -> SettingsError {
    SettingsError::BadValue { key: format!("router.tls.{key}"), reason: format!("it is only for router.tls.mode {modes}") }
}

/// The table `[router.tls]` with its defaults and its checks (9-3 ruling 3, checklist 31). A key of another mode is a
/// start error, so that no value is set that has no effect.
fn tls_settings(file: FileTls) -> Result<TlsSettings, SettingsError> {
    let mode = file.mode.unwrap_or(FileTlsMode::Off);
    let acme_keys = [("directory", file.directory.is_some()), ("email", file.email.is_some()), ("challenge", file.challenge.is_some())];
    let file_keys = [("certFile", file.cert_file.is_some()), ("keyFile", file.key_file.is_some())];
    if mode != FileTlsMode::Acme
        && let Some((key, _)) = acme_keys.iter().find(|(_, set)| *set)
    {
        return Err(not_in_mode(key, "\"acme\""));
    }
    if mode != FileTlsMode::Files
        && let Some((key, _)) = file_keys.iter().find(|(_, set)| *set)
    {
        return Err(not_in_mode(key, "\"files\""));
    }
    if mode == FileTlsMode::Off && file.http_bind.is_some() {
        return Err(not_in_mode("httpBind", "\"files\" or \"acme\""));
    }
    let mode = match mode {
        FileTlsMode::Off => TlsMode::None,
        FileTlsMode::Files => {
            let required = |key: &str, path: Option<PathBuf>| {
                let full = format!("router.tls.{key}");
                let path = path.ok_or_else(|| SettingsError::BadValue {
                    key: full.clone(),
                    reason: "it is required with router.tls.mode \"files\"".to_string(),
                })?;
                check_absolute(&full, &path)?;
                Ok::<_, SettingsError>(path)
            };
            TlsMode::Files { cert: required("certFile", file.cert_file)?, key: required("keyFile", file.key_file)? }
        }
        FileTlsMode::Acme => {
            let directory = file.directory.unwrap_or_else(|| LETSENCRYPT_DIRECTORY.to_owned());
            // The text must parse as a URL with the scheme `https` and a host: a prefix check passes `https://` alone,
            // which no order can use. The URL rules read `https:///directory` as the host `directory`, so it passes.
            let clean = !directory.chars().any(|c| c.is_whitespace() || c.is_control());
            let https = clean
                && url::Url::parse(&directory)
                    .is_ok_and(|parsed| parsed.scheme() == "https" && parsed.host_str().is_some_and(|host| !host.is_empty()));
            if !https {
                return Err(SettingsError::BadValue {
                    key: "router.tls.directory".to_string(),
                    reason: "it must be an https:// URL with a host".to_string(),
                });
            }
            if let Some(email) = &file.email {
                check_email(email)?;
            }
            let challenge = match file.challenge.unwrap_or(FileChallenge::TlsAlpn01) {
                FileChallenge::TlsAlpn01 => ferrobase_tls::acme::ChallengeKind::TlsAlpn01,
                FileChallenge::Http01 => ferrobase_tls::acme::ChallengeKind::Http01,
            };
            if challenge == ferrobase_tls::acme::ChallengeKind::Http01 && file.http_bind.is_none() {
                return Err(SettingsError::BadValue {
                    key: "router.tls.httpBind".to_string(),
                    reason: "it is required with router.tls.challenge \"http-01\": the ACME service asks on port 80".to_string(),
                });
            }
            TlsMode::Acme { directory, email: file.email, challenge }
        }
    };
    Ok(TlsSettings {
        mode,
        http_bind: file.http_bind,
        max_names: positive("router.tls.maxNames", file.max_names.unwrap_or(DEFAULT_TLS_MAX_NAMES))?,
    })
}

/// The contact of an ACME account: one `@` with text on each side, no whitespace or control character, at most
/// [`MAX_EMAIL_BYTES`].
fn check_email(email: &str) -> Result<(), SettingsError> {
    let parts = email.split_once('@').is_some_and(|(user, host)| !user.is_empty() && !host.is_empty() && !host.contains('@'));
    if parts && email.len() <= MAX_EMAIL_BYTES && !email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Ok(())
    } else {
        Err(SettingsError::BadValue {
            key: "router.tls.email".to_string(),
            reason: format!("it must be an email address of at most {MAX_EMAIL_BYTES} bytes"),
        })
    }
}

/// The table `[router.mail]` with its defaults and its checks (9-3 rulings 17, 21 and 22, checklist 31).
fn mail_settings(file: FileMail, tls: &TlsSettings) -> Result<MailSettings, SettingsError> {
    if let Some(name) = &file.mx_hostname {
        check_domain("router.mail.mxHostname", name)?;
        // The greeting name and the MX of each mail domain: a host name of the DNS (plan 9-3, Task 7).
        if !name.contains('.') || name.split('.').any(|label| label.ends_with('-')) {
            return Err(SettingsError::BadValue {
                key: "router.mail.mxHostname".to_string(),
                reason: "it must have at least two labels, and no label ends with -".to_string(),
            });
        }
    }
    if !file.ports.is_empty() && tls.mode == TlsMode::None {
        return Err(SettingsError::BadValue {
            key: "router.mail.ports".to_string(),
            reason: "a mail port needs router.tls.mode \"files\" or \"acme\": the router ends the TLS of each mail connection".to_string(),
        });
    }
    let mut ports = Vec::with_capacity(file.ports.len());
    for (index, port) in file.ports.into_iter().enumerate() {
        let listener_ok = port.listener.split_once('.').is_some_and(|(package, name)| {
            ferrobase_data::names::PackageName::parse(package).is_ok() && ferrobase_data::is_listener_name(name)
        });
        if !listener_ok {
            return Err(SettingsError::BadValue {
                key: format!("router.mail.ports[{index}].listener"),
                reason: "it must be <package>.<listener>, for example mail.imaps".to_string(),
            });
        }
        let kind = match port.kind {
            FilePortKind::Implicit => PortKind::Implicit,
            FilePortKind::Submission => PortKind::Submission,
            FilePortKind::Mx => PortKind::Mx,
        };
        if matches!(kind, PortKind::Mx | PortKind::Submission) && file.mx_hostname.is_none() {
            return Err(SettingsError::BadValue {
                key: "router.mail.mxHostname".to_string(),
                reason: "it is required with a mail port of kind mx or submission (the name of the greeting)".to_string(),
            });
        }
        ports.push(MailPort { bind: port.bind, kind, listener: port.listener });
    }
    let max_connections = positive("router.mail.maxConnections", file.max_connections.unwrap_or(DEFAULT_MAIL_MAX_CONNECTIONS))?;
    let max_per_address = positive("router.mail.maxPerAddress", file.max_per_address.unwrap_or(DEFAULT_MAIL_MAX_PER_ADDRESS))?;
    if max_per_address > max_connections {
        return Err(SettingsError::BadValue {
            key: "router.mail.maxPerAddress".to_string(),
            reason: format!("it must be at most router.mail.maxConnections ({max_connections})"),
        });
    }
    let max_message_mb = positive("router.mail.maxMessageMb", file.max_message_mb.unwrap_or(DEFAULT_MAIL_MAX_MESSAGE_MB))?;
    let spool_max_mb = positive("router.mail.spoolMaxMb", file.spool_max_mb.unwrap_or(DEFAULT_MAIL_SPOOL_MAX_MB))?;
    if max_message_mb > spool_max_mb {
        return Err(SettingsError::BadValue {
            key: "router.mail.maxMessageMb".to_string(),
            reason: format!("it must be at most router.mail.spoolMaxMb ({spool_max_mb}): a larger message never fits the spool"),
        });
    }
    Ok(MailSettings {
        mx_hostname: file.mx_hostname,
        ports,
        max_connections,
        max_per_address,
        max_message_mb,
        spool_max_mb,
        domains_per_org: positive("router.mail.domainsPerOrg", file.domains_per_org.unwrap_or(DEFAULT_MAIL_DOMAINS_PER_ORG))?,
    })
}

/// Two listeners of the router on one address are a start error. Port 0 is not checked: the system gives each such
/// bind its own port.
fn check_binds(http_bind: SocketAddr, tls: &TlsSettings, mail: &MailSettings) -> Result<(), SettingsError> {
    let mut binds = vec![("router.http.bind".to_string(), http_bind)];
    binds.extend(tls.http_bind.map(|bind| ("router.tls.httpBind".to_string(), bind)));
    binds.extend(mail.ports.iter().enumerate().map(|(index, port)| (format!("router.mail.ports[{index}].bind"), port.bind)));
    for (index, (key, bind)) in binds.iter().enumerate() {
        if bind.port() == 0 {
            continue;
        }
        if let Some((other, _)) = binds.iter().take(index).find(|(_, earlier)| earlier == bind) {
            return Err(SettingsError::BadValue { key: key.clone(), reason: format!("the address {bind} is the address of {other}") });
        }
    }
    Ok(())
}

/// `router.dns.resolver`: an IP address and a port.
fn parse_resolver(text: &str) -> Result<SocketAddr, SettingsError> {
    text.parse().map_err(|_| SettingsError::BadValue {
        key: "router.dns.resolver".to_string(),
        reason: format!("{text} is not an IP address and a port (for example 127.0.0.53:53)"),
    })
}

/// A trusted proxy range. A range that holds each address is refused (ruling 13).
fn parse_range(text: &str) -> Result<IpNet, SettingsError> {
    let bad = |reason: String| SettingsError::BadValue { key: "router.http.trustedProxy".to_string(), reason };
    let range: IpNet = text.parse().map_err(|_| bad(format!("{text} is not a CIDR range")))?;
    // Ruling R-7-2: a range shorter than these is refused, so that no list can hold each address (two halves, for
    // example). A trusted proxy is a host or a small network of the operator.
    let shortest = match range {
        IpNet::V4(_) => MIN_TRUSTED_PREFIX_V4,
        IpNet::V6(_) => MIN_TRUSTED_PREFIX_V6,
    };
    if range.prefix_len() < shortest {
        return Err(bad(format!("{text} is wider than /{shortest}")));
    }
    Ok(range)
}

/// An `http` or `https` URL with no space or control character.
fn check_url(key: &str, url: &str) -> Result<(), SettingsError> {
    let scheme = url.starts_with("https://") || url.starts_with("http://");
    if scheme && !url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Ok(())
    } else {
        Err(SettingsError::BadValue { key: key.to_string(), reason: "it must be an http or https URL".to_string() })
    }
}

/// The path template of a password reset link (ruling R-9-3): it starts with one `/` (no scheme and no host), holds
/// `{token}` exactly once, and has no whitespace, no control character and no `\`.
fn check_reset_path(key: &str, path: &str) -> Result<(), SettingsError> {
    let bad = |reason: &str| Err(SettingsError::BadValue { key: key.to_string(), reason: reason.to_string() });
    if !path.starts_with('/') || path.starts_with("//") {
        return bad("it must be a path that starts with one /, with no scheme and no host");
    }
    if path.matches("{token}").count() != 1 {
        return bad("it must hold {token} exactly once");
    }
    // R-9-3b: a browser does not send the fragment, so a token after `#` never reaches the access log of a server.
    let in_fragment = path.split_once('#').is_some_and(|(_, fragment)| fragment.contains("{token}"));
    if !in_fragment {
        return bad("it must hold {token} after a #, in the fragment, so the token never reaches an access log");
    }
    if path.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') {
        return bad("it must have no whitespace, no control character and no \\");
    }
    Ok(())
}

/// An absolute path.
fn check_absolute(key: &str, path: &Path) -> Result<(), SettingsError> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(SettingsError::BadValue { key: key.to_string(), reason: "it must be an absolute path".to_string() })
    }
}

/// The Sentry DSN of the shards: an `https://` text of at most 1 KiB (ruling 38). The error does not show the value.
fn check_dsn(dsn: String) -> Result<SentryDsn, SettingsError> {
    let valid = dsn.starts_with("https://") && dsn.len() <= MAX_DSN_BYTES && !dsn.chars().any(|c| c.is_whitespace() || c.is_control());
    if valid {
        Ok(SentryDsn(dsn))
    } else {
        Err(SettingsError::BadValue {
            key: "router.shardSentryDsn".to_string(),
            reason: format!("it must be an https:// URL of at most {MAX_DSN_BYTES} bytes"),
        })
    }
}
