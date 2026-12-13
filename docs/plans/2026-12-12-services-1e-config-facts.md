# Part 1e-1 (configuration and secrets): the facts

This file belongs to `docs/plans/2026-12-12-services-1e-config.md`. Part A holds the facts that were checked on 2026-12-12 against the branch `services-1e` at `eec1f3e7` (main after 1a to 1d, 2a to 2c, 3a, 5a to 5e). Part B holds the facts that Task 1 checks and answers in this file before any change of behaviour. A task cites a fact as "fact F7". A fact that turns out different is not a reason to guess: the implementer writes the answer below the item and reports the tasks that it changes.

## Part A. Checked on 2026-12-12

### The workspace

- **F1.** `Cargo.toml` has `members = ["crates/*"]`, so a new directory `crates/ferrobase-config` is a member with no edit of the member list. The workspace lints are `unsafe_code = "forbid"`, `missing_docs = "warn"` and the pedantic list (lines 120 to 160). `rust-version = "1.97"`.
- **F2.** `Cargo.lock` has no `toml` package. It has `toml_edit` 0.25.21, `toml_datetime` and `toml_parser` through other crates. `toml` 1.2.3 is the newest stable on crates.io (2026-11-25), minimum Rust 1.85; its features are `debug`, `default` (`std`, `serde`, `parse`, `display`), `display`, `fast_hash`, `parse`, `preserve_order`, `serde`, `std`, `unbounded`.
- **F3.** `serde_json` in the workspace has `preserve_order` and `arbitrary_precision` (`Cargo.toml` line 75). A number in a `serde_json::Value` keeps its text.
- **F4.** The workspace has `nix` =0.30.1 only as a dependency of `ferrobase-auth` and `ferrobase` (`[target.'cfg(unix)'.dependencies]`), with the features `fs` and `user`.

### The settings of 1c

- **F5.** `crates/ferrobase-auth/src/settings.rs`: `pub struct Sources { flags, env: EnvValues, package_json }` (line 23); `SettingKind` (line 35); `pub struct SettingKey { key, kind, default, from_package_json }` (line 71); `AuthSettings::KEYS` holds 44 keys (lines 304 to 349); `AuthSettings::env_name` (line 354); `AuthSettings::load(&Sources)` (line 391); the private `collect` (line 590) reads the flags, then the env names of the sections `AUTH` and `HTTP` (an unknown one stops the load, line 613 to 620), then the env values, then `package.json` (`PACKAGE_KEYS`, line 588). The private `enum Source { Flag, Env(String, EnvSource), Package, Default }` (line 219) and `enum Raw { Texts(Vec<String>), Json(Value) }` (line 242).
- **F6.** A secret key in 1c is a key whose last part is `secretKey` or `clientSecret` (`SECRET_NAMES`, line 98). The provider secrets are the env names `FERROBASE_AUTH_PROVIDER_<ID>_CLIENT_SECRET` (lines 528 to 583); `collect` skips them in the unknown-name check (line 615).
- **F7.** `crates/ferrobase-auth/tests/settings.rs` has the tests `settings_precedence` (line 45), `settings_env_names` (line 97, which asserts 44 keys at line 144), `settings_defaults`, `secrets_not_in_package_json` (line 329), `deployment_values_not_in_package_json` (line 376) and `env_file_rules` (line 391). Its helper `sources(more_flags, process, file, package_json)` is at line 23.
- **F8.** `EnvValues` and `EnvSource` are in `crates/ferrobase-auth/src/secrets.rs` (lines 324 to 372). `EnvValues::new(process, file)` keeps the names that start with `FERROBASE_`; `get(name)` gives the process value first; `names()` gives each name with its source. Its `Debug` prints names only.
- **F9.** `crates/ferrobase-auth/src/envfile.rs`: `pub fn read_with(path, app, prebuilt) -> AuthResult<BTreeMap<String, String>>` (line 96) holds the `.env` rules of 1c section 24.1 (mode 0600 or 0400, owner, no hard link, not in the app or prebuilt directory).

### The binary

- **F10.** `crates/ferrobase/src/lib.rs`: `pub struct Settings` (line 140) with `retention: Retention`, `sync: SyncSettings`, `storage: StorageSettings`, `server_code: ServerCodeSettings`, `native`, `auth: AuthStart`, `allow_acl`. `pub struct AuthStart { flags: Vec<(String, String)>, env_file: Option<PathBuf> }` (line 163). `fn ferrobase_environment()` (line 178) reads the `FERROBASE_` process variables. `fn load_auth_settings` (line 193) and `pub(crate) fn load_auth_settings_of(app, data, prebuilt, start)` (line 199) build `Sources` and call `AuthSettings::load`.
- **F11.** `crates/ferrobase/src/main.rs`, `Command::Serve` (lines 147 to 274): `--port` (`default_value_t = 8080`), `--public-url`, `--trusted-proxy`, `--env-file`, `--set`, `--allow-acl`, `--source-maps`, `--prebuilt`, `--tombstone-retention-days` and `--write-key-retention-days` (`default_value_t = 7`), `--allow-origin`, `--max-connections`, `--max-connections-per-user`, `--max-closing-sockets` (each with a `default_value_t`), the hidden `--ping-interval-ms`, `--idle-timeout-ms`, `--aggregate-interval-ms`, `--wal-ceiling-mb` (`default_value_t = 256`), `server_code: Box<ServerCodeFlags>` (flattened), `--log-format`, the test flags, `--native`, `--native-channel`, `--prebuilt-native`, `--ota-allow-plain-js`. The arm that builds `Settings` is at lines 1060 to 1142. `init_tracing` runs before the command (line 942) and reads `--log-format`.
- **F12.** `crates/ferrobase/src/server_code_settings.rs`: `pub struct ServerCodeFlags` (line 151) has 25 fields, each an `Option`; `ServerCodeFlags::settings()` (line 251) checks the values and names flags in its messages; the private `resolve()` (line 300) fills each `None` with its default.
- **F13.** `crates/ferrobase/src/auth_command.rs`: `pub struct Common { data, json, app, public_url, env_file }` (line 35); `pub async fn run(command)` (line 497) builds the request line and sends it through the socket or runs it directly (lines 530 to 550); `fn scrub_secrets` (line 560) removes `clientSecret`, `password`, `passwordHash` and `key` from the line; `fn direct_settings` (line 710); `fn direct` (line 729); `fn open_database` (line 769).

### The secrets and the guard of 1c

- **F14.** `crates/ferrobase-auth/src/secrets.rs`: `KEYED_TABLES: [&str; 6]` (line 58); `pub struct Wrapped { table, key_column, value_column, label, bound_columns }` (line 71); `pub static WRAPPED` with 6 entries (line 92); `rewrap_all` (line 131) builds its statements from the constants of `WRAPPED` only; `pub enum WrapLabel` with 5 labels and `const ALL` (lines 389 to 427); `WrapKey::seal(table, row, plain)` (line 511) and `WrapKey::open(table, row, sealed)` (line 529); `MasterKey::wrap_key(label)` (line 1043); `pub(crate) struct KeyBinding` and `KeyBinding::write(conn)` (lines 1057 to 1075); `fn database_has_keyed_rows` (line 1118) reads `KEYED_TABLES`.
- **F15.** `crates/ferrobase-auth/src/schema.rs`: `PRIVATE_TABLES` has 17 names (line 22); the `TABLES` text (line 43) makes each with `CREATE TABLE IF NOT EXISTS`; `AUTH_GUARD` (line 211) gives `PRIVATE_TABLES` to the guard of the data core (`crates/ferrobase-data/src/guard.rs`, `AuthGuard::private_tables`, line 35); `install(db)` (line 250). `crates/ferrobase-auth/tests/schema.rs` line 134 asserts `PRIVATE_TABLES.len() == 17`; `crates/ferrobase-auth/tests/rotate_master.rs` line 567 asserts that each table of `WRAPPED` is a private table.
- **F16.** `crates/ferrobase-auth/src/ops.rs`: `fn note(tx, event, user, actor, now, detail)` (line 199) writes one row of `_auth_events`; `pub fn key_rotate_master` (line 798); `pub fn reset_secrets(data, db, clock)` (line 876) deletes the rows of each table of `KEYED_TABLES` (line 898 to 901); `settings_get` and `settings_set` (lines 964 and 973) show the form of an op that writes with `db.system_write`.
- **F17.** `crates/ferrobase-auth/src/control.rs`: `pub async fn dispatch(auth, actor, request) -> Value` (line 465); the private `run` matches the op text (lines 489 to 586), each arm reads its args with `args(&op, given)` into a `#[serde(deny_unknown_fields)]` struct, and runs blocking work with `auth.blocking(...)`.
- **F18.** `crates/ferrobase-auth/src/service.rs`: `pub enum Actor` (line 59); `pub struct AuthParts { db, data, settings, master, timer, mailer, sockets }` (used at line 385); `Auth::master()` (line 552) gives the current key; a value is sealed on the writer with the key that it reads there (`oidc/providers.rs` lines 481 to 487).

### Other users of `FERROBASE_` names

- **F19.** Names in the code that are not settings: `FERROBASE_SECRET_KEY`, `FERROBASE_PUBLIC_*` (env values of the build, part 5a), `FERROBASE_E2E_*`, `FERROBASE_DEV_CA_DIR`, `FERROBASE_DEVICE_LOCK_*`, `FERROBASE_BLESS`, `FERROBASE_TEST_*`, `FERROBASE_HERMESC`, `FERROBASE_CHILD`, `FERROBASE_WRITE_VECTORS`, `FERROBASE_ROW`. None starts with the prefix of a section of the plan (`FERROBASE_HTTP_`, `FERROBASE_AUTH_`, `FERROBASE_SERVER_CODE_`, `FERROBASE_SYNC_`, `FERROBASE_RETENTION_`, `FERROBASE_STORAGE_`) or of the test section `probe` (`FERROBASE_PROBE_`). The names `FERROBASE_TEST_HOLD_MAIN`, `FERROBASE_TEST_DEV_END_ON_STDIN` and others exist, so no section, also of a test, is named `test` (pre-flight S1).

### Checked by the pre-flight review (2026-12-12)

- **F21.** `crates/ferrobase-auth/tests/rotate_master.rs` line 510 asserts `WRAPPED.len() == 6`.
- **F22.** `crates/ferrobase-auth/src/envfile.rs` lines 24 to 32: the `.env` file is opened with `O_NOFOLLOW | O_NONBLOCK`, and the type check is on the open file (`file.metadata()`).
- **F23.** `crates/ferrobase/src/test_main.rs`: the binary `ferrobase-test` (`crates/ferrobase/Cargo.toml` lines 18 to 20, `required-features = ["test-support"]`) has one subcommand, `Serve` (line 21). `crates/ferrobase/tests/common/mod.rs`: `start_app` (line 225) and `start_app_with` (line 230) run `CARGO_BIN_EXE_ferrobase` (line 118).
- **F24.** Each `AuthParts { … }` literal: `crates/ferrobase-auth/src/test_support.rs:409`, `crates/ferrobase/src/auth_command.rs:744`, `crates/ferrobase/src/backend.rs:509`. The direct path drops `env` after `MasterKey::load` (`auth_command.rs:737`).
- **F25.** `--source-maps` has `conflicts_with = "prebuilt"` (`main.rs` line 179).
- **F26.** `crates/ferrobase/tests/settings.rs` tests `ServerCodeFlags` and its messages.
- **F27.** `read_secret_file` (`auth_command.rs` line 379) has no mode check, and its message says "client secret file".
- **F28.** `origin/js-runtime-3b` does not exist (3b is not pushed). In 3b (`/Users/nas/code/ferrobase-3b`, `85b420da`) the route and fetch flags are a nested `#[command(flatten)] routes: RouteFlags` of `ServerCodeFlags` (lines 309 to 343), `migration_step_limit_ms` is a field of `ServerCodeFlags` (line 280), and `fetch_allow_cidr` is a `Vec<IpNet>`.
- **F29.** The guard tests of `crates/ferrobase-auth/tests/guard.rs` (lines 121, 526, 557) test DDL and triggers; no test there loops over raw reads of private tables through a reader. The log helper `log_lines` of `rotate_master.rs` (line 42) is private to that file.
- **F30.** The master spec line 161 says "17 private tables".

### Part 3b (branch `js-runtime-3b`, not merged)

- **F20.** 3b ruling 33 adds the flags `--route-calls`, `--route-wait-ms`, `--route-body-limit-mb`, `--route-stream-limit-mb`, `--route-stream-limit-ms`, `--fetch-allow-cidr` (repeatable), `--fetch-calls`, `--fetch-connections` to `serve`, `dev` and `test-server`, in `crates/ferrobase/src/server_code_settings.rs` (3b plan 2, Task 16). Its Task 10b adds `--migration-step-limit-ms`. 3b also changes `Cargo.toml` (ruling 24). The 1e-1 branch and the 3b branch both change `server_code_settings.rs` and `main.rs`.

## Part B. Task 1 checks these and writes each answer here

- **B1.** `git merge-base --is-ancestor eec1f3e7 HEAD` is true, and `git log --oneline -1 origin/main` names the base. Is 3b merged to `main` at this time? Decide by content, not by a branch name (fact F28): `git grep -q route_calls origin/main -- crates/ferrobase/src/server_code_settings.rs && echo merged`. (Task 12 asks again.)
- **B2.** A `toml::from_str::<toml::Table>` of a file with an integer, a boolean, a string, an array of strings and a nested table, converted to `serde_json::Value` with `serde_json::to_value`, gives the integer as a JSON number whose text is the TOML text (with `arbitrary_precision`). Answer with the output of the probe test.
- **B3.** A TOML text with one key two times (`a = 1` and `a = 2`) is an error of `toml::from_str`. A TOML date value converts to what in JSON? (The reader refuses it if the answer is an object.)
- **B4.** `cargo tree -p ferrobase-config -e normal` after Task 1 shows no other crate of the workspace.
- **B5.** The count of the `#[arg(long …)]` items of `ServerCodeFlags` is 25, and their flag names are the kebab-case form of the field names (`write_runtimes` is `--write-runtimes`). Write the list.
- **B6.** No test of `crates/ferrobase/tests/` sets a `FERROBASE_SERVER_CODE_`, `FERROBASE_SYNC_`, `FERROBASE_RETENTION_` or `FERROBASE_STORAGE_` variable today (`rg`).
- **B7.** The guard refuses a raw read of a private table through the reader connections of server code (1c section 5.5). Fact F29 says no test loops over such reads. Write the call that a test uses for a raw read as server code (`db.sql(origin, …)` or the reader function of `crates/ferrobase-data/src/raw_sql.rs`), with its file and line, so Task 8 can write its own test K1.
