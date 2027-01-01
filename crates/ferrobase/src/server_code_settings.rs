//! The settings of server code of `serve` (spec section 13): 29 flags, one for each line of the table, the 8
//! flags of routes and of `fetch` (`RouteFlags`, which `dev` and `test-server` have too), and the defaults that follow
//! the flags that a command line gives. Each flag is a key too (`serverCode.*`, `routes.*`, `fetch.*`).
//!
//! The sources of a setting (auth spec 1c, section 24.1) are, in order: a flag, the process env, the `.env` file,
//! `package.json`, the default. These settings have the first source and the last one now; [`ServerCodeFlags`] holds
//! the given values as options, so that the other sources fill the same options before [`ServerCodeFlags::settings`]
//! makes the defaults.
use std::{collections::BTreeMap, num::NonZero, sync::Arc, time::Duration};

use anyhow::bail;
use ferrobase_config::{KeySpec, Layers, Level, Place, Raw, Registry, Source};
use ferrobase_data::HookLimits;
use ferrobase_js::{EgressSettings, JobSettings, PoolSettings, RuntimeSettings};
use ipnet::IpNet;

use crate::routes_http::RouteSettings;

/// One MiB.
const MIB: usize = 1024 * 1024;

/// The default of `--call-memory-max-mb` (design section 7 of user-sql-read).
pub const DEFAULT_CALL_MEMORY_MAX_MB: usize = 256;
/// The default of `--loaded-memory-max-mb` (G148): the loaded server code of TinyCld core is about 8 MiB, so 64 MiB
/// holds it with nine packages of about 6 MiB each. It is a limit, not a reserved size.
pub const DEFAULT_LOADED_MEMORY_MAX_MB: usize = 64;
/// The largest `--write-runtimes`: each one is an OS thread with a heap of up to its memory.
pub const MAX_WRITE_RUNTIMES: usize = 1024;
/// The largest `--shared-threads`.
pub const MAX_SHARED_THREADS: usize = 256;
/// The largest `--shared-idle-runtimes`.
pub const MAX_IDLE_RUNTIMES: usize = 1024;
/// The largest `--after-hook-concurrency`, also as a default that follows the places.
pub const MAX_AFTER_HOOK_CONCURRENCY: usize = 1_000_000;
/// The largest `--runtime-queue-limit`.
pub const MAX_RUNTIME_QUEUE_LIMIT: usize = 1_000_000;
/// The largest `--after-hook-backlog`.
pub const MAX_AFTER_HOOK_BACKLOG: usize = 10_000_000;
/// The largest `--job-concurrency`, also as a default that follows the shared threads (the permits of a semaphore).
pub const MAX_JOB_CONCURRENCY: usize = 100_000;
/// The largest `--route-calls`, also as a default that follows the places.
pub const MAX_ROUTE_CALLS: usize = 1_000_000;
/// The largest `--route-wait-ms`: 1 minute (a client stops waiting long before).
pub const MAX_ROUTE_WAIT_MS: u64 = 60_000;
/// The largest `--route-body-limit-mb`: the body of a route that is not a `stream` route is held in memory.
pub const MAX_ROUTE_BODY_LIMIT_MB: usize = 256;
/// The largest `--route-stream-limit-mb`: 1 TiB.
pub const MAX_ROUTE_STREAM_LIMIT_MB: usize = 1_048_576;
/// The largest `--route-stream-limit-ms`: 1 day.
pub const MAX_ROUTE_STREAM_LIMIT_MS: u64 = 86_400_000;
/// The largest `--route-stream-grace-ms`: 10 min, the default call limit of a `stream` route.
pub const MAX_ROUTE_STREAM_GRACE_MS: u64 = 600_000;
/// The largest `--route-stream-min-bytes-per-second`: 1 GiB.
pub const MAX_ROUTE_STREAM_MIN_RATE: u64 = 1 << 30;
/// The default of `serverCode.sharedIdleRuntimes`: the constant of the pool, so that the library and the binary have one
/// default. The default of `serverCode.afterHookConcurrency` is `ferrobase_js::default_after_calls` (2 runs for each
/// shared thread, `ferrobase_js::AFTER_RUNS_PER_THREAD`).
pub use ferrobase_js::DEFAULT_IDLE_RUNTIMES;
/// The largest `--fetch-calls`.
pub const MAX_FETCH_CALLS: usize = 1000;
/// The largest `--fetch-connections`.
pub const MAX_FETCH_CONNECTIONS: usize = 100_000;

/// Each limit and setting of server code (spec section 13), in the order of its table. It is not named
/// `RuntimeSettings`: `ferrobase_js::RuntimeSettings` (the limits of one runtime) has that name (E11).
#[derive(Debug, Clone, PartialEq)]
pub struct ServerCodeSettings {
    /// `--write-runtimes`: the CPU cores less the shared threads, at least 2.
    pub write_runtimes: usize,
    /// `--shared-threads`: a quarter of the CPU cores, at least 1.
    pub shared_threads: usize,
    /// `--runtime-memory-mb`: the memory of one call on a write runtime, above the loaded size of the runtime, 128.
    pub runtime_memory_mb: usize,
    /// `--shared-call-memory-mb`: the memory of one call on a shared thread, above the loaded size of its runtime, 16.
    pub shared_call_memory_mb: usize,
    /// `--shared-thread-memory-mb`: the memory of the call runtimes of one shared thread, 2,048 (102 places).
    pub shared_thread_memory_mb: usize,
    /// `--call-memory-max-mb`: the most memory that a package can give a route call or an `rpc.define` call (`routeMemoryMb`),
    /// 256; at least `--shared-call-memory-mb`, at most the call memory of the whole places of a thread (`floor(thread / (1.25 * call)) * call`).
    pub call_memory_max_mb: usize,
    /// `--loaded-memory-max-mb`: the most loaded size of one runtime (the server code of all packages), 64. It is the
    /// memory limit of each load (G148).
    pub loaded_memory_max_mb: usize,
    /// `--shared-turn-limit-ms`: the JS of one call with no wait on a shared thread, 1 s.
    pub shared_turn_limit: Duration,
    /// `--shared-idle-runtimes`: the idle runtimes kept on one shared thread, 2.
    pub shared_idle_runtimes: usize,
    /// `--always-reuse-runtimes` of `dev` and `test-server`: each shared thread keeps every runtime of a call that ended
    /// clean (`PoolSettings::always_reuse_runtimes`). No key and no flag of `serve` sets it: always `false` from `resolve`.
    pub always_reuse_runtimes: bool,
    /// `--server-sessions`: the write runtimes that server sessions hold at one time, half of the write runtimes, at
    /// least 1.
    pub server_sessions: usize,
    /// `--after-hook-concurrency`: the `after` runs at one time, 2 for each shared thread, at most half of the places, at
    /// least 1.
    pub after_hook_concurrency: usize,
    /// `--runtime-load-limit-ms`: the load of the bundle in one runtime, 5 s.
    pub runtime_load_limit: Duration,
    /// `--hook-limit-ms`: the `before` hooks of one record, 100 ms.
    pub hook_limit: Duration,
    /// `--before-commit-limit-ms`: the `beforeCommit` hooks of one collection in one transaction, 100 ms.
    pub before_commit_limit: Duration,
    /// `--transaction-hook-limit-ms`: the hooks of one transaction, and the guards of one batch, 5 s.
    pub transaction_hook_limit: Duration,
    /// `--hook-wall-limit-ms`: the wall time of the hooks of one transaction, and of the guards of one batch; the
    /// transaction limit for hooks when it is not given, never below it.
    pub hook_wall_limit: Duration,
    /// `--guard-limit-ms`: the guards of one op, 100 ms.
    pub guard_limit: Duration,
    /// `--call-limit-ms`: the CPU limit of a route call (not `stream`), a function, a function rule of a channel, an
    /// `after` hook and a job step, 10 s.
    pub call_limit: Duration,
    /// `--call-wall-limit-ms`: the wall backstop of the calls of `--call-limit-ms`, and the limit of a Rust function and
    /// a Rust rule; three call limits when it is not given, never below the call limit (ruling 16 of g88).
    pub call_wall_limit: Duration,
    /// `--transaction-limit-ms`: the CPU limit of `db.transaction`, 1 s.
    pub transaction_limit: Duration,
    /// `--transaction-wall-limit-ms`: the wall backstop of `db.transaction`, the longest hold of the writer by one
    /// transaction; 3 s (or the transaction limit when that is longer) when it is not given, never below the limit.
    pub transaction_wall_limit: Duration,
    /// `--migration-step-limit-ms`: one call of the data step of a migration, `up` or `down`, 10 min.
    pub migration_step_limit: Duration,
    /// `--read-hold-max-ms`: the longest hold (`holdMs`) of a read with SQL as a user (`db.read`), 10 min.
    pub read_hold_max: Duration,
    /// `--hook-depth`: the deepest hook chain, 8.
    pub hook_depth: u8,
    /// `--runtime-queue-limit`: the write sessions that can wait, 1,000.
    pub runtime_queue_limit: usize,
    /// `--runtime-queue-wait-ms`: the wait of a write session, 5 s.
    pub runtime_queue_wait: Duration,
    /// `--after-hook-backlog`: the `after` runs that wait, 10,000.
    pub after_hook_backlog: usize,
    /// `--job-concurrency`: the jobs at one time, 4 for each shared thread.
    pub job_concurrency: usize,
    /// `--job-attempts`: the runs of a job before it fails, 5.
    pub job_attempts: u32,
    /// `--job-retry-base-ms`: the first retry delay, 10 s.
    pub job_retry_base: Duration,
    /// `--job-retry-max-ms`: the largest retry delay, 1 h.
    pub job_retry_max: Duration,
    /// `--failed-job-retention-days`: how long a failed job is kept, 7 days.
    pub failed_job_retention: Duration,
    /// `--route-calls`: the route calls at one time, half of the places of the shared threads, at least 1.
    pub route_calls: usize,
    /// `--route-wait-ms`: the wait of a route call for a place, 5 s.
    pub route_wait: Duration,
    /// `--route-body-limit-mb`: the body of a route that is not a `stream` route, 1 MiB.
    pub route_body_limit_mb: usize,
    /// `--route-stream-limit-mb`: the body of a `stream` route, 1,024 MiB.
    pub route_stream_limit_mb: usize,
    /// `--route-stream-limit-ms`: the call limit of a `stream` route, 10 min.
    pub route_stream_limit: Duration,
    /// `--route-stream-calls`: the calls of `stream` routes at one time, 16, at most `route_calls`; at run time the lower
    /// of this value and the route cap minus 1, and 1 at a route cap of 1.
    pub route_stream_calls: usize,
    /// `--route-stream-grace-ms`: the time of the body of a `stream` route before its rate counts, 30 s.
    pub route_stream_grace: Duration,
    /// `--route-stream-min-bytes-per-second`: the lowest rate of the body of a `stream` route after the grace, in the
    /// last window of the grace's length, 16 KiB.
    pub route_stream_min_rate: u64,
    /// `--fetch-allow-cidr`: the ranges that `fetch` may reach though they are not public, none.
    pub fetch_allow_cidr: Vec<IpNet>,
    /// `--fetch-calls`: the fetches in flight for one call, 8.
    pub fetch_calls: usize,
    /// `--fetch-connections`: the fetch connections in the process, 256.
    pub fetch_connections: usize,
    /// The limits of the JS listeners (`listeners.*`, plan 3c-2): the pool takes `calls` and `wait`.
    pub listeners: crate::listener_settings::ListenerSettings,
    /// The public URL of the server (`http.publicUrl`), for the pool. It is not a key of server code: the start that
    /// loads the settings of auth sets it.
    pub public_url: Option<url::Url>,
    /// True for `dev` and `test-server`, which set it (`PoolSettings::development`). Not a key.
    pub development: bool,
    /// `--writes-max-change-bytes`: the most change bytes of one transaction (`Options::max_change_bytes`), 256 MiB.
    pub max_change_bytes: u64,
    /// `--writes-drain-chunk-rows`: the most rows of one step of a drain (`Options::drain_chunk_rows`), 1000.
    pub drain_chunk_rows: usize,
}

impl Default for ServerCodeSettings {
    /// The defaults of the spec's table on this machine.
    fn default() -> Self {
        // No flag is given, so the shared thread total is not below the memory of a call.
        ServerCodeFlags::default().resolve()
    }
}

/// The flag of each key of routes and of `fetch` (`RouteFlags`).
const ROUTE_FLAGS: [(&str, &str); 11] = [
    ("routes.calls", "--route-calls"),
    ("routes.waitMs", "--route-wait-ms"),
    ("routes.bodyLimitMb", "--route-body-limit-mb"),
    ("routes.streamLimitMb", "--route-stream-limit-mb"),
    ("routes.streamLimitMs", "--route-stream-limit-ms"),
    ("routes.streamCalls", "--route-stream-calls"),
    ("routes.streamGraceMs", "--route-stream-grace-ms"),
    ("routes.streamMinBytesPerSecond", "--route-stream-min-bytes-per-second"),
    ("fetch.allowCidr", "--fetch-allow-cidr"),
    ("fetch.calls", "--fetch-calls"),
    ("fetch.connections", "--fetch-connections"),
];

/// The smallest value of `writes.maxChangeBytes`: 1 MiB. A smaller cap refuses ordinary writes of the server itself.
const MIN_CHANGE_BYTES: u64 = 1024 * 1024;

/// The key of a server code setting that is not repeated: a deployment value, so a flag, the env or the file. A key of
/// the org.
const fn code_key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat: false, level: Level::Org }
}

/// The key of a size of the pool (plan 9-1, ruling 11): a key of the shard, as the shard gives each org its sizes.
const fn size_key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat: false, level: Level::Shard }
}

/// The one key of server code that `dev` reads from its layers (G148); it is also in [`ServerCodeSettings::KEYS`].
pub(crate) const DEV_KEYS: &[KeySpec] = &[size_key("serverCode.loadedMemoryMaxMb")];

/// The places of a thread of `thread` MiB with calls of `call` MiB (`ferrobase_js::places_in`).
fn places_of_thread(thread: usize, call: usize) -> usize {
    ferrobase_js::places_in(thread.saturating_mul(MIB), call.saturating_mul(MIB))
}

/// The memory of one place of a shared thread for runtimes of `loaded` MiB and calls of `call` MiB
/// (`ferrobase_js::place_bytes`), in MiB, rounded up.
pub(crate) fn place_mb(loaded: usize, call: usize) -> usize {
    ferrobase_js::place_bytes(loaded.saturating_mul(MIB), call.saturating_mul(MIB)).div_ceil(MIB)
}

/// The memory of the whole places of a thread of `thread` MiB, in calls of `call` MiB.
fn whole_places(thread: usize, call: usize) -> usize {
    places_of_thread(thread, call).saturating_mul(call)
}

impl ServerCodeSettings {
    /// The 32 keys `serverCode.<camelCase of the field of ServerCodeFlags>`, then the 11 keys of routes and of `fetch`
    /// (`routes.*`, `fetch.*`, named in `ROUTE_FLAGS`) and `writes.maxChangeBytes`, each a deployment value. The five
    /// sizes of the pool, the largest memory of a call and the most loaded size are keys of the shard.
    pub const KEYS: &'static [KeySpec] = &[
        size_key("serverCode.writeRuntimes"),
        size_key("serverCode.sharedThreads"),
        size_key("serverCode.runtimeMemoryMb"),
        size_key("serverCode.sharedCallMemoryMb"),
        size_key("serverCode.sharedThreadMemoryMb"),
        // A size of the shard too: an org cannot give its own routes more memory than the shard allows.
        size_key("serverCode.callMemoryMaxMb"),
        // And the memory of each load of each runtime.
        size_key("serverCode.loadedMemoryMaxMb"),
        code_key("serverCode.sharedTurnLimitMs"),
        code_key("serverCode.sharedIdleRuntimes"),
        code_key("serverCode.serverSessions"),
        code_key("serverCode.afterHookConcurrency"),
        code_key("serverCode.runtimeLoadLimitMs"),
        code_key("serverCode.hookLimitMs"),
        code_key("serverCode.beforeCommitLimitMs"),
        code_key("serverCode.transactionHookLimitMs"),
        code_key("serverCode.hookWallLimitMs"),
        code_key("serverCode.guardLimitMs"),
        code_key("serverCode.callLimitMs"),
        code_key("serverCode.callWallLimitMs"),
        code_key("serverCode.transactionLimitMs"),
        code_key("serverCode.transactionWallLimitMs"),
        code_key("serverCode.migrationStepLimitMs"),
        code_key("serverCode.readHoldMaxMs"),
        code_key("serverCode.hookDepth"),
        code_key("serverCode.runtimeQueueLimit"),
        code_key("serverCode.runtimeQueueWaitMs"),
        code_key("serverCode.afterHookBacklog"),
        code_key("serverCode.jobConcurrency"),
        code_key("serverCode.jobAttempts"),
        code_key("serverCode.jobRetryBaseMs"),
        code_key("serverCode.jobRetryMaxMs"),
        code_key("serverCode.failedJobRetentionDays"),
        code_key("routes.calls"),
        code_key("routes.waitMs"),
        code_key("routes.bodyLimitMb"),
        code_key("routes.streamLimitMb"),
        code_key("routes.streamLimitMs"),
        code_key("routes.streamCalls"),
        code_key("routes.streamGraceMs"),
        code_key("routes.streamMinBytesPerSecond"),
        // A key of the shard: the ranges open hosts of the shard to the server code of an org. An org may only narrow
        // them (`shard_settings::org_start`).
        KeySpec { key: "fetch.allowCidr", place: Place::Deployment, repeat: true, level: Level::Shard },
        code_key("fetch.calls"),
        code_key("fetch.connections"),
        code_key("writes.drainChunkRows"),
        code_key("writes.maxChangeBytes"),
    ];

    /// The flag of each key, by key: for `serverCode.*` the kebab-case of the last part (`serverCode.jobRetryBaseMs` is
    /// `--job-retry-base-ms`), `--writes-max-change-bytes` for `writes.maxChangeBytes`, `--writes-drain-chunk-rows` for
    /// `writes.drainChunkRows`, for the others the line of `ROUTE_FLAGS`.
    #[must_use]
    pub fn flag_names() -> BTreeMap<String, String> {
        Self::KEYS
            .iter()
            .filter_map(|spec| {
                if spec.key == "writes.maxChangeBytes" {
                    return Some((spec.key.to_string(), "--writes-max-change-bytes".to_string()));
                }
                if spec.key == "writes.drainChunkRows" {
                    return Some((spec.key.to_string(), "--writes-drain-chunk-rows".to_string()));
                }
                let Some(name) = spec.key.strip_prefix("serverCode.") else {
                    let (_, flag) = ROUTE_FLAGS.iter().find(|(key, _)| *key == spec.key)?;
                    return Some((spec.key.to_string(), (*flag).to_string()));
                };
                let kebab: String =
                    name.chars().flat_map(|c| if c.is_ascii_uppercase() { vec!['-', c.to_ascii_lowercase()] } else { vec![c] }).collect();
                Some((spec.key.to_string(), format!("--{kebab}")))
            })
            .collect()
    }

    /// The memory of the whole places of a shared thread, in MiB: the places (`ferrobase_js::places_in`) times the call
    /// memory. A call takes whole places, so no call can have more memory than this (ruling 16 of plan user-sql-read).
    #[must_use]
    pub fn whole_places_mb(&self) -> usize {
        whole_places(self.shared_thread_memory_mb, self.shared_call_memory_mb)
    }

    /// Refuses a shared thread that does not hold one place at the most loaded size of a runtime (G148).
    ///
    /// # Errors
    /// The refusal names the two keys and their flags.
    pub(crate) fn check_place(&self, filled: &FilledFrom) -> anyhow::Result<()> {
        let place = place_mb(self.loaded_memory_max_mb, self.shared_call_memory_mb);
        if self.shared_thread_memory_mb < place {
            bail!(
                "{} (serverCode.sharedThreadMemoryMb, {}) is below the {place} MiB of one call place: {} \
                 (serverCode.loadedMemoryMaxMb, {}) and a call of serverCode.sharedCallMemoryMb ({}) with a quarter of it; \
                 raise serverCode.sharedThreadMemoryMb or lower serverCode.loadedMemoryMaxMb",
                filled.named("--shared-thread-memory-mb"),
                self.shared_thread_memory_mb,
                filled.named("--loaded-memory-max-mb"),
                self.loaded_memory_max_mb,
                self.shared_call_memory_mb
            );
        }
        Ok(())
    }

    /// The settings of the pool. They do not depend on the packages of the app: the idle runtimes are
    /// `serverCode.sharedIdleRuntimes` for each app (the listener rule of plan 3c-2 went in g105).
    #[must_use]
    pub fn pool(&self) -> PoolSettings {
        let mut pool = PoolSettings {
            write_runtimes: self.write_runtimes,
            shared_threads: self.shared_threads,
            runtime: RuntimeSettings {
                memory_bytes: self.runtime_memory_mb.saturating_mul(MIB),
                loaded_memory_max_bytes: self.loaded_memory_max_mb.saturating_mul(MIB),
                load_limit: self.runtime_load_limit,
            },
            shared_call_memory_bytes: self.shared_call_memory_mb.saturating_mul(MIB),
            shared_thread_memory_bytes: self.shared_thread_memory_mb.saturating_mul(MIB),
            call_memory_max_bytes: self.call_memory_max_mb.saturating_mul(MIB),
            turn_limit: self.shared_turn_limit,
            idle_runtimes: self.shared_idle_runtimes,
            always_reuse_runtimes: self.always_reuse_runtimes,
            call_limit: self.call_limit,
            call_wall_limit: Some(self.call_wall_limit),
            queue_limit: self.runtime_queue_limit,
            queue_wait: self.runtime_queue_wait,
            server_sessions: self.server_sessions,
            after_backlog: self.after_hook_backlog,
            after_calls: self.after_hook_concurrency,
            route_calls: self.route_calls,
            stream_calls: self.route_stream_calls,
            // Set below from the places of the threads (ruling 6).
            registry_calls: 1,
            registry_wait: Duration::from_secs(5),
            // Set below: `listeners.calls`, else a quarter of the places of the threads (plan 3c-2, ruling 11).
            listener_calls: 1,
            listener_wait: self.listeners.wait,
            // The guards read `guard` (one op), and `transaction` and `wall` (one batch).
            guard_limits: self.hooks(),
            egress: self.egress(),
            // Set after the app loads: the core registry `ferrobase.audit`, then the declarations of the Rust packages
            // (`App::catalogue`).
            registries: ferrobase_js::Catalogue::empty(),
            // The binary sets it from the settings of the packages after the app loads (Task 5).
            package_config: Arc::default(),
            // `serve` and `dev` have no seed source; a seed run sets it on its own pool (plan 4d, Task 6).
            seed: None,
            // Only a seed run has a serial pool and a turn limit of its own for the seed call (plan 4d, Task 6).
            serial: false,
            seed_turn_limit: None,
            seed_timers: None,
            // `App::pool_settings` gives the counts of the start (ruling 6 of plan 9-0).
            counts: ferrobase_js::EngineCounts::new(),
            public_url: self.public_url.clone(),
            development: self.development,
        };
        pool.registry_calls = pool.quarter_of_the_places();
        pool.listener_calls = self.listeners.calls.unwrap_or_else(|| pool.quarter_of_the_places());
        pool
    }

    /// The places of the shared threads: the threads times the calls of one thread.
    #[must_use]
    pub fn places(&self) -> usize {
        self.shared_threads.saturating_mul(places_of_thread(self.shared_thread_memory_mb, self.shared_call_memory_mb))
    }

    /// The limits of the HTTP side of routes.
    #[must_use]
    pub fn routes(&self) -> RouteSettings {
        let bytes = |mb: usize| u64::try_from(mb.saturating_mul(MIB)).unwrap_or(u64::MAX);
        let mut routes = RouteSettings::standard(self.call_limit);
        routes.limits.call_wall = self.call_wall_limit;
        routes.body_limit = bytes(self.route_body_limit_mb);
        routes.stream_limit = bytes(self.route_stream_limit_mb);
        routes.limits.stream_call = self.route_stream_limit;
        routes.limits.wait = self.route_wait;
        routes.stream_grace = self.route_stream_grace;
        routes.stream_min_rate = self.route_stream_min_rate;
        routes
    }

    /// Each range of `--fetch-allow-cidr` with what it reaches of loopback, link-local and cloud metadata addresses
    /// (each kind one time for a range). The start warns for each.
    #[must_use]
    pub fn sensitive_ranges(&self) -> Vec<(IpNet, &'static str)> {
        let mut found = Vec::new();
        for range in &self.fetch_allow_cidr {
            let mut kinds: Vec<&'static str> = Vec::new();
            for (text, what) in SENSITIVE_ADDRESSES {
                let Ok(sensitive) = text.parse::<IpNet>() else { continue };
                if (range.contains(&sensitive) || sensitive.contains(range)) && !kinds.contains(&what) {
                    kinds.push(what);
                }
            }
            found.extend(kinds.into_iter().map(|what| (*range, what)));
        }
        found
    }

    /// The limits of `fetch`.
    #[must_use]
    pub fn egress(&self) -> EgressSettings {
        EgressSettings::new(self.fetch_allow_cidr.clone(), self.fetch_calls, self.fetch_connections)
    }

    /// The limits of the hooks of the writer, and the hook depth.
    #[must_use]
    pub fn hooks(&self) -> HookLimits {
        HookLimits {
            record: self.hook_limit,
            commit: self.before_commit_limit,
            transaction: self.transaction_hook_limit,
            wall: self.hook_wall_limit,
            db_transaction: self.transaction_limit,
            db_transaction_wall: self.transaction_wall_limit,
            guard: self.guard_limit,
            depth: self.hook_depth,
            // The default `timeoutMs` of a statement of `db.read` (design section 7); server code gives 1 to 30,000 ms.
            read_statement: ferrobase_data::MAX_READ_TIMEOUT,
            read_hold_max: self.read_hold_max,
        }
    }

    /// The settings of the job runner.
    #[must_use]
    pub fn jobs(&self) -> JobSettings {
        JobSettings {
            kind: ferrobase_js::RunnerKind::Job,
            backlog_level: self.after_hook_backlog,
            concurrency: self.job_concurrency,
            attempts: self.job_attempts,
            retry_base: self.job_retry_base,
            retry_max: self.job_retry_max,
            failed_retention: self.failed_job_retention,
            wait_for_after: false,
        }
    }
}

/// The flags of server code of `serve`: a flag that a command line does not give is `None`, and its default follows
/// the flags that it gives ([`ServerCodeFlags::settings`]). Clap refuses 0 for each size, limit and count, with a
/// message that names the flag; `--shared-idle-runtimes` takes 0, its default.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ServerCodeFlags {
    /// The write runtimes, which run the hooks of client batches (default: the CPU cores less the shared threads, at
    /// least 2).
    #[arg(long, value_name = "N", value_parser = count())]
    pub write_runtimes: Option<usize>,
    /// The shared threads, which run `after` hooks and jobs (default: a quarter of the CPU cores, at least 1).
    #[arg(long, value_name = "N", value_parser = count())]
    pub shared_threads: Option<usize>,
    /// The memory of one call on a write runtime, above the size of the loaded server code, in MiB (default 128).
    #[arg(long, value_name = "MB", value_parser = count())]
    pub runtime_memory_mb: Option<usize>,
    /// The memory of one call on a shared thread, above the size of the loaded server code, in MiB (default 16).
    #[arg(long, value_name = "MB", value_parser = count())]
    pub shared_call_memory_mb: Option<usize>,
    /// The memory of the call runtimes of one shared thread, in MiB (default 2048). Divided by
    /// --shared-call-memory-mb, it gives the calls at one time on a thread; it cannot be below it.
    #[arg(long, value_name = "MB", value_parser = count())]
    pub shared_thread_memory_mb: Option<usize>,
    /// The most memory that a package can give the call of one of its routes or `rpc.define` functions (`routeMemoryMb`
    /// of its manifest), in MiB (default 256, or the nearest value from --shared-call-memory-mb to the call memory of the
    /// whole places of a thread, floor(--shared-thread-memory-mb / (1.25 * --shared-call-memory-mb)) *
    /// --shared-call-memory-mb). A package
    /// operation that asks for more is refused; at start, a stored package that asks for more gets this value.
    #[arg(long, value_name = "MB", value_parser = count())]
    pub call_memory_max_mb: Option<usize>,
    /// The most loaded size of one runtime, the server code of all packages together, in MiB (default 64). A load that
    /// needs more stops the start.
    #[arg(long, value_name = "MB", value_parser = count())]
    pub loaded_memory_max_mb: Option<usize>,
    /// The longest time that the JS of one call on a shared thread runs with no wait, in ms (default 1000).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub shared_turn_limit_ms: Option<u64>,
    /// The idle runtimes that a shared thread keeps for the next calls (default 2).
    #[arg(long, value_name = "N", value_parser = clap::builder::RangedU64ValueParser::<usize>::new())]
    pub shared_idle_runtimes: Option<usize>,
    /// The write runtimes that server sessions (writes of `after` hooks and jobs) hold at one time (default: half of
    /// the write runtimes, at least 1).
    #[arg(long, value_name = "N", value_parser = count())]
    pub server_sessions: Option<usize>,
    /// The `after` runs at one time (default: 2 for each shared thread, at most half of the places of the shared threads,
    /// at least 1).
    #[arg(long, value_name = "N", value_parser = count())]
    pub after_hook_concurrency: Option<usize>,
    /// The load of the bundle in one runtime, also in the runtime of a call, in ms (default 5000).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub runtime_load_limit_ms: Option<u64>,
    /// The `before` hooks of one record, together, in ms (default 100).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub hook_limit_ms: Option<u64>,
    /// The `beforeCommit` hooks of one collection in one transaction, together, in ms (default 100).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub before_commit_limit_ms: Option<u64>,
    /// All `before` and `beforeCommit` hooks of one transaction, and all guards of one batch, in ms (default 5000).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub transaction_hook_limit_ms: Option<u64>,
    /// The wall time of all hooks of one transaction, and of all guards of one batch, in ms: a backstop beside the
    /// limits above, which count CPU time (default: --transaction-hook-limit-ms; it cannot be below it).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub hook_wall_limit_ms: Option<u64>,
    /// The guards of one op, together, in ms (default 100).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub guard_limit_ms: Option<u64>,
    /// The CPU time of one call of a route (not a `stream` route), a function, a function rule of a channel, an `after`
    /// hook and a job step, in ms (default 10000).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub call_limit_ms: Option<u64>,
    /// The wall time of one of those calls, in ms: a backstop beside --call-limit-ms, which counts CPU time. It is also
    /// the limit of a function and a function rule of a Rust package (default: three times --call-limit-ms; it cannot be
    /// below it).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub call_wall_limit_ms: Option<u64>,
    /// The CPU time of one `db.transaction` of server code, in ms (default 1000).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub transaction_limit_ms: Option<u64>,
    /// The wall time of one `db.transaction`, in ms: a backstop beside --transaction-limit-ms, which counts CPU time,
    /// and the longest hold of the writer by one transaction (default 3000, or --transaction-limit-ms when that is
    /// longer; it cannot be below it).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub transaction_wall_limit_ms: Option<u64>,
    /// One call of the data step of a migration (`up` or `down`), in ms (default 600000). A step that runs longer fails
    /// the start, and its migration rolls back.
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub migration_step_limit_ms: Option<u64>,
    /// The longest hold of a read with SQL as a user (`db.read`, its `holdMs`): the time that it keeps its snapshot, in
    /// ms (default 600000).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub read_hold_max_ms: Option<u64>,
    /// The deepest chain of hooks that write (default 8).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(1..))]
    pub hook_depth: Option<u8>,
    /// The client write sessions that can wait for a write runtime (default 1000).
    #[arg(long, value_name = "N", value_parser = count())]
    pub runtime_queue_limit: Option<usize>,
    /// The longest wait of a client write session for a write runtime, in ms (default 5000).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub runtime_queue_wait_ms: Option<u64>,
    /// The `after` runs that can wait (default 10000).
    #[arg(long, value_name = "N", value_parser = count())]
    pub after_hook_backlog: Option<usize>,
    /// The jobs at one time (default: 4 for each shared thread).
    #[arg(long, value_name = "N", value_parser = count())]
    pub job_concurrency: Option<usize>,
    /// The runs of a job before it fails, when its definition gives none (default 5).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=i64::from(ferrobase_js::MAX_JOB_ATTEMPTS)))]
    pub job_attempts: Option<u32>,
    /// The delay before the second run of a job, in ms; each later delay is twice the one before (default 10000).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub job_retry_base_ms: Option<u64>,
    /// The largest delay before a run of a job, in ms (default 3600000).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub job_retry_max_ms: Option<u64>,
    /// How long a failed job is kept, in days (default 7).
    #[arg(long, value_name = "DAYS", value_parser = clap::value_parser!(u32).range(1..))]
    pub failed_job_retention_days: Option<u32>,
    /// The flags of routes and of `fetch`, which `dev` and `test-server` have too.
    #[command(flatten)]
    pub routes: RouteFlags,
    /// The most bytes of the old and new values of the rows that one transaction changes (default 268435456; at least
    /// 1048576). A larger transaction is rolled back with `write_too_large`.
    #[arg(long, value_name = "BYTES", value_parser = millis())]
    pub writes_max_change_bytes: Option<u64>,
    /// The most rows that one step of a drain sets to null (default 1000; at least 1). A delete of a row that more rows
    /// point to with a relation with `drain: true` runs in steps of this size.
    #[arg(long, value_name = "ROWS", value_parser = millis())]
    pub writes_drain_chunk_rows: Option<u64>,
}

/// The flags of routes and of `fetch` (plan 3b, ruling 33). A flag that a command line does not give is `None` (the
/// default follows the other settings), and the list of `--fetch-allow-cidr` is empty.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct RouteFlags {
    /// The route calls at one time (default: half of the places of the shared threads, at least 1; at most 1000000).
    #[arg(long, value_name = "N", value_parser = count())]
    pub route_calls: Option<usize>,
    /// The longest wait of a route call for a place, in ms (default 5000; at most 60000). Then the answer is 503.
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub route_wait_ms: Option<u64>,
    /// The largest body of a route that is not a `stream` route, in MiB (default 1; at most 256).
    #[arg(long, value_name = "MB", value_parser = count())]
    pub route_body_limit_mb: Option<usize>,
    /// The largest body of a `stream` route, in MiB (default 1024; at most 1048576).
    #[arg(long, value_name = "MB", value_parser = count())]
    pub route_stream_limit_mb: Option<usize>,
    /// The call limit of a `stream` route, in ms (default 600000; at most 86400000).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub route_stream_limit_ms: Option<u64>,
    /// The calls of `stream` routes at one time (default 16; at most 1000000). A `stream` call holds its place while its
    /// body arrives; the cap at run time is the lower of this value and the route cap minus 1 (1 at a route cap of 1).
    #[arg(long, value_name = "N", value_parser = count())]
    pub route_stream_calls: Option<usize>,
    /// The time of the body of a `stream` route before its rate counts, in ms (default 30000; at most 600000).
    #[arg(long, value_name = "MS", value_parser = millis())]
    pub route_stream_grace_ms: Option<u64>,
    /// The lowest rate of the body of a `stream` route after the grace, in bytes per second (default 16384; at most
    /// 1073741824). The rate counts in the last window of the grace's length. A slower body ends with 408 and frees the
    /// place of its call.
    #[arg(long, value_name = "BYTES", value_parser = rate())]
    pub route_stream_min_bytes_per_second: Option<u64>,
    /// A range of addresses (CIDR, for example 10.0.0.0/8) that `fetch` may reach though it is not public. Give the
    /// flag again for each range (default: none).
    #[arg(long, value_name = "CIDR", value_parser = cidr())]
    pub fetch_allow_cidr: Vec<IpNet>,
    /// The fetches in flight for one call (default 8; at most 1000).
    #[arg(long, value_name = "N", value_parser = count())]
    pub fetch_calls: Option<usize>,
    /// The fetch connections in the process (default 256; at most 100000).
    #[arg(long, value_name = "N", value_parser = count())]
    pub fetch_connections: Option<usize>,
}

/// Fills `$self.$field` from the key `$key`, when no flag gave it, with the range of its flag.
macro_rules! fill {
    ($flags:ident, $layers:ident, $registry:ident, $filled:ident, $field:ident, $key:literal, $flag:literal, $min:expr, $max:expr) => {
        if $flags.$field.is_none()
            && let Some((value, source)) = crate::serve_settings::whole($layers, $registry, $key, $min, $max)?
        {
            $flags.$field = Some(value.try_into()?);
            $filled.0.insert($flag, source);
        }
    };
}

impl RouteFlags {
    /// Whether a flag gave the value of each key of routes and of `fetch`.
    fn given_keys(&self) -> [(bool, &'static str); 11] {
        [
            (self.route_calls.is_some(), "routes.calls"),
            (self.route_wait_ms.is_some(), "routes.waitMs"),
            (self.route_body_limit_mb.is_some(), "routes.bodyLimitMb"),
            (self.route_stream_limit_mb.is_some(), "routes.streamLimitMb"),
            (self.route_stream_limit_ms.is_some(), "routes.streamLimitMs"),
            (self.route_stream_calls.is_some(), "routes.streamCalls"),
            (self.route_stream_grace_ms.is_some(), "routes.streamGraceMs"),
            (self.route_stream_min_bytes_per_second.is_some(), "routes.streamMinBytesPerSecond"),
            (!self.fetch_allow_cidr.is_empty(), "fetch.allowCidr"),
            (self.fetch_calls.is_some(), "fetch.calls"),
            (self.fetch_connections.is_some(), "fetch.connections"),
        ]
    }

    /// Fills each field that no flag gave from the layers, as [`ServerCodeFlags::fill_from`] does, with the largest value
    /// of its flag (checked later by [`ServerCodeFlags::settings_with_sources`], which names the source).
    fn fill_from(&mut self, layers: &Layers, registry: &Registry, filled: &mut FilledFrom) -> anyhow::Result<()> {
        let this = self;
        let size = u64::MAX;
        fill!(this, layers, registry, filled, route_calls, "routes.calls", "--route-calls", 1, size);
        fill!(this, layers, registry, filled, route_wait_ms, "routes.waitMs", "--route-wait-ms", 1, size);
        fill!(this, layers, registry, filled, route_body_limit_mb, "routes.bodyLimitMb", "--route-body-limit-mb", 1, size);
        fill!(this, layers, registry, filled, route_stream_limit_mb, "routes.streamLimitMb", "--route-stream-limit-mb", 1, size);
        fill!(this, layers, registry, filled, route_stream_limit_ms, "routes.streamLimitMs", "--route-stream-limit-ms", 1, size);
        fill!(this, layers, registry, filled, route_stream_calls, "routes.streamCalls", "--route-stream-calls", 1, size);
        fill!(this, layers, registry, filled, route_stream_grace_ms, "routes.streamGraceMs", "--route-stream-grace-ms", 1, size);
        fill!(
            this,
            layers,
            registry,
            filled,
            route_stream_min_bytes_per_second,
            "routes.streamMinBytesPerSecond",
            "--route-stream-min-bytes-per-second",
            1,
            size
        );
        fill!(this, layers, registry, filled, fetch_calls, "fetch.calls", "--fetch-calls", 1, size);
        fill!(this, layers, registry, filled, fetch_connections, "fetch.connections", "--fetch-connections", 1, size);
        if this.fetch_allow_cidr.is_empty()
            && let Some((ranges, source)) = ranges_from(layers, registry, "fetch.allowCidr")?
        {
            this.fetch_allow_cidr = ranges;
            filled.0.insert("--fetch-allow-cidr", source);
        }
        Ok(())
    }
}

/// The ranges of a key of a list kind from the layers (a list, or one text with the ranges between commas); `None`
/// when no layer has the key. Each range has the rule of `--fetch-allow-cidr`.
pub(crate) fn ranges_from(layers: &Layers, registry: &Registry, key: &str) -> anyhow::Result<Option<(Vec<IpNet>, Source)>> {
    let Some((raw, source)) = layers.raw(registry, key) else { return Ok(None) };
    let Raw::Texts(texts) = raw else { bail!("the setting {key} ({}): must be a list of texts", source.describe(key)) };
    let parse = cidr();
    let ranges = texts
        .iter()
        .flat_map(|text| text.split(','))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| parse(text).map_err(|failure| anyhow::anyhow!("the setting {key} ({}): {failure}", source.describe(key))))
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(Some((ranges, source)))
}

/// The addresses that a range of `--fetch-allow-cidr` must not open by chance, with their kind: server code that reaches
/// them can read the secrets of the host (the metadata service gives the credentials of the machine).
const SENSITIVE_ADDRESSES: [(&str, &str); 7] = [
    ("127.0.0.0/8", "loopback"),
    ("::1/128", "loopback"),
    ("169.254.0.0/16", "link-local"),
    ("fe80::/10", "link-local"),
    ("169.254.169.254/32", "cloud metadata"),
    ("100.100.100.200/32", "cloud metadata"),
    ("fd00:ec2::254/128", "cloud metadata"),
];

/// The parser of a range: `<address>/<prefix length>`. A prefix of 0 bits (`0.0.0.0/0`, `::/0`) opens each address, so the
/// parser refuses it.
fn cidr() -> impl Fn(&str) -> Result<IpNet, String> + Clone + Send + Sync + 'static {
    |text| {
        let range = text
            .parse::<IpNet>()
            .map_err(|_| format!("`{text}` is not a range of addresses: write it as <address>/<bits>, for example 10.0.0.0/8"))?;
        if range.prefix_len() == 0 {
            return Err(format!("`{text}` opens every address, also loopback and the metadata service: name the ranges that you need"));
        }
        Ok(range)
    }
}

/// The parser of a size or a count: at least 1.
fn count() -> clap::builder::RangedU64ValueParser<usize> {
    clap::builder::RangedU64ValueParser::<usize>::new().range(1..)
}

/// The parser of a time in ms: at least 1.
fn millis() -> clap::builder::RangedU64ValueParser<u64> {
    clap::builder::RangedU64ValueParser::<u64>::new().range(1..)
}

/// The parser of a rate in bytes per second: at least 1.
fn rate() -> clap::builder::RangedU64ValueParser<u64> {
    clap::builder::RangedU64ValueParser::<u64>::new().range(1..)
}

/// For each field that the layers filled: the flag, and the source of its value.
#[derive(Debug, Clone, Default)]
pub struct FilledFrom(pub BTreeMap<&'static str, Source>);

impl FilledFrom {
    /// `flag`, and `(from <source>)` after it when the layers gave its value.
    fn named(&self, flag: &str) -> String {
        match self.0.get(flag) {
            Some(source) => format!("{flag} (from {})", source.describe("")),
            None => flag.to_string(),
        }
    }
}

impl ServerCodeFlags {
    /// Fills each field that no flag gave from the layers (the env, the `.env` file, the configuration file), with the
    /// range of its flag. It returns the flag and the source of each field that it filled.
    ///
    /// # Errors
    ///
    /// A value that is not a whole number in the range of its flag, or a list for a key of one value; the message
    /// names the key and its source.
    pub fn fill_from(&mut self, layers: &Layers, registry: &Registry) -> anyhow::Result<FilledFrom> {
        let mut filled = FilledFrom::default();
        let this = self;
        let size = u64::MAX;
        fill!(this, layers, registry, filled, write_runtimes, "serverCode.writeRuntimes", "--write-runtimes", 1, size);
        fill!(this, layers, registry, filled, shared_threads, "serverCode.sharedThreads", "--shared-threads", 1, size);
        fill!(this, layers, registry, filled, runtime_memory_mb, "serverCode.runtimeMemoryMb", "--runtime-memory-mb", 1, size);
        fill!(this, layers, registry, filled, shared_call_memory_mb, "serverCode.sharedCallMemoryMb", "--shared-call-memory-mb", 1, size);
        fill!(
            this,
            layers,
            registry,
            filled,
            shared_thread_memory_mb,
            "serverCode.sharedThreadMemoryMb",
            "--shared-thread-memory-mb",
            1,
            size
        );
        fill!(this, layers, registry, filled, call_memory_max_mb, "serverCode.callMemoryMaxMb", "--call-memory-max-mb", 1, size);
        fill!(this, layers, registry, filled, loaded_memory_max_mb, "serverCode.loadedMemoryMaxMb", "--loaded-memory-max-mb", 1, size);
        fill!(this, layers, registry, filled, shared_turn_limit_ms, "serverCode.sharedTurnLimitMs", "--shared-turn-limit-ms", 1, size);
        fill!(this, layers, registry, filled, shared_idle_runtimes, "serverCode.sharedIdleRuntimes", "--shared-idle-runtimes", 0, size);
        fill!(this, layers, registry, filled, server_sessions, "serverCode.serverSessions", "--server-sessions", 1, size);
        fill!(
            this,
            layers,
            registry,
            filled,
            after_hook_concurrency,
            "serverCode.afterHookConcurrency",
            "--after-hook-concurrency",
            1,
            size
        );
        fill!(this, layers, registry, filled, runtime_load_limit_ms, "serverCode.runtimeLoadLimitMs", "--runtime-load-limit-ms", 1, size);
        fill!(this, layers, registry, filled, hook_limit_ms, "serverCode.hookLimitMs", "--hook-limit-ms", 1, size);
        fill!(
            this,
            layers,
            registry,
            filled,
            before_commit_limit_ms,
            "serverCode.beforeCommitLimitMs",
            "--before-commit-limit-ms",
            1,
            size
        );
        fill!(
            this,
            layers,
            registry,
            filled,
            transaction_hook_limit_ms,
            "serverCode.transactionHookLimitMs",
            "--transaction-hook-limit-ms",
            1,
            size
        );
        fill!(this, layers, registry, filled, hook_wall_limit_ms, "serverCode.hookWallLimitMs", "--hook-wall-limit-ms", 1, size);
        fill!(this, layers, registry, filled, guard_limit_ms, "serverCode.guardLimitMs", "--guard-limit-ms", 1, size);
        fill!(this, layers, registry, filled, call_limit_ms, "serverCode.callLimitMs", "--call-limit-ms", 1, size);
        fill!(this, layers, registry, filled, call_wall_limit_ms, "serverCode.callWallLimitMs", "--call-wall-limit-ms", 1, size);
        fill!(this, layers, registry, filled, transaction_limit_ms, "serverCode.transactionLimitMs", "--transaction-limit-ms", 1, size);
        fill!(
            this,
            layers,
            registry,
            filled,
            transaction_wall_limit_ms,
            "serverCode.transactionWallLimitMs",
            "--transaction-wall-limit-ms",
            1,
            size
        );
        fill!(
            this,
            layers,
            registry,
            filled,
            migration_step_limit_ms,
            "serverCode.migrationStepLimitMs",
            "--migration-step-limit-ms",
            1,
            size
        );
        fill!(this, layers, registry, filled, read_hold_max_ms, "serverCode.readHoldMaxMs", "--read-hold-max-ms", 1, size);
        fill!(this, layers, registry, filled, hook_depth, "serverCode.hookDepth", "--hook-depth", 1, u64::from(u8::MAX));
        fill!(this, layers, registry, filled, runtime_queue_limit, "serverCode.runtimeQueueLimit", "--runtime-queue-limit", 1, size);
        fill!(this, layers, registry, filled, runtime_queue_wait_ms, "serverCode.runtimeQueueWaitMs", "--runtime-queue-wait-ms", 1, size);
        fill!(this, layers, registry, filled, after_hook_backlog, "serverCode.afterHookBacklog", "--after-hook-backlog", 1, size);
        fill!(this, layers, registry, filled, job_concurrency, "serverCode.jobConcurrency", "--job-concurrency", 1, size);
        fill!(
            this,
            layers,
            registry,
            filled,
            job_attempts,
            "serverCode.jobAttempts",
            "--job-attempts",
            1,
            u64::from(ferrobase_js::MAX_JOB_ATTEMPTS)
        );
        fill!(this, layers, registry, filled, job_retry_base_ms, "serverCode.jobRetryBaseMs", "--job-retry-base-ms", 1, size);
        fill!(this, layers, registry, filled, job_retry_max_ms, "serverCode.jobRetryMaxMs", "--job-retry-max-ms", 1, size);
        fill!(
            this,
            layers,
            registry,
            filled,
            failed_job_retention_days,
            "serverCode.failedJobRetentionDays",
            "--failed-job-retention-days",
            1,
            u64::from(u32::MAX)
        );
        fill!(this, layers, registry, filled, writes_max_change_bytes, "writes.maxChangeBytes", "--writes-max-change-bytes", 1, size);
        fill!(this, layers, registry, filled, writes_drain_chunk_rows, "writes.drainChunkRows", "--writes-drain-chunk-rows", 1, size);
        this.routes.fill_from(layers, registry, &mut filled)?;
        Ok(filled)
    }

    /// The key of each field that a flag gave.
    #[must_use]
    pub fn given_keys(&self) -> Vec<&'static str> {
        let given = [
            (self.write_runtimes.is_some(), "serverCode.writeRuntimes"),
            (self.shared_threads.is_some(), "serverCode.sharedThreads"),
            (self.runtime_memory_mb.is_some(), "serverCode.runtimeMemoryMb"),
            (self.shared_call_memory_mb.is_some(), "serverCode.sharedCallMemoryMb"),
            (self.shared_thread_memory_mb.is_some(), "serverCode.sharedThreadMemoryMb"),
            (self.call_memory_max_mb.is_some(), "serverCode.callMemoryMaxMb"),
            (self.loaded_memory_max_mb.is_some(), "serverCode.loadedMemoryMaxMb"),
            (self.shared_turn_limit_ms.is_some(), "serverCode.sharedTurnLimitMs"),
            (self.shared_idle_runtimes.is_some(), "serverCode.sharedIdleRuntimes"),
            (self.server_sessions.is_some(), "serverCode.serverSessions"),
            (self.after_hook_concurrency.is_some(), "serverCode.afterHookConcurrency"),
            (self.runtime_load_limit_ms.is_some(), "serverCode.runtimeLoadLimitMs"),
            (self.hook_limit_ms.is_some(), "serverCode.hookLimitMs"),
            (self.before_commit_limit_ms.is_some(), "serverCode.beforeCommitLimitMs"),
            (self.transaction_hook_limit_ms.is_some(), "serverCode.transactionHookLimitMs"),
            (self.hook_wall_limit_ms.is_some(), "serverCode.hookWallLimitMs"),
            (self.guard_limit_ms.is_some(), "serverCode.guardLimitMs"),
            (self.call_limit_ms.is_some(), "serverCode.callLimitMs"),
            (self.call_wall_limit_ms.is_some(), "serverCode.callWallLimitMs"),
            (self.transaction_limit_ms.is_some(), "serverCode.transactionLimitMs"),
            (self.transaction_wall_limit_ms.is_some(), "serverCode.transactionWallLimitMs"),
            (self.migration_step_limit_ms.is_some(), "serverCode.migrationStepLimitMs"),
            (self.read_hold_max_ms.is_some(), "serverCode.readHoldMaxMs"),
            (self.hook_depth.is_some(), "serverCode.hookDepth"),
            (self.runtime_queue_limit.is_some(), "serverCode.runtimeQueueLimit"),
            (self.runtime_queue_wait_ms.is_some(), "serverCode.runtimeQueueWaitMs"),
            (self.after_hook_backlog.is_some(), "serverCode.afterHookBacklog"),
            (self.job_concurrency.is_some(), "serverCode.jobConcurrency"),
            (self.job_attempts.is_some(), "serverCode.jobAttempts"),
            (self.job_retry_base_ms.is_some(), "serverCode.jobRetryBaseMs"),
            (self.job_retry_max_ms.is_some(), "serverCode.jobRetryMaxMs"),
            (self.failed_job_retention_days.is_some(), "serverCode.failedJobRetentionDays"),
            (self.writes_max_change_bytes.is_some(), "writes.maxChangeBytes"),
            (self.writes_drain_chunk_rows.is_some(), "writes.drainChunkRows"),
        ];
        let given = given.into_iter().chain(self.routes.given_keys());
        given.filter_map(|(is_given, key)| is_given.then_some(key)).collect()
    }

    /// The settings: each given value, and the default of each other one, which follows the given values.
    ///
    /// # Errors
    ///
    /// As [`ServerCodeFlags::settings_with_sources`].
    pub fn settings(&self) -> anyhow::Result<ServerCodeSettings> {
        self.settings_with_sources(&FilledFrom::default())
    }

    /// [`ServerCodeFlags::settings`], and a message that names a flag whose value `filled` has gets
    /// `(from <source>)` after the flag.
    ///
    /// # Errors
    ///
    /// A `--shared-thread-memory-mb` below `--shared-call-memory-mb`: a shared thread would have no place for a call. A
    /// `--shared-thread-memory-mb` below one place at `--loaded-memory-max-mb` (`ServerCodeSettings::check_place`). A
    /// `--job-retry-base-ms` above `--job-retry-max-ms` (the given values or their defaults): the first retry delay would
    /// be above the largest. A given count above its largest value (`MAX_WRITE_RUNTIMES` and the others); a derived one
    /// is clamped. A given `--server-sessions` that is not below `--write-runtimes`. A given `--hook-wall-limit-ms` below
    /// `--transaction-hook-limit-ms` (the given value or its default). A given `--transaction-wall-limit-ms` below
    /// `--transaction-limit-ms` (the given value or its default).
    pub fn settings_with_sources(&self, filled: &FilledFrom) -> anyhow::Result<ServerCodeSettings> {
        let settings = self.resolve();
        if settings.shared_thread_memory_mb < settings.shared_call_memory_mb {
            bail!(
                "{} ({}) is below {} ({}): a shared thread would have no place for a call",
                filled.named("--shared-thread-memory-mb"),
                settings.shared_thread_memory_mb,
                filled.named("--shared-call-memory-mb"),
                settings.shared_call_memory_mb
            );
        }
        settings.check_place(filled)?;
        // A raised call takes places of its thread by its memory (ruling 16 of user-sql-read): below the memory of one
        // call the maximum means nothing, and above the memory of the whole places of a thread no thread could run the
        // call (the check below).
        if settings.call_memory_max_mb < settings.shared_call_memory_mb {
            bail!(
                "{} ({}) is below {} ({}): the most memory of a call cannot be below the memory of a call",
                filled.named("--call-memory-max-mb"),
                settings.call_memory_max_mb,
                filled.named("--shared-call-memory-mb"),
                settings.shared_call_memory_mb
            );
        }
        // A call takes whole places: above the memory of the whole places of a thread, the call would need one place
        // more than the thread has.
        let whole_places_mb = settings.whole_places_mb();
        if settings.call_memory_max_mb > whole_places_mb {
            bail!(
                "{} ({}) is above the {} MiB of the whole places of {} ({}) in places of {} ({}): a shared thread would have no place for a call with that memory",
                filled.named("--call-memory-max-mb"),
                settings.call_memory_max_mb,
                whole_places_mb,
                filled.named("--shared-thread-memory-mb"),
                settings.shared_thread_memory_mb,
                filled.named("--shared-call-memory-mb"),
                settings.shared_call_memory_mb
            );
        }
        if settings.job_retry_base > settings.job_retry_max {
            bail!(
                "{} ({}) is above {} ({}): the first retry delay would be above the largest",
                filled.named("--job-retry-base-ms"),
                settings.job_retry_base.as_millis(),
                filled.named("--job-retry-max-ms"),
                settings.job_retry_max.as_millis()
            );
        }
        // Each count has a largest value (spec 13): a larger job concurrency panicked in the semaphore of the runner
        // (review 6 of 3a, item 2). A given value above it is refused; a default that follows other values is clamped
        // to it in `resolve` (review 7 of 3a, item 5).
        let counts = [
            ("--write-runtimes", self.write_runtimes, MAX_WRITE_RUNTIMES),
            ("--shared-threads", self.shared_threads, MAX_SHARED_THREADS),
            ("--shared-idle-runtimes", self.shared_idle_runtimes, MAX_IDLE_RUNTIMES),
            ("--after-hook-concurrency", self.after_hook_concurrency, MAX_AFTER_HOOK_CONCURRENCY),
            ("--runtime-queue-limit", self.runtime_queue_limit, MAX_RUNTIME_QUEUE_LIMIT),
            ("--after-hook-backlog", self.after_hook_backlog, MAX_AFTER_HOOK_BACKLOG),
            ("--job-concurrency", self.job_concurrency, MAX_JOB_CONCURRENCY),
            ("--route-calls", self.routes.route_calls, MAX_ROUTE_CALLS),
            ("--route-body-limit-mb", self.routes.route_body_limit_mb, MAX_ROUTE_BODY_LIMIT_MB),
            ("--route-stream-limit-mb", self.routes.route_stream_limit_mb, MAX_ROUTE_STREAM_LIMIT_MB),
            ("--route-stream-calls", self.routes.route_stream_calls, MAX_ROUTE_CALLS),
            ("--fetch-calls", self.routes.fetch_calls, MAX_FETCH_CALLS),
            ("--fetch-connections", self.routes.fetch_connections, MAX_FETCH_CONNECTIONS),
        ];
        for (flag, value, largest) in counts {
            if let Some(value) = value
                && value > largest
            {
                bail!("{} ({value}) is above its largest value, {largest}", filled.named(flag));
            }
        }
        let times = [
            ("--route-wait-ms", self.routes.route_wait_ms, MAX_ROUTE_WAIT_MS),
            ("--route-stream-limit-ms", self.routes.route_stream_limit_ms, MAX_ROUTE_STREAM_LIMIT_MS),
            ("--route-stream-grace-ms", self.routes.route_stream_grace_ms, MAX_ROUTE_STREAM_GRACE_MS),
            ("--route-stream-min-bytes-per-second", self.routes.route_stream_min_bytes_per_second, MAX_ROUTE_STREAM_MIN_RATE),
        ];
        for (flag, value, largest) in times {
            if let Some(value) = value
                && value > largest
            {
                bail!("{} ({value}) is above its largest value, {largest}", filled.named(flag));
            }
        }
        // A backstop below the CPU limit would end a transaction before its CPU budget does (G112).
        if settings.transaction_wall_limit < settings.transaction_limit {
            bail!(
                "{} ({}) is below {} ({}): the wall limit of a transaction cannot be below the transaction limit",
                filled.named("--transaction-wall-limit-ms"),
                settings.transaction_wall_limit.as_millis(),
                filled.named("--transaction-limit-ms"),
                settings.transaction_limit.as_millis()
            );
        }
        // The wall limit for hooks is a backstop beside the CPU limits: below the transaction limit for hooks it would
        // end a batch before the CPU budget does (ruling 5 of lane hook-limit-cpu). The default equals it.
        if settings.hook_wall_limit < settings.transaction_hook_limit {
            bail!(
                "{} ({}) is below {} ({}): the wall limit for hooks cannot be below the transaction limit for hooks",
                filled.named("--hook-wall-limit-ms"),
                settings.hook_wall_limit.as_millis(),
                filled.named("--transaction-hook-limit-ms"),
                settings.transaction_hook_limit.as_millis()
            );
        }
        // The wall backstop of the call limit is beside the CPU limit: below it, it would end a call before the CPU
        // budget does (ruling 16 of g88). The default is three call limits.
        if settings.call_wall_limit < settings.call_limit {
            bail!(
                "{} ({}) is below {} ({}): the wall limit of a call cannot be below the call limit",
                filled.named("--call-wall-limit-ms"),
                settings.call_wall_limit.as_millis(),
                filled.named("--call-limit-ms"),
                settings.call_limit.as_millis()
            );
        }
        // One write runtime always stays free of server sessions, for the sessions of client batches (review 6 of 3a,
        // item 4). The default is below `--write-runtimes` (0 for one write runtime); only a given value can be at or
        // above it (the ruling of review 7 of 3a, item 6).
        if self.server_sessions.is_some() && settings.server_sessions >= settings.write_runtimes {
            bail!(
                "{} ({}) is not below {} ({}): one write runtime must stay free for the writes of clients",
                filled.named("--server-sessions"),
                settings.server_sessions,
                filled.named("--write-runtimes"),
                settings.write_runtimes
            );
        }
        if settings.max_change_bytes < MIN_CHANGE_BYTES {
            bail!(
                "{} ({}) is below the smallest value of writes.maxChangeBytes, {MIN_CHANGE_BYTES}",
                filled.named("--writes-max-change-bytes"),
                settings.max_change_bytes
            );
        }
        Ok(settings)
    }

    /// The settings with no check. A default that follows other values is clamped to the largest value of its count.
    fn resolve(&self) -> ServerCodeSettings {
        let cores = std::thread::available_parallelism().map_or(2, NonZero::get);
        let shared_threads = self.shared_threads.unwrap_or_else(|| (cores / 4).clamp(1, MAX_SHARED_THREADS));
        let write_runtimes = self.write_runtimes.unwrap_or_else(|| cores.saturating_sub(shared_threads).clamp(2, MAX_WRITE_RUNTIMES));
        let shared_call_memory_mb = self.shared_call_memory_mb.unwrap_or(16);
        let shared_thread_memory_mb = self.shared_thread_memory_mb.unwrap_or(2048);
        let places = places_of_thread(shared_thread_memory_mb, shared_call_memory_mb);
        let ms = |given: Option<u64>, default: u64| Duration::from_millis(given.unwrap_or(default));
        let routes = &self.routes;
        let route_calls = routes.route_calls.unwrap_or_else(|| (shared_threads.saturating_mul(places) / 2).clamp(1, MAX_ROUTE_CALLS));
        ServerCodeSettings {
            write_runtimes,
            shared_threads,
            runtime_memory_mb: self.runtime_memory_mb.unwrap_or(128),
            shared_call_memory_mb,
            shared_thread_memory_mb,
            // The default stays between the memory of a call and of the whole places of a thread; only a given value can
            // be outside.
            call_memory_max_mb: self.call_memory_max_mb.unwrap_or_else(|| {
                DEFAULT_CALL_MEMORY_MAX_MB.min(whole_places(shared_thread_memory_mb, shared_call_memory_mb)).max(shared_call_memory_mb)
            }),
            loaded_memory_max_mb: self.loaded_memory_max_mb.unwrap_or(DEFAULT_LOADED_MEMORY_MAX_MB),
            shared_turn_limit: ms(self.shared_turn_limit_ms, 1000),
            shared_idle_runtimes: self.shared_idle_runtimes.unwrap_or(DEFAULT_IDLE_RUNTIMES),
            // Only `dev` and `test-server` set it, after the resolve.
            always_reuse_runtimes: false,
            server_sessions: self.server_sessions.unwrap_or_else(|| ferrobase_js::default_server_sessions(write_runtimes)),
            after_hook_concurrency: self
                .after_hook_concurrency
                .unwrap_or_else(|| ferrobase_js::default_after_calls(shared_threads, places).min(MAX_AFTER_HOOK_CONCURRENCY)),
            runtime_load_limit: ms(self.runtime_load_limit_ms, 5000),
            hook_limit: ms(self.hook_limit_ms, 100),
            before_commit_limit: ms(self.before_commit_limit_ms, 100),
            transaction_hook_limit: ms(self.transaction_hook_limit_ms, 5000),
            // Ruling 5 of lane hook-limit-cpu: the default follows the transaction limit for hooks, so that the worst hold
            // of the writer does not grow.
            hook_wall_limit: self
                .hook_wall_limit_ms
                .map_or_else(|| ferrobase_data::hook_wall_default(ms(self.transaction_hook_limit_ms, 5000)), Duration::from_millis),
            guard_limit: ms(self.guard_limit_ms, 100),
            call_limit: ms(self.call_limit_ms, 10_000),
            // Ruling 16 of g88: the default is three call limits (saturating), as the wall backstop of the load limit.
            call_wall_limit: self
                .call_wall_limit_ms
                .map_or_else(|| ferrobase_data::call_backstop(ms(self.call_limit_ms, 10_000)), Duration::from_millis),
            transaction_limit: ms(self.transaction_limit_ms, 1000),
            transaction_wall_limit: self
                .transaction_wall_limit_ms
                .map_or_else(|| ferrobase_data::transaction_wall_default(ms(self.transaction_limit_ms, 1000)), Duration::from_millis),
            migration_step_limit: ms(self.migration_step_limit_ms, 600_000),
            read_hold_max: ms(self.read_hold_max_ms, 600_000),
            hook_depth: self.hook_depth.unwrap_or(8),
            runtime_queue_limit: self.runtime_queue_limit.unwrap_or(1000),
            runtime_queue_wait: ms(self.runtime_queue_wait_ms, 5000),
            after_hook_backlog: self.after_hook_backlog.unwrap_or(10_000),
            job_concurrency: self.job_concurrency.unwrap_or_else(|| shared_threads.saturating_mul(4).clamp(1, MAX_JOB_CONCURRENCY)),
            job_attempts: self.job_attempts.unwrap_or(5),
            job_retry_base: ms(self.job_retry_base_ms, 10_000),
            job_retry_max: ms(self.job_retry_max_ms, 3_600_000),
            failed_job_retention: Duration::from_secs(u64::from(self.failed_job_retention_days.unwrap_or(7)) * 24 * 3600),
            route_calls,
            route_wait: ms(routes.route_wait_ms, 5000),
            route_body_limit_mb: routes.route_body_limit_mb.unwrap_or(1),
            route_stream_limit_mb: routes.route_stream_limit_mb.unwrap_or(1024),
            route_stream_limit: ms(routes.route_stream_limit_ms, 600_000),
            // Never more than the route calls: the value in use, which `config show` and the start name. The threads clamp
            // it again to the route cap of the loaded size.
            route_stream_calls: routes.route_stream_calls.unwrap_or(ferrobase_js::DEFAULT_STREAM_CALLS).min(route_calls),
            route_stream_grace: routes.route_stream_grace_ms.map_or(crate::routes_http::DEFAULT_STREAM_GRACE, Duration::from_millis),
            route_stream_min_rate: routes.route_stream_min_bytes_per_second.unwrap_or(crate::routes_http::DEFAULT_STREAM_MIN_RATE),
            fetch_allow_cidr: routes.fetch_allow_cidr.clone(),
            fetch_calls: routes.fetch_calls.unwrap_or(8),
            fetch_connections: routes.fetch_connections.unwrap_or(256),
            // `serve` resolves them from the layers after these settings (`ListenerSettings::resolve`).
            listeners: crate::listener_settings::ListenerSettings::default(),
            public_url: None,
            development: false,
            max_change_bytes: self.writes_max_change_bytes.unwrap_or(ferrobase_data::DEFAULT_MAX_CHANGE_BYTES),
            drain_chunk_rows: self
                .writes_drain_chunk_rows
                .map_or(ferrobase_data::DEFAULT_DRAIN_CHUNK_ROWS, |rows| usize::try_from(rows).unwrap_or(usize::MAX)),
        }
    }
}

/// The values of `serve --log-format`: `text` (one line for each event) or `json` (one object for each event, with
/// the current span and the span list).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum LogFormat {
    /// One line for each event, and a line when a span closes.
    #[default]
    Text,
    /// One JSON object for each event, with the current span and the span list.
    Json,
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_IDLE_RUNTIMES, MAX_AFTER_HOOK_CONCURRENCY, MAX_IDLE_RUNTIMES, ServerCodeFlags};

    /// The value of `const <name> = <n>` in `client/src/testing.ts` (`_` separators allowed).
    fn client_bound(text: &str, name: &str) -> usize {
        let prefix = format!("const {name} = ");
        let line = text.lines().find_map(|line| line.trim().strip_prefix(&prefix)).unwrap_or_else(|| panic!("no {prefix} in testing.ts"));
        line.trim().replace('_', "").parse().unwrap_or_else(|_| panic!("{name} of testing.ts is not a number: {line}"))
    }

    /// The bounds that `startServer` of `client/src/testing.ts` checks are copies of the bounds of the binary: the two do
    /// not drift apart (g105 Task 9).
    #[test]
    fn the_bounds_of_start_server_are_those_of_the_binary() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../client/src/testing.ts");
        let text = std::fs::read_to_string(path).unwrap_or_else(|error| panic!("cannot read {path}: {error}"));
        assert_eq!(client_bound(&text, "MAX_IDLE_RUNTIMES"), MAX_IDLE_RUNTIMES, "MAX_IDLE_RUNTIMES");
        assert_eq!(client_bound(&text, "MAX_AFTER_HOOK_CONCURRENCY"), MAX_AFTER_HOOK_CONCURRENCY, "MAX_AFTER_HOOK_CONCURRENCY");
    }

    fn flags(idle: Option<usize>) -> ServerCodeFlags {
        ServerCodeFlags { shared_idle_runtimes: idle, ..ServerCodeFlags::default() }
    }

    /// Owner ruling 2 of g105: the pool keeps 2 idle runtimes on each shared thread when no value is given; a given
    /// value, also 0, wins.
    #[test]
    fn idle_runtimes_default_is_two_and_a_given_value_wins() {
        assert_eq!(DEFAULT_IDLE_RUNTIMES, 2);
        assert_eq!(flags(None).resolve().pool().idle_runtimes, 2);
        assert_eq!(flags(Some(0)).resolve().pool().idle_runtimes, 0, "a given 0 wins");
        assert_eq!(flags(Some(3)).resolve().pool().idle_runtimes, 3);
    }

    /// The controller ruling of the g105 fix wave: the default of the library (`PoolSettings::default()`) is the default
    /// of the binary, for the idle runtimes and for the `after` runs at one time.
    #[test]
    fn library_pool_default_equals_binary_default() {
        let library = ferrobase_js::PoolSettings::default();
        let binary = ServerCodeFlags { shared_threads: Some(library.shared_threads), ..ServerCodeFlags::default() }.resolve().pool();
        assert_eq!(library.places_of_a_thread(), binary.places_of_a_thread(), "the same places, so after_calls compares");
        assert_eq!(library.idle_runtimes, binary.idle_runtimes, "idle runtimes");
        assert_eq!(library.after_calls, binary.after_calls, "after runs at one time");
    }
}
