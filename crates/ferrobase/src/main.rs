//! The `ferrobase` command: `build` builds an app, `build-native` builds its React Native bundle,
//! `fingerprint` prints the runtime fingerprint of its native binary, `serve`
//! builds, migrates and serves it; `dev` serves it for development and builds it again when a file
//! changes; `migrate` writes, checks, lists and reverses migrations; `schema print`
//! prints a compiled schema; `types` writes the generated type files of the server code; `test e2e` builds the web app
//! one time and runs the Playwright of the app project on that build.
//!
//! Exit codes: 0 success, 1 failure, 2 a usage error (clap), 3 a change that needs a decision flag
//! (`migrate generate`). `build` and `build-native` print their result, also a failure, by their own
//! contract (see `ferrobase::build_command` and `ferrobase::build_native_command`).
use std::{io::Write, path::PathBuf, process::ExitCode};

use anyhow::{Context, bail};
use clap::{CommandFactory, Parser, Subcommand, error::ErrorKind};
use ferrobase::migrate::{self, DecisionFlags, GenerateArgs, Outcome};
use ferrobase_sync::limits::AllowedOrigin;

#[derive(Parser)]
#[command(version, about = "The Ferrobase server framework")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build the web app and the server bundle (server/<package>.js, never served) into a directory, and build and
    /// check the schemas and the server code.
    ///
    /// Stdout holds only the result: the output path, or with --json one JSON object (the fields of
    /// build.json, and `out`, `durationMs`, `peakMemoryBytes`, `warnings`, `reactCompiler`). Progress, warnings,
    /// the React Compiler lines and errors in text go to stderr. Exit 0: built. Exit 1: failed; with --json stdout
    /// holds `{"error": {code, message, file?, line?, column?}}` and, when there are more errors, `errors` (at most
    /// 20) and `omittedErrors`, then `warnings` (when there are some) and, when React Compiler ran,
    /// `reactCompiler`. A file that React Compiler cannot compile is a warning, not a failure. Exit 2: a usage
    /// error. The directory --out is replaced only when the build succeeds, and only when it is empty, absent or
    /// an earlier build. The build never reads vite.config.ts.
    Build {
        /// The app directory.
        #[arg(long)]
        app: PathBuf,
        /// The output directory: absent, empty, or an earlier Ferrobase build.
        #[arg(long)]
        out: PathBuf,
        /// Build the package set of this data directory (the base set of the app and the operator packages of its
        /// database) for an org of a shard, as `serve` builds it into <data>/build: with the same options and, for the
        /// same values, the same build id. The settings are those of the open of the org: --set, --env-file,
        /// <data>/.env, <data>/ferrobase.toml and the app's package.json, never the environment of this process; they
        /// give the manager roles and the public env values (FERROBASE_PUBLIC_*). build.json records the inputs of the
        /// set, and the open of the org refuses a build of other inputs (prebuilt_mismatch). No server may hold the data
        /// directory: the build holds its lock. As a start, the build fills the npm store from the lockfile of the
        /// database and makes the directory private.
        #[arg(long, value_name = "DIR", conflicts_with_all = ["source_maps", "no_minify", "no_react_compiler"])]
        data: Option<PathBuf>,
        /// With --data: a setting of the supervisor, as the `set` of the open of the org. Any number of times.
        #[arg(long = "set", value_name = "KEY=VALUE", value_parser = parse_set, requires = "data")]
        set: Vec<(String, String)>,
        /// With --data: the env file of the supervisor (mode 0600), as the `envFile` of the open of the org.
        #[arg(long, value_name = "FILE", requires = "data")]
        env_file: Option<PathBuf>,
        /// With --data: build also when the data directory has an extended ACL (macOS), as for `serve`.
        #[arg(long, requires = "data")]
        allow_acl: bool,
        /// Write the source maps to this directory (they are not in --out, and the files have no
        /// sourceMappingURL comment). Without it, no source maps are written.
        #[arg(long, value_name = "DIR")]
        source_maps: Option<PathBuf>,
        /// Do not minify the JavaScript and the CSS.
        #[arg(long)]
        no_minify: bool,
        /// A soft memory limit in MB (1 MB is 1,048,576 bytes), checked by sampling the resident size of the
        /// process every 50 ms: the build stops with the code memory_limit and the output is as it was. A
        /// build can pass the limit between two samples. The platform must give a resident size (Unix).
        #[arg(long, value_name = "MB", value_parser = clap::value_parser!(u64).range(1..))]
        max_memory: Option<u64>,
        /// Stop the whole build after this many seconds (a decimal is allowed; 0 is no limit) with the code
        /// time_limit; the output is as it was. The build runs in its own task, so the limit also fires during a
        /// long step (build code in QuickJS has its own limits, too). A step that is still running when the
        /// limit is reported ends alone and never changes the output.
        #[arg(long, value_name = "SECONDS", default_value_t = ferrobase::build_command::DEFAULT_TIME_LIMIT_SECONDS, value_parser = parse_seconds)]
        time_limit: f64,
        /// Print the result, or the error, as one JSON object on stdout.
        #[arg(long)]
        json: bool,
        /// Do not run React Compiler. The key "ferrobase": { "reactCompiler": false } of package.json does the
        /// same for each command.
        #[arg(long)]
        no_react_compiler: bool,
        /// Keep the output of React Compiler for each file in this directory, and read it in the next build. The
        /// directory must be outside --out and outside the app's sources. Protect it as you protect the source. A
        /// relative path starts at the current directory, not at --app.
        #[arg(long, value_name = "DIR")]
        cache: Option<PathBuf>,
        /// The limit of the check load of the server code in one runtime, in ms, as the flag of `serve`. Without it,
        /// the default of the setting serverCode.runtimeLoadLimitMs applies. A test setup on a loaded machine can
        /// give a larger value.
        #[arg(long, value_name = "MS", value_parser = clap::value_parser!(u64).range(1..))]
        runtime_load_limit_ms: Option<u64>,
        /// The most loaded size of the server code in one runtime, in MiB, for the check load, as the flag of `serve`.
        /// Without it, the check has serverCode.loadedMemoryMaxMb of the layers of --data, or its default.
        #[arg(long, value_name = "MB", value_parser = clap::value_parser!(u64).range(1..))]
        loaded_memory_max_mb: Option<u64>,
    },
    /// Build the React Native bundle of the app for iOS or Android into a directory.
    ///
    /// The directory gets `bundle.hbc` (Hermes bytecode from the compiler that this binary embeds) or, with
    /// --plain-js, `bundle.js`; the assets; and `native.json`. Stdout holds only the result: the output path,
    /// or with --json one JSON object `{bundleId, platform, bytecodeVersion, files, warnings, reactCompiler}`.
    /// Warnings, the React Compiler lines and errors in text go to stderr. Exit 0: built. Exit 1: failed; with
    /// --json stdout holds `{"error": {code, message, file?, line?, column?}}` and, when there are more errors,
    /// `errors` and `omittedErrors`, then `warnings` (when there are some) and, when React Compiler ran,
    /// `reactCompiler`. Exit 2: a usage error, or bytecode asked of a binary with no Hermes compiler. The
    /// directory --out is replaced only when the build succeeds, and only when it is empty, absent or an earlier
    /// native build.
    BuildNative {
        /// The app directory.
        #[arg(long)]
        app: PathBuf,
        /// The platform: ios or android.
        #[arg(long, value_parser = parse_platform)]
        platform: ferrobase_build::Platform,
        /// The output directory: absent, empty, or an earlier native build.
        #[arg(long)]
        out: PathBuf,
        /// Do not minify the bundle.
        #[arg(long)]
        no_minify: bool,
        /// Write plain JavaScript (`bundle.js`), not Hermes bytecode.
        #[arg(long)]
        plain_js: bool,
        /// A fingerprint of the app's native code: written to native.json and part of the bundle id.
        #[arg(long, value_name = "TEXT")]
        fingerprint: Option<String>,
        /// Stop the whole build after this many seconds (a decimal is allowed; 0 is no limit) with the code
        /// time_limit; the output is as it was, and a running Hermes compiler is killed. As for `build`.
        #[arg(long, value_name = "SECONDS", default_value_t = ferrobase::build_command::DEFAULT_TIME_LIMIT_SECONDS, value_parser = parse_seconds)]
        time_limit: f64,
        /// Print the result, or the error, as one JSON object on stdout.
        #[arg(long)]
        json: bool,
        /// A test setting: run this Hermes compiler, not the embedded one.
        #[arg(long, value_name = "PATH", hide = true, conflicts_with = "plain_js")]
        hermesc: Option<PathBuf>,
        /// Do not run React Compiler. The key "ferrobase": { "reactCompiler": false } of package.json does the
        /// same for each command.
        #[arg(long)]
        no_react_compiler: bool,
        /// Keep the output of React Compiler for each file in this directory, and read it in the next build. The
        /// directory must be outside --out and outside the app's sources. Protect it as you protect the source. A
        /// relative path starts at the current directory, not at --app.
        #[arg(long, value_name = "DIR")]
        cache: Option<PathBuf>,
    },
    /// Print the runtime fingerprint of the app's native binary for iOS or Android.
    ///
    /// The fingerprint is a hash of what the binary's native code depends on: the Hermes bytecode version
    /// of this binary's compiler, React Native and Hermes, each autolinked package with native code for the
    /// platform, vite.config.ts and the files that package.json lists in `ferrobase.nativeFiles.<platform>`.
    /// Stdout holds only the result: the fingerprint, or with --json one JSON object `{fingerprint,
    /// platform, bytecodeVersion, inputs, packages}`. Errors in text go to stderr. Exit 0: done. Exit 1:
    /// failed; with --json stdout holds `{"error": {code, message, file?}}`. Exit 2: a usage error.
    Fingerprint {
        /// The app directory.
        #[arg(long)]
        app: PathBuf,
        /// The platform: ios or android.
        #[arg(long, value_parser = parse_platform)]
        platform: ferrobase_build::Platform,
        /// The build configuration of the binary. A debug iOS binary links every One feature group, so it has
        /// another value than a release binary and reads no ios/one-link-set.json.
        #[arg(long, value_enum, default_value_t = ferrobase::fingerprint_command::Configuration::Release)]
        configuration: ferrobase::fingerprint_command::Configuration,
        /// Print the result, or the error, as one JSON object on stdout.
        #[arg(long)]
        json: bool,
    },
    /// Build, migrate and serve the app.
    Serve {
        #[arg(long)]
        app: PathBuf,
        #[arg(long)]
        data: PathBuf,
        /// The port of the server (default 8080; key http.port).
        #[arg(long)]
        port: Option<u16>,
        /// The public URL: the origin that users type, with no path, such as https://app.example.com. Required
        /// (here or as FERROBASE_HTTP_PUBLIC_URL). Mail links, the cookie rule and the token issuer use it, and a
        /// socket from this origin is let in.
        #[arg(long, value_name = "URL")]
        public_url: Option<String>,
        /// A proxy whose X-Forwarded-For the server reads, and that may send a session over plain HTTP (it ends TLS in
        /// front of the server), as a CIDR range (10.0.0.0/8). Any number of times.
        #[arg(long = "trusted-proxy", value_name = "CIDR")]
        trusted_proxy: Vec<String>,
        /// The .env file of the start-time settings; the default is <data>/.env when it exists. Its mode must be
        /// 0600, and it must be outside the app and the prebuilt directory.
        #[arg(long, value_name = "PATH")]
        env_file: Option<PathBuf>,
        /// The configuration file (TOML); the default is <data>/ferrobase.toml when it exists. Its mode must not let
        /// the group or others write it. It holds no secret.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// A setting, such as --set auth.otp.enabled=true. Any number of times. A flag wins over the
        /// environment, the .env file, the configuration file and package.json. No secret here.
        #[arg(long = "set", value_name = "KEY=VALUE", value_parser = parse_set)]
        set: Vec<(String, String)>,
        /// Start also when the data directory, `db/` or a key file has an extended ACL (macOS), which can let other
        /// users read what the modes keep private.
        #[arg(long)]
        allow_acl: bool,
        /// Serve source maps at /assets/*.map. The maps hold the source text of every bundled client module:
        /// that text becomes public to everyone who can reach the server. Off by default. Not with --prebuilt
        /// (the maps of a prebuilt directory are those that its build.json lists).
        #[arg(long, conflicts_with = "prebuilt")]
        source_maps: bool,
        /// Serve the web app and load the server bundle from this directory (made by `ferrobase build`) and build
        /// none into it. --app is still read for the schema and the migrations.
        /// The directory must match its
        /// build.json exactly, or the server does not start. The server writes nothing there. Without it, the
        /// build goes to <data>/build.
        #[arg(long, value_name = "DIR")]
        prebuilt: Option<PathBuf>,
        /// Run the downgrade of this package at start when the data directory has a newer version of it than the app (or
        /// this binary, for a Rust package) gives: the downs come from the migration ledger, after a backup, and the data
        /// that they drop is lost (the log lists it). Without it such a start stops with package_ahead. Any number of
        /// times.
        #[arg(long = "allow-downgrade", value_name = "NAME")]
        allow_downgrade: Vec<String>,
        /// Uninstall this package at start when the app no longer has it: its tables and its rows go, after a backup.
        /// Without it such a start stops with package_removed. Any number of times.
        #[arg(long = "allow-uninstall", value_name = "NAME")]
        allow_uninstall: Vec<String>,
        /// Keep the record of a deleted row this many days (at least 1). A client that was offline longer
        /// gets full snapshots when it reconnects, not only the changes.
        #[arg(long, value_name = "DAYS", value_parser = clap::value_parser!(u32).range(1..))]
        tombstone_retention_days: Option<u32>,
        /// Keep the key of a write this many days (at least 1). A write that a client sends again after
        /// this time runs again; it must be longer than any time in which a client sends a write again.
        #[arg(long, value_name = "DAYS", value_parser = clap::value_parser!(u32).range(1..))]
        write_key_retention_days: Option<u32>,
        /// Let web pages of this origin open the sync socket, in addition to localhost, 127.0.0.1 and [::1]
        /// on any port. An origin is a scheme (http or https), a host and an optional port, such as
        /// https://app.example.com: no path, no wildcard. A request with no Origin header (not a browser) is always let in.
        /// Any number of times.
        #[arg(long, value_name = "ORIGIN", value_parser = parse_origin)]
        allow_origin: Vec<String>,
        /// The most sync connections in all. A new connection beyond it gets HTTP 503.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        max_connections: Option<u32>,
        /// The most sync connections of one user. A hello beyond it gets the error too_many_connections and the
        /// socket closes with code 1013.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        max_connections_per_user: Option<u32>,
        /// The most sync sockets that the server closes at once: each sends its close frame (at most 500 ms) or reads
        /// and drops the rest of a frame over the limit (at most 2 s) after it stopped counting in the connection
        /// limits. One past it is dropped at once, and its client can see a reset with no close code.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        max_closing_sockets: Option<u32>,
        /// A test setting: the time between the WebSocket pings of the server, in ms.
        #[arg(long, value_name = "MS", hide = true, value_parser = clap::value_parser!(u64).range(1..))]
        ping_interval_ms: Option<u64>,
        /// A test setting: a connection that sent no frame for this long closes with code 4000, in ms.
        #[arg(long, value_name = "MS", hide = true, value_parser = clap::value_parser!(u64).range(1..))]
        idle_timeout_ms: Option<u64>,
        /// A test setting: a dirty live aggregate runs its query again when this time has passed since its
        /// last query, in ms (0 or more; 0 runs it at the first free turn of its connection).
        #[arg(long, value_name = "MS", hide = true)]
        aggregate_interval_ms: Option<u64>,
        /// A test setting: the most rows of a snapshot and the most entries of a delta, from 1 to the production limit
        /// 10 000 (`MAX_SNAPSHOT_ROWS`, `MAX_DELTA_ENTRIES`; a test pins that they are 10 000). 10 000 when left out.
        /// A test sets a small limit, so that it reaches the limit with a few rows.
        #[arg(long, value_name = "ROWS", hide = true, value_parser = clap::value_parser!(u64).range(1..=10_000))]
        row_limit: Option<u64>,
        /// The ceiling of the WAL file of the database, in MiB (at least 1). While a long read holds the WAL and the
        /// file grows above it, the server stops the reads that run (a client sends them again), and SQLite cuts the
        /// file back to it.
        #[arg(long, value_name = "MB", value_parser = clap::value_parser!(u64).range(1..))]
        wal_ceiling_mb: Option<u64>,
        /// The most calls of one connection that have no answer yet (1 to 1000). A call beyond it gets `too_many_calls`.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=1000))]
        rpc_max_in_flight: Option<u32>,
        /// The limits of channels: the subscriptions of a connection, the size of a message, the publish rate and the
        /// queue of a connection.
        #[command(flatten)]
        channels: ferrobase::channel_settings::ChannelFlags,
        /// The convert service: the workers and their limits.
        #[command(flatten)]
        convert: ferrobase::convert_settings::ConvertGiven,
        /// The limits of Yjs documents (`yjs.*`). Boxed, as the flags of server code: 22 options.
        #[command(flatten)]
        yjs: Box<ferrobase::yjs_settings::YjsFlags>,
        /// The limits of server code: the runtimes, the hooks and the jobs. Boxed: 25 options in place make the other
        /// commands as large.
        #[command(flatten)]
        server_code: Box<ferrobase::ServerCodeFlags>,
        /// The binds and the limits of the listeners (`listeners.*`). Boxed, as the flags of server code.
        #[command(flatten)]
        listeners: Box<ferrobase::listener_settings::ListenerFlags>,
        /// The format of the log on stderr: text (one line for each event) or json (one object for each event, with
        /// the current span and the span list). The ready line on stdout does not change.
        #[arg(long, value_enum, default_value_t = ferrobase::LogFormat::Text)]
        log_format: ferrobase::LogFormat,
        /// A test setting (feature `test-support`): after the database opened, the start waits for a line on stdin.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true)]
        test_hold_start: bool,
        /// A test setting (feature `test-support`): after the ready line, a line on stdin makes the writer panic.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true)]
        test_kill_writer: bool,
        /// A test setting (feature `test-support`): the first Yjs append waits before its commit for a line on stdin.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true)]
        test_hold_yjs_append: bool,
        /// A test setting (feature `test-support`): no limit of a hook, a call or the queue comes by real time.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true)]
        test_held_limits: bool,
        /// A test setting (feature `test-support`): each job run waits before the end of its row, until a line on stdin.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true)]
        test_hold_job_ends: bool,
        /// A test setting (feature `test-support`): after a line `arm` on stdin, the next user's write whose guards ran
        /// waits after its guards, until another line.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true)]
        test_hold_after_guards: bool,
        /// A test setting (feature `test-support`): the main thread panics at the stop signal.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true)]
        test_panic_at_stop: bool,
        /// A test setting (feature `test-support`): the PEM roots of the ACME client, in place of the system roots.
        #[cfg(feature = "test-support")]
        #[arg(long, value_name = "PATH", hide = true)]
        test_acme_root: Option<PathBuf>,
        /// A test setting (feature `test-support`): the limit of class L for the package listeners, in place of 600.
        #[cfg(feature = "test-support")]
        #[arg(long, value_name = "N", hide = true)]
        test_listen_limit: Option<u32>,
        /// Build the native bundle of the app for this platform (ios or android) at start, with the Hermes compiler of
        /// this binary, and release it to the update store. Any number of times. An iOS bundle is imported only when
        /// the store has the link-set record of its fingerprint (`ferrobase ota register`).
        #[arg(long = "native", value_name = "PLATFORM", value_parser = parse_platform)]
        native: Vec<ferrobase_build::Platform>,
        /// The channel of the releases of --native and --prebuilt-native: [a-z][a-z0-9-]{0,31}.
        #[arg(long, value_name = "NAME", default_value = ferrobase::ota::DEFAULT_CHANNEL, value_parser = parse_channel)]
        native_channel: ferrobase::ota::Channel,
        /// Release this native bundle (an output of `build-native --fingerprint`) at start, and build none for its
        /// platform. Any number of times, one directory for each platform. The directory must verify, or the server does
        /// not start.
        #[arg(long = "prebuilt-native", value_name = "DIR")]
        prebuilt_native: Vec<PathBuf>,
        /// A test setting: an update of the store that is plain JavaScript is served (a phone runs bytecode).
        #[arg(long, hide = true)]
        ota_allow_plain_js: bool,
    },
    /// Serve the app for the tests of the app (`@ferrobase/client/testing` starts it).
    ///
    /// It is `serve` on 127.0.0.1 with a free port, a temporary data directory that it makes and removes at its end (there
    /// is no option for a data directory), a clock that tests move, and the control routes below `/_test/`: they
    /// answer only a loopback peer that sends JSON to this server's own host, with the control token in the header
    /// x-ferrobase-control. Stdout has one ready line, `{"event":"ready","url":...,"buildId":...,"controlToken":...}`,
    /// with "listeners" (the port of each JS listener) for an app with JS listeners, "seed" ("day", "startMs",
    /// "utcOffsetMinutes", "env", "key") for an app with a seed, and "setupToken" while no superuser exists. The two
    /// tokens are on stdout only, not on stderr. It stops at the end of its stdin, at SIGTERM and at SIGINT.
    TestServer {
        /// The app directory.
        #[arg(long)]
        app: PathBuf,
        /// Serve the web app and load the server bundle from this directory (made by `ferrobase build`), and build none.
        #[arg(long, value_name = "DIR")]
        prebuilt: Option<PathBuf>,
        /// The seed environment: a name of 1 to 32 characters (a to z, 0 to 9, -), the first one a letter. An app with a
        /// seed starts with the snapshot of this environment. Default: the setting seed.env, else test.
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
        /// A proxy whose X-Forwarded-For the server reads, and that may send a session over plain HTTP (it ends TLS in
        /// front of the server), as a CIDR range (10.0.0.0/8). Any number of times. `@ferrobase/client/testing` passes
        /// `127.0.0.1/32` for `startServer({ trustProxy: true })`.
        #[arg(long = "trusted-proxy", value_name = "CIDR")]
        trusted_proxy: Vec<String>,
        /// The limits of routes and of `fetch`, as for `serve`.
        #[command(flatten)]
        routes: ferrobase::RouteFlags,
        /// The wall time of one call of a route, a function, a function rule, an `after` hook or a job step, in ms, as
        /// for `serve` (default: three times serverCode.callLimitMs; it cannot be below it).
        #[arg(long, value_name = "MS", value_parser = clap::value_parser!(u64).range(1..))]
        call_wall_limit_ms: Option<u64>,
        /// The binds and the limits of the listeners, as for `serve`. Each JS listener that no --listen names is bound on
        /// 127.0.0.1 with a free port; the ready line gives its port.
        #[command(flatten)]
        listeners: ferrobase::listener_settings::ListenerFlags,
        /// For the tests of Ferrobase: a lower decode limit of Yjs updates (1 to 1000000), and so a lower step budget.
        #[arg(long, hide = true, value_name = "N")]
        test_yjs_max_structs: Option<usize>,
        /// Each shared thread keeps every runtime of a call that ended clean, and gives it to the next call: a fault of
        /// server code that depends on module state shows at once. A dev and test setting; `serve` has no such flag.
        #[arg(long)]
        always_reuse_runtimes: bool,
        /// A setting, such as --set seed.clock=2026-03-15. Any number of times. A flag wins over the environment and
        /// package.json. In auth.urls.reset, verify, emailChange, invite, setup and oauthReturn a leading {origin} is
        /// http://127.0.0.1:<port> of this server, such as --set 'auth.urls.invite={origin}/invite#token={token}'.
        /// test-server sets mail.*, push.*, tls.*, http.publicUrl and listeners.* itself: --set of one is refused.
        /// The auth throttles (spec 14.2) are held by default; --set test.throttles=on counts them as serve does.
        #[arg(long = "set", value_name = "KEY=VALUE", value_parser = parse_set)]
        set: Vec<(String, String)>,
    },
    /// Run the tests of the app.
    Test {
        #[command(subcommand)]
        command: TestCommand,
    },
    /// Serve the app for development, and build it again when a file changes.
    ///
    /// The server listens on 127.0.0.1 only. It watches the app's files, builds only what changed, keeps the web
    /// output in memory (nothing goes into the app directory or into <data>/web), and sends the change to each open
    /// page: a component change is a hot update with React Fast Refresh (the state of the page stays), a style change
    /// swaps the stylesheet, and other changes reload the page. A change of server code or of a schema starts the
    /// backend again in the process. It is for development only: it serves the source text of the app. Each client
    /// signs in, as with `serve`: make the users with `ferrobase auth create-user --data <data>` (also while dev runs,
    /// through the control socket). Stdout has one JSON line for each event (ready, built, failed, backend, applied); the
    /// log goes to stderr. A build error of the app does not stop the server. SIGINT and SIGTERM stop it in order (the
    /// sockets close and the database stops): exit 130 or 143. A second signal exits at once with the same code.
    /// Exit 1: a failure at start that is no build error of the app (a locked data directory, a port in use), or a
    /// stop that failed. Exit 2: a usage error.
    #[command(subcommand_negates_reqs = true, args_conflicts_with_subcommands = true)]
    Dev {
        #[command(subcommand)]
        command: Option<DevCommand>,
        #[command(flatten)]
        run: DevRunArgs,
    },
    /// Serve many orgs in one process, for a supervisor (plan 9-1). The shard holds no list of orgs: the supervisor opens
    /// and closes each org over the config socket (HTTP/1.1 over a Unix socket: POST /shard/open, POST /shard/close,
    /// GET /shard/orgs, GET /shard/stats, POST /org/read-only, POST /org/snapshot, GET /org/events, POST /org/control). The
    /// HTTP socket takes the requests of the orgs (one Ferrobase-Org header each); the listener socket takes the
    /// connections of the listeners of their Rust packages (a FERROBASE-ORG first line each). The directory of each socket
    /// must exist with the mode 0700 and belong to the user of the shard; each socket gets the mode 0600. With
    /// --supervisor-gid and --supervisor-uid (both or neither), the directory must have the mode 0710 and the supervisor
    /// group, each socket gets the mode 0660 and that group, and the config socket takes only the uid of the shard and the
    /// supervisor uid. When the three sockets accept,
    /// stdout has one ready line, `{"event":"ready","configSocket":…,"httpSocket":…,"listenSocket":…}`. SIGTERM and SIGINT
    /// close each org in order, then exit 0. Exit 70: the stop of an org failed, the writer of an org died, or the kept
    /// runtimes of all orgs passed shard.maxKeptRuntimes. Exit 1: a failure at start. The lines of the shard itself (with
    /// no org) go to stderr, and to the Sentry of the shard when FERROBASE_LOG_SENTRY_DSN is in its environment.
    Shard {
        /// The path of the config socket.
        #[arg(long, value_name = "PATH")]
        config_socket: PathBuf,
        /// The path of the HTTP socket.
        #[arg(long, value_name = "PATH")]
        http_socket: PathBuf,
        /// The path of the listener socket.
        #[arg(long, value_name = "PATH")]
        listen_socket: PathBuf,
        /// A setting of the shard: a key shard.* (shard.maxOrgs, shard.maxKeptRuntimes, shard.memoryMb, shard.org.*), or
        /// log.sentry.environment or log.sentry.sampleRate of the Sentry of the shard.
        #[arg(long = "set", value_name = "KEY=VALUE", value_parser = parse_set)]
        set: Vec<(String, String)>,
        /// The group of a supervisor that runs as another user (give --supervisor-uid too): the socket directory must
        /// have the mode 0710 and this group, and each socket gets the mode 0660 and this group.
        #[arg(long, value_name = "GID")]
        supervisor_gid: Option<u32>,
        /// The uid of a supervisor that runs as another user (give --supervisor-gid too): the config socket takes
        /// connections of this uid and of the uid of the shard only.
        #[arg(long, value_name = "UID")]
        supervisor_uid: Option<u32>,
        /// Each boot of an org logs `org_boot_held` and waits for a line on stdin.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true)]
        test_hold_boot: bool,
        /// After each open, the engine of the org counts this many kept runtimes.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true, default_value_t = 0)]
        test_kept_at_open: usize,
        /// Each boot of the org of this name panics.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true, value_name = "ORG")]
        test_panic_boot: Option<String>,
        /// Each close of the org of this name panics after its instance closed.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true, value_name = "ORG")]
        test_panic_close: Option<String>,
        /// The answer of each `/shard/close` waits for the stop of the shard, and a moment more.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true)]
        test_late_close_answer: bool,
    },
    /// Write, check, list and reverse migrations.
    Migrate {
        #[command(subcommand)]
        command: MigrateCommand,
    },
    /// List the installed packages of a data directory, and check the packages of an app.
    Package {
        #[command(subcommand)]
        command: PackageCommand,
    },
    /// Write the generated type files of the server code of each package: packages/<name>/server/ferrobase-env.d.ts
    /// (the schemas for the declarations of `ferrobase:server`) and packages/<name>/server/ferrobase-fields.ts (the
    /// field references of each collection). Run it after a change of a schema.ts.
    ///
    /// The command writes only a file whose content differs, and only for a package that has a server/ directory.
    /// Stdout holds each path that it wrote, one on each line; nothing when the files were current. Exit 0: done.
    /// Exit 1: the app does not load, or a file cannot be written. Exit 2: a usage error.
    Types {
        /// The app directory.
        #[arg(long)]
        app: PathBuf,
    },
    /// Print a compiled schema.
    Schema {
        #[command(subcommand)]
        command: SchemaCommand,
    },
    /// Work on a data directory that no server holds.
    Data {
        #[command(subcommand)]
        command: DataCommand,
    },
    /// Change users, sessions, keys and org settings. Through the control socket when a server runs on --data, else
    /// directly under the lock of the data directory. A secret comes from stdin. Exit 0: done. Exit 1: an error; with
    /// --json stdout holds {"ok": false, "error": {code, message}}. Exit 2: a usage error.
    Auth {
        #[command(subcommand)]
        command: ferrobase::auth_command::AuthCommand,
    },
    /// The settings of a start: each key with its value and the source of the value. A command here changes nothing
    /// on disk. A secret is named with its source, never shown. Exit 0: done. Exit 1: `error:` on stderr; with --json
    /// stdout holds {"ok": false, "error": {code, message}}. Exit 2: a usage error.
    Config {
        #[command(subcommand)]
        command: ferrobase::config_command::ConfigCommand,
    },
    /// Print the lines of the log database of --data (`<data>/db/logs.sqlite`, written by `serve`): the newest --limit
    /// lines that match, oldest first. --level is the lowest level (error, warn, info, debug, trace); --since is `30s`,
    /// `15m`, `2h`, `7d` or an RFC 3339 time; --grep is a plain text in the message or the fields. It works beside a
    /// running server, and it makes and changes nothing. Control characters are printed escaped. Exit 0: done, also with
    /// no line. Exit 1: `error:` on stderr (no log database, a file that others can read, a bad --since); with --json
    /// stdout holds {"ok": false, "error": {code, message}}. Exit 2: a usage error.
    Logs(ferrobase::logs_command::LogsArgs),
    /// Over-the-air updates of native apps: the update store of a data directory. Each command takes only the lock
    /// of the store, so it works beside a running server. Exit 0: one result line, or with --json one JSON object.
    /// Exit 1: `error:` on stderr; with --json stdout holds `{"error": {code, message}}`. Exit 2: a usage error.
    Ota {
        #[command(subcommand)]
        command: OtaCommand,
    },
    /// The blobs of files. Each command runs only with no server on --data.
    Files {
        #[command(subcommand)]
        command: FilesCommand,
    },
    /// Backup sets of a deployment: its database (a consistent copy while the server goes on), its blobs (a pool that
    /// sets share) and the files of the registered backup parts. The target is `backup.target`: a directory (`backup.dir`,
    /// not encrypted) or an S3 bucket (each object encrypted with FERROBASE_BACKUP_KEY). A set counts only after its
    /// seal. A backup key and an S3 secret are read from the environment (or the .env file) and are never printed. Exit
    /// 0: done. Exit 1: an error; with --json stdout holds {"ok": false, "error": {code, message}}. Exit 2: a usage error.
    Backup {
        #[command(subcommand)]
        command: BackupCli,
    },
    /// Push devices of a running server, through its control socket (with no server: exit 1, `server_not_running`). No
    /// output shows a device token. Exit 0: done. Exit 1: an error; with --json stdout holds {"ok": false, "error":
    /// {code, message}}. Exit 2: a usage error.
    Push {
        #[command(subcommand)]
        command: PushCli,
    },
    /// Use an app server over the network as a user: sign in, read and write records, call functions, send files.
    /// `ferrobase remote --help` lists the commands. stdout holds the result only; with --json it holds exactly one JSON
    /// document, also for an error: {"error": {code, message, hint, status, requestId}}. Exit 0: success. 1: a
    /// failure. 2: a usage error. 3: a decision flag is needed. 4: not signed in. 5: not allowed. 6: not found. 7:
    /// refused. 8: not available, try again later. 9: the result is not known.
    #[command(disable_help_flag = true)]
    Remote {
        /// The arguments of the remote command. `ferrobase_remote::run` parses them, so that a usage error with --json
        /// is one JSON document too.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// The worker process of the document converter. `main` runs it before it parses anything (see
    /// `ferrobase_convert::worker`), so this variant exists only to keep the command out of `--help` and to make a stray
    /// parse of it no error.
    #[command(hide = true)]
    ConvertWorker,
    /// Run the seeds of the app on a data directory. A directory with no database gets the seeded rows (a failed run leaves
    /// it with none); a directory with a database gets an in-place run that sets back the rows and the users that a seed
    /// owns, deletes the seeded rows that no seed writes now, and touches no row that a person made. When a server runs
    /// on the directory, the run goes through its control socket and the command waits for its end. A database that no
    /// `ferrobase dev` run marked needs --production-seed. A database with a migration that is not applied is refused:
    /// start `serve` first. Exit 0: done. Exit 1: an error (a failed in-place run is partly re-seeded: run it again).
    /// Exit 2: a usage error.
    Seed {
        /// The data directory.
        #[arg(long)]
        data: PathBuf,
        /// The app directory.
        #[arg(long)]
        app: PathBuf,
        /// The environment: a name of 1 to 32 characters (a to z, 0 to 9, -), the first one a letter. Default: the setting
        /// seed.env, else dev.
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
        /// Seed a database that `ferrobase dev` did not make. The run logs one `production_seed` warning.
        #[arg(long)]
        production_seed: bool,
        /// The call limit and the turn limit of a seed, in ms (1 to 86,400,000). Default: the setting seed.limitMs, else
        /// 600,000.
        #[arg(long, value_name = "MS", value_parser = clap::value_parser!(u64).range(1..=86_400_000))]
        seed_limit_ms: Option<u64>,
        /// Print the report as one JSON document.
        #[arg(long)]
        json: bool,
        /// A test setting (feature `test-support`): no hook limit, call limit or turn limit of the seed comes by real time.
        #[cfg(feature = "test-support")]
        #[arg(long, hide = true)]
        test_held_limits: bool,
    },
}

#[derive(Subcommand)]
enum PushCli {
    /// List the devices of a user. Stdout holds one line for each device: `<id>  <platform>  <environment>  <bundle>
    /// seen <RFC 3339 time>  [disabled <reason>]`; with --json `{devices: [...]}`.
    Devices {
        /// A user id or an email.
        #[arg(long)]
        user: String,
        /// The data directory.
        #[arg(long)]
        data: PathBuf,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Remove a device. Stdout holds `removed` or `no such device`; with --json `{removed}`.
    Remove {
        /// The id of the device.
        id: String,
        /// The data directory.
        #[arg(long)]
        data: PathBuf,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Send a test push to the devices of a user. Stdout holds `sent N, failed N, disabled N`; with --json `{sent,
    /// failed, disabled}`.
    Test {
        /// A user id or an email.
        #[arg(long)]
        user: String,
        /// The title (default `Test`).
        #[arg(long)]
        title: Option<String>,
        /// The text (default `A test push from ferrobase`).
        #[arg(long)]
        body: Option<String>,
        /// The data directory.
        #[arg(long)]
        data: PathBuf,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Show the last 100 captured pushes, the oldest first (the transport `capture`; none with `send`). Stdout holds one
    /// line for each push: `<RFC 3339 time>  <platform>  <device>  <payload JSON>`; with --json `{transport, pushes}`.
    Captured {
        /// The data directory.
        #[arg(long)]
        data: PathBuf,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
}

impl PushCli {
    /// The data directory, `--json` and the command.
    fn into_parts(self) -> (PathBuf, bool, ferrobase::push_command::PushCommand) {
        use ferrobase::push_command::PushCommand;
        match self {
            PushCli::Devices { user, data, json } => (data, json, PushCommand::Devices { user }),
            PushCli::Remove { id, data, json } => (data, json, PushCommand::Remove { id }),
            PushCli::Test { user, title, body, data, json } => (data, json, PushCommand::Test { user, title, body }),
            PushCli::Captured { data, json } => (data, json, PushCommand::Captured),
        }
    }
}

#[derive(Subcommand)]
enum BackupCli {
    /// Make one set now. Through the control socket when a server runs on --data; else directly under the lock of the
    /// data directory (it never does both). Stdout holds `set <id> (<kind>): <bytes> bytes, <n> blobs (<copied> copied,
    /// <present> present); pruned <m> sets`; with --json `{set, kind, target, blobsCopied, blobsPresent, bytes, pruned}`.
    /// A target belongs to one deployment (its backup owner id): the target of another deployment is refused.
    Now {
        /// The data directory.
        #[arg(long)]
        data: PathBuf,
        /// The configuration file (TOML) of the settings; the default is <data>/ferrobase.toml when it exists.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// The .env file of the settings; the default is <data>/.env when it exists.
        #[arg(long, value_name = "PATH")]
        env_file: Option<PathBuf>,
        /// The public URL of the server (as `serve --public-url`). Also FERROBASE_HTTP_PUBLIC_URL.
        #[arg(long, value_name = "URL")]
        public_url: Option<String>,
        /// The app directory, whose package.json gives settings.
        #[arg(long, value_name = "DIR")]
        app: Option<PathBuf>,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
    /// List the sealed sets of the target (--from target, the default) or of the sets before migrations (--from
    /// pre-migration). It reads the target only, writes nothing, and works beside a running server. A set that does not
    /// check is listed as damaged. Stdout holds one line for each set: `<id>  <kind>  <UTC time>  <bytes> bytes  <blobs>
    /// blobs`; with --json `{sets: [...]}`.
    List {
        /// The data directory.
        #[arg(long)]
        data: PathBuf,
        /// The place of the sets.
        #[arg(long, value_enum, default_value = "target")]
        from: ferrobase::backup_command::SetPlace,
        /// The configuration file (TOML) of the settings; the default is <data>/ferrobase.toml when it exists.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// The .env file of the settings; the default is <data>/.env when it exists.
        #[arg(long, value_name = "PATH")]
        env_file: Option<PathBuf>,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Put a set in a data directory that no server uses (a server is refused: `server_running`). Every hash of the set
    /// is checked before anything is replaced. The database gets a NEW database id and a NEW backup owner id, so the
    /// restored deployment must use another backup.dir or backup.s3.prefix than the old one. A database that exists in
    /// --data is refused unless --replace; with it the old database goes to <data>/replaced/<time>/ (never deleted). With
    /// or without --replace, an old <data>/backups goes there too. The blobs are added to <data>/files, and the restored
    /// database records no S3 files store (use files.store = local, or run `files migrate-store --to s3`). An S3 set is
    /// decrypted straight into <data>/restore/. secret.key and .env are not in a set: a restore with another
    /// master key loses each TOTP enrolment, recovery code, provider secret, stored configuration secret and app
    /// password, and the TLS certificates and the ACME account (the command
    /// prints this; `ferrobase auth reset-secrets --yes` starts again with a new key and deletes each app password). An S3 set needs
    /// FERROBASE_BACKUP_KEY and FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY in the environment.
    Restore {
        /// The id of the set (see `backup list`).
        set: String,
        /// The data directory.
        #[arg(long)]
        data: PathBuf,
        /// The place of the set.
        #[arg(long, value_enum, default_value = "target")]
        from: ferrobase::backup_command::SetPlace,
        /// Move an existing database aside to <data>/replaced/<time>/.
        #[arg(long)]
        replace: bool,
        /// The configuration file (TOML) of the settings; the default is <data>/ferrobase.toml when it exists.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// The .env file of the settings; the default is <data>/.env when it exists.
        #[arg(long, value_name = "PATH")]
        env_file: Option<PathBuf>,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Print a new backup key, `FERROBASE_BACKUP_KEY=<base64url of 32 random bytes>`, once on stdout. It is written
    /// nowhere else. Keep it apart from the backups: a lost key loses each S3 set.
    NewKey,
}

impl BackupCli {
    fn into_command(self) -> ferrobase::backup_command::BackupCommand {
        use ferrobase::backup_command::BackupCommand;
        match self {
            BackupCli::Now { data, config, env_file, public_url, app, json } => {
                BackupCommand::Now { data, config, env_file, public_url, app, json }
            }
            BackupCli::List { data, from, config, env_file, json } => BackupCommand::List { data, from, config, env_file, json },
            BackupCli::Restore { set, data, from, replace, config, env_file, json } => {
                BackupCommand::Restore { set, data, from, replace, config, env_file, json }
            }
            BackupCli::NewKey => BackupCommand::NewKey,
        }
    }
}

#[derive(Subcommand)]
enum FilesCommand {
    /// Copy each blob that a file row or a thumbnail row names to the other store (--to local or s3), check each copy
    /// (its size and its SHA-256 are read back from the target), and then record the new store. It runs only with no
    /// server: a running server is refused (`server_running`). It takes the lock of the data directory for the whole
    /// run. It never deletes a blob of either store, so the old store stays whole, and the operator removes it by hand.
    /// A failure stops at once and leaves the recorded store as it was; run the command again to copy the rest (a blob
    /// that the target has is read back and kept). Each copied blob and each blob that the target has already is read
    /// back in full: a copy to S3 doubles the transfer (S3 egress), and a run again reads the present blobs again. Only
    /// the blobs that a file row or a thumbnail row names are copied: the blobs of the trash stay in the old store, and
    /// a move back into a store that was not cleared keeps its stale blobs, which no trash row names (remove them by
    /// hand). A thumbnail whose blob the old store lost is dropped with a warning (it is made again at the next
    /// request); a lost blob of a file stops the copy. `--to s3` needs files.store = s3 and the files.s3 keys, and the
    /// secret files.s3.secretAccessKey; `--to local` from S3 needs the files.s3 keys of the store that holds the
    /// blobs. When the blobs are in the target already: exit 0 with `nothing to do`. After the copy, set files.store
    /// to the new store before the next start. Exit 0: done; stdout holds `copied <n>, present <m>`, with --json
    /// `{"copied", "present", "store"}`. Exit 1: an error on stderr; with --json stdout holds `{"ok": false, "error":
    /// {code, message}}`. Exit 2: a usage error.
    MigrateStore {
        /// The store that gets the blobs.
        #[arg(long, value_enum)]
        to: ferrobase::files_command::StoreTarget,
        /// The data directory of the server.
        #[arg(long)]
        data: PathBuf,
        /// The configuration file (TOML) of the settings; the default is <data>/ferrobase.toml when it exists.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// The .env file of the settings; the default is <data>/.env when it exists.
        #[arg(long, value_name = "PATH")]
        env_file: Option<PathBuf>,
        /// The public URL of the server (as `serve --public-url`). Also FERROBASE_HTTP_PUBLIC_URL.
        #[arg(long, value_name = "URL")]
        public_url: Option<String>,
        /// The app directory, whose package.json gives settings.
        #[arg(long, value_name = "DIR")]
        app: Option<PathBuf>,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum OtaCommand {
    /// Import a build-native output directory (--bundle) or take an update of the store (--id), and release it to
    /// the channel. --id moves an update from one channel to another.
    #[command(group = clap::ArgGroup::new("from").required(true).multiple(false))]
    Publish {
        #[arg(long)]
        data: PathBuf,
        /// A build-native output directory, built with --fingerprint.
        #[arg(long, group = "from")]
        bundle: Option<PathBuf>,
        /// An update id that the store holds.
        #[arg(long, group = "from")]
        id: Option<String>,
        /// The channel: [a-z][a-z0-9-]{0,31}.
        #[arg(long, default_value = ferrobase::ota::DEFAULT_CHANNEL, value_parser = parse_channel)]
        channel: ferrobase::ota::Channel,
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
        /// A test setting: take a plain JavaScript bundle (a phone runs bytecode).
        #[arg(long, hide = true)]
        allow_plain_js: bool,
    },
    /// A release rollback: the release before the current one (or --to) becomes the current one. --fingerprint is
    /// necessary only when the platform has more than one active fingerprint.
    Rollback {
        #[arg(long)]
        data: PathBuf,
        /// The platform: ios or android.
        #[arg(long, value_parser = parse_platform)]
        platform: ferrobase_build::Platform,
        /// The channel: [a-z][a-z0-9-]{0,31}.
        #[arg(long, default_value = ferrobase::ota::DEFAULT_CHANNEL, value_parser = parse_channel)]
        channel: ferrobase::ota::Channel,
        /// The fingerprint of the line: [0-9a-f]{20}.
        #[arg(long, value_parser = parse_fingerprint)]
        fingerprint: Option<String>,
        /// The update id of a release of the list.
        #[arg(long)]
        to: Option<String>,
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
    },
    /// Set a line inactive: a binary of that fingerprint gets no update.
    Retire {
        #[arg(long)]
        data: PathBuf,
        /// The platform: ios or android.
        #[arg(long, value_parser = parse_platform)]
        platform: ferrobase_build::Platform,
        /// The fingerprint of the line: [0-9a-f]{20}.
        #[arg(long, value_parser = parse_fingerprint)]
        fingerprint: String,
        /// The channel: [a-z][a-z0-9-]{0,31}.
        #[arg(long, default_value = ferrobase::ota::DEFAULT_CHANNEL, value_parser = parse_channel)]
        channel: ferrobase::ota::Channel,
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
    },
    /// Print the index: each channel, platform and fingerprint with its releases; `*` marks the current one.
    Status {
        #[arg(long)]
        data: PathBuf,
        /// Print the index as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Keep the link-set record of an iOS binary (the file that `ota embed` wrote for it) under its fingerprint. An
    /// iOS update is imported only when its fingerprint has a record and the record holds each group it uses.
    Register {
        #[arg(long)]
        data: PathBuf,
        /// The fingerprint of the binary: [0-9a-f]{20}.
        #[arg(long, value_parser = parse_fingerprint)]
        fingerprint: String,
        /// The record file: "all", or {"groups": [...], "frameworks": [...]}.
        #[arg(long)]
        record: PathBuf,
        /// Replace the record that the store has for this fingerprint (also one that does not read), with a warning
        /// and a line in <data>/ota/audit.log.
        #[arg(long)]
        replace: bool,
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
    },
    /// Write the launcher patch of One into <app>/patches/ and print the patchedDependencies lines for
    /// pnpm-workspace.yaml. With --check: exit 0 and `ok` when the installed One has the patch (or the app has no One),
    /// exit 1 with ota_patch_missing when it does not. Both warn (worklets_reload_crash) when the app's
    /// react-native-worklets is below 0.14.
    Patch {
        /// The app directory.
        #[arg(long)]
        app: PathBuf,
        /// Only check the installed One; write nothing.
        #[arg(long)]
        check: bool,
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
    },
    /// Print the embedded manifest of a bundle for the binary build: {"id","createdAt","runtimeVersion"} and a line
    /// feed. The installed One of the app must have the launcher patch. For an iOS bundle it also writes the binary's
    /// link-set record to --record-out: what the Release pod compiled (from ios/Pods), or "all" with --debug.
    Embed {
        /// The app directory.
        #[arg(long)]
        app: PathBuf,
        /// A build-native output directory, built with --fingerprint.
        #[arg(long)]
        bundle: PathBuf,
        /// The binary is a debug build: its pod compiles every group, so its record is "all" (iOS only).
        #[arg(long)]
        debug: bool,
        /// The file of the binary's link-set record (iOS only; `ota register --record` reads it).
        #[arg(long, value_name = "FILE")]
        record_out: Option<PathBuf>,
        /// Print an error as one JSON object (the manifest is the same).
        #[arg(long)]
        json: bool,
    },
}

/// The flags of `ferrobase dev` with no subcommand.
#[derive(clap::Args)]
struct DevRunArgs {
    /// The app directory.
    // `Option` with `required`: the derive reads these fields also when a subcommand is given, and
    // `subcommand_negates_reqs` lifts the requirement then.
    #[arg(long, required = true)]
    app: Option<PathBuf>,
    /// The data directory: the database and the React Compiler cache.
    #[arg(long, required = true)]
    data: Option<PathBuf>,
    /// The port on 127.0.0.1 (0 is a free port).
    #[arg(long, default_value_t = 8080)]
    port: u16,
    /// The public URL, as for `serve`. The default is the URL of the dev server, http://127.0.0.1:<port>.
    #[arg(long, value_name = "URL")]
    public_url: Option<String>,
    /// The .env file of the start-time settings, as for `serve`.
    #[arg(long, value_name = "PATH")]
    env_file: Option<PathBuf>,
    /// A start-time setting, as for `serve`. Any number of times.
    #[arg(long = "set", value_name = "KEY=VALUE", value_parser = parse_set)]
    set: Vec<(String, String)>,
    /// Start also when the data directory has an extended ACL (macOS), as for `serve`.
    #[arg(long)]
    allow_acl: bool,
    /// No React Fast Refresh: a JavaScript change gives a full reload of the page. A style change still gives a
    /// stylesheet update.
    #[arg(long)]
    no_fast_refresh: bool,
    /// Read the file system at an interval, for a file system that gives no change events.
    #[arg(long)]
    watch_poll: bool,
    /// Serve a native bundle of this platform (ios or android) to a React Native debug binary, beside
    /// the web page. Give it once for each platform. A stock binary asks on port 8081: start with `--port 8081`,
    /// or run `ferrobase dev device` for the running devices.
    #[arg(long, value_name = "ios|android", value_parser = parse_platform)]
    native: Vec<ferrobase_build::Platform>,
    /// Also listen on this address of the machine (a private IP address, never 0.0.0.0 and no IPv6 link-local), on the
    /// same port, for a phone on the LAN. Needs one or more devices. The listener serves phones only and answers 403 to each peer
    /// that is not a listed device.
    #[arg(long, value_name = "ADDRESS")]
    lan: Option<String>,
    /// A phone that the LAN listener answers (a private or link-local IP address). Give it once for each device, at
    /// most 16. Only with a LAN address.
    #[arg(long, value_name = "IP")]
    device: Vec<String>,
    /// Also serve HTTPS and WSS, beside each HTTP listener, with a certificate of the development CA of this user (made
    /// on first use). A phone or a browser trusts the CA after `ferrobase dev trust`, or after it installs the CA from
    /// the caUrl of the ready line. A debug binary still loads its bundle over HTTP.
    #[arg(long)]
    tls: bool,
    /// The port of each HTTPS listener (0 is a free port). Only with --tls.
    #[arg(long, value_name = "N", requires = "tls")]
    tls_port: Option<u16>,
    /// The limits of routes and of `fetch`, as for `serve`.
    #[command(flatten)]
    routes: ferrobase::RouteFlags,
    /// The wall time of one call of a route, a function, a function rule, an `after` hook or a job step, in ms, as for
    /// `serve` (default 30000: three times the call limit; it cannot be below the call limit, 10000).
    #[arg(long, value_name = "MS", value_parser = clap::value_parser!(u64).range(1..))]
    call_wall_limit_ms: Option<u64>,
    /// The binds and the limits of the listeners, as for `serve`. Each JS listener that no --listen names is bound on
    /// 127.0.0.1 with a free port, which the line listener_bound of the log gives; a restart keeps the port.
    #[command(flatten)]
    listeners: ferrobase::listener_settings::ListenerFlags,
    /// Each shared thread keeps every runtime of a call that ended clean, and gives it to the next call: a fault of
    /// server code that depends on module state shows at once. A dev and test setting; `serve` has no such flag.
    #[arg(long)]
    always_reuse_runtimes: bool,
    /// Seed the database at the start. An empty database gets the snapshot of the environment (made one time in
    /// <app>/.ferrobase/cache/seed); a database with data gets an in-place run of the seeds, which sets back the rows
    /// that a seed owns and touches no other row. A backend restart of the session does not seed again.
    #[arg(long)]
    seed: bool,
    /// The environment of the seed at the start (it needs the seed flag): a name of 1 to 32 characters (a to z, 0 to 9, -),
    /// the first one a letter. Default: the setting seed.env, else dev.
    #[arg(long, value_name = "NAME", requires = "seed")]
    env: Option<String>,
}

#[derive(Subcommand)]
enum TestCommand {
    /// Build the web app one time, then run the Playwright of the app project with that build.
    ///
    /// It runs `<app>/node_modules/.bin/playwright test` with the arguments after `--`, in the current directory, with
    /// FERROBASE_BIN (this binary), FERROBASE_APP (the app directory), FERROBASE_PREBUILT (the build) and
    /// FERROBASE_PREBUILT_APP (the realpath of the app of the build) in env, and
    /// with the stdin, stdout and stderr of this command, and with the TZ of the caller (the engine runs on UTC; with no
    /// TZ at the caller, Playwright gets none). It starts no server: the fixture of `@ferrobase/playwright`
    /// starts one test server for each worker, from the build. The build is in a private temporary directory, which the
    /// command removes after Playwright ended, also after a signal. A SIGTERM goes on to Playwright. A SIGINT does not:
    /// a Ctrl-C of a terminal reaches Playwright too, so a SIGINT to the pid of ferrobase alone does not stop
    /// Playwright. After each signal the command waits for Playwright. Exit: the code of Playwright, or 128 + the signal
    /// number when a signal ended Playwright; 1 when the build fails; 128 + the signal number after a signal during the
    /// build; 2 when the app project has no Playwright (install @playwright/test, or flashwright-test), or a usage
    /// error.
    E2e {
        /// The app directory: the app project, with the `node_modules` of Playwright.
        #[arg(long, default_value = ".")]
        app: PathBuf,
        /// The arguments of `playwright test`, after `--`, such as `-- -c e2e/playwright.config.ts --workers 2`.
        #[arg(last = true, value_name = "PLAYWRIGHT ARGS")]
        playwright: Vec<std::ffi::OsString>,
    },
}

#[derive(Subcommand)]
enum DevCommand {
    /// Set up each running device for the dev server, and end.
    ///
    /// For each Android device in the state `device` of `adb devices`: `adb reverse tcp:<port> tcp:<port>`. For each
    /// booted iOS simulator: `defaults write <bundle id> RCT_jsLocation localhost:<port>`. The bundle id is
    /// --ios-bundle-id, else the key `ferrobase.iosBundleId` of the `package.json` of --app; with neither, the
    /// simulators are skipped and the output says why. A program that is not installed (`adb`, `xcrun`) is no error
    /// for the other platform. Stdout has one line for each device, or with --json one object `{"devices": [...]}`.
    /// Exit 0: each action passed (also with no device). Exit 1: an action failed. Exit 2: a usage error.
    Device {
        /// The app directory, for the key `ferrobase.iosBundleId` of its package.json.
        #[arg(long)]
        app: Option<PathBuf>,
        /// The port of the running dev server.
        #[arg(long, default_value_t = 8080, value_parser = clap::value_parser!(u16).range(1..))]
        port: u16,
        /// Only the devices of this platform (ios or android). Give it once for each platform; the default is both.
        #[arg(long, value_name = "ios|android", value_parser = parse_platform)]
        platform: Vec<ferrobase_build::Platform>,
        /// The bundle id of the iOS app, for RCT_jsLocation.
        #[arg(long, value_name = "ID", value_parser = parse_bundle_id)]
        ios_bundle_id: Option<String>,
        /// Print one JSON object on stdout.
        #[arg(long)]
        json: bool,
    },
    /// Install the development CA in the TLS trust store of this computer and of the devices that you name, and end.
    ///
    /// Makes the CA when it does not exist (`FERROBASE_DEV_CA_DIR`, else the CA directory of this user). On macOS:
    /// `security add-trusted-cert -r trustRoot -p ssl -k <login keychain> ca.pem` (macOS asks for your password; the
    /// CA is trusted for TLS only). On Linux: prints the commands of Debian and Fedora and runs none (they need root).
    /// With none of --udid, --serial and --all-booted, only this computer changes. --udid <id>: that iOS simulator,
    /// `xcrun simctl keychain <udid> add-root-cert ca.pem`. --serial <id>: that Android device or emulator, `adb push`
    /// of ca.pem to Download, and the steps in the Settings app. Each of the two can be given more than once.
    /// WARNING: --all-booted adds each booted simulator and each running emulator to the named devices, also a
    /// simulator or an emulator that you use for something else. --remove takes the CA out of this computer and of
    /// the named Android devices, prints the command that erases the trust of a named simulator, and deletes the CA
    /// directory. Stdout has one line for each result, or with --json one object `{"devices": [...]}`. Exit 0: each
    /// step passed. Exit 1: a step failed. Exit 2: a usage error.
    Trust {
        /// Take the CA out, and delete the CA directory.
        #[arg(long)]
        remove: bool,
        /// The UDID of an iOS simulator that gets (or loses) the CA. Can be given more than once.
        #[arg(long, value_name = "ID", value_parser = parse_device_id)]
        udid: Vec<String>,
        /// The serial of an Android device or emulator that gets (or loses) the CA. Can be given more than once.
        #[arg(long, value_name = "ID", value_parser = parse_device_id)]
        serial: Vec<String>,
        /// Also each booted iOS simulator and each running Android emulator (WARNING: all of them).
        #[arg(long)]
        all_booted: bool,
        /// Print one JSON object on stdout.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum DataCommand {
    /// Write a new random database id. Every client then takes a full snapshot when it reconnects, as
    /// no session of the old id resumes. Use it after you restored the data directory from an older
    /// backup by hand: its sequence numbers go back, and a client could get a delta that misses
    /// changes. Refused while a server holds the data directory. Prints the old and the new id in hex.
    NewId {
        #[arg(long)]
        data: PathBuf,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Check or make again the search indexes, for an operator who changed the database with another tool. Without
    /// --check: makes every object of each index again from the schema of the app (the index, its tables and its
    /// triggers), fills it from the rows, and prints `reindexed <table>`. With --check: writes nothing, compares each
    /// index with the schema and with its rows, and prints `ok <table>` or `differs <table>: <reasons>`. An index that
    /// cannot be checked or made again prints `error <table>: <message>`, and the others go on. Exits with 1 when an
    /// index differs or has an error. Refused while a server holds the data directory.
    Reindex {
        #[arg(long)]
        app: PathBuf,
        #[arg(long)]
        data: PathBuf,
        /// Only the index of this collection (for example `notes/notes`).
        #[arg(long)]
        collection: Option<String>,
        /// Compare each index with the schema and with its rows, and change nothing.
        #[arg(long)]
        check: bool,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum MigrateCommand {
    /// Write the next migration of a package from the difference between its migrations and its
    /// schema.ts. Exit 0: written, or "no changes"; 1: an error; 3: the change needs a decision flag.
    Generate {
        #[arg(long)]
        app: PathBuf,
        #[arg(long)]
        package: String,
        /// The name of the migration: a-z, 0-9 and _.
        #[arg(long)]
        name: String,
        /// A collection or field that is now called otherwise; its data is kept.
        #[arg(long, value_name = "OLD:NEW")]
        rename: Vec<String>,
        /// A collection or field that may be removed with its data.
        #[arg(long, value_name = "PATH")]
        allow_drop: Vec<String>,
        /// The value (a JSON literal, or text) that the up step writes into the rows that need one.
        #[arg(long, value_name = "COLLECTION.FIELD=VALUE")]
        backfill: Vec<String>,
        /// A field whose type may change; the up step converts each value.
        #[arg(long, value_name = "COLLECTION.FIELD")]
        allow_cast: Vec<String>,
        /// A field whose type change may lose values.
        #[arg(long, value_name = "COLLECTION.FIELD")]
        allow_lossy: Vec<String>,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
        /// Print the file and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Exit 1 when the migrations and schema.ts of a package disagree, with the differences. Touches no database. For CI.
    Check {
        #[arg(long)]
        app: PathBuf,
        /// Check only this package.
        #[arg(long)]
        package: Option<String>,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
    /// List the applied and the pending migrations of each package. Reads the database beside a running server.
    Status {
        #[arg(long)]
        app: PathBuf,
        #[arg(long)]
        data: PathBuf,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Reverse the migrations of a package that come after --to. Refused while a server runs on the data directory.
    Down {
        #[arg(long)]
        app: PathBuf,
        #[arg(long)]
        data: PathBuf,
        #[arg(long)]
        package: String,
        /// The migration to keep as the last one applied (with or without .sql), or `none`.
        #[arg(long, value_name = "NAME|none")]
        to: String,
        /// Print one JSON document.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum PackageCommand {
    /// Print the installed packages that the database holds: name, kind, origin, version and source, and for a Rust package
    /// its state (`active` or `inactive`, with the keys that have no value). A running server gives the state that it
    /// decided; with no server the command computes it from the env, the `.env` file, the configuration file and the stored
    /// secrets (`stateSource` is then `offline`). Exit 1 when the data directory has no database.
    List {
        #[arg(long)]
        data: PathBuf,
        /// Print one JSON document: `{"packages": [{name, kind, origin, version, source, grants, state, missing, stateSource}]}`.
        #[arg(long)]
        json: bool,
    },
    /// Load the packages of an app with no database: each manifest, the check of the set and the order of the
    /// dependencies. Exit 0: the order. Exit 1: each failure, with its code.
    Check {
        #[arg(long)]
        app: PathBuf,
        /// Print one JSON document: `{"status": "ok", "order": [...]}` or `{"status": "error", "failures": [{code, package, message}]}`.
        #[arg(long)]
        json: bool,
    },
    /// Install operator packages: a path of a local package directory outside `packages/`, or the name of a Rust package
    /// of the binary. A running `serve` runs the operation live; with no server the command runs it here, and the next
    /// start serves the package. Exit 1 for a refusal or an operation that did not end `done`.
    Install {
        /// The packages: a path (`./crm`, `/srv/crm`) or a name of a Rust package.
        #[arg(required = true)]
        specs: Vec<String>,
        #[command(flatten)]
        op: OperationFlags,
        #[command(flatten)]
        grant: GrantFlags,
    },
    /// Upgrade operator packages to a higher version: the path of the directory that holds it, or the name (the stored
    /// directory is read again).
    Upgrade {
        /// The packages: a path or a name.
        #[arg(required = true)]
        specs: Vec<String>,
        #[command(flatten)]
        op: OperationFlags,
        #[command(flatten)]
        grant: GrantFlags,
    },
    /// Downgrade operator packages to a lower version: the path of the directory that holds it, or `<name>@<version>`.
    /// The newer migrations run down from the text that the ledger keeps.
    Downgrade {
        /// The packages: a path or `<name>@<version>`.
        #[arg(required = true)]
        specs: Vec<String>,
        #[command(flatten)]
        op: OperationFlags,
        #[command(flatten)]
        grant: GrantFlags,
    },
    /// Uninstall operator packages: each object of the package, its rows of the core tables, its files and its secrets
    /// go, after a backup set. A package with an applied migration that has no down section cannot be uninstalled.
    Uninstall {
        /// The names of the packages.
        #[arg(required = true)]
        names: Vec<String>,
        /// The files of the package are gone (a local directory that is gone, or a Rust package that this binary lacks):
        /// use only the stored record and the ledger.
        #[arg(long)]
        files_gone: bool,
        #[command(flatten)]
        op: OperationFlags,
    },
    /// Print what a package asks for (`capabilities`), what it has (`grants`) and who gives it (`grantedBy`: `binary`, `app` or
    /// `operator`). A running server answers; with no server the command reads the database read-only.
    Grants {
        /// The name of the package.
        name: String,
        #[arg(long)]
        data: PathBuf,
        /// Print one JSON document: `{"package", "kind", "origin", "capabilities", "grants", "grantedBy"}`.
        #[arg(long)]
        json: bool,
    },
    /// Take a capability away from an operator package: `<package>:<fetch|sql|listen|sessions>`. A running `serve` applies it
    /// at once (one swap of the pool generation; a call in flight keeps its grant until it ends); with no server the next
    /// start does.
    Revoke {
        /// The package and the capability.
        #[arg(value_name = "PACKAGE:CAPABILITY")]
        grant: String,
        #[arg(long)]
        data: PathBuf,
        /// Print one JSON document: `{"package", "capability", "grants"}`, or `{"status": "error", "code", ...}`.
        #[arg(long)]
        json: bool,
    },
    /// Give an operator package a capability that its manifest asks and that it has not:
    /// `<package>:<fetch|sql|listen|sessions>`. Applied as `revoke` is.
    Grant {
        /// The package and the capability.
        #[arg(value_name = "PACKAGE:CAPABILITY")]
        grant: String,
        #[arg(long)]
        data: PathBuf,
        /// Print one JSON document: `{"package", "capability", "grants"}`, or `{"status": "error", "code", ...}`.
        #[arg(long)]
        json: bool,
    },
    /// Fill the store of the npm packages with no server: fetch each tarball that the lockfile of the database names and
    /// the store lacks (after a restore to a new machine), check it against its integrity, and make the module tree again.
    /// A start of `serve` does the same; a running server is refused (`server_running`).
    Fetch {
        #[arg(long)]
        data: PathBuf,
        #[arg(long, default_value = ".")]
        app: PathBuf,
        /// Print one JSON document: `{"fetched": ["<name>@<version>", ...], "warnings": [...]}`, or `{"status": "error", "code", ...}`.
        #[arg(long)]
        json: bool,
    },
    /// Print the record of the package operations, newest first, or the one operation with its plan.
    Ops {
        /// The id of one operation.
        id: Option<String>,
        #[arg(long)]
        data: PathBuf,
        /// Print one JSON document: the row of the id, or `{"ops": [rows]}`.
        #[arg(long)]
        json: bool,
    },
}

/// The flags of each package operation.
#[derive(clap::Args)]
struct OperationFlags {
    #[arg(long)]
    data: PathBuf,
    #[arg(long, default_value = ".")]
    app: PathBuf,
    /// Print the plan and change nothing.
    #[arg(long)]
    dry_run: bool,
    /// Accept the data that a down loses (the backup set keeps it).
    #[arg(long)]
    allow_data_loss: bool,
    /// Do not compare the memory that the operation needs with the free memory (a `warn` line says so).
    #[arg(long)]
    skip_memory_check: bool,
    /// On a server with --prebuilt-native: go on when the operation changes the schema version. The clients of each
    /// prebuilt platform then get 4005 and have no sync until a new bundle is published; the operation ends
    /// done_with_errors.
    #[arg(long)]
    keep_prebuilt_native: bool,
    /// On a server with --native: go on when the packages of the new set need a native module that the current release of
    /// an update line does not have. The operator ships a new store binary; the operation retires each such line, and its
    /// binaries get 426 update_app.
    #[arg(long)]
    new_store_binary: bool,
    /// Print one JSON document: `{"operation", "plan", "state", "error"}`, or `{"status": "error", "code", ...}`.
    #[arg(long)]
    json: bool,
    /// With a server: answer when the operation starts, not when it ends.
    #[arg(long)]
    no_wait: bool,
}

/// The grant flags of an install, an upgrade and a downgrade (plan 4f, ruling 11).
#[derive(clap::Args, Default)]
struct GrantFlags {
    /// Give an operator package of the operation a capability that its manifest asks:
    /// `<package>:<fetch|sql|listen|sessions>`.
    /// Give it once for each capability.
    #[arg(long = "grant", value_name = "PACKAGE:CAPABILITY")]
    grants: Vec<String>,
    /// Give each operator package of the operation each capability that its manifest asks.
    #[arg(long)]
    grant_all: bool,
}

impl OperationFlags {
    /// The arguments of `package_command::operate`.
    fn into_args(
        self,
        kind: ferrobase::operation::OpKind,
        specs: Vec<String>,
        files_gone: bool,
        grant: GrantFlags,
    ) -> ferrobase::package_command::OperateArgs {
        ferrobase::package_command::OperateArgs {
            app: self.app,
            data: self.data,
            kind,
            specs,
            dry_run: self.dry_run,
            allow_data_loss: self.allow_data_loss,
            files_gone,
            skip_memory_check: self.skip_memory_check,
            keep_prebuilt_native: self.keep_prebuilt_native,
            new_store_binary: self.new_store_binary,
            grants: grant.grants,
            grant_all: grant.grant_all,
            json: self.json,
            no_wait: self.no_wait,
        }
    }
}

#[derive(Subcommand)]
enum SchemaCommand {
    /// Print the compiled schema of a package, or of core with --core.
    Print {
        #[arg(long, requires = "package", conflicts_with = "core", required_unless_present = "core")]
        app: Option<PathBuf>,
        #[arg(long, requires = "app")]
        package: Option<String>,
        /// Core's compiled schema, as the binary embeds it.
        #[arg(long)]
        core: bool,
        /// Indent the JSON.
        #[arg(long)]
        pretty: bool,
    },
}

impl Command {
    /// True when the command prints one JSON document, also for an error.
    fn json(&self) -> bool {
        match self {
            Command::Migrate { command } => match command {
                MigrateCommand::Generate { json, .. }
                | MigrateCommand::Check { json, .. }
                | MigrateCommand::Status { json, .. }
                | MigrateCommand::Down { json, .. } => *json,
            },
            Command::Package { command } => match command {
                PackageCommand::List { json, .. }
                | PackageCommand::Check { json, .. }
                | PackageCommand::Ops { json, .. }
                | PackageCommand::Fetch { json, .. }
                | PackageCommand::Grants { json, .. }
                | PackageCommand::Revoke { json, .. }
                | PackageCommand::Grant { json, .. } => *json,
                PackageCommand::Install { op, .. }
                | PackageCommand::Upgrade { op, .. }
                | PackageCommand::Downgrade { op, .. }
                | PackageCommand::Uninstall { op, .. } => op.json,
            },
            Command::Data { command: DataCommand::NewId { json, .. } | DataCommand::Reindex { json, .. } } => *json,
            Command::Dev { command: Some(DevCommand::Device { json, .. } | DevCommand::Trust { json, .. }), .. } => *json,
            Command::Auth { command } => command.json(),
            Command::Logs(args) => args.json,
            Command::Files { command: FilesCommand::MigrateStore { json, .. } } => *json,
            Command::Seed { json, .. } => *json,
            Command::Backup { command } => match command {
                BackupCli::Now { json, .. } | BackupCli::List { json, .. } | BackupCli::Restore { json, .. } => *json,
                BackupCli::NewKey => false,
            },
            Command::Push { command } => match command {
                PushCli::Devices { json, .. }
                | PushCli::Remove { json, .. }
                | PushCli::Test { json, .. }
                | PushCli::Captured { json, .. } => *json,
            },
            // The remote client writes its own JSON documents, also for an error.
            Command::Remote { .. } => false,
            _ => false,
        }
    }

    /// The first platform that `--native` names more than once.
    fn repeated_native(&self) -> Option<ferrobase_build::Platform> {
        let Command::Dev { command: None, run: DevRunArgs { native, .. } } = self else { return None };
        native.iter().enumerate().find(|(index, platform)| native[..*index].contains(platform)).map(|(_, platform)| *platform)
    }

    /// The LAN listener of `dev` that `--lan` and `--device` ask for (spec 13 of 5e).
    ///
    /// # Errors
    ///
    /// A refused value; `Ok(None)` for a command with no `--lan`.
    fn lan(&self) -> Result<Option<ferrobase::dev::lan::Lan>, ferrobase::dev::lan::LanError> {
        let Command::Dev { command: None, run } = self else { return Ok(None) };
        let lan = ferrobase::dev::lan::parse(run.lan.as_deref(), &run.device)?;
        if let Some(lan) = &lan {
            ferrobase::dev::lan::check_ours(lan)?;
        }
        Ok(lan)
    }

    /// The default log filter: `serve`, `dev` and `build` log their start-up at `info`; the other commands
    /// print a result and are quiet on success.
    fn default_log_filter(&self) -> &'static str {
        match self {
            Command::Dev { command: Some(_), .. } => "warn",
            // `test e2e`: the start-up of its build, and the line of each signal that it takes.
            Command::Build { .. } | Command::BuildNative { .. } | Command::Serve { .. } | Command::Dev { .. } | Command::Test { .. } => {
                "info,rolldown=warn"
            }
            // `shard` never reads it: its subscriber is its log routes (`ferrobase_log::LogRoutes`).
            Command::Shard { .. }
            | Command::Migrate { .. }
            | Command::Package { .. }
            | Command::Schema { .. }
            | Command::Data { .. }
            | Command::Fingerprint { .. }
            | Command::Types { .. }
            | Command::TestServer { .. }
            | Command::Ota { .. }
            | Command::Config { .. }
            | Command::Logs(_)
            | Command::Files { .. }
            | Command::Backup { .. }
            | Command::Push { .. }
            | Command::ConvertWorker
            | Command::Seed { .. }
            | Command::Auth { .. }
            | Command::Remote { .. } => "warn",
        }
    }

    /// The log format: `serve --log-format`; text for the other commands.
    fn log_format(&self) -> ferrobase::LogFormat {
        match self {
            Command::Serve { log_format, .. } => *log_format,
            _ => ferrobase::LogFormat::Text,
        }
    }
}

/// Logs go to stderr: stdout carries only the JSON ready line of `serve`, or the result of a command.
/// `RUST_LOG` sets the filter (for example `RUST_LOG=debug`); the default is `default` (see
/// `Command::default_log_filter`).
///
/// Text: one line for each event; a span's fields (a build's duration, a write's result) show on the line that closes
/// it. JSON (spec 12.2 item 7): one object for each event, with the current span and the span list, and one object at
/// the end of each span with its fields. Each span of Ferrobase passes the filter, so that an event has the fields of
/// its spans also when `RUST_LOG` names only the target of the event.
///
/// A write to stderr that fails (a log pipe whose reader ended) loses its line and nothing else: the subscriber's own
/// report of the failure (`log_internal_errors`) is off, because it is an `eprintln!` into the same broken stderr,
/// which panics on the thread that logged (the open failure of Task 8: the line of the stop panicked on the main thread).
///
/// With `deliver`, the delivery layer joins the subscriber with its filter OFF (the start of `serve` turns it on) and
/// is given back for the settings.
///
/// No `RUST_LOG` lifts the hold (`ferrobase_log::held`): only the targets of Ferrobase log at `trace`. Each target of
/// a dependency writes `debug` at most, `lettre` `info` at most, and `rustls` `error` at most, because their lower lines
/// can hold bytes of a connection (a frame, a request, a host name, an SMTP command). The bridge of the `log` crate
/// asks with the real target, so the hold applies to its records too.
fn init_tracing(default: &str, format: ferrobase::LogFormat, deliver: bool) -> Option<ferrobase_log::layer::Delivery> {
    use std::io::IsTerminal;
    use tracing_subscriber::util::SubscriberInitExt;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    let (delivery, parts) = match deliver.then(|| ferrobase_log::layer::Delivery::new(std::sync::Arc::new(ferrobase_data::SystemClock))) {
        Some((delivery, parts)) => (Some(delivery), Some(parts)),
        None => (None, None),
    };
    subscriber_of(filter, format, std::io::stderr, std::io::stderr().is_terminal(), parts).init();
    delivery
}

/// The subscriber of `format` with the stderr filter `filter` and, when given, the delivery layer under it (ruling 9).
/// `writer` is stderr in `main` and a buffer in the tests.
///
/// The stderr filter belongs to the stderr layer alone, so the log database has its own level. The delivery layer is
/// the first layer, as its parts need the bare registry.
fn subscriber_of<W>(
    filter: tracing_subscriber::EnvFilter,
    format: ferrobase::LogFormat,
    writer: W,
    ansi: bool,
    delivery: Option<ferrobase_log::layer::DeliveryParts>,
) -> Box<dyn tracing::Subscriber + Send + Sync>
where
    W: for<'w> tracing_subscriber::fmt::MakeWriter<'w> + Send + Sync + 'static,
{
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::{Layer, filter::FilterExt};
    let registry = tracing_subscriber::registry().with(delivery);
    match format {
        ferrobase::LogFormat::Text => {
            let inner = registry.with(
                tracing_subscriber::fmt::layer()
                    .with_writer(writer)
                    .log_internal_errors(false)
                    .with_ansi(ansi)
                    // The message of server code is a quoted field, never the bare message of a line (`log_format`).
                    .fmt_fields(ferrobase::log_format::LogFields)
                    .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
                    .with_filter(AskEachTime(filter)),
            );
            let hold = ferrobase_log::held::Hold::over(&inner);
            Box::new(inner.with(hold))
        }
        ferrobase::LogFormat::Json => {
            let spans = tracing_subscriber::filter::filter_fn(is_span);
            let layer = tracing_subscriber::fmt::layer()
                .json()
                .with_current_span(true)
                .with_span_list(true)
                // The same span events as the text format: the end of a span is an object with its fields
                // (`duration_us`, `outcome`), which the span records at its end (review 6 of 3a, item 1).
                .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
                .with_writer(writer)
                .log_internal_errors(false)
                .with_filter(AskEachTime(filter.or(spans)));
            let inner = registry.with(layer);
            let hold = ferrobase_log::held::Hold::over(&inner);
            Box::new(inner.with(hold))
        }
    }
}

/// A per-layer filter that gives `sometimes` where `F` gives `always`, so that `tracing` asks the subscriber before each
/// event and each per-layer filter writes its answer for that event.
///
/// `tracing-subscriber` keeps the answer of each per-layer filter in a thread-local map between `enabled` and the event.
/// A question that no event follows (`tracing::enabled!`, a `log` record that the bridge only tests, or the call site
/// that a second thread reaches while the first registers it, as Rolldown's `enabled!(TRACE)` in its parallel hooks)
/// leaves a refusal in that map. The next event of an `always` call site on that thread skips `enabled`, reads the old
/// refusal and is lost with no error: the serve test of a refused cache lost its line `react compiler` so on macOS.
/// With `sometimes`, `enabled` runs before each event and writes each answer again. A call site that `F` refuses stays
/// `never`.
struct AskEachTime<F>(F);

impl<S, F: tracing_subscriber::layer::Filter<S>> tracing_subscriber::layer::Filter<S> for AskEachTime<F> {
    fn enabled(&self, meta: &tracing::Metadata<'_>, cx: &tracing_subscriber::layer::Context<'_, S>) -> bool {
        self.0.enabled(meta, cx)
    }

    fn callsite_enabled(&self, meta: &'static tracing::Metadata<'static>) -> tracing::subscriber::Interest {
        let interest = self.0.callsite_enabled(meta);
        if interest.is_never() { interest } else { tracing::subscriber::Interest::sometimes() }
    }

    fn event_enabled(&self, event: &tracing::Event<'_>, cx: &tracing_subscriber::layer::Context<'_, S>) -> bool {
        self.0.event_enabled(event, cx)
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        self.0.max_level_hint()
    }

    fn on_new_span(&self, attrs: &tracing::span::Attributes<'_>, id: &tracing::span::Id, ctx: tracing_subscriber::layer::Context<'_, S>) {
        self.0.on_new_span(attrs, id, ctx);
    }

    fn on_record(&self, id: &tracing::span::Id, values: &tracing::span::Record<'_>, ctx: tracing_subscriber::layer::Context<'_, S>) {
        self.0.on_record(id, values, ctx);
    }

    fn on_enter(&self, id: &tracing::span::Id, ctx: tracing_subscriber::layer::Context<'_, S>) {
        self.0.on_enter(id, ctx);
    }

    fn on_exit(&self, id: &tracing::span::Id, ctx: tracing_subscriber::layer::Context<'_, S>) {
        self.0.on_exit(id, ctx);
    }

    fn on_close(&self, id: tracing::span::Id, ctx: tracing_subscriber::layer::Context<'_, S>) {
        self.0.on_close(id, ctx);
    }
}

/// The filter that lets each span of Ferrobase pass, in the JSON format. The spans of other crates (the trace spans of
/// the bundler) stay under `RUST_LOG`: each span that passes writes one object at its end.
fn is_span(meta: &tracing::Metadata<'_>) -> bool {
    meta.is_span() && meta.target().starts_with("ferrobase")
}

/// The shortest keepalive time that `serve` takes: a smaller one closes healthy connections.
const MIN_KEEPALIVE: std::time::Duration = std::time::Duration::from_millis(100);

/// Refuses keepalive times that close healthy connections: either time below [`MIN_KEEPALIVE`], or a
/// ping interval that is not below the idle time (a client that only answers pings would be closed).
fn check_keepalive(ping_interval: std::time::Duration, idle_timeout: std::time::Duration) -> anyhow::Result<()> {
    if ping_interval < MIN_KEEPALIVE {
        bail!("--ping-interval-ms must be at least {} ms", MIN_KEEPALIVE.as_millis());
    }
    if idle_timeout < MIN_KEEPALIVE {
        bail!("--idle-timeout-ms must be at least {} ms", MIN_KEEPALIVE.as_millis());
    }
    if ping_interval >= idle_timeout {
        bail!(
            "the ping interval ({} ms, --ping-interval-ms) must be below the idle time ({} ms, --idle-timeout-ms)",
            ping_interval.as_millis(),
            idle_timeout.as_millis()
        );
    }
    Ok(())
}

/// The value of `--allow-origin`: an origin, as `AllowedOrigin::parse` reads it.
fn parse_origin(text: &str) -> Result<String, String> {
    AllowedOrigin::parse(text).map(|_| text.to_string()).map_err(|failure| failure.to_string())
}

/// The value of `--set`: `KEY=VALUE`, with a key that is not empty. The value can be empty and can hold `=`.
fn parse_set(text: &str) -> Result<(String, String), String> {
    match text.split_once('=') {
        Some((key, value)) if !key.trim().is_empty() => Ok((key.trim().to_string(), value.to_string())),
        _ => Err("must be KEY=VALUE, such as auth.otp.enabled=true".to_string()),
    }
}

/// The value of `--platform`: `ios` or `android`; the error lists the platforms.
fn parse_platform(text: &str) -> Result<ferrobase_build::Platform, String> {
    text.parse()
}

/// The value of `--udid` and `--serial`: an id that goes to `xcrun` or `adb` as an argument.
fn parse_device_id(text: &str) -> Result<String, String> {
    if ferrobase::dev::device::is_device_id(text) {
        Ok(text.to_string())
    } else {
        Err("a device id has 1 to 128 characters of A-Z, a-z, 0-9, ., _, : and -, and does not start with -".into())
    }
}

/// The value of `--ios-bundle-id`: a bundle id, which goes to `xcrun` as an argument.
fn parse_bundle_id(text: &str) -> Result<String, String> {
    if ferrobase::dev::device::is_bundle_id(text) {
        Ok(text.to_string())
    } else {
        Err("a bundle id has 1 to 255 characters of A-Z, a-z, 0-9, . and -, at least two labels with a dot between them, and does not start with -".into())
    }
}

/// The value of `--channel`: `[a-z][a-z0-9-]{0,31}`.
fn parse_channel(text: &str) -> Result<ferrobase::ota::Channel, String> {
    text.parse()
}

/// The value of `--fingerprint`: 20 lower-case hex characters.
fn parse_fingerprint(text: &str) -> Result<String, String> {
    if text.len() == 20 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        Ok(text.to_string())
    } else {
        Err(format!("{text:?} is no fingerprint: a fingerprint has the form [0-9a-f]{{20}}"))
    }
}

/// A number of seconds: a finite number, not negative, that a `Duration` can hold.
fn parse_seconds(text: &str) -> Result<f64, String> {
    match text.parse::<f64>() {
        Ok(seconds) if seconds >= 0.0 && std::time::Duration::try_from_secs_f64(seconds).is_ok() => Ok(seconds),
        _ => Err(format!("{text:?} is not a number of seconds (0 or more)")),
    }
}

/// A test step at the first step of `main` (feature `test-support`): with `FERROBASE_TEST_HOLD_MAIN` set, the process
/// writes one line to stderr and waits for a line on stdin, so that a test can send a signal there.
#[cfg(feature = "test-support")]
fn hold_at_the_first_step() {
    if std::env::var_os("FERROBASE_TEST_HOLD_MAIN").is_some() {
        eprintln!("held at the first step of main");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

fn main() -> ExitCode {
    // The very first step (ruling 7): the converter's worker sets its limits before it reads a byte, with no other
    // thread, so it comes before the runtime, the arguments and the log.
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(ferrobase_convert::worker::WORKER_ARG)) {
        return ferrobase_convert::worker::run();
    }
    // Server JS runs on UTC (lane js-utc): with any other `TZ`, the binary execs itself with `TZ=UTC` here, before any
    // thread and any descriptor. The worker above runs no JS and keeps its empty environment, so it is not started again.
    if let Some(code) = ferrobase::utc_zone::exec_on_utc() {
        return code;
    }
    // A shard closes each inherited descriptor above 2 before its runtime, with one thread and before any package or JS
    // code: an org's code, a convert worker or another child must not get a descriptor that the parent leaked (plan 9-2,
    // checklist 41, ruling R-6-D1b). The router passes no descriptor on purpose (the shard binds its own sockets), so
    // there is no list of descriptors to keep; a parent that passes one later must add that list here.
    // The order of the first steps of `main` (plan 9-2, R-9-UTC): the convert-worker check, then the re-exec with
    // `TZ=UTC` above, then this close. The exec of `exec_on_utc` (`Command::exec`) keeps each inherited descriptor as it
    // is (it sets no close-on-exec flag on one and closes none), so after an exec the close still sees them. The router
    // starts each shard with `TZ=UTC`, so a shard of the router does not exec there.
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("shard"))
        && let Err(error) = ferrobase_spawn::close_inherited_fds()
    {
        eprintln!("error: the shard cannot close its inherited descriptors: {error}");
        return ExitCode::FAILURE;
    }
    // The first step: the runtime and the handler of SIGHUP, before the arguments and the log (review 7 of 3a, item
    // 7). From here on a SIGHUP never ends the process: `serve` reloads after it is ready, each other command ignores
    // it with a log line.
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: the async runtime did not start: {error}");
            return ExitCode::FAILURE;
        }
    };
    let caught = runtime.block_on(async { ferrobase::catch_hangups() });
    #[cfg(feature = "test-support")]
    hold_at_the_first_step();
    let cli = Cli::parse();
    if let Some(platform) = cli.command.repeated_native() {
        // An argument error: clap prints it with the usage and exits with code 2.
        Cli::command().error(ErrorKind::ArgumentConflict, format!("--native {platform} is given more than once")).exit();
    }
    let lan = match cli.command.lan() {
        Ok(lan) => lan,
        Err(error) => Cli::command().error(ErrorKind::ArgumentConflict, error.to_string()).exit(),
    };
    // Before the command runs: a platform to build needs the compiler, as `build-native` does.
    if let Command::Serve { native, prebuilt_native, .. } = &cli.command
        && let Some(text) = ferrobase::ota::compiler_refusal(native, prebuilt_native, ferrobase::hermesc::embedded().is_some())
    {
        eprintln!("error: {text}");
        return ExitCode::from(2);
    }
    // A shard has one subscriber, its log routes (plan 9-1, ruling 16): each line of an org goes to the delivery of the
    // org, each other line to stderr. Each other command has the subscriber of `init_tracing`.
    let routes = matches!(cli.command, Command::Shard { .. }).then(|| ferrobase_log::LogRoutes::new(true));
    let delivery = match &routes {
        Some(routes) => {
            use tracing_subscriber::util::SubscriberInitExt as _;
            routes.dispatch().clone().init();
            None
        }
        None => init_tracing(cli.command.default_log_filter(), cli.command.log_format(), matches!(cli.command, Command::Serve { .. })),
    };
    for warning in lan.iter().flat_map(ferrobase::dev::lan::Lan::warnings) {
        tracing::warn!("{warning}");
    }
    if let Err(error) = caught {
        // `serve` tries again at its start, and fails there when it cannot catch the signal.
        tracing::warn!(error = %error, "the first step could not catch SIGHUP");
    }
    // `test-server` ignores SIGHUP too (plan test-e2e, ruling 1b): it serves a prebuilt directory, and a reload would
    // build nothing that a test wants.
    if !matches!(cli.command, Command::Serve { .. }) {
        // A task of the whole process: a detached task, with no span of its caller (the rule of `ferrobase_log::spawn`).
        ferrobase_log::spawn_detached_on(runtime.handle(), ferrobase::ignore_hangups());
    }
    let json = cli.command.json();
    // A panic of the command (the hook printed it already) must not unwind through the drop of the runtime: that drop
    // waits with no limit for each blocking task, and `serve` has one (the wait on the end of the writer) that only a
    // closed database ends. The runtime then ends as after a command, below.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(run(cli.command, lan, delivery, routes))));
    // After a limit, a blocking task (a build step) may still run. Dropping the runtime would wait for it; this gives
    // it a short time and then ends the process.
    runtime.shutdown_timeout(std::time::Duration::from_millis(200));
    let Ok(result) = result else {
        return ExitCode::FAILURE;
    };
    match result {
        Ok(outcome) => {
            print!("{}", outcome.stdout);
            eprint!("{}", outcome.stderr);
            let _ = std::io::stdout().flush();
            ExitCode::from(outcome.code)
        }
        Err(error) => {
            // The message can hold a file name or a text of the app: escaped line by line, as each other line of the
            // commands.
            eprintln!("error: {}", ferrobase::build_command::printable_lines(&format!("{error:#}")));
            if json {
                print!("{}", ferrobase::build_command::json_line(&serde_json::json!({"status": "error", "message": format!("{error:#}")})));
            }
            ExitCode::FAILURE
        }
    }
}

async fn run(
    command: Command,
    lan: Option<ferrobase::dev::lan::Lan>,
    delivery: Option<ferrobase_log::layer::Delivery>,
    routes: Option<ferrobase_log::LogRoutes>,
) -> anyhow::Result<Outcome> {
    let done = |()| Outcome { code: 0, stdout: String::new(), stderr: String::new() };
    match command {
        Command::Shard {
            config_socket,
            http_socket,
            listen_socket,
            set,
            supervisor_gid,
            supervisor_uid,
            #[cfg(feature = "test-support")]
            test_hold_boot,
            #[cfg(feature = "test-support")]
            test_kept_at_open,
            #[cfg(feature = "test-support")]
            test_panic_boot,
            #[cfg(feature = "test-support")]
            test_panic_close,
            #[cfg(feature = "test-support")]
            test_late_close_answer,
        } => {
            let Some(routes) = routes else { bail!("the shard started with no log routes") };
            #[cfg(feature = "test-support")]
            let seams = ferrobase::shard::ShardSeams {
                hold_boots: test_hold_boot,
                kept_at_open: test_kept_at_open,
                panic_boot: test_panic_boot,
                panic_close: test_panic_close,
                late_close_answer: test_late_close_answer,
                ..ferrobase::shard::ShardSeams::default()
            };
            #[cfg(not(feature = "test-support"))]
            let seams = ferrobase::shard::ShardSeams::default();
            let supervisor = ferrobase::shard::Supervisor::from_flags(supervisor_gid, supervisor_uid)?;
            let args = ferrobase::shard::ShardArgs { config_socket, http_socket, listen_socket, set, supervisor, seams };
            let code = ferrobase::shard::run(args, routes).await?;
            Ok(Outcome { code, stdout: String::new(), stderr: String::new() })
        }
        Command::Build {
            app,
            out,
            data,
            set,
            env_file,
            allow_acl,
            source_maps,
            no_minify,
            max_memory,
            time_limit,
            json,
            no_react_compiler,
            cache,
            runtime_load_limit_ms,
            loaded_memory_max_mb,
        } => {
            let data = data.map(|dir| ferrobase::build_command::DataBuild { dir, set: set.into_iter().collect(), env_file, allow_acl });
            // A value that does not fit this machine is no limit.
            let loaded_memory_max = loaded_memory_max_mb.map(|mb| usize::try_from(mb).unwrap_or(usize::MAX).saturating_mul(1024 * 1024));
            let args = ferrobase::build_command::BuildArgs {
                app,
                out,
                data,
                source_maps,
                minify: !no_minify,
                max_memory_mb: max_memory,
                time_limit_seconds: Some(time_limit),
                json,
                react_compiler: !no_react_compiler,
                cache,
                runtime_load_limit: runtime_load_limit_ms.map(std::time::Duration::from_millis),
                loaded_memory_max,
            };
            Ok(ferrobase::build_command::run(&args).await)
        }
        Command::BuildNative {
            app,
            platform,
            out,
            no_minify,
            plain_js,
            fingerprint,
            time_limit,
            json,
            hermesc,
            no_react_compiler,
            cache,
        } => {
            let args = ferrobase::build_native_command::BuildNativeArgs {
                app,
                out,
                platform,
                minify: !no_minify,
                plain_js,
                fingerprint,
                json,
                time_limit_seconds: Some(time_limit),
                hermesc,
                react_compiler: !no_react_compiler,
                cache,
            };
            Ok(ferrobase::build_native_command::run(&args).await)
        }
        Command::Fingerprint { app, platform, configuration, json } => {
            Ok(ferrobase::fingerprint_command::run(&ferrobase::fingerprint_command::FingerprintArgs { app, platform, configuration, json }))
        }
        Command::Ota { command } => {
            use ferrobase::ota_command::{self as ota, PublishFrom};
            Ok(match command {
                OtaCommand::Publish { data, bundle, id, channel, json, allow_plain_js } => {
                    // The clap group lets exactly one of the two through; the last arm is the usage error all the same.
                    let plain_js = if allow_plain_js { ferrobase::ota::PlainJs::Allow } else { ferrobase::ota::PlainJs::Refuse };
                    match (bundle, id) {
                        (Some(bundle), None) => ota::publish(&data, &PublishFrom::Bundle(bundle), &channel, plain_js, json),
                        (None, Some(id)) => ota::publish(&data, &PublishFrom::Id(id), &channel, plain_js, json),
                        _ => Outcome { code: 2, stdout: String::new(), stderr: "error: give exactly one of --bundle and --id\n".into() },
                    }
                }
                OtaCommand::Rollback { data, platform, channel, fingerprint, to, json } => {
                    ota::rollback(&data, &channel, platform, fingerprint.as_deref(), to.as_deref(), json)
                }
                OtaCommand::Retire { data, platform, fingerprint, channel, json } => {
                    ota::retire(&data, &channel, platform, &fingerprint, json)
                }
                OtaCommand::Status { data, json } => ota::status(&data, json),
                OtaCommand::Register { data, fingerprint, record, replace, json } => {
                    ota::register(&data, &fingerprint, &record, replace, json)
                }
                OtaCommand::Patch { app, check, json } => ota::patch(&app, check, json),
                OtaCommand::Embed { app, bundle, debug, record_out, json } => {
                    let binary = if debug { ferrobase::ota::embed::Binary::Debug } else { ferrobase::ota::embed::Binary::Release };
                    ota::embed(&app, &bundle, binary, record_out.as_deref(), json)
                }
            })
        }
        Command::Serve {
            app,
            data,
            port,
            public_url,
            trusted_proxy,
            env_file,
            config,
            set,
            allow_acl,
            source_maps,
            prebuilt,
            allow_downgrade,
            allow_uninstall,
            tombstone_retention_days,
            write_key_retention_days,
            allow_origin,
            max_connections,
            max_connections_per_user,
            max_closing_sockets,
            ping_interval_ms,
            idle_timeout_ms,
            aggregate_interval_ms,
            row_limit,
            wal_ceiling_mb,
            rpc_max_in_flight,
            channels,
            convert,
            yjs,
            server_code,
            listeners,
            log_format: _,
            #[cfg(feature = "test-support")]
            test_hold_start,
            #[cfg(feature = "test-support")]
            test_kill_writer,
            #[cfg(feature = "test-support")]
            test_hold_yjs_append,
            #[cfg(feature = "test-support")]
            test_held_limits,
            #[cfg(feature = "test-support")]
            test_hold_job_ends,
            #[cfg(feature = "test-support")]
            test_hold_after_guards,
            #[cfg(feature = "test-support")]
            test_panic_at_stop,
            #[cfg(feature = "test-support")]
            test_acme_root,
            #[cfg(feature = "test-support")]
            test_listen_limit,
            native,
            native_channel,
            prebuilt_native,
            ota_allow_plain_js,
        } => {
            let mut flags: Vec<(String, String)> = Vec::new();
            flags.extend(public_url.map(|url| ("http.publicUrl".to_string(), url)));
            flags.extend(trusted_proxy.into_iter().map(|range| ("http.trustedProxy".to_string(), range)));
            // The flags of the listeners are flags of their keys: the layers check each value as the value of its key.
            flags.extend(listeners.flags());
            let start = ferrobase::AuthStart { flags, set, env_file, config, no_config: false };
            // One registry and one set of layers for the whole start: the keys of serve, of server code and of auth.
            let registry = ferrobase::serve_settings::registry()?;
            let given = ferrobase::serve_settings::ServeGiven {
                port,
                default_port: None,
                source_maps,
                prebuilt: prebuilt.is_some(),
                allow_origin,
                max_connections,
                max_connections_per_user,
                max_closing_sockets,
                tombstone_retention_days,
                write_key_retention_days,
                wal_ceiling_mb,
                rpc_max_in_flight,
                channels,
                convert,
                yjs: *yjs,
            };
            ferrobase::serve_settings::refuse_doubled(&given, &server_code, &start.set)?;
            let defaults = ferrobase::SyncSettings::default();
            let ping_interval = ping_interval_ms.map_or(defaults.ping_interval, std::time::Duration::from_millis);
            let idle_timeout = idle_timeout_ms.map_or(defaults.idle_timeout, std::time::Duration::from_millis);
            check_keepalive(ping_interval, idle_timeout)?;
            let sync = ferrobase::SyncSettings {
                ping_interval,
                idle_timeout,
                aggregate_interval: aggregate_interval_ms.map_or(defaults.aggregate_interval, std::time::Duration::from_millis),
                row_limits: row_limit.map_or(defaults.row_limits, |rows| {
                    let rows = usize::try_from(rows).unwrap_or(usize::MAX);
                    ferrobase_data::RowLimits { snapshot_rows: rows, delta_entries: rows }
                }),
                ..defaults
            };
            let read = ferrobase::serve_settings::read(&given, *server_code, start, (&data, &app, prebuilt.as_deref()), registry, sync)?;
            let (port, source_maps) = (read.port, read.source_maps);
            let native = ferrobase::NativeServe {
                platforms: native,
                channel: Some(native_channel),
                prebuilt: prebuilt_native,
                allow_plain_js: ota_allow_plain_js,
            };
            let settings = ferrobase::Settings {
                delivery,
                native,
                harness: None,
                js_listener_defaults: false,
                allow_acl,
                seed: None,
                seed_on_start: None,
                allow_downgrade,
                allow_uninstall,
                #[cfg(feature = "test-support")]
                test: ferrobase::TestSeams {
                    hold_start: test_hold_start,
                    kill_writer: test_kill_writer,
                    hold_yjs_append: test_hold_yjs_append,
                    held_limits: test_held_limits,
                    timer: None,
                    hold_job_ends: test_hold_job_ends,
                    hold_after_guards: test_hold_after_guards,
                    panic_at_stop: test_panic_at_stop,
                    acme_root: test_acme_root,
                    without_rust: Vec::new(),
                    hold_seed: false,
                    listen_limit: test_listen_limit,
                    listeners: None,
                },
                ..read.settings
            };
            ferrobase::serve(&app, &data, port, source_maps, prebuilt.as_deref(), settings).await.map(done)
        }
        Command::TestServer {
            app,
            prebuilt,
            env,
            trusted_proxy,
            routes,
            call_wall_limit_ms,
            listeners,
            test_yjs_max_structs,
            always_reuse_runtimes,
            set,
        } => {
            let server_code = ferrobase::ServerCodeFlags { routes, call_wall_limit_ms, ..ferrobase::ServerCodeFlags::default() };
            ferrobase::test_server::run(ferrobase::test_server::TestServerArgs {
                app,
                prebuilt,
                env,
                trusted_proxy,
                server_code,
                listeners,
                yjs_max_structs: test_yjs_max_structs,
                always_reuse_runtimes,
                set,
            })
            .await
            .map(done)
        }
        #[cfg(unix)]
        Command::Test { command: TestCommand::E2e { app, playwright } } => {
            ferrobase::test_e2e_command::run(ferrobase::test_e2e_command::TestE2eArgs { app, playwright }).await
        }
        #[cfg(not(unix))]
        Command::Test { command: TestCommand::E2e { .. } } => Ok(Outcome {
            code: 1,
            stdout: String::new(),
            stderr: "error: ferrobase test e2e is not supported on this platform\n".to_string(),
        }),
        Command::Dev { command: Some(DevCommand::Device { app, port, platform, ios_bundle_id, json }), .. } => {
            let args = ferrobase::dev::device::DeviceArgs { app, port, platforms: platform, ios_bundle_id, json };
            let results = ferrobase::dev::device::device(&args, &ferrobase::dev::device::SystemRunner)?;
            Ok(Outcome {
                code: ferrobase::dev::device::exit_code(&results),
                stdout: ferrobase::dev::device::render(&results, json),
                stderr: String::new(),
            })
        }
        Command::Dev { command: Some(DevCommand::Trust { remove, udid, serial, all_booted, json }), .. } => {
            let home = std::env::home_dir().context("the home directory of this user is not known")?;
            let macos = cfg!(target_os = "macos");
            let dir = ferrobase::dev::ca::ca_dir(|name| std::env::var(name).ok(), &home, macos)?;
            // Always the login keychain of the user: no flag and no test seam changes it (spec 21 of 5e).
            let keychain = ferrobase::dev::trust::login_keychain(&home);
            let args = ferrobase::dev::trust::TrustArgs { remove, json, udids: udid, serials: serial, all_booted };
            let now = time::OffsetDateTime::now_utc();
            let results = ferrobase::dev::trust::trust(&args, &dir, macos, &keychain, &ferrobase::dev::device::SystemRunner, now)?;
            Ok(Outcome {
                code: ferrobase::dev::device::exit_code(&results),
                stdout: ferrobase::dev::device::render(&results, json),
                stderr: String::new(),
            })
        }
        Command::Dev { command: None, run } => {
            let DevRunArgs {
                app,
                data,
                port,
                public_url,
                env_file,
                set,
                allow_acl,
                no_fast_refresh,
                watch_poll,
                native,
                tls,
                tls_port,
                routes,
                call_wall_limit_ms,
                listeners,
                always_reuse_runtimes,
                seed,
                env,
                ..
            } = run;
            let (Some(app), Some(data)) = (app, data) else { bail!("--app and --data are required") };
            let mut flags: Vec<(String, String)> = Vec::new();
            flags.extend(public_url.map(|url| ("http.publicUrl".to_string(), url)));
            // The flags of the listeners are flags of their keys (plan 3c-2, ruling 4): the session resolves them from the
            // layers, with the env and the `.env` file.
            flags.extend(listeners.flags());
            let auth = ferrobase::AuthStart { flags, set, env_file, config: None, no_config: true };
            let flag_code = ferrobase::ServerCodeFlags { routes, call_wall_limit_ms, ..ferrobase::ServerCodeFlags::default() };
            // A flag of `dev` alone: no key of the layers gives it.
            let server_code = ferrobase::ServerCodeSettings { always_reuse_runtimes, ..flag_code.settings()? };
            let settings =
                ferrobase::Settings { auth, allow_acl, server_code, js_listener_defaults: true, ..ferrobase::Settings::default() };
            let args = ferrobase::dev::DevArgs {
                app,
                data,
                port,
                fast_refresh: !no_fast_refresh,
                watch_poll,
                native,
                lan,
                tls: tls.then(|| tls_port.unwrap_or(ferrobase::dev::tls::DEFAULT_TLS_PORT)),
                settings,
                seed: seed.then_some(env),
            };
            // A stop in order (a signal) has the exit code of the signal; any other end is an error (spec 5: never 0).
            ferrobase::dev::dev(args).await.map(|stopped| Outcome {
                code: stopped.exit_code(),
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        Command::Migrate { command } => match command {
            MigrateCommand::Generate { app, package, name, rename, allow_drop, backfill, allow_cast, allow_lossy, json, dry_run } => {
                let flags = DecisionFlags { rename, allow_drop, backfill, allow_cast, allow_lossy };
                migrate::generate(&GenerateArgs { app, package, name, flags, json, dry_run }).await
            }
            MigrateCommand::Check { app, package, json } => migrate::check(&app, package.as_deref(), json).await,
            MigrateCommand::Status { app, data, json } => migrate::status(&app, &data, json).await,
            MigrateCommand::Down { app, data, package, to, json } => migrate::down(&app, &data, &package, &to, json).await,
        },
        Command::Package { command } => match command {
            PackageCommand::List { data, json } => ferrobase::package_command::list(&data, json).await,
            PackageCommand::Check { app, json } => ferrobase::package_command::check(&app, json).await,
            PackageCommand::Install { specs, op, grant } => {
                ferrobase::package_command::operate(op.into_args(ferrobase::operation::OpKind::Install, specs, false, grant)).await
            }
            PackageCommand::Upgrade { specs, op, grant } => {
                ferrobase::package_command::operate(op.into_args(ferrobase::operation::OpKind::Upgrade, specs, false, grant)).await
            }
            PackageCommand::Downgrade { specs, op, grant } => {
                ferrobase::package_command::operate(op.into_args(ferrobase::operation::OpKind::Downgrade, specs, false, grant)).await
            }
            PackageCommand::Uninstall { names, files_gone, op } => {
                let kind = ferrobase::operation::OpKind::Uninstall;
                ferrobase::package_command::operate(op.into_args(kind, names, files_gone, GrantFlags::default())).await
            }
            PackageCommand::Ops { id, data, json } => ferrobase::package_command::ops(&data, id.as_deref(), json).await,
            PackageCommand::Fetch { data, app, json } => ferrobase::package_command::fetch(&data, &app, json).await,
            PackageCommand::Grants { name, data, json } => ferrobase::package_command::grants(&data, &name, json).await,
            PackageCommand::Revoke { grant, data, json } => {
                ferrobase::package_command::change(&data, &grant, ferrobase::grants_command::GrantChange::Revoke, json).await
            }
            PackageCommand::Grant { grant, data, json } => {
                ferrobase::package_command::change(&data, &grant, ferrobase::grants_command::GrantChange::Grant, json).await
            }
        },
        Command::Data { command: DataCommand::NewId { data, json } } => ferrobase::data_command::new_id(&data, json),
        Command::Data { command: DataCommand::Reindex { app, data, collection, check, json } } => {
            ferrobase::data_command::reindex(&app, &data, collection.as_deref(), check, json).await
        }
        Command::Auth { command } => ferrobase::auth_command::run(command).await,
        // The client writes stdout and stderr itself (it streams); the outcome has the code only.
        Command::Remote { args } => {
            let code = ferrobase_remote::run(args, ferrobase_remote::Env::process(), ferrobase_remote::Io::process()).await;
            Ok(Outcome { code, stdout: String::new(), stderr: String::new() })
        }
        Command::Config { command } => ferrobase::config_command::run(command, ferrobase::serve_settings::registry()?).await,
        Command::Logs(args) => Ok(ferrobase::logs_command::run(&args)),
        Command::Backup { command } => ferrobase::backup_command::run(command.into_command()).await,
        Command::Seed {
            data,
            app,
            env,
            production_seed,
            seed_limit_ms,
            json,
            #[cfg(feature = "test-support")]
            test_held_limits,
        } => {
            let limit = seed_limit_ms.map(std::time::Duration::from_millis);
            ferrobase::seed_command::run(ferrobase::seed_command::SeedArgs {
                data,
                app,
                env,
                production_seed,
                json,
                limit,
                #[cfg(feature = "test-support")]
                held_limits: test_held_limits,
            })
            .await
        }
        Command::Push { command } => {
            let (data, json, command) = command.into_parts();
            ferrobase::push_command::run(&data, json, command).await
        }
        Command::Files { command: FilesCommand::MigrateStore { to, data, config, env_file, public_url, app, json } } => {
            ferrobase::files_command::migrate_store(ferrobase::files_command::MigrateArgs {
                to,
                data,
                config,
                env_file,
                public_url,
                app,
                json,
            })
            .await
        }
        // Never reached: `main` runs the worker before it parses.
        Command::ConvertWorker => Ok(Outcome { code: 2, stdout: String::new(), stderr: String::new() }),
        Command::Types { app } => ferrobase::types_command::run(&app).await,
        Command::Schema { command: SchemaCommand::Print { app, package, core, pretty } } => match (app, package) {
            (Some(app), Some(package)) if !core => migrate::print_schema(&app, &package, pretty).await,
            _ => Ok(migrate::print_core_schema()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text that a subscriber with `filter` writes for one debug record and one info record of `rustls`, and one
    /// debug record of another target.
    fn written_with(filter: tracing_subscriber::EnvFilter) -> String {
        let buffer = Buffer::default();
        let subscriber = tracing_subscriber::fmt().with_writer(buffer.writer()).with_ansi(false).with_env_filter(filter).finish();
        tracing::subscriber::with_default(subscriber, rustls_records);
        buffer.text()
    }

    /// One debug, info, warn and error record of `rustls`, and one debug record of another target.
    fn rustls_records() {
        tracing::debug!(target: "rustls::client::hs", "rustls-debug-marker");
        tracing::info!(target: "rustls::client::hs", "rustls-info-marker");
        tracing::warn!(target: "rustls::msgs::handshake", "rustls-warn-marker");
        tracing::error!(target: "rustls::common_state", "rustls-error-marker");
        tracing::debug!(target: "other", "other-debug-marker");
    }

    /// A shared buffer that a subscriber writes to.
    #[derive(Clone, Default)]
    struct Buffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Buffer {
        fn writer(&self) -> impl Fn() -> Buffer + Send + Sync + 'static {
            let buffer = self.clone();
            move || buffer.clone()
        }

        fn text(&self) -> String {
            String::from_utf8(self.0.lock().expect("lock").clone()).expect("text")
        }
    }

    /// Task 7 of 1e-3 and Task 5 of mail-1a: the debug records of `rustls` hold the host name and its warn records hold
    /// bytes of a client, so no `RUST_LOG` shows them; its error records pass; the other targets keep the level that
    /// `RUST_LOG` gives (the twin: without the cap the debug and warn records are written).
    /// The longer directive `rustls::client::hs=trace` is tried before a shorter one (fact F3), so the hold is a layer and
    /// not a directive.
    #[test]
    fn rustls_is_held_at_error() {
        let uncapped = written_with(tracing_subscriber::EnvFilter::new("debug"));
        assert!(uncapped.contains("rustls-debug-marker"), "the twin sees the debug record: {uncapped}");
        assert!(uncapped.contains("rustls-warn-marker"), "the twin sees the warn record: {uncapped}");
        let givens = [
            "debug",
            "trace",
            "info",
            "warn",
            "rustls=trace,debug",
            "rustls=debug",
            "rustls=warn",
            "rustls::client::hs=trace,error",
            "rustls::msgs=warn,debug",
        ];
        for given in givens {
            let (text, _) = new_output(ferrobase::LogFormat::Text, given, None, rustls_records);
            assert!(!text.contains("rustls-debug-marker"), "{given}: {text}");
            assert!(!text.contains("rustls-info-marker"), "{given}: {text}");
            assert!(!text.contains("rustls-warn-marker"), "{given}: {text}");
            assert!(text.contains("rustls-error-marker"), "{given}: {text}");
        }
        // Only the longer directive: no other target is on.
        let (text, _) = new_output(ferrobase::LogFormat::Text, "rustls::client::hs=trace", None, rustls_records);
        assert!(!text.contains("rustls-debug-marker") && !text.contains("rustls-info-marker"), "{text}");
        let (other, _) = new_output(ferrobase::LogFormat::Text, "debug", None, rustls_records);
        assert!(other.contains("other-debug-marker"), "{other}");
    }

    /// The hold refuses only; it asks for no level. The level hint of the subscriber (which sets `LevelFilter::current()`
    /// and the level of the `log` bridge at `init`) stays the hint of the stderr filter while the delivery is off, as
    /// before the hold. With the delivery on, the delivery's own hint (`TRACE`) raises it, so the hold hides no record.
    #[test]
    fn the_hold_raises_no_level_hint() {
        use tracing::level_filters::LevelFilter;
        for (given, want) in [("warn", LevelFilter::WARN), ("info,rolldown=warn", LevelFilter::INFO), ("debug", LevelFilter::DEBUG)] {
            let off = subscriber_of(
                tracing_subscriber::EnvFilter::new(given),
                ferrobase::LogFormat::Text,
                Buffer::default().writer(),
                false,
                None,
            );
            assert_eq!(off.max_level_hint(), Some(want), "{given}, no delivery");
            let (delivery, parts) = delivery();
            let with = subscriber_of(
                tracing_subscriber::EnvFilter::new(given),
                ferrobase::LogFormat::Text,
                Buffer::default().writer(),
                false,
                Some(parts),
            );
            assert_eq!(with.max_level_hint(), Some(want), "{given}, delivery off");
            // The other way: a delivery that opens after the build raises the hint (its spans pass at each level), and
            // the hint that the hold took at the build does not keep it low.
            let data = ferrobase_testlog::private_tempdir();
            delivery.open_database(data.path(), database(LevelFilter::INFO)).expect("the log database opens");
            assert_eq!(with.max_level_hint(), Some(LevelFilter::TRACE), "{given}, delivery on");
            delivery.stop();
        }
    }

    /// A record of the `log` crate through the bridge, the form in which `rustls` and `tungstenite` log.
    fn bridge(level: tracing_log::log::Level, target: &str, marker: &str) {
        tracing_log::format_trace(&tracing_log::log::Record::builder().args(format_args!("{marker}")).level(level).target(target).build())
            .expect("traced");
    }

    /// The hold (`ferrobase_log::held`) in the subscriber of the binary, under each `RUST_LOG` that names `TRACE`:
    /// `tungstenite` (each frame with its payload at `TRACE`) and a target that no table names are held above `DEBUG` on
    /// stderr and in the log database at `TRACE`; our own targets keep `TRACE`. Bridged and native records, text and JSON.
    /// The record right after the held ones is an allowed one on the same thread: a refusal of the outer layer leaves no
    /// stale answer of a per-layer filter (`AskEachTime`).
    #[test]
    fn tungstenite_frames_are_held_at_every_filter() {
        use tracing_log::log::Level;
        let held = ["frame-trace-held", "native-frame-trace-held", "foreign-trace-held", "native-foreign-trace-held"];
        let kept = [
            "after-held-kept",
            "frame-debug-kept",
            "foreign-debug-kept",
            "native-foreign-debug-kept",
            "own-trace-kept",
            "native-own-trace-kept",
        ];
        for format in [ferrobase::LogFormat::Text, ferrobase::LogFormat::Json] {
            for given in ["trace", "tungstenite=trace", "tungstenite::protocol=trace"] {
                let (text, rows) = new_output(format, given, Some(tracing::level_filters::LevelFilter::TRACE), || {
                    bridge(Level::Trace, "tungstenite::protocol", "frame-trace-held");
                    tracing::trace!(target: "tungstenite::protocol", "native-frame-trace-held");
                    bridge(Level::Trace, "some_foreign_crate::module", "foreign-trace-held");
                    tracing::trace!(target: "some_foreign_crate::native", "native-foreign-trace-held");
                    tracing::error!(target: "ferrobase::held_test", "after-held-kept");
                    bridge(Level::Debug, "tungstenite::protocol", "frame-debug-kept");
                    bridge(Level::Debug, "some_foreign_crate::module", "foreign-debug-kept");
                    tracing::debug!(target: "some_foreign_crate::native", "native-foreign-debug-kept");
                    bridge(Level::Trace, "ferrobase_sync::server", "own-trace-kept");
                    tracing::trace!(target: "ferrobase::held_test", "native-own-trace-kept");
                });
                for marker in held {
                    assert!(!text.contains(marker), "{format:?} {given}: {marker} on stderr: {text}");
                    assert!(!rows.iter().any(|row| row == marker), "{format:?} {given}: {marker} in the rows: {rows:?}");
                }
                for marker in kept {
                    assert!(rows.iter().any(|row| row == marker), "{format:?} {given}: {marker} not in the rows: {rows:?}");
                }
                // `RUST_LOG=tungstenite=trace` lets only tungstenite through to stderr.
                let on_stderr: &[&str] = if given == "trace" { &kept } else { &["frame-debug-kept"] };
                for marker in on_stderr {
                    assert!(text.contains(marker), "{format:?} {given}: {marker} not on stderr: {text}");
                }
            }
        }
    }

    /// The line without its time stamp (the first word) and with the elapsed times of a span replaced by `X`.
    fn steady(text: &str) -> String {
        let mut out = String::new();
        for line in text.lines() {
            let rest = line.split_once(' ').map_or("", |(_, rest)| rest);
            let mut left = rest;
            while let Some(at) = ["time.busy=", "time.idle="].iter().filter_map(|key| left.find(key).map(|at| (at, key.len()))).min() {
                let (start, key) = at;
                out.push_str(&left[..start + key]);
                out.push('X');
                let after = &left[start + key..];
                left = after.find(' ').map_or("", |end| &after[end..]);
            }
            out.push_str(left);
            out.push('\n');
        }
        out
    }

    /// The fixed sequence of events of M1 and M2.
    fn sequence() {
        let job = tracing::info_span!("ferrobase.job", job = "j", outcome = tracing::field::Empty);
        job.in_scope(|| {
            tracing::info!(n = 1, "inside");
            job.record("outcome", "ok");
        });
        drop(job);
        tracing::debug!("debug-line");
        tracing::warn!(target: "ferrobase::server_code", message = "q\"x");
    }

    /// The messages in the log database of `data`.
    fn stored(data: &std::path::Path) -> Vec<String> {
        let file = std::fs::canonicalize(data).expect("the data directory").join("db").join("logs.sqlite");
        let query = ferrobase_log::read::Query { min_level: tracing::Level::TRACE, since: None, grep: None, limit: 1000 };
        let (lines, _) = ferrobase_log::read::read(&file, &query, 0).expect("the log rows");
        lines.into_iter().map(|line| line.message).collect()
    }

    fn delivery() -> (ferrobase_log::layer::Delivery, ferrobase_log::layer::DeliveryParts) {
        ferrobase_log::layer::Delivery::new(std::sync::Arc::new(ferrobase_data::SystemClock))
    }

    fn database(level: tracing::level_filters::LevelFilter) -> ferrobase_log::database::DatabaseConfig {
        ferrobase_log::database::DatabaseConfig { level, keep_days: 14 }
    }

    /// What the text subscriber that `init_tracing` built before the delivery layer (a global filter) writes for `work`.
    fn old_text(work: impl FnOnce()) -> String {
        ferrobase_testlog::keep_call_sites_open();
        let buffer = Buffer::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(buffer.writer())
            .log_internal_errors(false)
            .with_ansi(false)
            .fmt_fields(ferrobase::log_format::LogFields)
            .with_env_filter(tracing_subscriber::EnvFilter::new("info,rustls=error"))
            .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
            .finish();
        tracing::subscriber::with_default(subscriber, work);
        buffer.text()
    }

    /// What the JSON subscriber that `init_tracing` built before the delivery layer writes for `work`.
    fn old_json(work: impl FnOnce()) -> String {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::{Layer, filter::FilterExt};
        ferrobase_testlog::keep_call_sites_open();
        let buffer = Buffer::default();
        let layer = tracing_subscriber::fmt::layer()
            .json()
            .with_current_span(true)
            .with_span_list(true)
            .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
            .with_writer(buffer.writer())
            .log_internal_errors(false)
            .with_filter(tracing_subscriber::EnvFilter::new("info,rustls=error").or(tracing_subscriber::filter::filter_fn(is_span)));
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), work);
        buffer.text()
    }

    /// What `subscriber_of` writes for `work` with the stderr filter `filter`, and the messages in the log database
    /// when `database_level` is given: the delivery is on from the start of `work` at that level, and off otherwise.
    fn new_output(
        format: ferrobase::LogFormat,
        filter: &str,
        database_level: Option<tracing::level_filters::LevelFilter>,
        work: impl FnOnce(),
    ) -> (String, Vec<String>) {
        ferrobase_testlog::keep_call_sites_open();
        let data = ferrobase_testlog::private_tempdir();
        let buffer = Buffer::default();
        let (delivery, parts) = delivery();
        let subscriber = subscriber_of(tracing_subscriber::EnvFilter::new(filter), format, buffer.writer(), false, Some(parts));
        tracing::subscriber::with_default(subscriber, || {
            if let Some(level) = database_level {
                delivery.open_database(data.path(), database(level)).expect("the log database opens");
            }
            work();
            delivery.flush();
        });
        delivery.stop();
        let rows = if database_level.is_some() { stored(data.path()) } else { Vec::new() };
        (buffer.text(), rows)
    }

    /// The objects of a JSON output with no time stamp and with the elapsed times of a span replaced by `X`.
    fn steady_json(text: &str) -> Vec<serde_json::Value> {
        text.lines()
            .map(|line| {
                let mut object: serde_json::Value = serde_json::from_str(line).expect("a JSON object");
                object.as_object_mut().expect("an object").remove("timestamp");
                for key in ["time.busy", "time.idle"] {
                    if let Some(value) = object["fields"].get_mut(key) {
                        *value = serde_json::Value::from("X");
                    }
                }
                object
            })
            .collect()
    }

    /// `sequence` inside a debug span of Ferrobase, which only the delivery at a low level lets through.
    fn wrapped_sequence() {
        tracing::debug_span!(target: "ferrobase.x", "ferrobase.wrap", wrap = 1).in_scope(sequence);
    }

    /// M1: the bytes on stderr are the bytes that the subscriber wrote before the delivery layer (global filter).
    #[test]
    fn the_stderr_text_is_the_same() {
        let old = old_text(sequence);
        let (new, _) = new_output(ferrobase::LogFormat::Text, "info", None, sequence);
        assert!(old.contains("outcome=\"ok\""), "{old}");
        assert!(!old.contains("debug-line"), "{old}");
        assert_eq!(steady(&new), steady(&old));
    }

    /// M1 with the delivery on: the debug span of Ferrobase that only the delivery enables is not on stderr.
    #[test]
    fn the_stderr_text_is_the_same_with_the_database_open() {
        let old = old_text(wrapped_sequence);
        let (new, rows) =
            new_output(ferrobase::LogFormat::Text, "info", Some(tracing::level_filters::LevelFilter::TRACE), wrapped_sequence);
        assert!(!old.contains("ferrobase.wrap"), "{old}");
        assert!(rows.iter().any(|row| row == "debug-line"), "the database holds the debug line: {rows:?}");
        assert_eq!(steady(&new), steady(&old));
    }

    /// The JSON twin of M1, with the delivery off and on.
    #[test]
    fn the_stderr_json_is_the_same() {
        let old = steady_json(&old_json(wrapped_sequence));
        assert!(old.iter().any(|object| object["fields"]["message"] == "inside"), "{old:?}");
        let (off, _) = new_output(ferrobase::LogFormat::Json, "info", None, wrapped_sequence);
        assert_eq!(steady_json(&off), old);
        let (on, rows) = new_output(ferrobase::LogFormat::Json, "info", Some(tracing::level_filters::LevelFilter::TRACE), wrapped_sequence);
        assert_eq!(steady_json(&on), old);
        assert!(rows.iter().any(|row| row == "inside"), "the database holds the line of a JSON subscriber: {rows:?}");
    }

    /// A call site that is hit while the delivery is off, and again after the database opens: the early line is on stderr
    /// only, the later one is in both (fact B4 in the real composition).
    #[test]
    fn a_call_site_hit_before_the_open_reaches_the_database_after_it() {
        fn hit() {
            tracing::info!("site-m5");
        }
        ferrobase_testlog::keep_call_sites_open();
        let data = ferrobase_testlog::private_tempdir();
        let buffer = Buffer::default();
        let (delivery, parts) = delivery();
        let subscriber =
            subscriber_of(tracing_subscriber::EnvFilter::new("info"), ferrobase::LogFormat::Text, buffer.writer(), false, Some(parts));
        tracing::subscriber::with_default(subscriber, || {
            hit();
            delivery.open_database(data.path(), database(tracing::level_filters::LevelFilter::INFO)).expect("the log database opens");
            hit();
            delivery.flush();
        });
        delivery.stop();
        assert_eq!(buffer.text().matches("site-m5").count(), 2, "{}", buffer.text());
        assert_eq!(stored(data.path()).iter().filter(|row| *row == "site-m5").count(), 1);
    }

    /// The twin of M4 for a record of the `log` bridge, the form in which `rustls` logs: its `debug`, `info` and `warn`
    /// records are in no output; its `error` record is.
    #[test]
    fn rustls_debug_through_the_log_bridge_reaches_no_output() {
        fn bridged(level: tracing_log::log::Level, target: &str, args: std::fmt::Arguments<'_>) {
            let record = tracing_log::log::Record::builder().args(args).level(level).target(target).build();
            tracing_log::format_trace(&record).expect("traced");
        }
        let (text, rows) = new_output(ferrobase::LogFormat::Text, "debug", Some(tracing::level_filters::LevelFilter::TRACE), || {
            bridged(tracing_log::log::Level::Debug, "rustls::client::hs", format_args!("host-bridge"));
            bridged(tracing_log::log::Level::Info, "rustls::client::hs", format_args!("info-bridge"));
            bridged(tracing_log::log::Level::Warn, "rustls::msgs::handshake", format_args!("warn-bridge"));
            bridged(tracing_log::log::Level::Error, "rustls::common_state", format_args!("error-bridge"));
            bridged(tracing_log::log::Level::Debug, "other", format_args!("other-bridge"));
        });
        for held in ["host-bridge", "info-bridge", "warn-bridge"] {
            assert!(!text.contains(held), "{held}: {text}");
            assert!(!rows.iter().any(|row| row == held), "{held}: {rows:?}");
        }
        assert!(text.contains("error-bridge"), "{text}");
        assert!(text.contains("other-bridge"), "the twin: another target at debug is written: {text}");
        assert!(rows.iter().any(|row| row == "error-bridge"), "{rows:?}");
        assert!(rows.iter().any(|row| row == "other-bridge"), "{rows:?}");
    }

    /// M2: the JSON format keeps the spans of Ferrobase under a `warn` filter.
    #[test]
    fn json_keeps_its_spans() {
        ferrobase_testlog::keep_call_sites_open();
        let buffer = Buffer::default();
        let subscriber =
            subscriber_of(tracing_subscriber::EnvFilter::new("warn"), ferrobase::LogFormat::Json, buffer.writer(), false, None);
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::debug_span!(target: "ferrobase.x", "ferrobase.route", route = "/r");
            span.in_scope(|| tracing::warn!("in-route"));
        });
        let text = buffer.text();
        let lines: Vec<serde_json::Value> = text.lines().map(|line| serde_json::from_str(line).expect("a JSON object")).collect();
        // The end of the span is one more object, without a message.
        let events: Vec<_> = lines.iter().filter(|line| line["fields"]["message"] == "in-route").collect();
        assert_eq!(events.len(), 1, "{text}");
        let spans = events[0]["spans"].as_array().expect("a span list");
        assert!(spans.iter().any(|span| span["name"] == "ferrobase.route"), "{text}");
    }

    /// M3: the database has its own level, apart from the stderr filter.
    #[test]
    fn the_delivery_sees_its_own_level() {
        use tracing::level_filters::LevelFilter;
        ferrobase_testlog::keep_call_sites_open();
        for (stderr, level, in_stderr, in_database) in [
            ("info", LevelFilter::DEBUG, ["inf-m3"].as_slice(), ["dbg-m3", "inf-m3"].as_slice()),
            ("debug", LevelFilter::WARN, ["dbg-m3", "inf-m3"].as_slice(), [].as_slice()),
        ] {
            let data = ferrobase_testlog::private_tempdir();
            let buffer = Buffer::default();
            let (delivery, parts) = delivery();
            let subscriber =
                subscriber_of(tracing_subscriber::EnvFilter::new(stderr), ferrobase::LogFormat::Text, buffer.writer(), false, Some(parts));
            tracing::subscriber::with_default(subscriber, || {
                delivery.open_database(data.path(), database(level)).expect("the log database opens");
                tracing::debug!("dbg-m3");
                tracing::info!("inf-m3");
                delivery.flush();
            });
            delivery.stop();
            let text = buffer.text();
            for marker in ["dbg-m3", "inf-m3"] {
                assert_eq!(text.contains(marker), in_stderr.contains(&marker), "{stderr}: {marker} on stderr: {text}");
            }
            let rows = stored(data.path());
            for marker in ["dbg-m3", "inf-m3"] {
                assert_eq!(
                    rows.iter().any(|row| row == marker),
                    in_database.contains(&marker),
                    "{stderr}: {marker} in the database: {rows:?}"
                );
            }
        }
    }

    /// M4: no output shows a `debug`, `info` or `warn` record of `rustls`; its `error` record is in both.
    #[test]
    fn rustls_debug_reaches_no_output() {
        ferrobase_testlog::keep_call_sites_open();
        let data = ferrobase_testlog::private_tempdir();
        let buffer = Buffer::default();
        let (delivery, parts) = delivery();
        let subscriber =
            subscriber_of(tracing_subscriber::EnvFilter::new("debug"), ferrobase::LogFormat::Text, buffer.writer(), false, Some(parts));
        tracing::subscriber::with_default(subscriber, || {
            delivery.open_database(data.path(), database(tracing::level_filters::LevelFilter::TRACE)).expect("the log database opens");
            tracing::debug!(target: "rustls::client::hs", "host-m4");
            tracing::info!(target: "rustls::client::hs", "info-m4");
            tracing::warn!(target: "rustls::msgs::handshake", "warn-m4");
            tracing::error!(target: "rustls::common_state", "error-m4");
            delivery.flush();
        });
        delivery.stop();
        let text = buffer.text();
        let rows = stored(data.path());
        for held in ["host-m4", "info-m4", "warn-m4"] {
            assert!(!text.contains(held), "{held}: {text}");
            assert!(!rows.iter().any(|row| row == held), "{held}: {rows:?}");
        }
        assert!(text.contains("error-m4"), "{text}");
        assert!(rows.iter().any(|row| row == "error-m4"), "{rows:?}");
    }

    /// The environment variable that makes [`a_filter_query_with_no_event_loses_no_line`] run its child part.
    const QUERY_CHILD: &str = "FERROBASE_TEST_QUERY_CHILD";

    /// A question to the subscriber that no event follows (`tracing::enabled!`, the `log` bridge, or the call site that a
    /// second thread reaches while the first registers it, as Rolldown's `enabled!(TRACE)` in parallel hooks) does not
    /// make the stderr layer lose the next line of a call site that both outputs take. The serve test of the refused cache
    /// lost its line `react compiler` in this way. The child has the subscriber of `init_tracing` as the global default
    /// and no other dispatcher: a second dispatcher (as `keep_call_sites_open` makes in this process) hides the fault.
    /// Mutation: the stderr filter of `subscriber_of` gives `always` again → the child writes no `after-the-query`.
    #[test]
    fn a_filter_query_with_no_event_loses_no_line() {
        const NAME: &str = "tests::a_filter_query_with_no_event_loses_no_line";
        if std::env::var_os(QUERY_CHILD).is_some() {
            let data = ferrobase_testlog::private_tempdir();
            let buffer = Buffer::default();
            let (delivery, parts) = delivery();
            let subscriber = subscriber_of(
                tracing_subscriber::EnvFilter::new("info,rolldown=warn"),
                ferrobase::LogFormat::Text,
                buffer.writer(),
                false,
                Some(parts),
            );
            tracing::subscriber::set_global_default(subscriber).expect("the only global default");
            delivery.open_database(data.path(), database(tracing::level_filters::LevelFilter::INFO)).expect("the log database opens");
            // The stderr filter refuses it and the delivery takes it: the call site is "sometimes", so `enabled` asks
            // each filter, and no event follows.
            assert!(tracing::enabled!(target: "rolldown_plugin", tracing::Level::INFO));
            tracing::info!("after-the-query");
            delivery.flush();
            delivery.stop();
            println!("CHILD-TEXT {:?}", buffer.text());
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
            .args(["--exact", NAME, "--nocapture", "--test-threads", "1"])
            .env(QUERY_CHILD, "1")
            .output()
            .expect("the child runs");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let report = format!("status {:?}\n{stdout}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "{report}");
        let text =
            stdout.lines().find_map(|line| line.split_once("CHILD-TEXT ").map(|(_, text)| text)).unwrap_or_else(|| panic!("{report}"));
        assert!(text.contains("after-the-query"), "the stderr layer lost the line: {report}");
    }

    fn serve_args(extra: &[&str]) -> Result<Cli, clap::Error> {
        let mut args = vec!["ferrobase", "serve", "--app", "app", "--data", "data"];
        args.extend_from_slice(extra);
        Cli::try_parse_from(args)
    }

    fn storage_of(cli: Cli) -> ferrobase::StorageSettings {
        let Command::Serve { wal_ceiling_mb, .. } = cli.command else { panic!("a serve command") };
        let given = ferrobase::serve_settings::ServeGiven { wal_ceiling_mb, ..Default::default() };
        let registry = ferrobase::serve_settings::registry().expect("the registry");
        ferrobase::serve_settings::resolve(&given, &ferrobase_config::Layers::default(), &registry).expect("the values").storage
    }

    #[test]
    fn the_wal_ceiling_flag_sets_the_storage_setting() {
        assert_eq!(storage_of(serve_args(&["--wal-ceiling-mb", "64"]).unwrap()).wal_ceiling, 64 * 1024 * 1024);
        assert_eq!(storage_of(serve_args(&[]).unwrap()).wal_ceiling, ferrobase_data::DEFAULT_WAL_CEILING);
    }

    #[test]
    fn a_wal_ceiling_of_zero_is_refused() {
        let Err(error) = serve_args(&["--wal-ceiling-mb", "0"]) else { panic!("0 is refused") };
        assert!(error.to_string().contains("--wal-ceiling-mb"), "{error}");
    }

    #[test]
    fn the_row_limit_is_from_1_to_the_production_limit() {
        for refused in ["0", "10001", "18446744073709551615"] {
            let Err(error) = serve_args(&["--row-limit", refused]) else { panic!("{refused} is refused") };
            assert!(error.to_string().contains("--row-limit"), "{error}");
        }
        for accepted in ["1", "10000"] {
            let cli = serve_args(&["--row-limit", accepted]).unwrap_or_else(|error| panic!("{accepted}: {error}"));
            let Command::Serve { row_limit, .. } = cli.command else { panic!("a serve command") };
            assert_eq!(row_limit.map(|rows| rows.to_string()).as_deref(), Some(accepted));
        }
        assert_eq!(ferrobase_data::MAX_SNAPSHOT_ROWS, 10_000);
        assert_eq!(ferrobase_data::MAX_DELTA_ENTRIES, 10_000);
    }
}
