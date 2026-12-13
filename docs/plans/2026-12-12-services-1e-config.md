# Services Part 1e-1: Configuration and Secrets Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A deployment of `serve` is set by one TOML configuration file and the environment, through one registry of keys, and the credentials of later services are stored in the database, sealed with the master key, and changed while the server runs.

**Architecture:** A new crate `ferrobase-config` reads the configuration file, keeps the registry of keys, and gives each key its raw value and its source in the order flag, env, `.env`, file, `package.json`, default. Each owner of settings (the auth crate, `ServerCodeSettings`, the sync and storage settings of the binary) declares its keys and parses its own values. The auth crate gets the private table `_secrets` (sealed with a new HKDF label, covered by rotation, reset and the guard of 1c), a `Secrets` service with a watch channel, and three control-socket ops; the binary gets `ferrobase config show` and `ferrobase config secret set|list|remove`. The test binary `ferrobase-test` gets the same `config` command with a test registry, so the tests can use a secret key before a real one exists.

**Tech Stack:** Rust (edition 2024, workspace `rust-version` 1.97), `toml` 1.2.3 (new), `serde`, `serde_json` (with `preserve_order`, `arbitrary_precision`), `zeroize`, `chacha20poly1305` and `hkdf` through the auth crate, `rusqlite` 0.37, `tokio` (`sync::watch`), `clap` 4, `nix` =0.30.1.

**Spec:** `docs/specs/2026-12-12-services-1e-design.md`, section 5 (binding; an executor reads sections 3, 5, 12 and 13). Parent specs: `docs/specs/2026-12-10-auth-1c-design.md` sections 5.2, 5.5, 10, 24 and 26; `docs/specs/2026-12-06-js-runtime-3-design.md` section 13. Facts: `docs/plans/2026-12-12-services-1e-config-facts.md` (cited as "fact F<n>" and "fact B<n>"). The pre-flight review: `.superpowers/sdd/2026-12-12-services-1e-config/preflight.md` (its findings are applied below; each is named where it changed a task).

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`. The spec's rulings 2 to 14 and 36 to 40 apply; these add the details of the plan.

1. Ruling: `Registry::new` takes an iterator of `KeySpec` values — the auth crate keeps its own `SettingKey` type with the parse kind and gives `KeySpec` values from it — none.
2. Ruling: the configuration file is a source for `serve` and for the direct path of `ferrobase auth` and `ferrobase config`; `dev` reads none (spec ruling 12) — the direct path must see the same settings as the server — none.
3. Ruling: a value of the file is turned into the raw text form that the env gives (an integer and a boolean as their text, an array as its items), so each owner parses one form for flags, env and file; `package.json` keeps its JSON form as in 1c — one parser for each kind — a TOML float or date is refused, which no key needs.
4. Ruling: the hidden test flags of sync (`--ping-interval-ms`, `--idle-timeout-ms`, `--aggregate-interval-ms`) and `--ota-allow-plain-js` stay flags only — they are test seams — none.
5. Ruling (changed by pre-flight B1 and S1): no key of the real registry is a `Place::Secret` key of a service in 1e-1. The tests use the keys of the section `probe` (`probe.number`, `probe.list`, `probe.host`, `probe.secret`; env `FERROBASE_PROBE_*`) from `ferrobase_config::test_keys()` (feature `test-support`). The binary `ferrobase-test` builds its registry with `serve_settings::registry_with(test_keys())` and gets a `config` subcommand; the binary `ferrobase` never holds the test keys — a section named `test` would make the `FERROBASE_TEST_*` names of the test hooks stop a start — the tests of secrets run on `ferrobase-test`, not on the shipped binary.
6. Ruling: `config show` loads the settings as `serve` would and prints `key = value  # source` for each key: the raw value as its source gives it, or `<derived: parsed value>` for a default that other values decide (`serverCode.writeRuntimes`, an empty `auth.firstRole`); for each secret key the source only. It exits 1 with the message of the first error — one command both shows and checks a deployment — none.
7. Ruling: the events are `secret.set` and `secret.removed` in `_auth_events`, with `{key}` as detail; `updated_by` is `cli` for each `Actor::Cli` and the user id for a user — the audit table of 1c already holds each change by `cli` — none.
8. Ruling (pre-flight N6): `AuthSettings::load` calls `layers.check(registry)`, and `serve` also calls it one time before it reads server code; the check runs two times in `serve` — each caller of `load` stays safe alone — a second pass over the keys at start.
9. Ruling (pre-flight S2): `Layers::raw` gives `None` for a `Place::Secret` key; `Layers::secret_source` gives only its source; the value of a secret key reaches code only through `Secrets::get`; `ConfigFile`, `FileValue`, `Layers` and `Raw` have hand-written `Debug` that prints keys and paths only — spec 5.6: a secret is only in `Zeroizing` types — none.
10. Ruling (pre-flight S4): `config show` and the direct `secret.list` change nothing on disk (spec ruling 38) — none.
11. Ruling (pre-flight S8): a test walks the `clap` arguments of `ServerCodeFlags` (with each flattened group) and requires a key for each long flag, and a flag for each key — the branch of 1e-1 or of 3b that merges second then gets a red test — none.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-1e`, branch `services-1e`. Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase`, `/Users/nas/code/ferrobase-1c` or `/Users/nas/code/ferrobase-3b`. Start no container.
- Edit files only with the Edit and Write tools (no `sed -i`, no shell redirection into a source file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. A command below that shows `cargo …` alone runs with this environment.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: when a new name does not exist yet, the task first adds the name with a body that gives a wrong answer (an empty value, an error or `false`; `todo!()` is not permitted), sees the assertion fail, and then writes the code.
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (a wait that fails the test after 60 s, on a failure path only). A test waits on an event: a channel message, a watch value, a process exit, a ready line, a log line. No random test: no proptest and no random input in this plan; ids in tests are `test_id("name")`. No test picks a free port and gives it to another process (port 0 or a refused start only). Each task states these rules again in its line "Test rules".
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X never happens" has a twin that sees X happen without the fault. A test that looks for a secret in output uses a marker of 20 characters or more.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()` and no `#[allow]` on a production path (tests may use them). No `unsafe`: the workspace has `unsafe_code = "forbid"`, and the owner allows unsafe only case by case with explicit approval. Each public item has a doc comment.
- SQL text is never built from a variable value. Each value is bound. An identifier in SQL text is a constant of the code (the table and column names of `WRAPPED` are constants).
- Every request from JS to Rust is built from null-prototype objects (no task of this plan adds JS; a task that does follows it).
- A log line, a span, an error message, a `Debug` text and an answer never hold a secret value, a file's text, or an env value; they hold keys, names, paths and sources.
- No backward compatibility and no upgrade path: the product is not live. Replace a format outright.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its last step; never the whole workspace); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`.
- **Full suites only at the end of the plan and in CI** (Task 12). A task runs its targeted tests.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** A task marked **[Security]** is reviewed after the task and before the next task starts. The implementer lists in the commit message body each check of the task that stops an attack, with the test that holds it.
- A task that finds an interface of an earlier task wrong stops and reports. It does not change the interface alone.

## Review Focus

1. **A configuration file that is a link to a file of another user, a link to a link, a FIFO, or a file that the group can write.** The start stops and names the path; no value of it is read; the start never waits. [Task 3, tests C3, C4 and C7]
2. **A secret key given with `--set`, in the file, or in `package.json`, and a typo of an env name of a known section.** Each stops the start with the key and the source; the value is not in the message. [Task 4, tests L3 and L5]
3. **`secret set` of a key that nothing reads (a typo).** It is `invalid_request`, and no row is written. [Task 9, test S4]
4. **A master key rotation while secrets exist, and `reset-secrets` with only secret rows.** The rotation keeps each value readable; the reset deletes the rows and names the keys; a database that holds only `_secrets` rows never gets a new random key. [Task 8, tests K2, K3 and K4]
5. **A value of a secret in a log line, an answer, a `Debug` text, a database file (with its WAL) or the request line kept by the CLI.** None holds it. [Task 4, test L6; Task 9, test S6; Task 10, tests X1 and X3]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-config/{Cargo.toml,src/lib.rs}`, `crates/ferrobase-config/tests/facts_1e1.rs` | `Cargo.toml` (the `toml` line), the facts file (part B) |
| 2 | `crates/ferrobase-config/src/{env.rs,registry.rs}`, `crates/ferrobase-config/tests/registry.rs` | `crates/ferrobase-config/{Cargo.toml,src/lib.rs}`, `crates/ferrobase-auth/src/secrets.rs` (re-export), `crates/ferrobase-auth/Cargo.toml` (the dependency, and `test-support` turns on `ferrobase-config/test-support`) |
| 3 | `crates/ferrobase-config/src/file.rs`, `crates/ferrobase-config/tests/file.rs` | `crates/ferrobase-config/Cargo.toml` (`nix`), `lib.rs` |
| 4 | `crates/ferrobase-config/src/layers.rs`, `crates/ferrobase-config/tests/layers.rs` | `lib.rs` |
| 5 | | `crates/ferrobase-auth/src/{settings.rs,test_support.rs}`, `crates/ferrobase-auth/tests/settings.rs`, `crates/ferrobase/src/lib.rs` |
| 6 | `crates/ferrobase/src/serve_settings.rs`, `crates/ferrobase/tests/serve_settings.rs` | `crates/ferrobase/src/{server_code_settings.rs,lib.rs,main.rs,auth_command.rs}`, `crates/ferrobase/tests/serve.rs`, `crates/ferrobase/Cargo.toml` (`ferrobase-config`) |
| 7 | `crates/ferrobase/src/config_command.rs`, `crates/ferrobase/tests/config_cli.rs` | `main.rs`, `lib.rs` |
| 8 | `crates/ferrobase-auth/tests/config_secrets_table.rs` | `crates/ferrobase-auth/src/{schema.rs,secrets.rs,ops.rs}`, `crates/ferrobase-auth/tests/{schema.rs,rotate_master.rs}`, `crates/ferrobase/src/auth_command.rs` (the reset text), `crates/ferrobase/tests/auth_cli.rs` |
| 9 | `crates/ferrobase-auth/src/config_secrets.rs`, `crates/ferrobase-auth/tests/config_secrets.rs` | `crates/ferrobase-auth/src/{service.rs,lib.rs,test_support.rs}`, `crates/ferrobase/src/{auth_command.rs,backend.rs}` (the `AuthParts` literals, fact F24) |
| 10 | `crates/ferrobase/tests/config_secret_cli.rs` | `crates/ferrobase-auth/src/control.rs`, `crates/ferrobase-auth/tests/control.rs`, `crates/ferrobase/src/{auth_command.rs,config_command.rs,test_main.rs,main.rs,lib.rs}`, `crates/ferrobase/tests/common/mod.rs` (`start_test_server`), `crates/ferrobase/Cargo.toml` (`[[test]] config_secret_cli`) |
| 11 | | `crates/ferrobase/src/config_command.rs`, `crates/ferrobase/tests/config_secret_cli.rs` |
| 12 | | `README.md`, `crates/ferrobase/tests/readme.rs`, `docs/specs/2026-12-12-services-1e-design.md`, `docs/specs/2026-11-30-ferrobase-design.md`, `docs/specs/2026-12-06-js-runtime-3-design.md`; with 3b merged: `crates/ferrobase/src/server_code_settings.rs`, `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs}` |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `ferrobase_config::{EnvValues, EnvSource}` (moved; `ferrobase_auth::secrets` re-exports them) | Task 2 | 4, 5, 6, 9 |
| `Place::{Start, Deployment, Secret}`, `KeySpec { key, place, repeat }`, `Registry::new(impl IntoIterator<Item = KeySpec>) -> Result<Registry, ConfigError>`, `Registry::allow_env_family(&mut self, prefix, suffix)`, `Registry::env_name(key) -> String`, `Registry::spec(key) -> Option<KeySpec>`, `Registry::keys()`, `Registry::secret_keys() -> impl Iterator<Item = &'static str>`, `test_keys() -> Vec<KeySpec>` (`probe.*`, feature `test-support`) | Task 2 | 4 to 11 |
| `ConfigError { message: String }` (`Display`, `std::error::Error`) | Task 2 | all |
| `ConfigFile::read(path) -> Result<ConfigFile, ConfigError>`, `ConfigFile::read_as(path, euid)`, `ConfigFile::find(data, given: Option<&Path>) -> Result<Option<ConfigFile>, ConfigError>`, `ConfigFile::path()` (the path as given), `ConfigFile::entries() -> &BTreeMap<String, FileValue>`, `FileValue::{Text(String), List(Vec<String>), Table}`, `MAX_CONFIG_BYTES = 1024 * 1024`, `CONFIG_FILE = "ferrobase.toml"` | Task 3 | 4, 6, 7 |
| `Layers { flags, flag_names, env, file, package_json }`, `Layers::check(&self, &Registry) -> Result<(), ConfigError>`, `Layers::raw(&self, &Registry, key) -> Option<(Raw, Source)>` (`None` for a secret key), `Layers::secret_source(&self, &Registry, key) -> Option<Source>`, `Raw::{Texts(Vec<String>), Json(Value)}`, `Source::{Flag(String), Env(String, EnvSource), File(PathBuf), Package, Default}`, `Source::describe(&self, key) -> String` | Task 4 | 5, 6, 7, 11 |
| `AuthSettings::key_specs() -> impl Iterator<Item = KeySpec>`, `AuthSettings::load(&Layers, &Registry) -> AuthResult<AuthSettings>` (`Sources` is removed), `AuthSettings::test_registry() -> Registry` (feature `test-support`) | Task 5 | 6, 7 |
| `serve_settings::{SERVE_KEYS, registry() -> Result<Registry, ConfigError>, registry_with(extra: impl IntoIterator<Item = KeySpec>) -> Result<Registry, ConfigError>, layers(data, app, prebuilt, start: &AuthStart) -> anyhow::Result<Layers>, ServeGiven, ServeValues, resolve(&ServeGiven, &Layers, &Registry) -> anyhow::Result<ServeValues>}`, `ServerCodeSettings::KEYS`, `FilledFrom`, `ServerCodeFlags::fill_from(&mut self, &Layers, &Registry) -> anyhow::Result<FilledFrom>`, `ServerCodeFlags::settings_with_sources(&self, &FilledFrom) -> anyhow::Result<ServerCodeSettings>`, `AuthStart.config` | Task 6 | 7, 10, 11, 12 |
| `config_command::{ConfigCommand, ConfigCommon, run(command: ConfigCommand, registry: Registry) -> anyhow::Result<Outcome>}`; `ConfigCommon { data, json, app, public_url, env_file, config }` | Task 7 | 10, 11 |
| `WrapLabel::ConfigSecret` (`ferrobase/1/wrap/config-secret`), the table `_secrets` | Task 8 | 9 |
| `config_secrets::{Secrets, SecretSource, SecretView, MAX_SECRET_BYTES, list_offline(data: &Path) -> AuthResult<Vec<SecretView>>}`, `Auth::secrets() -> &Secrets`, `AuthParts::{secret_keys: Vec<&'static str>, env: EnvValues}` | Task 9 | 10, 11 |
| ops `secret.set`, `secret.remove`, `secret.list`; `auth_command::{DirectInputs, send(data: &Path, line: &Value, direct: &DirectInputs) -> (Value, bool)}`; `tests/common::start_test_server` | Task 10 | 11 |

---

## Stage A: the crate

### Task 1: The facts, and the crate `ferrobase-config`

**Files:**
- Create: `crates/ferrobase-config/Cargo.toml`, `crates/ferrobase-config/src/lib.rs`, `crates/ferrobase-config/tests/facts_1e1.rs`
- Modify: `Cargo.toml` (one line in `[workspace.dependencies]`), `docs/plans/2026-12-12-services-1e-config-facts.md` (part B answers)

**Interfaces:**
- Consumes: nothing.
- Produces: the crate `ferrobase-config` (features: `test-support`), the workspace line `toml`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Check the base.** Run `git -C /Users/nas/code/ferrobase-1e merge-base --is-ancestor eec1f3e7 HEAD && echo ok` — Expected: `ok`. Else STOP and report. Answer fact B1 by content (fact F28): `git -C /Users/nas/code/ferrobase-1e fetch origin && git -C /Users/nas/code/ferrobase-1e grep -q route_calls origin/main -- crates/ferrobase/src/server_code_settings.rs && echo merged || echo not-merged`.

- [ ] **Step 2: Add the workspace line.** In `Cargo.toml`, after the `url` line:

```toml
# The configuration file of a deployment (part 1e-1, spec section 5.3): TOML 1.0, parse only.
toml = { version = "=1.2.3", default-features = false, features = ["std", "serde", "parse"] }
```

- [ ] **Step 3: Write the crate.** `crates/ferrobase-config/Cargo.toml`:

```toml
[package]
name = "ferrobase-config"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true
publish = false

[features]
# The test registry with the keys of the section `probe` (ruling 5 of the plan). The binary `ferrobase` never turns it on.
test-support = []

[dependencies]
serde.workspace = true
serde_json.workspace = true
toml.workspace = true
zeroize.workspace = true

[dev-dependencies]
tempfile.workspace = true

[lints]
workspace = true
```

`src/lib.rs` is a crate doc comment only ("The configuration of a deployment: the file, the registry of keys and the order of the sources (docs/specs/2026-12-12-services-1e-design.md, section 5).").

- [ ] **Step 4: Write the probe test** `crates/ferrobase-config/tests/facts_1e1.rs` (facts B2, B3):

```rust
//! Facts B2 and B3 of docs/plans/2026-12-12-services-1e-config-facts.md.

#[test]
fn b2_toml_values_as_json() {
    let table: toml::Table = toml::from_str(
        "[serverCode]\nwriteRuntimes = 4\n[http]\nsourceMaps = true\npublicUrl = \"https://a.example\"\nallowOrigin = [\"https://b.example\"]\n",
    )
    .unwrap();
    let json = serde_json::to_value(&table).unwrap();
    assert_eq!(json["serverCode"]["writeRuntimes"].to_string(), "4");
    assert_eq!(json["http"]["sourceMaps"], serde_json::Value::Bool(true));
    assert_eq!(json["http"]["allowOrigin"][0], "https://b.example");
}

#[test]
fn b3_a_repeated_key_is_an_error() {
    assert!(toml::from_str::<toml::Table>("a = 1\na = 2\n").is_err());
}

#[test]
fn b3_a_date_is_a_datetime_value() {
    let table: toml::Table = toml::from_str("d = 1979-05-27\n").unwrap();
    assert!(matches!(table["d"], toml::Value::Datetime(_)));
}
```

- [ ] **Step 5: Run it.** `cargo test -p ferrobase-config --test facts_1e1` — Expected: PASS (these are facts, not new behaviour; when one fails, write the true answer in the facts file and report the tasks that change). Run `cargo tree -p ferrobase-config -e normal` and write fact B4.

- [ ] **Step 6: Answer B5, B6 and B7** in the facts file: B5 with `rg -n '#\[arg\(long' crates/ferrobase/src/server_code_settings.rs`; B6 with `rg -n 'FERROBASE_(SERVER_CODE|SYNC|RETENTION|STORAGE|PROBE)_' crates`; B7 by reading `crates/ferrobase-data/src/raw_sql.rs` and `crates/ferrobase-auth/tests/guard.rs` (fact F29).

- [ ] **Step 7: The last commands** (Global Constraints), with `cargo test -p ferrobase-config`. Commit:

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-config docs/plans/2026-12-12-services-1e-config-facts.md
git commit -m "config: the crate ferrobase-config, and the facts of part 1e-1"
```

### Task 2: The env values and the registry of keys

**Files:**
- Create: `crates/ferrobase-config/src/env.rs`, `crates/ferrobase-config/src/registry.rs`, `crates/ferrobase-config/tests/registry.rs`
- Modify: `crates/ferrobase-config/Cargo.toml` (dev-dependency on itself with `test-support`), `crates/ferrobase-config/src/lib.rs`, `crates/ferrobase-auth/src/secrets.rs` (lines 324 to 372 leave; a re-export comes in), `crates/ferrobase-auth/Cargo.toml` (`ferrobase-config = { path = "../ferrobase-config" }`; its feature `test-support` adds `"ferrobase-config/test-support"`)

**Interfaces:**
- Consumes: fact F8 (the code of `EnvValues` and `EnvSource`, moved as it is with its doc comments and its `Debug`).
- Produces:

```rust
// env.rs
pub enum EnvSource { Process, File }
pub struct EnvValues { /* as in 1c */ }
// registry.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place { Start, Deployment, Secret }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec { pub key: &'static str, pub place: Place, pub repeat: bool }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError { pub message: String }
pub struct Registry { /* BTreeMap<&'static str, KeySpec>, sections, env families */ }
impl Registry {
    pub fn new(keys: impl IntoIterator<Item = KeySpec>) -> Result<Registry, ConfigError>;
    pub fn allow_env_family(&mut self, prefix: &'static str, suffix: &'static str);
    pub fn env_name(key: &str) -> String;
    pub fn spec(&self, key: &str) -> Option<KeySpec>;
    pub fn by_env_name(&self, name: &str) -> Option<KeySpec>;
    pub fn is_section_env_name(&self, name: &str) -> bool;     // starts with the env prefix of a section
    pub fn is_family_env_name(&self, name: &str) -> bool;
    pub fn keys(&self) -> impl Iterator<Item = KeySpec> + '_;  // in key order
    pub fn secret_keys(&self) -> impl Iterator<Item = &'static str> + '_;
}
#[cfg(feature = "test-support")]
pub fn test_keys() -> Vec<KeySpec>;   // `probe.number` (Start), `probe.list` (Start, repeat), `probe.host` (Deployment), `probe.secret` (Secret)
```

**Rules:**
- `env_name` is the 1c rule (fact F5, `AuthSettings::env_name`; move its helper `words` here, and make `AuthSettings::env_name` call this one in Task 5).
- A key has at least two parts, each `[a-z][A-Za-z0-9]*`. A key given two times, a key that is a prefix of another key (`a.b` and `a.b.c`), and two keys with one env name (`a.bC` and `a.b.c`; pre-flight N3) are each a `ConfigError` that names both keys.
- The section of a key is its first part; its env prefix is `env_name(section)` and `_` (`serverCode` gives `FERROBASE_SERVER_CODE_`). A section whose env prefix is the start of another section's prefix (`foo` and `fooBar`) is refused.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-config/tests/registry.rs`:

```rust
use ferrobase_config::{KeySpec, Place, Registry};

const fn start(key: &'static str) -> KeySpec { KeySpec { key, place: Place::Start, repeat: false } }

#[test]
fn r1_env_names_follow_the_rule_of_1c() {
    assert_eq!(Registry::env_name("serverCode.writeRuntimes"), "FERROBASE_SERVER_CODE_WRITE_RUNTIMES");
    assert_eq!(Registry::env_name("auth.argon2.memoryKiB"), "FERROBASE_AUTH_ARGON2_MEMORY_KIB");
    assert_eq!(Registry::env_name("http.publicUrl"), "FERROBASE_HTTP_PUBLIC_URL");
}

#[test]
fn r2_a_key_once_and_no_key_below_a_key() {
    let twice = Registry::new([start("a.b"), start("a.b")]).err().unwrap();
    assert!(twice.message.contains("a.b"), "{}", twice.message);
    let below = Registry::new([start("a.b"), start("a.b.c")]).err().unwrap();
    assert!(below.message.contains("a.b.c"), "{}", below.message);
    let one_env = Registry::new([start("a.bC"), start("a.b.c")]).err().unwrap();
    assert!(one_env.message.contains("a.bC") && one_env.message.contains("FERROBASE_A_B_C"), "{}", one_env.message);
    assert!(Registry::new([start("one")]).is_err(), "a key has two parts at least");
}

#[test]
fn r3_section_names_and_families() {
    let mut registry = Registry::new([start("serverCode.writeRuntimes"), start("auth.roles")]).unwrap();
    registry.allow_env_family("FERROBASE_AUTH_PROVIDER_", "_CLIENT_SECRET");
    assert!(registry.is_section_env_name("FERROBASE_SERVER_CODE_WRITE_RUNTIME"));
    assert!(!registry.is_section_env_name("FERROBASE_PUBLIC_X"));
    assert!(!registry.is_section_env_name("FERROBASE_SECRET_KEY"));
    assert!(!registry.is_section_env_name("FERROBASE_TEST_HOLD_MAIN"));
    assert!(registry.is_family_env_name("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET"));
    assert_eq!(registry.by_env_name("FERROBASE_AUTH_ROLES").map(|spec| spec.key), Some("auth.roles"));
}

#[test]
fn r4_a_section_prefix_inside_another_is_refused() {
    let error = Registry::new([start("foo.a"), start("fooBar.b")]).err().unwrap();
    assert!(error.message.contains("fooBar"), "{}", error.message);
}

#[test]
fn r5_secret_keys_are_listed() {
    let registry = Registry::new(ferrobase_config::test_keys()).unwrap();
    let secrets: Vec<_> = registry.secret_keys().collect();
    assert_eq!(secrets, vec!["probe.secret"]);
    assert_eq!(registry.keys().count(), 4);
}
```

In `crates/ferrobase-config/Cargo.toml` add the dev-dependency `ferrobase-config = { path = ".", features = ["test-support"] }`.

- [ ] **Step 2: Add the names with wrong bodies** (`Registry::new` gives `Ok` with no keys; `env_name` gives an empty text; the checks give `false`), run `cargo test -p ferrobase-config --test registry` — Expected: FAIL on the assertions of R1 to R5.

- [ ] **Step 3: Implement** `registry.rs`; move `EnvValues` and `EnvSource` into `env.rs` with no change of behaviour; in `crates/ferrobase-auth/src/secrets.rs` put `pub use ferrobase_config::{EnvSource, EnvValues};` in place of the moved code, so each `ferrobase_auth::secrets::EnvValues` path still builds.

- [ ] **Step 4: Run** `cargo test -p ferrobase-config --test registry` and `cargo test -p ferrobase-auth --test settings --test secrets` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit:

```bash
git add crates/ferrobase-config crates/ferrobase-auth Cargo.lock
git commit -m "config: the registry of keys, and the env values moved from the auth crate"
```

### Task 3: The configuration file **[Security]**

**Files:**
- Create: `crates/ferrobase-config/src/file.rs`, `crates/ferrobase-config/tests/file.rs`
- Modify: `crates/ferrobase-config/Cargo.toml` (`[target.'cfg(unix)'.dependencies] nix = { version = "=0.30.1", default-features = false, features = ["fs", "user"] }`, and `nix` with `fs` and `user` in the dev-dependencies), `crates/ferrobase-config/src/lib.rs`

**Interfaces:**
- Consumes: `ConfigError` (Task 2); facts B2, B3, F22; spec section 5.3 and rulings 36 and 39.
- Produces:

```rust
pub const CONFIG_FILE: &str = "ferrobase.toml";
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
#[derive(Clone, PartialEq, Eq)]
pub enum FileValue { Text(String), List(Vec<String>), Table }   // Table: a TOML table at that dotted key (spec ruling 36)
#[derive(Clone)]
pub struct ConfigFile { /* path as given, entries */ }
impl ConfigFile {
    pub fn read(path: &Path) -> Result<ConfigFile, ConfigError>;
    pub fn read_as(path: &Path, euid: u32) -> Result<ConfigFile, ConfigError>;   // the checks for a given user (tests)
    pub fn find(data: &Path, given: Option<&Path>) -> Result<Option<ConfigFile>, ConfigError>;
    pub fn path(&self) -> &Path;                                // the path as given, never the target of a link
    pub fn entries(&self) -> &BTreeMap<String, FileValue>;      // the dotted key of each leaf, and of each table
}
// Debug of FileValue prints the variant only; Debug of ConfigFile prints the path and the keys only.
```

**Rules:**
- `find`: with `given`, read it (a missing file is an error that names the path); else read `<data>/ferrobase.toml` when `symlink_metadata` finds it, else `Ok(None)`.
- `read_as` (pre-flight S14 and N12): `symlink_metadata(path)`; when it is a link, `read_link` one time (a relative target is relative to the link's directory), and the target is the path to open; else the path itself. Open the path to open with `O_NOFOLLOW | O_NONBLOCK` (the form of `envfile.rs`, fact F22): a link to a link fails here and is refused; a FIFO does not hold the open. `fstat` the open file (`file.metadata()`); refuse when it is not a regular file, is owned by a user that is not `euid` and not 0, has the group-write or other-write bit, or is larger than `MAX_CONFIG_BYTES`. Read at most `MAX_CONFIG_BYTES + 1` bytes and refuse at the extra byte. Each message names the path as given (pre-flight N4).
- Parse with `toml::from_str::<toml::Table>`. Walk the tables: the dotted key of a leaf is the path of table names and the key. A leaf is an integer (its text), a boolean (`true` or `false`), a string, or an array of strings; another type (float, date, array of another type, array of tables) is an error that names the key and the path. Each table also gets the entry `FileValue::Table` at its own dotted key, so the layers can refuse a table below a key (spec ruling 36). The file holds no other check: the registry checks the keys (Task 4).
- The text of the file never goes into a message; a TOML error is given with its line and column only (from `toml::de::Error::span`), not with `message()` text that can quote the source.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-config/tests/file.rs`:

```rust
use std::{os::unix::fs::PermissionsExt as _, path::Path};
use ferrobase_config::{ConfigFile, FileValue};

fn write(path: &Path, text: &str, mode: u32) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}
fn euid() -> u32 { nix::unistd::geteuid().as_raw() }

#[test]
fn c1_leaves_become_dotted_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ferrobase.toml");
    write(&path, "[serverCode]\nwriteRuntimes = 4\n[http]\nsourceMaps = true\nallowOrigin = [\"https://b.example\"]\nauth.roles = [\"owner\"]\n", 0o644);
    let file = ConfigFile::read(&path).unwrap();
    let entries = file.entries();
    assert_eq!(entries["serverCode.writeRuntimes"], FileValue::Text("4".into()));
    assert_eq!(entries["http.sourceMaps"], FileValue::Text("true".into()));
    assert_eq!(entries["http.allowOrigin"], FileValue::List(vec!["https://b.example".into()]));
    assert_eq!(entries["http.auth.roles"], FileValue::List(vec!["owner".into()]));
    assert_eq!(entries["serverCode"], FileValue::Table);
    assert_eq!(entries.values().filter(|value| **value != FileValue::Table).count(), 4);
    assert_eq!(file.path(), path.as_path());
}

#[test]
fn c2_other_types_are_refused_with_the_key() {
    let dir = tempfile::tempdir().unwrap();
    for (text, key) in [("a.b = 1.5\n", "a.b"), ("a.b = 1979-05-27\n", "a.b"), ("a.b = [1, 2]\n", "a.b"), ("[[a.b]]\nc = 1\n", "a.b")] {
        let path = dir.path().join("f.toml");
        write(&path, text, 0o600);
        let error = ConfigFile::read(&path).err().unwrap();
        assert!(error.message.contains(key) && error.message.contains("f.toml"), "{text}: {}", error.message);
    }
}

#[test]
fn c3_a_file_that_others_can_write_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ferrobase.toml");
    for mode in [0o664, 0o646, 0o666] {
        write(&path, "a.b = 1\n", mode);
        let error = ConfigFile::read(&path).err().unwrap();
        assert!(error.message.contains("ferrobase.toml") && error.message.contains("write"), "{mode:o}: {}", error.message);
    }
    write(&path, "a.b = 1\n", 0o644);
    assert!(ConfigFile::read(&path).is_ok(), "the twin: a file that only its owner writes is read");
}

#[test]
fn c4_owner_and_link_checks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("real.toml");
    write(&path, "a.b = 1\n", 0o644);
    let other = euid().wrapping_add(1).max(1);
    let error = ConfigFile::read_as(&path, other).err().unwrap();
    assert!(error.message.contains("owner"), "{}", error.message);
    let link = dir.path().join("ferrobase.toml");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let file = ConfigFile::read(&link).unwrap();
    assert_eq!(file.path(), link.as_path(), "the twin: one link to a good file is read, and named as given");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(ConfigFile::read(&link).is_err(), "the checks are on the target of a link");
}

#[test]
fn c5_size_limit_and_no_text_in_messages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.toml");
    let mut text = String::from("a.b = \"");
    text.push_str(&"x".repeat(1024 * 1024));
    text.push_str("\"\n");
    write(&path, &text, 0o600);
    let error = ConfigFile::read(&path).err().unwrap();
    assert!(error.message.contains("1 MiB") && error.message.contains("big.toml"), "{}", error.message);
    write(&path, "a.b = \"fb-marker-file-text-7c20\nbroken", 0o600);
    let error = ConfigFile::read(&path).err().unwrap();
    assert!(!error.message.contains("fb-marker-file-text-7c20"), "{}", error.message);
    write(&path, "a.b = \"fb-marker-file-text-7c20\"\n", 0o600);
    let file = ConfigFile::read(&path).unwrap();
    assert!(!format!("{file:?}").contains("fb-marker-file-text-7c20"), "Debug prints keys only");
}

#[test]
fn c6_find_reads_the_default_or_the_given_file() {
    let dir = tempfile::tempdir().unwrap();
    assert!(ConfigFile::find(dir.path(), None).unwrap().is_none());
    write(&dir.path().join("ferrobase.toml"), "a.b = 1\n", 0o600);
    assert_eq!(ConfigFile::find(dir.path(), None).unwrap().unwrap().entries().len(), 1);
    let missing = dir.path().join("none.toml");
    assert!(ConfigFile::find(dir.path(), Some(&missing)).err().unwrap().message.contains("none.toml"));
}

#[test]
fn c7_a_fifo_and_a_link_to_a_link_are_refused_with_no_wait() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("fifo.toml");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let error = ConfigFile::read(&fifo).err().unwrap();
    assert!(error.message.contains("fifo.toml") && error.message.contains("not a file"), "{}", error.message);
    let real = dir.path().join("real.toml");
    write(&real, "a.b = 1\n", 0o600);
    let first = dir.path().join("first.toml");
    let second = dir.path().join("second.toml");
    std::os::unix::fs::symlink(&real, &first).unwrap();
    std::os::unix::fs::symlink(&first, &second).unwrap();
    let error = ConfigFile::read(&second).err().unwrap();
    assert!(error.message.contains("second.toml") && error.message.contains("link"), "{}", error.message);
}
```

- [ ] **Step 2: Add the names with wrong bodies** (`read` gives an empty file and opens nothing), run `cargo test -p ferrobase-config --test file` — Expected: FAIL on the assertions (C7 fails on its assertion and does not wait: the wrong body opens nothing).

- [ ] **Step 3: Implement** `file.rs` by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-config --test file` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (C3: group and other write; C4: owner and link target; C5: size bound, no file text in a message or in `Debug`; C7: a FIFO and a chain of links):

```bash
git add crates/ferrobase-config Cargo.lock
git commit -m "config: read the configuration file with its owner, mode, type and size checks"
```

### Task 4: The layers of sources **[Security]**

**Files:**
- Create: `crates/ferrobase-config/src/layers.rs`, `crates/ferrobase-config/tests/layers.rs`
- Modify: `crates/ferrobase-config/src/lib.rs`

**Interfaces:**
- Consumes: Tasks 2 and 3.
- Produces:

```rust
#[derive(Clone, PartialEq)]
pub enum Raw { Texts(Vec<String>), Json(serde_json::Value) }        // Debug: the variant and the count only
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source { Flag(String), Env(String, EnvSource), File(PathBuf), Package, Default }
impl Source { pub fn describe(&self, key: &str) -> String; }
#[derive(Clone, Default)]
pub struct Layers {                                                   // Debug: flag keys, env names, file path, "package.json" only
    pub flags: Vec<(String, String)>,              // (key, value)
    pub flag_names: BTreeMap<String, String>,      // key -> a named flag (`http.publicUrl` -> `--public-url`)
    pub env: EnvValues,
    pub file: Option<ConfigFile>,
    pub package_json: serde_json::Value,
}
impl Layers {
    pub fn check(&self, registry: &Registry) -> Result<(), ConfigError>;
    pub fn raw(&self, registry: &Registry, key: &str) -> Option<(Raw, Source)>;
    pub fn secret_source(&self, registry: &Registry, key: &str) -> Option<Source>;
}
```

**Rules:**
- `raw` reads the sources in the order of spec 5.2 (1 to 5), and `Source::Flag` holds the named flag when `flag_names` has the key, else `--set <key>`. A `Place::Deployment` key never reads `package.json`. A `Place::Secret` key gives `None` (ruling 9). `secret_source` gives `Source::Env(name, …)` when the env or the `.env` file has `Registry::env_name(key)`, else `None`.
- `package.json` is read below `"ferrobase"`: the value at the path of the key's parts (`auth.urls.reset` is `ferrobase.auth.urls.reset`), as `Raw::Json`.
- `Source::describe` gives the texts of 1c (fact F5): `the flag --public-url`, `the flag --set <key>`, `<NAME> of the process environment`, `<NAME> of the .env file`, `<path> (the configuration file)`, `package.json ferrobase.<key>`, `the default`.
- `check` refuses, each with the key and its source and never the value: a flag of an unknown key; two flags for one key with `repeat` false, also when one is a named flag and one is `--set` (spec ruling 40; message "is given more than one time"); a flag, a file entry or a `package.json` value of a `Place::Secret` key (the message names `Registry::env_name(key)` and `ferrobase config secret set <key>`); an env name with the prefix of a section that is not a key's env name and not in a family; a file entry of an unknown key, with this exception: a `FileValue::Table` entry whose key is a section or a part of a key's path is skipped; a `FileValue::Table` at a registered key, and an entry below a registered key (`http.csp.script-src`), is refused with "give <key> as one JSON string" (spec ruling 36); a `package.json` value of a `Place::Deployment` key. `package.json` keys of the sections that the registry does not know stay as 1c checks them (Task 5 keeps the 1c check of `PACKAGE_KEYS`).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-config/tests/layers.rs`:

```rust
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt as _};
use ferrobase_config::{ConfigFile, EnvSource, EnvValues, KeySpec, Layers, Place, Raw, Registry, Source, test_keys};
use serde_json::json;

fn env(process: &[(&str, &str)], file: &[(&str, &str)]) -> EnvValues {
    let map = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
    EnvValues::new(map(process), map(file))
}
fn file(dir: &std::path::Path, text: &str) -> ConfigFile {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    ConfigFile::read(&path).unwrap()
}
fn text(raw: Option<(Raw, Source)>) -> (String, Source) {
    match raw.unwrap() { (Raw::Texts(items), source) => (items.join(","), source), (Raw::Json(value), source) => (value.to_string(), source) }
}
const MARKER: &str = "fb-marker-secret-value-7c21";

#[test]
fn l1_sources_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::new(test_keys()).unwrap();
    let mut layers = Layers {
        flags: vec![("probe.number".into(), "1".into())],
        env: env(&[("FERROBASE_PROBE_NUMBER", "2")], &[("FERROBASE_PROBE_NUMBER", "3")]),
        file: Some(file(dir.path(), "probe.number = 4\n")),
        package_json: json!({"ferrobase": {"probe": {"number": 5}}}),
        ..Layers::default()
    };
    layers.check(&registry).unwrap();
    assert_eq!(text(layers.raw(&registry, "probe.number")), ("1".to_string(), Source::Flag("--set probe.number".into())));
    layers.flags.clear();
    assert_eq!(text(layers.raw(&registry, "probe.number")).0, "2");
    layers.env = env(&[], &[("FERROBASE_PROBE_NUMBER", "3")]);
    assert_eq!(text(layers.raw(&registry, "probe.number")), ("3".to_string(), Source::Env("FERROBASE_PROBE_NUMBER".into(), EnvSource::File)));
    layers.env = env(&[], &[]);
    let (value, source) = text(layers.raw(&registry, "probe.number"));
    assert_eq!(value, "4");
    assert!(matches!(source, Source::File(_)));
    layers.file = None;
    assert_eq!(text(layers.raw(&registry, "probe.number")), ("5".to_string(), Source::Package));
    layers.package_json = json!(null);
    assert!(layers.raw(&registry, "probe.number").is_none());
}

#[test]
fn l2_a_deployment_key_never_reads_package_json() {
    let registry = Registry::new(test_keys()).unwrap();
    let layers = Layers { package_json: json!({"ferrobase": {"probe": {"host": "a"}}}), ..Layers::default() };
    let error = layers.check(&registry).err().unwrap();
    assert!(error.message.contains("probe.host"), "{}", error.message);
    assert!(layers.raw(&registry, "probe.host").is_none());
}

#[test]
fn l3_a_secret_only_from_the_env_and_never_as_a_value() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::new(test_keys()).unwrap();
    let wrong = [
        Layers { flags: vec![("probe.secret".into(), MARKER.into())], ..Layers::default() },
        Layers { file: Some(file(dir.path(), &format!("probe.secret = \"{MARKER}\"\n"))), ..Layers::default() },
        Layers { package_json: json!({"ferrobase": {"probe": {"secret": MARKER}}}), ..Layers::default() },
    ];
    for layers in &wrong {
        let error = layers.check(&registry).err().unwrap();
        assert!(error.message.contains("probe.secret") && error.message.contains("FERROBASE_PROBE_SECRET"), "{}", error.message);
        assert!(error.message.contains("ferrobase config secret set"), "{}", error.message);
        assert!(!error.message.contains(MARKER), "{}", error.message);
    }
    let right = Layers { env: env(&[], &[("FERROBASE_PROBE_SECRET", MARKER)]), ..Layers::default() };
    right.check(&registry).unwrap();
    assert!(right.raw(&registry, "probe.secret").is_none(), "a secret value never leaves through the layers");
    assert_eq!(right.secret_source(&registry, "probe.secret"), Some(Source::Env("FERROBASE_PROBE_SECRET".into(), EnvSource::File)));
}

#[test]
fn l4_repeat_and_unknown_flags() {
    let registry = Registry::new(test_keys()).unwrap();
    let twice = Layers { flags: vec![("probe.number".into(), "1".into()), ("probe.number".into(), "2".into())], ..Layers::default() };
    assert!(twice.check(&registry).err().unwrap().message.contains("more than one time"));
    let named_and_set = Layers {
        flags: vec![("probe.number".into(), "1".into()), ("probe.number".into(), "2".into())],
        flag_names: [("probe.number".to_string(), "--probe-number".to_string())].into(),
        ..Layers::default()
    };
    assert!(named_and_set.check(&registry).err().unwrap().message.contains("more than one time"));
    let list = Layers { flags: vec![("probe.list".into(), "a".into()), ("probe.list".into(), "b".into())], ..Layers::default() };
    list.check(&registry).unwrap();
    assert_eq!(text(list.raw(&registry, "probe.list")).0, "a,b");
    let unknown = Layers { flags: vec![("probe.nothing".into(), "1".into())], ..Layers::default() };
    assert!(unknown.check(&registry).err().unwrap().message.contains("probe.nothing"));
}

#[test]
fn l5_unknown_names_of_a_section_stop_and_others_pass() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::new(test_keys()).unwrap();
    let typo = Layers { env: env(&[("FERROBASE_PROBE_NUMBR", "1")], &[]), ..Layers::default() };
    let error = typo.check(&registry).err().unwrap();
    assert!(error.message.contains("FERROBASE_PROBE_NUMBR") && error.message.contains("process environment"), "{}", error.message);
    let other = Layers {
        env: env(&[("FERROBASE_PUBLIC_X", "1"), ("FERROBASE_SECRET_KEY", "k"), ("FERROBASE_TEST_HOLD_MAIN", "1")], &[]),
        ..Layers::default()
    };
    other.check(&registry).unwrap();
    let in_file = Layers { file: Some(file(dir.path(), "probe.numbr = 1\n")), ..Layers::default() };
    let error = in_file.check(&registry).err().unwrap();
    assert!(error.message.contains("probe.numbr") && error.message.contains("ferrobase.toml"), "{}", error.message);
}

#[test]
fn l6_a_json_key_is_one_string_and_debug_holds_no_value() {
    let dir = tempfile::tempdir().unwrap();
    let mut keys = test_keys();
    keys.push(KeySpec { key: "probe.csp", place: Place::Start, repeat: false });
    let registry = Registry::new(keys).unwrap();
    let table = Layers { file: Some(file(dir.path(), "[probe.csp]\nscript-src = [\"'self'\"]\n")), ..Layers::default() };
    let error = table.check(&registry).err().unwrap();
    assert!(error.message.contains("probe.csp") && error.message.contains("one JSON string"), "{}", error.message);
    let string = Layers { file: Some(file(dir.path(), "probe.csp = '{\"script-src\": [\"https://a.example\"]}'\n")), ..Layers::default() };
    string.check(&registry).unwrap();
    let layers = Layers {
        flags: vec![("probe.number".into(), MARKER.into())],
        env: env(&[("FERROBASE_PROBE_SECRET", MARKER)], &[]),
        package_json: json!({"ferrobase": {"probe": {"list": [MARKER]}}}),
        ..Layers::default()
    };
    assert!(!format!("{layers:?}").contains(MARKER));
    assert!(!format!("{:?}", Raw::Texts(vec![MARKER.into()])).contains(MARKER));
}
```

- [ ] **Step 2: Add the names with wrong bodies** (`check` gives `Ok`, `raw` and `secret_source` give `None`, `Debug` prints nothing), run `cargo test -p ferrobase-config --test layers` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** `layers.rs` by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-config` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (L3: a secret only from the env, and never a value through the layers; L5: a typo of a section's env name stops the start; L2: a deployment value never from `package.json`; L6: no value in `Debug`):

```bash
git add crates/ferrobase-config
git commit -m "config: the layers of sources, in the order of spec 5.2, with their checks"
```

## Stage B: the owners of settings read the layers

### Task 5: The settings of auth on the layers

**Files:**
- Modify: `crates/ferrobase-auth/src/settings.rs`, `crates/ferrobase-auth/src/test_support.rs`, `crates/ferrobase-auth/tests/settings.rs`, `crates/ferrobase/src/lib.rs` (`load_auth_settings_of`), and each other caller of `AuthSettings::load` and `Sources` (`rg -n 'Sources \{|AuthSettings::load' crates`)

**Interfaces:**
- Consumes: Tasks 2 and 4; facts F5, F6, F7.
- Produces: `AuthSettings::key_specs() -> impl Iterator<Item = KeySpec>` (each key of `KEYS`; `from_package_json: false` is `Place::Deployment`, else `Place::Start`; `http.trustedProxy` has `repeat: true`); `AuthSettings::load(layers: &Layers, registry: &Registry) -> AuthResult<AuthSettings>`; `AuthSettings::test_registry() -> Registry` (feature `test-support`: `Registry::new(key_specs())` plus the provider family). `Sources` and the private `collect`, `Source` and `Raw` of settings.rs are removed; the `parse` of each kind stays and reads `ferrobase_config::Raw`.

**Rules:**
- The provider secrets family (`FERROBASE_AUTH_PROVIDER_*_CLIENT_SECRET`) is registered with `allow_env_family` by each code that builds a registry (the binary in Task 6; `test_registry` here).
- `SECRET_NAMES` stays: a key of `package.json`, a flag or a file entry whose last part is `secretKey` or `clientSecret` is refused with the 1c message (also below an unknown key), before `layers.check` runs.
- `load` calls `layers.check(registry)` (ruling 8).
- The code that builds `Layers` for auth fills `flag_names` with `http.publicUrl` → `--public-url` and `http.trustedProxy` → `--trusted-proxy` (pre-flight N5), so the 1c texts stay.
- Each message of 1c keeps its text, with the new source `<path> (the configuration file)`.
- The 1c check of unknown `package.json` keys of `"ferrobase"` (`PACKAGE_KEYS`) stays in the auth crate.
- The `Csp` kind parses a `Raw::Texts` item as JSON (the env form, as today), so the file form of spec ruling 36 works with no other change.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Change the helper and write the failing tests.** In `crates/ferrobase-auth/tests/settings.rs`, the helper `sources(...)` (fact F7) becomes `layers(more_flags, process, file, package_json) -> Layers` (with the two `flag_names`), and `load`/`refused` call `AuthSettings::load(&layers, &AuthSettings::test_registry())`. Add:

```rust
#[test]
fn the_configuration_file_is_between_dotenv_and_package_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ferrobase.toml");
    std::fs::write(&path, "[auth]\npasswordMinLength = 20\n[http]\npublicUrl = \"https://file.example\"\n").unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let mut layers = layers(&[], &[], &[], package(json!({"passwordMinLength": 30})));
    layers.flags.retain(|(key, _)| key != "http.publicUrl");
    layers.file = Some(ferrobase_config::ConfigFile::read(&path).unwrap());
    let settings = load(&layers);
    assert_eq!(settings.password_min_length, 20);
    assert_eq!(settings.public_url.as_str(), "https://file.example/");
    layers.env = EnvValues::new(map(&[]), map(&[("FERROBASE_AUTH_PASSWORD_MIN_LENGTH", "25")]));
    assert_eq!(load(&layers).password_min_length, 25);
}

#[test]
fn a_secret_of_auth_in_the_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ferrobase.toml");
    std::fs::write(&path, "[auth.providers.google]\nclientSecret = \"fb-marker-client-secret-7c22\"\n").unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let mut layers = layers(&[], &[], &[], Value::Null);
    layers.file = Some(ferrobase_config::ConfigFile::read(&path).unwrap());
    let message = refused(&layers);
    assert!(message.contains("auth.providers.google.clientSecret") && !message.contains("fb-marker-client-secret-7c22"), "{message}");
}

#[test]
fn the_csp_in_the_file_is_one_json_string() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ferrobase.toml");
    std::fs::write(&path, "[http]\ncsp = '{\"img-src\": [\"https://img.example\"]}'\n").unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let mut layers = layers(&[], &[], &[], Value::Null);
    layers.file = Some(ferrobase_config::ConfigFile::read(&path).unwrap());
    assert_eq!(load(&layers).csp["img-src"], vec!["https://img.example".to_string()]);
}
```

The existing tests `settings_precedence`, `settings_env_names` (44 keys), `secrets_not_in_package_json`, `deployment_values_not_in_package_json` and `provider_secret_sources` keep their assertions with the new helper.

- [ ] **Step 2: Add `load(&Layers, &Registry)` as a wrapper that ignores the file** (it builds the old `Sources` from `flags`, `env`, `package_json`), run `cargo test -p ferrobase-auth --test settings` — Expected: FAIL in the three new tests (the file value is not read), each other test PASS.

- [ ] **Step 3: Implement**: `collect` goes; `load` runs the `SECRET_NAMES` walk, `layers.check(registry)`, then `layers.raw(registry, key)` for each key of `KEYS`; `AuthSettings::env_name` calls `Registry::env_name`. Change the callers (`lib.rs` `load_auth_settings_of` builds `Layers` with `file: None` and the registry `Registry::new(AuthSettings::key_specs())` plus the family in this task; Task 6 gives it the file and the serve registry).

- [ ] **Step 4: Run** `cargo test -p ferrobase-auth --test settings --test whole --test control` and `cargo test -p ferrobase --test auth_cli` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit:

```bash
git add crates/ferrobase-auth crates/ferrobase
git commit -m "auth: the start-time settings read the layers of ferrobase-config"
```

### Task 6: The keys of serve, and `--config`

**Files:**
- Create: `crates/ferrobase/src/serve_settings.rs`, `crates/ferrobase/tests/serve_settings.rs`
- Modify: `crates/ferrobase/src/server_code_settings.rs`, `crates/ferrobase/src/lib.rs` (`AuthStart` gets `config: Option<PathBuf>`; `load_auth_settings_of` uses `serve_settings::layers` and takes a `&Registry`), `crates/ferrobase/src/main.rs` (the `Serve` arm and its flags), `crates/ferrobase/src/auth_command.rs` (`Common` gets `--config`), `crates/ferrobase/tests/serve.rs`, `crates/ferrobase/Cargo.toml` (`ferrobase-config`)

**Interfaces:**
- Consumes: Tasks 2 to 5; facts F10, F11, F12, F25, F26, B5, B6.
- Produces:

```rust
// server_code_settings.rs
impl ServerCodeSettings { pub const KEYS: &'static [KeySpec]; }       // 25 keys `serverCode.<camelCase of the field>`, each Place::Deployment
/// For each field that the layers filled: (the flag, the source).
#[derive(Debug, Clone, Default)]
pub struct FilledFrom(pub BTreeMap<&'static str, ferrobase_config::Source>);
impl ServerCodeFlags {
    pub fn fill_from(&mut self, layers: &Layers, registry: &Registry) -> anyhow::Result<FilledFrom>;
    pub fn settings_with_sources(&self, filled: &FilledFrom) -> anyhow::Result<ServerCodeSettings>;   // `settings()` with "(from <source>)"
}
// serve_settings.rs
pub const SERVE_KEYS: &[KeySpec];   // http.port, http.sourceMaps, http.allowOrigin (repeat), sync.maxConnections,
                                    // sync.maxConnectionsPerUser, sync.maxClosingSockets, retention.tombstoneDays,
                                    // retention.writeKeyDays, storage.walCeilingMb — each Place::Deployment
pub fn registry() -> Result<Registry, ConfigError>;   // SERVE_KEYS + ServerCodeSettings::KEYS + AuthSettings::key_specs() + the provider family
pub fn registry_with(extra: impl IntoIterator<Item = KeySpec>) -> Result<Registry, ConfigError>;   // registry() plus `extra` (the test binary)
#[derive(Debug, Clone, Default)]
pub struct ServeGiven { pub port: Option<u16>, pub source_maps: bool, pub prebuilt: bool, pub allow_origin: Vec<String>,
    pub max_connections: Option<u32>, pub max_connections_per_user: Option<u32>, pub max_closing_sockets: Option<u32>,
    pub tombstone_retention_days: Option<u32>, pub write_key_retention_days: Option<u32>, pub wal_ceiling_mb: Option<u64> }
pub struct ServeValues { pub port: u16, pub source_maps: bool, pub allowed_origins: Vec<AllowedOrigin>, pub max_connections: usize,
    pub max_connections_per_user: usize, pub max_closing_sockets: usize, pub retention: Retention, pub storage: StorageSettings }
pub fn resolve(given: &ServeGiven, layers: &Layers, registry: &Registry) -> anyhow::Result<ServeValues>;
pub fn layers(data: &Path, app: Option<&Path>, prebuilt: Option<&Path>, start: &AuthStart) -> anyhow::Result<Layers>;
```

**Rules:**
- The keys of server code are `Place::Deployment`. Their names are the camel-case of each field of fact B5 (`job_retry_base_ms` is `serverCode.jobRetryBaseMs`, `failed_job_retention_days` is `serverCode.failedJobRetentionDays`). `fill_from` fills each `None` from the layers, with the parser of its flag (the same range), and records (flag, source) in `FilledFrom`. A wrong value is an error that names the key and `Source::describe`.
- `settings_with_sources` runs the checks of `settings()` (fact F12); a message that names a flag gets " (from <source>)" for each named flag whose value came from `filled` (pre-flight N15). `settings()` stays and equals `settings_with_sources(&FilledFrom::default())`.
- The flags of `Serve` lose their `default_value_t` (fact F11) and become `Option`, except `--source-maps` (a bool: given means true; else the layers). A flag wins (spec 5.2, source 1). The defaults stay the values of today (8080, 7, 7, the sync limits of `ferrobase_sync::limits`, 256). `layers` fills `flag_names` for each named flag of `serve` (`http.port` → `--port`, `serverCode.writeRuntimes` → `--write-runtimes`, …).
- `resolve` refuses `http.sourceMaps` true from any source together with `prebuilt` (pre-flight S11, fact F25), with the key, the source and `--prebuilt`.
- `--config <path>` is a flag of `serve` and of `Common` of `ferrobase auth`. `AuthStart.config` carries it. The file is found with `ConfigFile::find(data, config)`.
- `serve` takes its registry from its caller (`main.rs` gives `registry()`; Task 10 gives the test binary's), builds the layers one time, calls `layers.check(&registry)`, and gives the same layers and registry to auth, server code and `resolve`. `ferrobase auth`'s direct path uses `registry()`.
- `dev` does not change (spec ruling 12).
- `s7` walks the arguments of `ServerCodeFlags` through `clap::Args::augment_args(clap::Command::new("t"))`, which also holds each flattened group (ruling 11).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; no free port given to another process; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/serve_settings.rs` (library tests of `ferrobase::serve_settings`; no server):

```rust
use std::os::unix::fs::PermissionsExt as _;
use ferrobase::{AuthStart, serve_settings::{self, ServeGiven}};

fn config(dir: &std::path::Path, text: &str) -> AuthStart {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    AuthStart { flags: vec![("http.publicUrl".into(), "https://a.example".into())], env_file: None, config: None }
}

#[test]
fn s1_the_file_sets_serve_and_server_code_and_a_flag_wins() {
    let dir = tempfile::tempdir().unwrap();
    let start = config(dir.path(), "[http]\nport = 9001\nsourceMaps = true\n[serverCode]\nwriteRuntimes = 3\nsharedThreads = 1\n[retention]\ntombstoneDays = 30\n");
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let values = serve_settings::resolve(&ServeGiven::default(), &layers, &registry).unwrap();
    assert_eq!(values.port, 9001);
    assert!(values.source_maps);
    assert_eq!(values.retention.tombstones, std::time::Duration::from_secs(30 * 24 * 3600));
    let mut flags = ferrobase::ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry).unwrap();
    let code = flags.settings_with_sources(&filled).unwrap();
    assert_eq!((code.write_runtimes, code.shared_threads), (3, 1));
    let given = ServeGiven { port: Some(9100), ..ServeGiven::default() };
    assert_eq!(serve_settings::resolve(&given, &layers, &registry).unwrap().port, 9100);
    let prebuilt = ServeGiven { prebuilt: true, ..ServeGiven::default() };
    let error = format!("{:#}", serve_settings::resolve(&prebuilt, &layers, &registry).err().unwrap());
    assert!(error.contains("http.sourceMaps") && error.contains("--prebuilt") && error.contains("ferrobase.toml"), "{error}");
}

#[test]
fn s2_a_wrong_value_names_the_key_and_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let start = config(dir.path(), "[serverCode]\nwriteRuntimes = 0\n");
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let mut flags = ferrobase::ServerCodeFlags::default();
    let error = format!("{:#}", flags.fill_from(&layers, &registry).err().unwrap());
    assert!(error.contains("serverCode.writeRuntimes") && error.contains("ferrobase.toml"), "{error}");
    let start = config(dir.path(), "[serverCode]\njobRetryBaseMs = 5000\njobRetryMaxMs = 1000\n");
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let mut flags = ferrobase::ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry).unwrap();
    let error = format!("{:#}", flags.settings_with_sources(&filled).err().unwrap());
    assert!(error.contains("--job-retry-base-ms") && error.contains("(from ") && error.contains("ferrobase.toml"), "{error}");
}

#[test]
fn s3_the_registry_holds_each_flag_of_serve_once() {
    let registry = serve_settings::registry().unwrap();
    let keys: Vec<_> = registry.keys().map(|spec| spec.key).collect();
    assert_eq!(keys.iter().filter(|key| key.starts_with("serverCode.")).count(), 25);
    assert_eq!(keys.len(), 44 + 25 + 9);
    assert!(registry.spec("serverCode.jobRetryBaseMs").is_some());
    assert_eq!(registry.secret_keys().count(), 0, "the shipped registry has no test key");
}

#[test]
fn s4_an_env_typo_of_server_code_stops_and_the_env_wins_over_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let start = config(dir.path(), "[serverCode]\nhookDepth = 4\n");
    let registry = serve_settings::registry().unwrap();
    let mut layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.env = ferrobase_config::EnvValues::new([("FERROBASE_SERVER_CODE_HOOK_DEPTH".to_string(), "6".to_string())].into(), Default::default());
    layers.check(&registry).unwrap();
    let mut flags = ferrobase::ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry).unwrap();
    assert_eq!(flags.settings_with_sources(&filled).unwrap().hook_depth, 6);
    layers.env = ferrobase_config::EnvValues::new([("FERROBASE_SERVER_CODE_HOOK_DEPT".to_string(), "6".to_string())].into(), Default::default());
    assert!(layers.check(&registry).err().unwrap().message.contains("FERROBASE_SERVER_CODE_HOOK_DEPT"));
}

#[test]
fn s7_each_flag_of_server_code_is_a_key() {
    use clap::Args as _;
    let command = ferrobase::ServerCodeFlags::augment_args(clap::Command::new("t"));
    let flags: Vec<String> = command.get_arguments().filter_map(|arg| arg.get_long().map(str::to_string)).collect();
    assert!(!flags.is_empty());
    let registry = serve_settings::registry().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &AuthStart::default()).unwrap();
    for flag in &flags {
        assert!(layers.flag_names.values().any(|named| named == &format!("--{flag}")), "--{flag} has no key");
    }
    for spec in ferrobase::ServerCodeSettings::KEYS {
        assert!(registry.spec(spec.key).is_some());
        assert!(layers.flag_names.get(spec.key).is_some_and(|named| flags.iter().any(|flag| named == &format!("--{flag}"))), "{} has no flag", spec.key);
    }
}
```

`AuthStart` derives `Default` (it does today: fact F10). In `crates/ferrobase/tests/serve.rs` add (pre-flight S9; a real start, which waits for the ready line or the exit as the file's other tests do) `s5_serve_reads_the_configuration_file`: `<data>/ferrobase.toml` holds `[sync]\nmaxConnections = 0`; `serve` exits with code 1 and stderr names `sync.maxConnections` and the path of the file. The twin: the file holds `[http]\nport = 0` and `serve` gets no `--port`; the ready line comes (port 0 lets the OS choose).

- [ ] **Step 2: Add the names with wrong bodies** (`registry()` gives an empty registry; `resolve` gives the defaults; `fill_from` does nothing; `layers` gives no `flag_names`), run `cargo test -p ferrobase --test serve_settings` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement**, in this order: `ServerCodeSettings::KEYS`, `FilledFrom`, `fill_from`, `settings_with_sources`; `serve_settings.rs`; the flags of `Serve` in `main.rs` become `Option` and the arm of fact F11 calls `registry`, `layers`, `check`, `resolve`, `fill_from` and `settings_with_sources`; `AuthStart.config`; `Common.config` of `auth_command.rs` goes into `direct_settings`.

- [ ] **Step 4: Run** `cargo test -p ferrobase --test serve_settings --test settings --test serve --test auth_cli --test readme` — Expected: PASS. (`settings` tests `ServerCodeFlags` and its messages, fact F26; `readme` checks that each flag of `serve` is in the README; the flags did not change names.)

- [ ] **Step 5: The last commands**, then commit:

```bash
git add crates/ferrobase Cargo.lock
git commit -m "ferrobase: each setting of serve is a key of the configuration file, and --config"
```

### Task 7: `ferrobase config show`

**Files:**
- Create: `crates/ferrobase/src/config_command.rs`, `crates/ferrobase/tests/config_cli.rs`
- Modify: `crates/ferrobase/src/main.rs` (the command `Config { command: ConfigCommand }`, which calls `config_command::run(command, serve_settings::registry()?)`), `crates/ferrobase/src/lib.rs` (`pub mod config_command`)

**Interfaces:**
- Consumes: Task 6 (`serve_settings::{registry, layers, resolve}`, `fill_from`), `AuthSettings::load`, `Layers::secret_source`.
- Produces: `pub enum ConfigCommand { Show { common: ConfigCommon } }` (the `Secret` arm comes in Task 10); `#[derive(Debug, Clone, clap::Args)] pub struct ConfigCommon { data: PathBuf, json: bool, app: Option<PathBuf>, public_url: Option<String>, env_file: Option<PathBuf>, config: Option<PathBuf> }`; `pub async fn run(command: ConfigCommand, registry: Registry) -> anyhow::Result<Outcome>`.

**Rules:**
- `show` changes nothing on disk (spec ruling 38): it does not call `secure_data_dir`, and it makes no file or directory. It loads the layers as `serve` (Task 6) with the given `registry`, checks them, and loads `AuthSettings`, server code and the serve values.
- For each key of the registry in key order it prints `<key> = <value as TOML>  # <source>` (ruling 6): the raw value as its source gives it (a `Raw::Texts` of one item as a TOML integer or boolean when its text is one, else a TOML string; a list as a TOML array; `Raw::Json` as its JSON text); for a default, the default text; for a derived default, `<derived: parsed value>`. `--json` prints one object `{"keys": [{"key", "value", "source"}]}`.
- A secret key prints `<key>: secret  # <source>` from `Layers::secret_source`, else `not set` (Task 11 adds the database source). A provider secret of the env prints `FERROBASE_AUTH_PROVIDER_<ID>_CLIENT_SECRET: secret  # <source>`.
- Any error of a load is exit code 1 with `error: <message>` on stderr (`--json`: `{"ok": false, "error": {"code": "invalid_config", "message"}}`).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path; markers of 20 characters or more.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/config_cli.rs` (they run `ferrobase`, as `crates/ferrobase/tests/auth_cli.rs` does):

```rust
use std::{os::unix::fs::PermissionsExt as _, path::Path, process::Command};

fn show(data: &Path, env: &[(&str, &str)]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ferrobase"));
    command.args(["config", "show", "--data"]).arg(data).args(["--public-url", "https://a.example"]);
    for (name, value) in env { command.env(name, value); }
    command.output().unwrap()
}
fn config(data: &Path, text: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(data).unwrap();
    let path = data.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    path
}

#[test]
fn x1_show_prints_each_key_with_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let path = config(&data, "[serverCode]\nhookDepth = 4\n");
    let output = show(&data, &[]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains(&format!("serverCode.hookDepth = 4  # {} (the configuration file)", path.display())), "{stdout}");
    assert!(stdout.contains("http.publicUrl = \"https://a.example\"  # the flag --public-url"), "{stdout}");
    assert!(stdout.contains("http.port = 8080  # the default"), "{stdout}");
    assert!(stdout.contains("serverCode.writeRuntimes = <derived: "), "{stdout}");
    assert_eq!(stdout.lines().filter(|line| line.contains(" = ")).count(), 78);
}

#[test]
fn x2_the_env_wins_and_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    config(&data, "[serverCode]\nhookDepth = 4\n");
    let stdout = String::from_utf8(show(&data, &[("FERROBASE_SERVER_CODE_HOOK_DEPTH", "5")]).stdout).unwrap();
    assert!(stdout.contains("serverCode.hookDepth = 5  # FERROBASE_SERVER_CODE_HOOK_DEPTH of the process environment"), "{stdout}");
}

#[test]
fn x3_a_wrong_value_is_exit_1_with_the_key_and_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let path = config(&data, "serverCode.writeRuntimes = 0\n");
    let output = show(&data, &[]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("serverCode.writeRuntimes") && stderr.contains(&path.display().to_string()), "{stderr}");
}

#[test]
fn x4_a_provider_secret_is_named_never_shown_and_show_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let marker = "fb-marker-provider-secret-7c23";
    let output = show(&data, &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", marker)]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET: secret"), "{stdout}");
    assert!(!stdout.contains(marker) && !String::from_utf8_lossy(&output.stderr).contains(marker));
    assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0, "show made no file in the data directory");
    let missing = dir.path().join("typo");
    let _ = show(&missing, &[]);
    assert!(!missing.exists(), "show made no data directory");
}
```

- [ ] **Step 2: Add the command with a body that prints nothing and exits 0**, run `cargo test -p ferrobase --test config_cli` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** `config_command.rs`.

- [ ] **Step 4: Run** `cargo test -p ferrobase --test config_cli` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit:

```bash
git add crates/ferrobase
git commit -m "ferrobase: config show prints each key with its value and its source"
```

## Stage C: secrets

### Task 8: The table `_secrets`, its label, the rotation and the reset **[Security]**

**Files:**
- Create: `crates/ferrobase-auth/tests/config_secrets_table.rs`
- Modify: `crates/ferrobase-auth/src/schema.rs` (`PRIVATE_TABLES`, `TABLES`), `crates/ferrobase-auth/src/secrets.rs` (`WrapLabel::ConfigSecret`, `WRAPPED`, `KEYED_TABLES`), `crates/ferrobase-auth/src/ops.rs` (`reset_secrets`), `crates/ferrobase-auth/tests/schema.rs` (line 134: 18), `crates/ferrobase-auth/tests/rotate_master.rs` (line 510: 7; fact F21), `crates/ferrobase/src/auth_command.rs` (the reset text), `crates/ferrobase/tests/auth_cli.rs`

**Interfaces:**
- Consumes: facts F14, F15, F16, F21, F29, B7.
- Produces: the table text

```sql
CREATE TABLE IF NOT EXISTS "_secrets" (
    "key" TEXT PRIMARY KEY NOT NULL, "value" BLOB NOT NULL, "updated_at" INTEGER NOT NULL, "updated_by" TEXT NOT NULL
) STRICT;
```

`WrapLabel::ConfigSecret` with `text()` `"ferrobase/1/wrap/config-secret"` (index 5; `ALL` has 6); `Wrapped { table: "_secrets", key_column: "key", value_column: "value", label: WrapLabel::ConfigSecret, bound_columns: &[] }`; `KEYED_TABLES: [&str; 7]` with `"_secrets"`; `reset_secrets` gives `Vec<String>` (the deleted keys).

**Rules:**
- The associated data of a value is the table name and the key (the form of `WrapKey::seal(table, row, plain)`, fact F14).
- `reset_secrets` (fact F16) reads the keys of `_secrets` (`SELECT key FROM _secrets ORDER BY key`, a static text) before the deletes, in the same transaction; its event detail gets `secretsDeleted: [<keys>]`, and it gives the keys. The CLI text of `reset-secrets` names them ("deleted the stored secrets: …; set them again with ferrobase config secret set").

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-auth/tests/config_secrets_table.rs`, with `TestAuth` and `StoppedAuth` of `ferrobase_auth::test_support` (the form of `crates/ferrobase-auth/tests/rotate_master.rs`; the helpers of that file are private, so this file writes the ones that it needs, pre-flight N9). Each test has exact assertions:
  - **K1 `the_table_is_private`:** `PRIVATE_TABLES` contains `_secrets`; a raw read `SELECT key FROM _secrets` as server code (the call of fact B7) is refused with the guard's storage error that names `_secrets`; the twin: the same read inside `auth.database().auth_read(...)` gives `Ok`.
  - **K2 `rotate_master_key_keeps_secrets`:** insert a row whose value is `auth.master().wrap_key(WrapLabel::ConfigSecret).seal("_secrets", b"probe.secret", b"fb-marker-rotate-value-7c24")` inside `system_write`; run the op `key.rotate_master` through `control::dispatch`; the row's bytes changed, open with the new key to the marker, and do not open with the old key (hold the old `Arc<MasterKey>` from before).
  - **K3 `reset_secrets_deletes_secrets`:** stop with a row in `_secrets`, give a new key file (as the reset tests of `rotate_master.rs` do), run `ops::reset_secrets`; `_secrets` is empty; the event `secrets.reset` has `secretsDeleted: ["probe.secret"]`; the result is `["probe.secret"]`.
  - **K4 `a_database_with_only_secrets_keeps_its_key`:** a database with one `_secrets` row and no other keyed row; remove `secret.key`; `MasterKey::load` refuses to make a new key (the message of 1c for a lost key); the twin: with no `_secrets` row it makes one.
  - **K5 `a_value_cannot_move`:** a value sealed for key `a.b` and copied to the row of key `c.d` does not open.
  In `crates/ferrobase/tests/auth_cli.rs` add `cli_reset_secrets_names_the_deleted_keys` (pre-flight N17): with one `_secrets` row written by an SQL insert into a stopped database and a lost key, the stdout of `auth reset-secrets --yes` names `probe.secret`.

- [ ] **Step 2: Add `WrapLabel::ConfigSecret`, the table and the name in `PRIVATE_TABLES`, but not the entries of `WRAPPED` and `KEYED_TABLES` and not the reset detail**, run `cargo test -p ferrobase-auth --test config_secrets_table` and `cargo test -p ferrobase --test auth_cli cli_reset_secrets_names_the_deleted_keys` — Expected: K2, K3, K4 and the CLI test FAIL on their assertions; K1 and K5 PASS.

- [ ] **Step 3: Implement** the entries, the reset detail and text, and the counts of `tests/schema.rs` (18) and `tests/rotate_master.rs` (7).

- [ ] **Step 4: Run** `cargo test -p ferrobase-auth --test config_secrets_table --test schema --test rotate_master --test guard` and `cargo test -p ferrobase --test auth_cli` — Expected: PASS (`rotate_master.rs` line 567 also sees `_secrets` as private).

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (K1 guard; K2 rotation; K3 reset; K4 no new key over sealed rows; K5 the associated data):

```bash
git add crates/ferrobase-auth crates/ferrobase
git commit -m "auth: the private table _secrets, sealed with its own label, in the rotation, the reset and the guard"
```

### Task 9: The `Secrets` service **[Security]**

**Files:**
- Create: `crates/ferrobase-auth/src/config_secrets.rs`, `crates/ferrobase-auth/tests/config_secrets.rs`
- Modify: `crates/ferrobase-auth/src/service.rs` (`AuthParts::{secret_keys, env}`, `Auth::secrets()`), `crates/ferrobase-auth/src/lib.rs`, `crates/ferrobase-auth/src/test_support.rs` (its `AuthParts` gets the secret keys of `test_keys()` and the env of the patch), `crates/ferrobase/src/auth_command.rs` and `crates/ferrobase/src/backend.rs` (the `AuthParts` literals, fact F24: the binary gives the secret keys of its registry and its `EnvValues`; the direct path keeps `env` until `AuthParts` is built)

**Interfaces:**
- Consumes: Task 8; facts F16 (`note`), F18, F24.
- Produces:

```rust
pub const MAX_SECRET_BYTES: usize = 65_536;
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum SecretSource { #[serde(rename = "env")] Env, #[serde(rename = ".env")] EnvFile, #[serde(rename = "database")] Database }
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretView { pub key: String, pub source: Option<SecretSource>, pub updated_at: Option<i64>, pub updated_by: Option<String>, pub hidden_by: Option<SecretSource> }
pub struct Secrets { /* keys: BTreeSet<&'static str>, env: the env values of those keys only, generation: watch::Sender<u64> */ }
impl Secrets {
    pub fn get(&self, auth: &Auth, key: &str) -> AuthResult<Option<(Zeroizing<String>, SecretSource)>>;
    pub fn set(&self, auth: &Auth, actor: &Actor, key: &str, value: Zeroizing<String>) -> AuthResult<SecretView>;
    pub fn remove(&self, auth: &Auth, actor: &Actor, key: &str) -> AuthResult<bool>;
    pub fn list(&self, auth: &Auth) -> AuthResult<Vec<SecretView>>;
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64>;
}
/// The keys and times of `_secrets` with no master key and no write (spec ruling 38): a read-only (`query_only`)
/// connection to `<data>/db`; a missing database or table is an empty list. `source` is `Database`; `hidden_by` is none.
pub fn list_offline(data: &Path) -> AuthResult<Vec<SecretView>>;
// service.rs
pub struct AuthParts { /* … */ pub secret_keys: Vec<&'static str>, pub env: EnvValues }
impl Auth { pub fn secrets(&self) -> &Secrets; }
```

**Rules:**
- `Secrets` keeps only the env values whose names are `Registry::env_name` of a registered secret key (pre-flight N8), as `Zeroizing<String>`; `FERROBASE_SECRET_KEY` is not kept.
- A key not in `secret_keys` is `invalid_request` ("<key> is not a secret key of this server; the secret keys are: …").
- A value: 1 to `MAX_SECRET_BYTES` bytes, no NUL; else `invalid_request` with no value in the message.
- `set` seals on the writer with the key that it reads there (fact F18), writes `KeyBinding` (fact F14), the row (`INSERT … ON CONFLICT (key) DO UPDATE`; `updated_by` `cli` for `Actor::Cli` and the user id for a user, ruling 7), and the event `secret.set` with `{key}`, in one `system_write`; after the commit it raises the generation. `remove` deletes the row, writes `secret.removed`, and raises the generation only when a row went.
- `get`: the env value, then the `.env` value, then the row opened with `ConfigSecret`. The opened `Zeroizing<Vec<u8>>` becomes `Zeroizing<String>` with no plain copy (take the vector out with `std::mem::take`, `String::from_utf8`, wrap at once; on an error, zeroize the vector of the error). A row that does not open is `storage` ("the secret <key> does not open with the master key").
- `Debug` of `Secrets` prints the keys only. No `tracing` event holds a value; each event names the key.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path; markers of 20 characters or more.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-auth/tests/config_secrets.rs` with `TestAuth::start(SettingsPatch::default())` (its secret keys are those of `test_keys()`; `SettingsPatch::env` sets an env value). The markers are `fb-marker-stored-7c25` (stored) and `fb-marker-env-7c26` (env). Each with exact assertions:
  - **S1 `set_then_get`:** set `probe.secret` to the stored marker as `Actor::Cli`; get gives (the marker, `Database`); the event `secret.set` has detail `{"key": "probe.secret"}`; `updated_by` is `cli`.
  - **S2 `the_env_wins`:** with `FERROBASE_PROBE_SECRET` = the env marker, get gives (the env marker, `Env`); after a set, `list` gives the row with `hiddenBy` `Env`; `serde_json::to_value(SecretSource::EnvFile)` gives `".env"`.
  - **S3 `the_row_is_sealed`:** after set, the raw bytes of `_secrets.value` (read in `auth_read`) do not contain the stored marker.
  - **S4 `an_unknown_key_is_refused`:** set `probe.secrte` is `invalid_request`, and `_secrets` has 0 rows; the twin: set `probe.secret` makes 1 row.
  - **S5 `value_limits`:** an empty value, a value of `MAX_SECRET_BYTES + 1` bytes, and a value with a NUL are `invalid_request`; a value of `MAX_SECRET_BYTES` bytes is stored.
  - **S6 `secret_values_never_logged`:** collect the log lines of the test (write the collector here with `tracing_subscriber`, in the form of `rotate_master.rs` line 42; pre-flight N9) around a set, a get, a refused set (`probe.secrte`) and a remove of the stored marker; no line contains it; `format!("{:?}", auth.auth().secrets())` does not contain it; the twin: a line contains `probe.secret`.
  - **S7 `a_change_is_seen`:** `let mut changes = auth.auth().secrets().changes();` set; `changes.changed().await` (under `HANG_GUARD`) and the value is 1 more; a remove of a key with no row leaves `changes.has_changed()` false.
  - **S8 `remove`:** remove gives true, then false; get gives `None`; the event `secret.removed`.
  - **S9 `list_offline_reads_no_value_and_writes_nothing`:** after a set and a stop, `list_offline(data)` gives one view with `key` `probe.secret` and `source` `Database`; the names and sizes of the files below `data` are the same before and after; on an empty directory it gives an empty list and makes no file.

- [ ] **Step 2: Add the names with wrong bodies** (`get` gives `None`, `set` gives `Ok` and writes nothing, `list_offline` gives an empty list), run `cargo test -p ferrobase-auth --test config_secrets` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** `config_secrets.rs` and the fields of `AuthParts`; change the three literals of fact F24.

- [ ] **Step 4: Run** `cargo test -p ferrobase-auth --test config_secrets --test config_secrets_table --test whole` and `cargo test -p ferrobase --test auth_cli --test serve` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (S3 sealed; S4 no row for an unknown key; S5 limits; S6 no value in a log or in `Debug`; S9 the offline list reads no value and writes nothing):

```bash
git add crates/ferrobase-auth crates/ferrobase
git commit -m "auth: the secrets service: get, set, remove, list, and a watch of changes"
```

### Task 10: The ops, `ferrobase config secret`, and the test binary **[Security]**

**Files:**
- Create: `crates/ferrobase/tests/config_secret_cli.rs`
- Modify: `crates/ferrobase-auth/src/control.rs` (three arms), `crates/ferrobase-auth/tests/control.rs` (test X5), `crates/ferrobase/src/auth_command.rs` (extract `send`; `scrub_secrets` gets `value`; `read_secret_file` gets a `what` argument), `crates/ferrobase/src/config_command.rs` (`SecretCommand`), `crates/ferrobase/src/test_main.rs` (a `Config` subcommand; `Serve` uses `registry_with(test_keys())`), `crates/ferrobase/src/main.rs`, `crates/ferrobase/src/lib.rs` (`serve` takes the registry as an argument), `crates/ferrobase/tests/common/mod.rs` (`start_test_server`), `crates/ferrobase/Cargo.toml` (`[[test]] name = "config_secret_cli"` with `required-features = ["test-support"]`; the feature `test-support` turns on `ferrobase-config/test-support`)

**Interfaces:**
- Consumes: Task 9; facts F13, F17, F23, F27.
- Produces: the ops of spec 5.5 (`secret.set {key, value}` → `SecretView`; `secret.remove {key}` → `{removed}`; `secret.list` → `{secrets}`); `pub(crate) struct DirectInputs { app: Option<PathBuf>, public_url: Option<String>, env_file: Option<PathBuf>, config: Option<PathBuf>, secret_keys: Vec<&'static str> }` and `pub(crate) async fn send(data: &Path, line: &Value, direct: &DirectInputs) -> (Value, bool)` in `auth_command.rs` (the lines 530 to 550 of fact F13, moved, with the same behaviour; the bool is "the answer may be lost"; `run` calls it); `pub enum SecretCommand { Set { common: ConfigCommon, key: String, value_stdin: bool, value_file: Option<PathBuf> }, Remove { common: ConfigCommon, key: String }, List { common: ConfigCommon } }`; `ConfigCommand::Secret { command: SecretCommand }`; `pub fn start_test_server(app: &Path, data: &Path) -> Server` in `tests/common` (as `start_app`, fact F23, with `CARGO_BIN_EXE_ferrobase-test` and its `serve` arguments).

**Rules:**
- `ferrobase` builds the registry with `serve_settings::registry()`; `ferrobase-test` with `serve_settings::registry_with(ferrobase_config::test_keys())`, for `serve` (its `AuthParts::secret_keys`) and for `config` (pre-flight B1). `config_command::run` and the direct path take the registry from their caller; no code of the binary `ferrobase` reaches `test_keys()`.
- `Set` needs exactly one of `--value-stdin` and `--value-file` (a clap `ArgGroup`, required). The value is read into `Zeroizing<String>`; one trailing line feed of stdin is removed. `--value-file` reads with `read_secret_file(path, "secret value file")` (pre-flight N19; fact F27) and writes one `warn` line when the group or others can read the file.
- `secret.list` on the direct path calls `config_secrets::list_offline` (spec ruling 38): no `secure_data_dir`, no master key, no migrations. `secret.set` and `secret.remove` on the direct path use `direct()` (fact F13), with the `--public-url` and `--app` of `ConfigCommon` (spec ruling 37).
- `scrub_secrets` removes `value` too, so the kept request line holds no value.
- The ops' args structs are `deny_unknown_fields`; the value of `secret.set` goes into `Zeroizing` at once.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path; markers of 20 characters or more.

- [ ] **Step 1: Write the failing tests.** `crates/ferrobase/tests/config_secret_cli.rs` runs `CARGO_BIN_EXE_ferrobase-test config …` with `--public-url https://a.example` on each direct-path command. Marker `fb-marker-stored-7c27`. Each with exact assertions:
  - **X1 `cli_secret_without_server`:** `config secret set probe.secret --value-stdin` with stdin "<marker>\n" on a stopped data directory: exit 0; `config secret list --json` gives one entry `{key: "probe.secret", source: "database"}`; no file below `<data>/db/` (the database, `-wal`, `-shm`) holds the marker bytes; the twin: the stdin text that the test wrote holds them.
  - **X2 `cli_secret_beside_server`:** with `start_test_server` running, set through the socket; `list` gives the entry; `remove` gives `{"removed": true}`; a second `remove` gives `{"removed": false}`.
  - **X3 `the_value_is_never_an_argument_or_in_output`:** `config secret set probe.secret <marker>` (a value as an argument) is a usage error (exit 2); after a set with `--value-file`, neither stdout nor stderr of set and list holds the marker.
  - **X4 `an_unknown_key`:** `config secret set nope.key --value-stdin` exits 1 with `invalid_request` and the list of keys (`probe.secret`).
  - **X6 `the_shipped_binary_has_no_test_key`:** `ferrobase config secret set probe.secret --value-stdin --public-url https://a.example` (the binary `ferrobase`) exits 1 with `invalid_request`.
  In `crates/ferrobase-auth/tests/control.rs` add (pre-flight S5, spec 5.7 `secret_change_is_seen`):
  - **X5 `a_set_through_the_socket_is_seen`:** with a `TestAuth`, take `auth.auth().secrets().changes()`, send `{"v":1,"op":"secret.set","args":{"key":"probe.secret","value":"fb-marker-socket-7c28"}}` through `control::dispatch` with `Actor::Cli`; the answer is `ok`; `changes.changed().await` under `HANG_GUARD`; the answer and the log lines do not hold the marker.

- [ ] **Step 2: Add the arms with a body that answers `unknown_op`, and a `config` subcommand of `ferrobase-test` that does nothing**, run `cargo test -p ferrobase --features test-support --test config_secret_cli` and `cargo test -p ferrobase-auth --test control` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** the ops, `send` and `DirectInputs`, `SecretCommand`, the `ferrobase-test` subcommand and registry, `start_test_server`, and the registry argument of `serve`.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test config_secret_cli --test auth_cli --test config_cli --test serve` and `cargo test -p ferrobase-auth --test control` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (X3: no value as an argument, none in output; X1: none in the database files; the scrubbed request line; `deny_unknown_fields`; X6: the shipped binary has no test key):

```bash
git add crates/ferrobase crates/ferrobase-auth
git commit -m "ferrobase: config secret set, list and remove, through the control socket or directly"
```

### Task 11: `config show` with the stored secrets

**Files:**
- Modify: `crates/ferrobase/src/config_command.rs`, `crates/ferrobase/tests/config_secret_cli.rs`

**Interfaces:**
- Consumes: Tasks 7 and 10 (`send` with `secret.list`; `list_offline`).
- Produces: no new name.

**Rules:**
- For the secret keys, `show` gets the list through the socket when a server runs, else with `list_offline` (it still changes nothing on disk), and prints `<key>: secret  # <source>` with the source `the database (set <time> by <actor>)`, `<NAME> of the process environment`, `<NAME> of the .env file`, or `not set`. A stored value that the env hides gets `(the stored value is hidden)`.
- When the list cannot be read (`server_unreachable`, a database that does not open), `show` still prints the other keys and ends with exit 1 and the error.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path; markers of 20 characters or more.

- [ ] **Step 1: Write the failing test** in `config_secret_cli.rs` (pre-flight S10): **X7 `show_names_the_source_of_each_secret`**: after `config secret set probe.secret` (stdin `fb-marker-stored-7c29`), `ferrobase-test config show --data <d> --public-url https://a.example` prints a line that starts with `probe.secret: secret  # the database`; with `FERROBASE_PROBE_SECRET=fb-marker-env-7c30` in the process env of the command it prints `FERROBASE_PROBE_SECRET of the process environment` and `(the stored value is hidden)`; neither marker is in stdout or stderr of either run; the twin: the env marker is in the env of the command that the test built.

- [ ] **Step 2: Run it** — `cargo test -p ferrobase --features test-support --test config_secret_cli` — Expected: FAIL on the assertion (Task 7 prints `not set`).

- [ ] **Step 3: Implement.**

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test config_secret_cli --test config_cli` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit:

```bash
git add crates/ferrobase
git commit -m "ferrobase: config show names the source of each secret"
```

## Stage D: the end

### Task 12: The documents, the 3b flags, and the full suites

**Files:**
- Modify: `README.md` (a section "Configuration": the file, the order of sources, the env names, `config show`, `config secret`), `crates/ferrobase/tests/readme.rs` (the section exists and names `ferrobase.toml`, `--config` and `config secret set`), `docs/specs/2026-12-12-services-1e-design.md` (status: 1e-1 built; a section "Changes made during the build"), `docs/specs/2026-11-30-ferrobase-design.md` (the "Configuration" and "Secrets" lines of section 4 point to spec section 5; line 161 says 18 private tables (fact F30); the 1e row of section 12 says "1e-1 built"), `docs/specs/2026-12-06-js-runtime-3-design.md` section 13 (one line: each flag is also the key `serverCode.<name>`); with 3b merged: `crates/ferrobase/src/server_code_settings.rs`, `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs}`

**Interfaces:**
- Consumes: each task; facts B1, F28.
- Produces: no new name.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: The 3b flags (spec ruling 14; pre-flight S7 and S8).** Decide by content: `git -C /Users/nas/code/ferrobase-1e fetch origin && git -C /Users/nas/code/ferrobase-1e grep -q route_calls origin/main -- crates/ferrobase/src/server_code_settings.rs && echo merged`. When `merged`: merge `origin/main` into `services-1e`; solve the conflicts of `server_code_settings.rs`, `main.rs`, `lib.rs` and `Cargo.toml` by the rules of Task 6; then test S7 of Task 6 is red for each new flag. Add the keys `serverCode.migrationStepLimitMs` and, for the nested `RouteFlags` (fact F28), `routes.calls`, `routes.waitMs`, `routes.bodyLimitMb`, `routes.streamLimitMb`, `routes.streamLimitMs`, `fetch.allowCidr` (repeat; an empty `Vec` means "not given"), `fetch.calls`, `fetch.connections`, each `Place::Deployment`, with a failing test first in `serve_settings.rs` (`s6_the_route_and_fetch_keys`: a file with `[routes]\ncalls = 4` and `fetch.allowCidr = ["10.0.0.0/8"]` gives those values). Change S3's counts (`serverCode.` 26; total 44 + 26 + 9 + 8) and X1's line count of `config_cli.rs` (87). When not merged: write in the spec's section "Changes made during the build" that the branch that merges second adds the keys of 3b, and that test S7 turns red at that merge; do nothing else here.

- [ ] **Step 2: Write the failing README test** in `readme.rs`, run `cargo test -p ferrobase --test readme` — Expected: FAIL on the assertion. Write the README section and the spec changes. The spec's section "Changes made during the build" records (pre-flight N18): the signatures of `Secrets` (each takes `&Auth`; `set` gives `SecretView`), `updated_by` `cli`, `--ota-allow-plain-js` as a hidden test flag, the test binary's `config` command and the section `probe`, and each review ruling of the build that changed the text. Run again — Expected: PASS.

- [ ] **Step 3: The full suites, one time.** `cargo test --workspace` and `cargo test --workspace --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support`, then the three clippy commands and `cargo fmt --all --check` of the Global Constraints. Each must pass. A failure is fixed at its root cause (Global Constraints).

- [ ] **Step 4: Commit:**

```bash
git add README.md crates docs
git commit -m "docs: the configuration file and the secrets of part 1e-1"
```

## After the last task

Report to the owner: what is proved (the tests of each task), and what is not: a real secret key of a service (the first comes with 1e-3), the watch of a service that makes its client again (1e-3 and later), and the keys of 3b when 3b was not merged at Task 12.

## Self-review record

- Spec coverage: section 5.1 (Tasks 1 to 7, 10), 5.2 (Tasks 4, 6), 5.3 (Task 3; ruling 36 in Tasks 3 to 5; ruling 39 in Task 3), 5.4 (Tasks 2, 4, 5), 5.5 table (Task 8), service (Task 9), ops and CLI (Tasks 10, 11; rulings 37 and 38 in Tasks 7, 9, 10, 11), 5.6 (Tasks 3, 4, 9, 10), 5.7 (each row: `sources_in_order` L1; `secret_in_wrong_source` L3; `config_file_rules` C2 to C7; `unknown_env_name` L5 and Task 6 S4; `secret_is_sealed` S3 and K5; `raw_sql_cannot_read_secrets` K1; `rotate_master_key_keeps_secrets` K2; `reset_secrets_deletes_secrets` K3 and K4; `secret_change_is_seen` S7 and X5 through the socket; `secret_values_never_logged` S6). Spec ruling 14: Task 12, step 1, held by Task 6 S7. Spec ruling 40: Task 4 L4.
- Names: the table "Names that the tasks share" was checked against each task's Interfaces block after the pre-flight review (S12): `Layers::raw(&self, &Registry, key)`, `AuthSettings::load(&Layers, &Registry)`, `fill_from` gives `FilledFrom`, `send(data, line, direct)`, `ConfigCommon` for the `config` commands and `Common` for `auth`.
- The Review Focus lines each have a test: C3/C4/C7, L3/L5, S4, K2/K3/K4, L6/S6/X1/X3.
- Pre-flight findings: B1 and S1 to S15 applied as proposed; notes N1 to N19 applied in the tasks (N6 as ruling 8; N12 as spec ruling 39, with a `read_link` once and `O_NOFOLLOW` in place of `canonicalize`; N18 as spec ruling 40 and Task 12's record).
