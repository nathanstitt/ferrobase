# Services Part 1e-1: Configuration and Secrets Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A deployment of `serve` is set by one TOML configuration file and the environment, through one registry of keys, and the credentials of later services are stored in the database, sealed with the master key, and changed while the server runs.

**Architecture:** A new crate `ferrobase-config` reads the configuration file, keeps the registry of keys, and gives each key its raw value and its source in the order flag, env, `.env`, file, `package.json`, default. Each owner of settings (the auth crate, `ServerCodeSettings`, the sync and storage settings of the binary) declares its keys and parses its own values. The auth crate gets the private table `_secrets` (sealed with a new HKDF label, covered by rotation, reset and the guard of 1c), a `Secrets` service with a watch channel, and three control-socket ops; the binary gets `ferrobase config show` and `ferrobase config secret set|list|remove`.

**Tech Stack:** Rust (edition 2024, workspace `rust-version` 1.97), `toml` 1.2.3 (new), `serde`, `serde_json` (with `preserve_order`, `arbitrary_precision`), `zeroize`, `chacha20poly1305` and `hkdf` through the auth crate, `rusqlite` 0.37, `tokio` (`sync::watch`), `clap` 4, `nix` =0.30.1.

**Spec:** `docs/specs/2026-12-12-services-1e-design.md`, section 5 (binding; an executor reads sections 3, 5, 12 and 13). Parent specs: `docs/specs/2026-12-10-auth-1c-design.md` sections 5.2, 5.5, 10, 24 and 26; `docs/specs/2026-12-06-js-runtime-3-design.md` section 13. Facts: `docs/plans/2026-12-12-services-1e-config-facts.md` (cited as "fact F<n>" and "fact B<n>").

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`. The spec's rulings 2 to 14 apply; these add the details of the plan.

1. Ruling: `Registry::new` takes an iterator of `KeySpec` values (the spec's section 5.4 was written so) — the auth crate keeps its own `SettingKey` type with the parse kind and gives `KeySpec` values from it — none.
2. Ruling: the configuration file is a source for `serve` and for the direct path of `ferrobase auth` and `ferrobase config`; `dev` and the 1c test binary read none (spec ruling 12) — the direct path must see the same settings as the server — none.
3. Ruling: a value of the file is turned into the raw text form that the env gives (an integer and a boolean as their text, an array as its items), so each owner parses one form for flags, env and file; `package.json` keeps its JSON form as in 1c — one parser for each kind — a TOML float or date is refused, which no key needs.
4. Ruling: the hidden test flags of sync (`--ping-interval-ms`, `--idle-timeout-ms`, `--aggregate-interval-ms`) stay flags only — they are test seams — none.
5. Ruling: no key in this plan is a `Place::Secret` key of a service; the tests use the key `test.secret` of a test registry (`ferrobase_config::test_keys`, feature `test-support`), and the spec's later sub-parts add the real ones — no credential is read before 1e-3 — a test registry must not reach the binary: the binary builds its registry only from the owners' lists.
6. Ruling: `config show` loads the settings as `serve` would, prints `key = value  # source` for each key, and for each registered secret key the source only (`secret list` through the socket or directly); it exits 1 with the message of the first error — one command both shows and checks a deployment — none.
7. Ruling: the events are `secret.set` and `secret.removed` in `_auth_events`, with `{key}` as detail — the audit table of 1c already holds each change by `cli` — none.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-1e`, branch `services-1e`. Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase`, `/Users/nas/code/ferrobase-1c` or `/Users/nas/code/ferrobase-3b`. Start no container.
- Edit files only with the Edit and Write tools (no `sed -i`, no shell redirection into a source file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. A command below that shows `cargo …` alone runs with this environment.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: when a new name does not exist yet, the task first adds the name with a body that gives a wrong answer (an empty value, an error or `false`; `todo!()` is not permitted), sees the assertion fail, and then writes the code.
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (a wait that fails the test after 60 s, on a failure path only). A test waits on an event: a channel message, a watch value, a process exit, a log line. No random test: no proptest and no random input in this plan; ids in tests are `test_id("name")`. Each task states these rules again in its line "Test rules".
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X never happens" has a twin that sees X happen without the fault.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()` and no `#[allow]` on a production path (tests may use them). No `unsafe`: the workspace has `unsafe_code = "forbid"`, and the owner allows unsafe only case by case with explicit approval. Each public item has a doc comment. Each new error code is a named constant or a literal in one place.
- SQL text is never built from a variable value. Each value is bound. An identifier in SQL text is a constant of the code (the table and column names of `WRAPPED` are constants).
- Every request from JS to Rust is built from null-prototype objects (no task of this plan adds JS; a task that does follows it).
- A log line, a span, an error message and an answer never hold a secret value, a file's text, or an env value; they hold keys, names, paths and sources.
- No backward compatibility and no upgrade path: the product is not live. Replace a format outright.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its last step; never the whole workspace); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`.
- **Full suites only at the end of the plan and in CI** (Task 12). A task runs its targeted tests.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** A task marked **[Security]** is reviewed after the task and before the next task starts. The implementer lists in the commit message body each check of the task that stops an attack, with the test that holds it.
- A task that finds an interface of an earlier task wrong stops and reports. It does not change the interface alone.

## Review Focus

1. **A configuration file that is a link to a file of another user, or that the group can write.** The start stops and names the path; no value of it is read. [Task 3, tests C3 and C4]
2. **A secret key given with `--set`, in the file, or in `package.json`, and a typo of an env name of a known section.** Each stops the start with the key and the source; the value is not in the message. [Task 4, tests L3 and L5]
3. **`secret set` of a key that nothing reads (a typo).** It is `invalid_request`, and no row is written. [Task 9, test S4]
4. **A master key rotation while secrets exist, and `reset-secrets` with only secret rows.** The rotation keeps each value readable; the reset deletes the rows and names the keys; a database that holds only `_secrets` rows never gets a new random key. [Task 8, tests K2, K3 and K4]
5. **A value of a secret in a log line, an answer or the request line kept by the CLI.** None holds it. [Task 9, test S6; Task 10, test X3]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-config/{Cargo.toml,src/lib.rs}`, `crates/ferrobase-config/tests/facts_1e1.rs` | `Cargo.toml` (the `toml` line), the facts file (part B) |
| 2 | `crates/ferrobase-config/src/{env.rs,registry.rs}`, `crates/ferrobase-config/tests/registry.rs` | `crates/ferrobase-config/src/lib.rs`, `crates/ferrobase-auth/src/secrets.rs` (re-export), `crates/ferrobase-auth/Cargo.toml` |
| 3 | `crates/ferrobase-config/src/file.rs`, `crates/ferrobase-config/tests/file.rs` | `crates/ferrobase-config/Cargo.toml` (`nix`), `lib.rs` |
| 4 | `crates/ferrobase-config/src/layers.rs`, `crates/ferrobase-config/tests/layers.rs` | `lib.rs` |
| 5 | | `crates/ferrobase-auth/src/settings.rs`, `crates/ferrobase-auth/tests/settings.rs` |
| 6 | `crates/ferrobase/src/serve_settings.rs`, `crates/ferrobase/tests/serve_settings.rs` | `crates/ferrobase/src/{server_code_settings.rs,lib.rs,main.rs,auth_command.rs}`, `crates/ferrobase/Cargo.toml` |
| 7 | `crates/ferrobase/src/config_command.rs`, `crates/ferrobase/tests/config_cli.rs` | `main.rs`, `lib.rs` |
| 8 | `crates/ferrobase-auth/tests/config_secrets_table.rs` | `crates/ferrobase-auth/src/{schema.rs,secrets.rs}`, `crates/ferrobase-auth/tests/schema.rs` (the count) |
| 9 | `crates/ferrobase-auth/src/config_secrets.rs`, `crates/ferrobase-auth/tests/config_secrets.rs` | `crates/ferrobase-auth/src/{service.rs,lib.rs,test_support.rs}` |
| 10 | `crates/ferrobase/tests/config_secret_cli.rs` | `crates/ferrobase-auth/src/control.rs`, `crates/ferrobase/src/{auth_command.rs,config_command.rs,main.rs,lib.rs}` |
| 11 | | `crates/ferrobase/src/{lib.rs,config_command.rs}`, `crates/ferrobase/tests/config_cli.rs` |
| 12 | | `README.md`, `crates/ferrobase/tests/readme.rs`, `docs/specs/2026-12-12-services-1e-design.md`, `docs/specs/2026-11-30-ferrobase-design.md`; with 3b merged: `crates/ferrobase/src/server_code_settings.rs` |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `ferrobase_config::{EnvValues, EnvSource}` (moved; `ferrobase_auth::secrets` re-exports them) | Task 2 | 4, 5, 6, 9 |
| `Place::{Start, Deployment, Secret}`, `KeySpec { key, place, repeat }`, `Registry::new(impl IntoIterator<Item = KeySpec>) -> Result<Registry, ConfigError>`, `Registry::allow_env_family(prefix, suffix)`, `Registry::env_name(key) -> String`, `Registry::spec(key) -> Option<KeySpec>`, `Registry::secret_keys() -> impl Iterator<Item = &'static str>` | Task 2 | 4, 5, 6, 7, 9 |
| `ConfigError { message: String }` (`Display`, `std::error::Error`) | Task 2 | all |
| `ConfigFile::read(path: &Path) -> Result<ConfigFile, ConfigError>`, `ConfigFile::find(data: &Path, given: Option<&Path>) -> Result<Option<ConfigFile>, ConfigError>`, `ConfigFile::path()`, `ConfigFile::entries() -> &BTreeMap<String, FileValue>`, `FileValue::{Text(String), List(Vec<String>)}`, `MAX_CONFIG_BYTES = 1024 * 1024`, `CONFIG_FILE = "ferrobase.toml"` | Task 3 | 4, 6, 7 |
| `Layers { flags, env, file, package_json }`, `Layers::check(&Registry) -> Result<(), ConfigError>`, `Layers::raw(&self, key) -> Option<(Raw, Source)>`, `Raw::{Texts(Vec<String>), Json(Value)}`, `Source::{Flag(String), Env(String, EnvSource), File(PathBuf), Package, Default}` with `Source::describe(&self, key) -> String` | Task 4 | 5, 6, 7 |
| `AuthSettings::key_specs() -> impl Iterator<Item = KeySpec>`, `AuthSettings::load(&Layers) -> AuthResult<AuthSettings>` (replaces `load(&Sources)`; `Sources` is removed) | Task 5 | 6, 7 |
| `serve_settings::{ServeKeys, registry() -> Result<Registry, ConfigError>, layers(...)}`, `ServerCodeSettings::KEYS`, `ServerCodeFlags::fill_from(&mut self, &Layers) -> anyhow::Result<()>`, `ServeKeys::resolve(&Layers) -> anyhow::Result<ServeValues>` | Task 6 | 7, 11, 12 |
| `WrapLabel::ConfigSecret` (`ferrobase/1/wrap/config-secret`), the table `_secrets` | Task 8 | 9 |
| `config_secrets::{Secrets, SecretSource, SecretView, MAX_SECRET_BYTES}`, `Auth::secrets() -> &Secrets`, `AuthParts::secret_keys: Vec<&'static str>` | Task 9 | 10, 11 |
| ops `secret.set`, `secret.remove`, `secret.list`; `auth_command::send(data: &Path, op: &str, args: Value, direct: DirectInputs) -> Value` | Task 10 | 11 |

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

- [ ] **Step 1: Check the base.** Run `git -C /Users/nas/code/ferrobase-1e merge-base --is-ancestor eec1f3e7 HEAD && echo ok` — Expected: `ok`. Else STOP and report. Run `git -C /Users/nas/code/ferrobase-1e log --oneline -1 origin/main` and `git -C /Users/nas/code/ferrobase-1e branch -r --contains $(git -C /Users/nas/code/ferrobase-3b rev-parse HEAD)` and write the answer to fact B1.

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
# The test registry with the key `test.secret` (ruling 5 of the plan). The binary never turns it on.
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

- [ ] **Step 6: Answer B5, B6 and B7** in the facts file: B5 with `rg -n '#\[arg\(long' crates/ferrobase/src/server_code_settings.rs`; B6 with `rg -n 'FERROBASE_(SERVER_CODE|SYNC|RETENTION|STORAGE)_' crates`; B7 with `rg -n 'fn .*private' crates/ferrobase-auth/tests/guard.rs`.

- [ ] **Step 7: The last commands** (Global Constraints), with `cargo test -p ferrobase-config`. Commit:

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-config docs/plans/2026-12-12-services-1e-config-facts.md
git commit -m "config: the crate ferrobase-config, and the facts of part 1e-1"
```

### Task 2: The env values and the registry of keys

**Files:**
- Create: `crates/ferrobase-config/src/env.rs`, `crates/ferrobase-config/src/registry.rs`, `crates/ferrobase-config/tests/registry.rs`
- Modify: `crates/ferrobase-config/src/lib.rs`, `crates/ferrobase-auth/src/secrets.rs` (lines 324 to 372 leave; a re-export comes in), `crates/ferrobase-auth/Cargo.toml` (`ferrobase-config = { path = "../ferrobase-config" }`)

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
    pub fn keys(&self) -> impl Iterator<Item = KeySpec> + '_;
    pub fn secret_keys(&self) -> impl Iterator<Item = &'static str> + '_;
}
#[cfg(feature = "test-support")]
pub fn test_keys() -> Vec<KeySpec>;   // `test.number` (Start), `test.list` (Start, repeat), `test.host` (Deployment), `test.secret` (Secret)
```

**Rules:**
- `env_name` is the 1c rule (fact F5, `AuthSettings::env_name`; move its helper `words` here, and make `AuthSettings::env_name` call this one in Task 5).
- A key has at least two parts, each `[a-z][A-Za-z0-9]*`. A key given two times, or a key that is a prefix of another key (`a.b` and `a.b.c`), is a `ConfigError` that names both.
- The section of a key is its first part; its env prefix is `env_name(section)` and `_` (`serverCode` gives `FERROBASE_SERVER_CODE_`).
- A section whose env prefix is the start of another section's prefix (`foo` and `fooBar`) is refused (`FERROBASE_FOO_` and `FERROBASE_FOO_BAR_`).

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
    assert!(Registry::new([start("one")]).is_err(), "a key has two parts at least");
}

#[test]
fn r3_section_names_and_families() {
    let mut registry = Registry::new([start("serverCode.writeRuntimes"), start("auth.roles")]).unwrap();
    registry.allow_env_family("FERROBASE_AUTH_PROVIDER_", "_CLIENT_SECRET");
    assert!(registry.is_section_env_name("FERROBASE_SERVER_CODE_WRITE_RUNTIME"));
    assert!(!registry.is_section_env_name("FERROBASE_PUBLIC_X"));
    assert!(!registry.is_section_env_name("FERROBASE_SECRET_KEY"));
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
    assert_eq!(secrets, vec!["test.secret"]);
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
- Modify: `crates/ferrobase-config/Cargo.toml` (`[target.'cfg(unix)'.dependencies] nix = { version = "=0.30.1", default-features = false, features = ["fs", "user"] }`), `crates/ferrobase-config/src/lib.rs`

**Interfaces:**
- Consumes: `ConfigError` (Task 2); facts B2, B3; spec section 5.3.
- Produces:

```rust
pub const CONFIG_FILE: &str = "ferrobase.toml";
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileValue { Text(String), List(Vec<String>) }
#[derive(Debug, Clone)]
pub struct ConfigFile { /* path, entries */ }
impl ConfigFile {
    pub fn read(path: &Path) -> Result<ConfigFile, ConfigError>;
    pub fn read_as(path: &Path, euid: u32) -> Result<ConfigFile, ConfigError>;   // the checks for a given user (tests)
    pub fn find(data: &Path, given: Option<&Path>) -> Result<Option<ConfigFile>, ConfigError>;
    pub fn path(&self) -> &Path;
    pub fn entries(&self) -> &BTreeMap<String, FileValue>;   // the dotted key of each leaf
}
```

**Rules:**
- `find`: with `given`, read it (a missing file is an error that names the path); else read `<data>/ferrobase.toml` when `symlink_metadata` finds it, else `Ok(None)`.
- `read_as`: open the path (a link is followed one time: `std::fs::canonicalize`, then the checks are on the target and on the open file); refuse when the file is not a regular file, is owned by a user that is not `euid` and not 0, has the group-write or other-write bit, or is larger than `MAX_CONFIG_BYTES` (read at most `MAX_CONFIG_BYTES + 1` bytes and refuse at the extra byte, so a file that grows after the check is also refused). Each message names the path.
- Parse with `toml::from_str::<toml::Table>`. Walk the tables: the dotted key of a leaf is the path of table names and the key. A leaf is an integer (its text), a boolean (`true` or `false`), a string, or an array of strings; another type (float, date, array of another type, array of tables) is an error that names the key and the path. The file holds no other check: the registry checks the keys (Task 4).
- The text of the file never goes into a message; a TOML error message is given with its line and column only (`toml::de::Error::span`), not the source line.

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
    assert_eq!(entries.len(), 4);
    assert_eq!(entries["serverCode.writeRuntimes"], FileValue::Text("4".into()));
    assert_eq!(entries["http.sourceMaps"], FileValue::Text("true".into()));
    assert_eq!(entries["http.allowOrigin"], FileValue::List(vec!["https://b.example".into()]));
    assert_eq!(entries["http.auth.roles"], FileValue::List(vec!["owner".into()]));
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
    assert!(ConfigFile::read(&path).err().unwrap().message.contains("1 MiB"));
    write(&path, "a.b = \"hunter2-secret-text\nbroken", 0o600);
    let error = ConfigFile::read(&path).err().unwrap();
    assert!(!error.message.contains("hunter2"), "{}", error.message);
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
```

Add `nix` (`features = ["user"]`) to the dev-dependencies too.

- [ ] **Step 2: Add the names with wrong bodies** (`read` gives an empty file), run `cargo test -p ferrobase-config --test file` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** `file.rs` by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-config --test file` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (C3: group and other write; C4: owner and link target; C5: size bound and no file text in a message):

```bash
git add crates/ferrobase-config Cargo.lock
git commit -m "config: read the configuration file with its owner, mode and size checks"
```

### Task 4: The layers of sources **[Security]**

**Files:**
- Create: `crates/ferrobase-config/src/layers.rs`, `crates/ferrobase-config/tests/layers.rs`
- Modify: `crates/ferrobase-config/src/lib.rs`

**Interfaces:**
- Consumes: Tasks 2 and 3.
- Produces:

```rust
#[derive(Debug, Clone, PartialEq)]
pub enum Raw { Texts(Vec<String>), Json(serde_json::Value) }
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source { Flag(String), Env(String, EnvSource), File(PathBuf), Package, Default }
impl Source { pub fn describe(&self, key: &str) -> String; }
#[derive(Debug, Clone, Default)]
pub struct Layers {
    pub flags: Vec<(String, String)>,   // (key, value); a named flag gives the flag text in `Source::Flag`
    pub flag_names: BTreeMap<String, String>,   // key -> the named flag (`http.publicUrl` -> `--public-url`)
    pub env: EnvValues,
    pub file: Option<ConfigFile>,
    pub package_json: serde_json::Value,
}
impl Layers {
    pub fn check(&self, registry: &Registry) -> Result<(), ConfigError>;
    pub fn raw(&self, registry: &Registry, key: &str) -> Option<(Raw, Source)>;
}
```

**Rules:**
- `raw` reads the sources in the order of spec 5.2 (1 to 5); a `Place::Secret` key reads only the env and the `.env` file (the database comes from Task 9). A `Place::Deployment` key never reads `package.json`.
- `package.json` is read below `"ferrobase"`: the value at the path of the key's parts (`auth.urls.reset` is `ferrobase.auth.urls.reset`), as `Raw::Json`.
- `Source::describe` gives the texts of 1c (fact F5, `Source::describe`): `the flag --public-url`, `the flag --set <key>`, `<NAME> of the process environment`, `<NAME> of the .env file`, `<path> (the configuration file)`, `package.json ferrobase.<key>`, `the default`.
- `check` refuses, each with the key and its source and never the value: a flag of an unknown key; a flag given two times for a key with `repeat` false; a flag, a file entry or a `package.json` value of a `Place::Secret` key (the message names `Registry::env_name(key)` and `ferrobase config secret set <key>`); an env name with the prefix of a section that is not a key's env name and not in a family; a file entry of an unknown key; a `package.json` value of a `Place::Deployment` key. `package.json` keys of the sections that the registry does not know stay as 1c checks them (Task 5 keeps the 1c check of `PACKAGE_KEYS`).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-config/tests/layers.rs`:

```rust
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt as _};
use ferrobase_config::{ConfigFile, EnvValues, Layers, Raw, Registry, Source, test_keys};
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

#[test]
fn l1_sources_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::new(test_keys()).unwrap();
    let mut layers = Layers {
        flags: vec![("test.number".into(), "1".into())],
        env: env(&[("FERROBASE_TEST_NUMBER", "2")], &[("FERROBASE_TEST_NUMBER", "3")]),
        file: Some(file(dir.path(), "test.number = 4\n")),
        package_json: json!({"ferrobase": {"test": {"number": 5}}}),
        ..Layers::default()
    };
    layers.check(&registry).unwrap();
    assert_eq!(text(layers.raw(&registry, "test.number")).0, "1");
    layers.flags.clear();
    assert_eq!(text(layers.raw(&registry, "test.number")).0, "2");
    layers.env = env(&[], &[("FERROBASE_TEST_NUMBER", "3")]);
    assert_eq!(text(layers.raw(&registry, "test.number")).0, "3");
    layers.env = env(&[], &[]);
    let (value, source) = text(layers.raw(&registry, "test.number"));
    assert_eq!(value, "4");
    assert!(matches!(source, Source::File(_)));
    layers.file = None;
    assert_eq!(text(layers.raw(&registry, "test.number")), ("5".to_string(), Source::Package));
    layers.package_json = json!(null);
    assert!(layers.raw(&registry, "test.number").is_none());
}

#[test]
fn l2_a_deployment_key_never_reads_package_json() {
    let registry = Registry::new(test_keys()).unwrap();
    let layers = Layers { package_json: json!({"ferrobase": {"test": {"host": "a"}}}), ..Layers::default() };
    let error = layers.check(&registry).err().unwrap();
    assert!(error.message.contains("test.host"), "{}", error.message);
    assert!(layers.raw(&registry, "test.host").is_none());
}

#[test]
fn l3_a_secret_only_from_the_env() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::new(test_keys()).unwrap();
    let wrong = [
        Layers { flags: vec![("test.secret".into(), "s3cr3t-value".into())], ..Layers::default() },
        Layers { file: Some(file(dir.path(), "test.secret = \"s3cr3t-value\"\n")), ..Layers::default() },
        Layers { package_json: json!({"ferrobase": {"test": {"secret": "s3cr3t-value"}}}), ..Layers::default() },
    ];
    for layers in &wrong {
        let error = layers.check(&registry).err().unwrap();
        assert!(error.message.contains("test.secret") && error.message.contains("FERROBASE_TEST_SECRET"), "{}", error.message);
        assert!(error.message.contains("ferrobase config secret set"), "{}", error.message);
        assert!(!error.message.contains("s3cr3t-value"), "{}", error.message);
    }
    let right = Layers { env: env(&[], &[("FERROBASE_TEST_SECRET", "s3cr3t-value")]), ..Layers::default() };
    right.check(&registry).unwrap();
    assert_eq!(text(right.raw(&registry, "test.secret")).0, "s3cr3t-value");
}

#[test]
fn l4_repeat_and_unknown_flags() {
    let registry = Registry::new(test_keys()).unwrap();
    let twice = Layers { flags: vec![("test.number".into(), "1".into()), ("test.number".into(), "2".into())], ..Layers::default() };
    assert!(twice.check(&registry).err().unwrap().message.contains("more than one time"));
    let list = Layers { flags: vec![("test.list".into(), "a".into()), ("test.list".into(), "b".into())], ..Layers::default() };
    list.check(&registry).unwrap();
    assert_eq!(text(list.raw(&registry, "test.list")).0, "a,b");
    let unknown = Layers { flags: vec![("test.nothing".into(), "1".into())], ..Layers::default() };
    assert!(unknown.check(&registry).err().unwrap().message.contains("test.nothing"));
}

#[test]
fn l5_unknown_names_of_a_section_stop_and_others_pass() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::new(test_keys()).unwrap();
    let typo = Layers { env: env(&[("FERROBASE_TEST_NUMBR", "1")], &[]), ..Layers::default() };
    let error = typo.check(&registry).err().unwrap();
    assert!(error.message.contains("FERROBASE_TEST_NUMBR") && error.message.contains("process environment"), "{}", error.message);
    let other = Layers { env: env(&[("FERROBASE_PUBLIC_X", "1"), ("FERROBASE_SECRET_KEY", "k")], &[]), ..Layers::default() };
    other.check(&registry).unwrap();
    let in_file = Layers { file: Some(file(dir.path(), "test.numbr = 1\n")), ..Layers::default() };
    let error = in_file.check(&registry).err().unwrap();
    assert!(error.message.contains("test.numbr") && error.message.contains("ferrobase.toml"), "{}", error.message);
}
```

- [ ] **Step 2: Add the names with wrong bodies** (`check` gives `Ok`, `raw` gives `None`), run `cargo test -p ferrobase-config --test layers` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** `layers.rs` by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-config` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (L3: a secret only from the env; L5: a typo of a section's env name stops the start; L2: a deployment value never from `package.json`):

```bash
git add crates/ferrobase-config
git commit -m "config: the layers of sources, in the order of spec 5.2, with their checks"
```

## Stage B: the owners of settings read the layers

### Task 5: The settings of auth on the layers

**Files:**
- Modify: `crates/ferrobase-auth/src/settings.rs`, `crates/ferrobase-auth/tests/settings.rs`, and each caller of `AuthSettings::load` and `Sources` (`crates/ferrobase/src/lib.rs` `load_auth_settings_of`, `crates/ferrobase-auth/src/test_support.rs`; find them with `rg -n 'Sources \{|AuthSettings::load' crates`)

**Interfaces:**
- Consumes: Tasks 2 and 4; facts F5, F6, F7.
- Produces: `AuthSettings::key_specs() -> impl Iterator<Item = KeySpec>` (each key of `KEYS`; `from_package_json: false` is `Place::Deployment`, else `Place::Start`; `http.trustedProxy` has `repeat: true`); `AuthSettings::registry_part()` is not needed: the binary chains `key_specs()` into its registry (Task 6). `AuthSettings::load(layers: &Layers, registry: &Registry) -> AuthResult<AuthSettings>`. `Sources` and the private `collect`, `Source` and `Raw` of settings.rs are removed; the `parse` of each kind stays and reads `ferrobase_config::Raw`.

**Rules:**
- The provider secrets family (`FERROBASE_AUTH_PROVIDER_*_CLIENT_SECRET`) is registered with `allow_env_family` by the code that builds a registry (the binary; and `AuthSettings::test_registry()` with feature `test-support`, which is `Registry::new(key_specs())` plus the family).
- `SECRET_NAMES` stays: a key of `package.json`, a flag or a file entry whose last part is `secretKey` or `clientSecret` is refused with the 1c message (also below an unknown key), before the registry checks run.
- Each message of 1c keeps its text, with the new source `<path> (the configuration file)`.
- The 1c check of unknown `package.json` keys of `"ferrobase"` (`PACKAGE_KEYS`) stays in the auth crate.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Change the helper and write the failing tests.** In `crates/ferrobase-auth/tests/settings.rs`, the helper `sources(...)` (fact F7) becomes `layers(more_flags, process, file, package_json) -> Layers` and `load`/`refused` call `AuthSettings::load(&layers, &AuthSettings::test_registry())`. Add:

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
    std::fs::write(&path, "[auth.providers.google]\nclientSecret = \"x-secret\"\n").unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let mut layers = layers(&[], &[], &[], Value::Null);
    layers.file = Some(ferrobase_config::ConfigFile::read(&path).unwrap());
    let message = refused(&layers);
    assert!(message.contains("auth.providers.google.clientSecret") && !message.contains("x-secret"), "{message}");
}
```

The existing tests `settings_precedence`, `settings_env_names` (44 keys), `secrets_not_in_package_json`, `deployment_values_not_in_package_json` and `provider_secret_sources` keep their assertions with the new helper.

- [ ] **Step 2: Add `load(&Layers, &Registry)` as a wrapper that ignores the file** (it builds the old `Sources` from `flags`, `env`, `package_json`), run `cargo test -p ferrobase-auth --test settings` — Expected: FAIL in the two new tests (the file value is not read), each other test PASS.

- [ ] **Step 3: Implement**: `collect` goes; `load` calls `layers.check(registry)` (after the 1c `SECRET_NAMES` walk), then `layers.raw(registry, key)` for each key of `KEYS`; `AuthSettings::env_name` calls `Registry::env_name`. Change the callers (`lib.rs` `load_auth_settings_of` builds `Layers` with `file: None` in this task; Task 6 gives it the file).

- [ ] **Step 4: Run** `cargo test -p ferrobase-auth --test settings --test whole --test control` and `cargo test -p ferrobase --test auth_cli` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit:

```bash
git add crates/ferrobase-auth crates/ferrobase
git commit -m "auth: the start-time settings read the layers of ferrobase-config"
```

### Task 6: The keys of serve, and `--config`

**Files:**
- Create: `crates/ferrobase/src/serve_settings.rs`, `crates/ferrobase/tests/serve_settings.rs`
- Modify: `crates/ferrobase/src/server_code_settings.rs`, `crates/ferrobase/src/lib.rs` (`AuthStart` gets `config: Option<PathBuf>`; `load_auth_settings_of` builds the layers with `ConfigFile::find`), `crates/ferrobase/src/main.rs` (the `Serve` arm and its flags), `crates/ferrobase/src/auth_command.rs` (`Common` gets `--config`), `crates/ferrobase/Cargo.toml` (`ferrobase-config`)

**Interfaces:**
- Consumes: Tasks 2 to 5; facts F10, F11, F12, B5, B6.
- Produces:

```rust
// server_code_settings.rs
impl ServerCodeSettings { pub const KEYS: &'static [KeySpec]; }       // 25 keys `serverCode.<camelCase of the field>`, each Place::Deployment
impl ServerCodeFlags { pub fn fill_from(&mut self, layers: &Layers, registry: &Registry) -> anyhow::Result<()>; }
// serve_settings.rs
pub const SERVE_KEYS: &[KeySpec];   // http.port, http.sourceMaps, http.allowOrigin (repeat), sync.maxConnections,
                                    // sync.maxConnectionsPerUser, sync.maxClosingSockets, retention.tombstoneDays,
                                    // retention.writeKeyDays, storage.walCeilingMb — each Place::Deployment
pub fn registry() -> Result<Registry, ConfigError>;   // SERVE_KEYS + ServerCodeSettings::KEYS + AuthSettings::key_specs() + the provider family
pub struct ServeGiven { pub port: Option<u16>, pub source_maps: bool, pub allow_origin: Vec<String>, pub max_connections: Option<u32>,
    pub max_connections_per_user: Option<u32>, pub max_closing_sockets: Option<u32>, pub tombstone_retention_days: Option<u32>,
    pub write_key_retention_days: Option<u32>, pub wal_ceiling_mb: Option<u64> }
pub struct ServeValues { pub port: u16, pub source_maps: bool, pub allowed_origins: Vec<AllowedOrigin>, pub max_connections: usize,
    pub max_connections_per_user: usize, pub max_closing_sockets: usize, pub retention: Retention, pub storage: StorageSettings }
pub fn resolve(given: &ServeGiven, layers: &Layers, registry: &Registry) -> anyhow::Result<ServeValues>;
pub fn layers(data: &Path, app: Option<&Path>, prebuilt: Option<&Path>, start: &AuthStart) -> anyhow::Result<Layers>;
```

**Rules:**
- The keys of server code are `Place::Deployment` (they are limits of a machine; `package.json` must not set them). Their names: `serverCode.writeRuntimes`, `serverCode.sharedThreads`, … the camel-case of each field of fact B5 (`job_retry_base_ms` is `serverCode.jobRetryBaseMs`, `failed_job_retention_days` is `serverCode.failedJobRetentionDays`).
- The flags lose their `default_value_t` (fact F11) and become `Option`, except `--source-maps` (a bool: given means true; else the layers). A flag wins (spec 5.2, source 1): `fill_from` and `resolve` take a value from the layers only for a `None`. The defaults stay the values of today (8080, 7, 7, the sync limits of `ferrobase_sync::limits`, 256).
- A value from the layers is parsed with the parser of its flag (the same range: `--write-runtimes` takes 1 and more, `--job-attempts` 1 to `MAX_JOB_ATTEMPTS`), and a wrong one is an error that names the key and `Source::describe` (not the flag). A check of `ServerCodeFlags::settings()` that names a flag names the flag also when the value came from the file (the message stays one form; the source line is added: "(from <source>)").
- `--config <path>` is a flag of `serve` and of `Common` of `ferrobase auth` (and so of `ferrobase config`, Task 7). `AuthStart.config` carries it. The file is found with `ConfigFile::find(data, config)`.
- `serve` builds the layers one time, calls `layers.check(&registry)` once, and gives the same layers to auth, server code and `resolve`.
- `dev` does not change (spec ruling 12).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/serve_settings.rs` (a library test of `ferrobase::serve_settings`; no server):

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
    let start = config(dir.path(), "[http]\nport = 9001\n[serverCode]\nwriteRuntimes = 3\nsharedThreads = 1\n[retention]\ntombstoneDays = 30\n");
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let values = serve_settings::resolve(&ServeGiven::default(), &layers, &registry).unwrap();
    assert_eq!(values.port, 9001);
    assert_eq!(values.retention.tombstones, std::time::Duration::from_secs(30 * 24 * 3600));
    let mut flags = ferrobase::ServerCodeFlags::default();
    flags.fill_from(&layers, &registry).unwrap();
    let code = flags.settings().unwrap();
    assert_eq!((code.write_runtimes, code.shared_threads), (3, 1));
    let given = ServeGiven { port: Some(9100), ..ServeGiven::default() };
    assert_eq!(serve_settings::resolve(&given, &layers, &registry).unwrap().port, 9100);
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
}

#[test]
fn s3_the_registry_holds_each_flag_of_serve_once() {
    let registry = serve_settings::registry().unwrap();
    let keys: Vec<_> = registry.keys().map(|spec| spec.key).collect();
    assert_eq!(keys.iter().filter(|key| key.starts_with("serverCode.")).count(), 25);
    assert_eq!(keys.len(), 44 + 25 + 9);
    assert!(registry.spec("serverCode.jobRetryBaseMs").is_some());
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
    flags.fill_from(&layers, &registry).unwrap();
    assert_eq!(flags.settings().unwrap().hook_depth, 6);
    layers.env = ferrobase_config::EnvValues::new([("FERROBASE_SERVER_CODE_HOOK_DEPT".to_string(), "6".to_string())].into(), Default::default());
    assert!(layers.check(&registry).err().unwrap().message.contains("FERROBASE_SERVER_CODE_HOOK_DEPT"));
}
```

Add one test to `crates/ferrobase/tests/serve.rs` (a real start, which waits for the ready line as the file's other tests do): `s5_serve_reads_the_configuration_file`: write `<data>/ferrobase.toml` with `[http]\nport = <a free port>` and start `serve` with no `--port`; the ready line names that port.

- [ ] **Step 2: Add the names with wrong bodies** (`registry()` gives an empty registry; `resolve` gives the defaults; `fill_from` does nothing), run `cargo test -p ferrobase --test serve_settings` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement**, in this order: `ServerCodeSettings::KEYS` and `fill_from`; `serve_settings.rs`; the flags of `Serve` in `main.rs` become `Option` and the arm of fact F11 calls `layers`, `check`, `resolve`, `fill_from`; `AuthStart.config`; `Common.config` of `auth_command.rs` goes into `direct_settings`.

- [ ] **Step 4: Run** `cargo test -p ferrobase --test serve_settings --test serve --test auth_cli --test readme` — Expected: PASS. (`readme` checks that each flag of `serve` is in the README; the flags did not change names.)

- [ ] **Step 5: The last commands**, then commit:

```bash
git add crates/ferrobase Cargo.lock
git commit -m "ferrobase: each setting of serve is a key of the configuration file, and --config"
```

### Task 7: `ferrobase config show`

**Files:**
- Create: `crates/ferrobase/src/config_command.rs`, `crates/ferrobase/tests/config_cli.rs`
- Modify: `crates/ferrobase/src/main.rs` (the command `Config { command: ConfigCommand }`), `crates/ferrobase/src/lib.rs` (`pub mod config_command`)

**Interfaces:**
- Consumes: Task 6 (`serve_settings::{registry, layers, resolve}`, `ServerCodeFlags::fill_from`), `AuthSettings::load`.
- Produces: `pub enum ConfigCommand { Show { common: ConfigCommon }, Secret { command: SecretCommand } }` (the `Secret` arm comes in Task 10); `pub struct ConfigCommon { data, app: Option<PathBuf>, config: Option<PathBuf>, env_file: Option<PathBuf>, public_url: Option<String>, json: bool }`; `pub async fn run(command: ConfigCommand) -> anyhow::Result<Outcome>`.

**Rules:**
- `show` loads the layers as `serve` (Task 6) and checks them, loads `AuthSettings`, server code and the serve values. For each key of the registry in key order it prints `<key> = <value as TOML>  # <source>`; `--json` prints one object `{"keys": [{"key", "value", "source"}]}`. A secret key prints `<key>: secret  # <source or "not set">` and never a value (Task 11 adds the database source).
- A provider secret of the env is shown as `FERROBASE_AUTH_PROVIDER_<ID>_CLIENT_SECRET: secret  # <source>`.
- Any error of a load is exit code 1 with `error: <message>` on stderr (`--json`: `{"ok": false, "error": {"code": "invalid_config", "message"}}`).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/config_cli.rs` (they run the binary as `crates/ferrobase/tests/auth_cli.rs` does, with its helper `ferrobase()` of `tests/common`):

```rust
// X1: `config show --data <d> --public-url https://a.example` with <d>/ferrobase.toml holding `[serverCode]\nhookDepth = 4`
//     prints a line `serverCode.hookDepth = 4  # <d>/ferrobase.toml (the configuration file)`, a line
//     `http.publicUrl = "https://a.example"  # the flag --public-url`, and a line `http.port = 8080  # the default`;
//     the count of lines that are not secrets equals 78 (44 + 25 + 9).
// X2: with FERROBASE_SERVER_CODE_HOOK_DEPTH=5 in the process env, the line is `serverCode.hookDepth = 5  # FERROBASE_SERVER_CODE_HOOK_DEPTH of the process environment`.
// X3: a file with `serverCode.writeRuntimes = 0`: exit code 1, stderr names `serverCode.writeRuntimes` and the path.
// X4: with FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET=topsecret-1 set: stdout has the variable name and `secret`, and not `topsecret-1`.
```

Write each as a `#[test]` with the exact assertions above.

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
- Modify: `crates/ferrobase-auth/src/schema.rs` (`PRIVATE_TABLES`, `TABLES`), `crates/ferrobase-auth/src/secrets.rs` (`WrapLabel::ConfigSecret`, `WRAPPED`, `KEYED_TABLES`), `crates/ferrobase-auth/tests/schema.rs` (line 134: 18)

**Interfaces:**
- Consumes: facts F14, F15, F16, B7.
- Produces: the table text

```sql
CREATE TABLE IF NOT EXISTS "_secrets" (
    "key" TEXT PRIMARY KEY NOT NULL, "value" BLOB NOT NULL, "updated_at" INTEGER NOT NULL, "updated_by" TEXT NOT NULL
) STRICT;
```

`WrapLabel::ConfigSecret` with `text()` `"ferrobase/1/wrap/config-secret"` (index 5; `ALL` has 6); `Wrapped { table: "_secrets", key_column: "key", value_column: "value", label: WrapLabel::ConfigSecret, bound_columns: &[] }`; `KEYED_TABLES: [&str; 7]` with `"_secrets"`.

**Rules:**
- The associated data of a value is the table name and the key (the form of `WrapKey::seal(table, row, plain)`, fact F14).
- `reset_secrets` (fact F16) deletes `_secrets` with the other keyed tables, and its event detail gets `secretsDeleted: [<keys>]` (the keys are read before the delete in the same transaction). The CLI's text for `reset-secrets` names the deleted keys.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-auth/tests/config_secrets_table.rs`, with `TestAuth` and `StoppedAuth` of `ferrobase_auth::test_support` (the form of `crates/ferrobase-auth/tests/rotate_master.rs`):

```rust
// K1 the_table_is_private: `_secrets` is in PRIVATE_TABLES; a raw read `SELECT * FROM _secrets` through the reader
//    connection of server code is refused by the guard (add `_secrets` to the loop of the test named in fact B7, and
//    assert the loop's list is not empty); the twin: the same read inside `auth_read` works.
// K2 rotate_master_key_keeps_secrets: insert a row with the value sealed by
//    `auth.master().wrap_key(WrapLabel::ConfigSecret).seal("_secrets", b"test.secret", b"v1")` inside `system_write`;
//    run the op `key.rotate_master`; the row's bytes changed, and they open with the new key to `v1`; they do not open
//    with the old key.
// K3 reset_secrets_deletes_secrets: stop with a row in `_secrets`, give a new key file (as the reset tests of
//    rotate_master.rs do), run `ops::reset_secrets`; `_secrets` is empty and the event `secrets.reset` has
//    `secretsDeleted: ["test.secret"]`.
// K4 a_database_with_only_secrets_keeps_its_key: a database with one `_secrets` row and no other keyed row; remove
//    `secret.key`; `MasterKey::load` refuses to make a new key (the message of 1c for a lost key); the twin: with no
//    `_secrets` row it makes one.
// K5 a_value_cannot_move: a value sealed for key `a.b` copied to the row of key `c.d` does not open.
```

Write each with exact assertions.

- [ ] **Step 2: Add `WrapLabel::ConfigSecret` and the table, but not the entries of `WRAPPED` and `KEYED_TABLES`**, run `cargo test -p ferrobase-auth --test config_secrets_table` — Expected: K2, K3 and K4 FAIL on their assertions (K1 fails until `PRIVATE_TABLES` has the name).

- [ ] **Step 3: Implement** the entries, the reset detail, and the count of `tests/schema.rs`.

- [ ] **Step 4: Run** `cargo test -p ferrobase-auth --test config_secrets_table --test schema --test rotate_master --test guard` — Expected: PASS (`rotate_master.rs` line 567 also sees `_secrets` as private).

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (K1 guard; K2 rotation; K3 reset; K4 no new key over sealed rows; K5 the associated data):

```bash
git add crates/ferrobase-auth
git commit -m "auth: the private table _secrets, sealed with its own label, in the rotation, the reset and the guard"
```

### Task 9: The `Secrets` service **[Security]**

**Files:**
- Create: `crates/ferrobase-auth/src/config_secrets.rs`, `crates/ferrobase-auth/tests/config_secrets.rs`
- Modify: `crates/ferrobase-auth/src/service.rs` (`AuthParts::secret_keys`, `Auth::secrets()`), `crates/ferrobase-auth/src/lib.rs`, `crates/ferrobase-auth/src/test_support.rs` (the test registry's secret keys go into `AuthParts`), each `AuthParts { … }` literal (`rg -n 'AuthParts \{' crates`)

**Interfaces:**
- Consumes: Task 8; fact F16 (`note`), F18.
- Produces:

```rust
pub const MAX_SECRET_BYTES: usize = 65_536;
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SecretSource { Env, EnvFile, Database }
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretView { pub key: String, pub source: Option<SecretSource>, pub updated_at: Option<i64>, pub updated_by: Option<String>, pub hidden_by: Option<SecretSource> }
pub struct Secrets { /* db, env: EnvValues, keys: BTreeSet<&'static str>, generation: watch::Sender<u64> */ }
impl Secrets {
    pub fn get(&self, auth: &Auth, key: &str) -> AuthResult<Option<(Zeroizing<String>, SecretSource)>>;
    pub fn set(&self, auth: &Auth, actor: &Actor, key: &str, value: Zeroizing<String>) -> AuthResult<SecretView>;
    pub fn remove(&self, auth: &Auth, actor: &Actor, key: &str) -> AuthResult<bool>;
    pub fn list(&self, auth: &Auth) -> AuthResult<Vec<SecretView>>;
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64>;
}
// service.rs
pub struct AuthParts { /* … */ pub secret_keys: Vec<&'static str>, pub env: EnvValues }
impl Auth { pub fn secrets(&self) -> &Secrets; }
```

**Rules:**
- A key not in `secret_keys` is `invalid_request` ("<key> is not a secret key of this server; the secret keys are: …").
- A value: 1 to `MAX_SECRET_BYTES` bytes, no NUL; else `invalid_request` with no value in the message.
- `set` seals on the writer with the key that it reads there (fact F18), writes `KeyBinding` (fact F14) and the row (`INSERT … ON CONFLICT (key) DO UPDATE`), and the event `secret.set` with `{key}`, in one `system_write`; after the commit it raises the generation. `remove` deletes the row, writes `secret.removed`, raises the generation only when a row went.
- `get`: the env value, then the `.env` value (by `Registry::env_name(key)`, held in `env`), then the row opened with `ConfigSecret`; a row that does not open is `storage` ("the secret <key> does not open with the master key").
- Each type that holds a value is `Zeroizing`; `Debug` of `Secrets` prints the keys only.
- No `tracing` event holds a value; each event names the key.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-auth/tests/config_secrets.rs` with `TestAuth::start(SettingsPatch::default())` (its registry is the test registry with `test.secret`; `SettingsPatch::env` sets an env value):

```rust
// S1 set_then_get: set("test.secret", "v1") as `Actor::Cli`; get gives ("v1", Database); the event `secret.set` has
//    detail {"key": "test.secret"} and no "v1" anywhere in the row.
// S2 the_env_wins: with FERROBASE_TEST_SECRET=env-v in the env, get gives ("env-v", Env); list gives
//    source Env, hiddenBy None for the env and the stored row shows hiddenBy Env after a set.
// S3 the_row_is_sealed: after set, the raw bytes of `_secrets.value` (read in `auth_read`) do not contain "v1".
// S4 an_unknown_key_is_refused: set("test.secrte", …) is `invalid_request`, and `_secrets` has no row (count 0);
//    the twin: set("test.secret", …) makes 1 row.
// S5 value_limits: an empty value, a value of MAX_SECRET_BYTES + 1, and a value with a NUL are `invalid_request`;
//    a value of MAX_SECRET_BYTES is stored.
// S6 secret_values_never_logged: collect the log lines (the helper of `crates/ferrobase-auth/tests/rotate_master.rs`,
//    `log_lines`) around a set, a get, a refused set and a remove of the value "hunter2-zz"; no line contains it;
//    the twin: a line contains "test.secret".
// S7 a_change_is_seen: let mut changes = auth.auth().secrets().changes(); set; `changes.changed().await` (under
//    HANG_GUARD) and the value is 1 more; a remove of a key with no row does not change it (assert with
//    `changes.has_changed()` false).
// S8 remove: remove gives true then false; get gives None; the event `secret.removed`.
```

Write each with exact assertions.

- [ ] **Step 2: Add the names with wrong bodies** (`get` gives `None`, `set` gives `Ok` and writes nothing), run `cargo test -p ferrobase-auth --test config_secrets` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** `config_secrets.rs` and the fields of `AuthParts`.

- [ ] **Step 4: Run** `cargo test -p ferrobase-auth --test config_secrets --test config_secrets_table --test whole` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (S3 sealed; S4 no row for an unknown key; S5 limits; S6 no value in a log):

```bash
git add crates/ferrobase-auth crates/ferrobase
git commit -m "auth: the secrets service: get, set, remove, list, and a watch of changes"
```

### Task 10: The ops and `ferrobase config secret` **[Security]**

**Files:**
- Create: `crates/ferrobase/tests/config_secret_cli.rs`
- Modify: `crates/ferrobase-auth/src/control.rs` (three arms), `crates/ferrobase/src/auth_command.rs` (extract `send`; `scrub_secrets` gets `value`), `crates/ferrobase/src/config_command.rs` (`SecretCommand`), `crates/ferrobase/src/main.rs`, `crates/ferrobase/src/lib.rs` (`serve` gives `AuthParts::secret_keys` from its registry and `env`)

**Interfaces:**
- Consumes: Task 9; facts F13, F17.
- Produces: the ops of spec 5.5 (`secret.set {key, value}` → `SecretView`; `secret.remove {key}` → `{removed}`; `secret.list` → `{secrets}`); `pub(crate) async fn send(common: &Common, op: &str, args: Value) -> Value` in `auth_command.rs` (the lines 530 to 550 of fact F13, moved, with the same behaviour; `run` calls it); `pub enum SecretCommand { Set { common, key, value_stdin: bool, value_file: Option<PathBuf> }, Remove { common, key }, List { common } }`.

**Rules:**
- `Set` needs exactly one of `--value-stdin` and `--value-file` (a clap `ArgGroup`, required). The value is read into `Zeroizing<String>`; one trailing line feed of stdin is removed. `--value-file` reads the file with the checks of `read_secret_file` (fact F13, line 379).
- `scrub_secrets` removes `value` too, so the kept request line holds no value.
- The ops' args structs are `deny_unknown_fields`; the value of `secret.set` goes into `Zeroizing` at once.
- The direct path builds `AuthParts::secret_keys` from `serve_settings::registry()` (the same list as `serve`).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/config_secret_cli.rs` (binary tests, as `auth_cli.rs`). The binary has no real secret key before 1e-3 (ruling 5), so these tests use the binary `ferrobase-test` of 1c (feature `test-support`), whose registry adds `test_keys()`; read `crates/ferrobase/src/test_main.rs` first and give it the test keys:

```rust
// X1 cli_secret_without_server: `config secret set test.secret --value-stdin` with stdin "abc\n" on a stopped data
//    directory: exit 0; `config secret list --json` gives one entry {key: "test.secret", source: "database"}; the
//    database file's bytes do not contain "abc".
// X2 cli_secret_beside_server: with a server running (the helper `start_app` of tests/common), set through the socket;
//    then `remove`: {"removed": true}; a second remove: {"removed": false}.
// X3 the_value_is_never_an_argument_or_in_output: `config secret set test.secret abc` (a value as an argument) is a
//    usage error (exit 2); after a set with --value-file, neither stdout nor stderr of set and list holds the value.
// X4 an_unknown_key: `config secret set nope.key --value-stdin` exits 1 with `invalid_request` and the list of keys.
```

Write each with exact assertions.

- [ ] **Step 2: Add the arms with a body that answers `unknown_op`**, run `cargo test -p ferrobase --features test-support --test config_secret_cli` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** the ops, `send`, `SecretCommand`, and the parts of `serve`.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test config_secret_cli --test auth_cli` and `cargo test -p ferrobase-auth --test control` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (X3: no value as an argument, none in output; the scrubbed request line; `deny_unknown_fields`):

```bash
git add crates/ferrobase crates/ferrobase-auth
git commit -m "ferrobase: config secret set, list and remove, through the control socket or directly"
```

### Task 11: `config show` with the stored secrets

**Files:**
- Modify: `crates/ferrobase/src/config_command.rs`, `crates/ferrobase/tests/config_cli.rs`

**Interfaces:**
- Consumes: Tasks 7 and 10 (`send` with `secret.list`).
- Produces: no new name.

**Rules:**
- For the secret keys, `show` sends `secret.list` (socket or directly) and prints `<key>: secret  # <source>` with the source `the database (set <time> by <actor>)`, `<NAME> of the process environment`, `<NAME> of the .env file`, or `not set`. A stored value that the env hides gets `(the stored value is hidden)`.
- When the list cannot be read (`server_unreachable`, a key that does not fit), `show` still prints the other keys and ends with exit 1 and the error.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing test** in `config_cli.rs`, with the `ferrobase-test` binary of Task 10: `x5_show_names_the_source_of_each_secret`: after `config secret set test.secret` (stdin `v`), `config show` prints a line that starts with `test.secret: secret  # the database`; with `FERROBASE_TEST_SECRET=w` it prints `FERROBASE_TEST_SECRET of the process environment` and `(the stored value is hidden)`; neither output holds `v` or `w` as a value (assert that no line ends with `= "v"` or `= "w"`, and that the text `w\n` is not in stdout).

- [ ] **Step 2: Run it** — Expected: FAIL on the assertion (Task 7 prints `not set`).

- [ ] **Step 3: Implement.**

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test config_cli` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit:

```bash
git add crates/ferrobase
git commit -m "ferrobase: config show names the source of each secret"
```

## Stage D: the end

### Task 12: The documents, the 3b flags, and the full suites

**Files:**
- Modify: `README.md` (a section "Configuration": the file, the order of sources, the env names, `config show`, `config secret`), `crates/ferrobase/tests/readme.rs` (the section exists and names `ferrobase.toml`, `--config` and `config secret set`), `docs/specs/2026-12-12-services-1e-design.md` (status: 1e-1 built; a section "Changes made during the build" with each ruling of a review that changed the text), `docs/specs/2026-11-30-ferrobase-design.md` (the "Configuration" and "Secrets" lines of section 4 point to spec section 5; the 1e row of section 12 says "1e-1 built"), `docs/specs/2026-12-06-js-runtime-3-design.md` section 13 (one line: each flag is also the key `serverCode.<name>`); with 3b merged: `crates/ferrobase/src/server_code_settings.rs` and `crates/ferrobase/tests/serve_settings.rs`

**Interfaces:**
- Consumes: each task; fact B1 (is 3b merged?).
- Produces: no new name.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: The 3b flags (spec ruling 14).** Run `git -C /Users/nas/code/ferrobase-1e fetch origin && git -C /Users/nas/code/ferrobase-1e merge-base --is-ancestor origin/js-runtime-3b origin/main && echo merged`. When `merged`: merge `origin/main` into `services-1e`, solve the conflicts of `server_code_settings.rs` and `main.rs` by the rules of Task 6, and add the keys `routes.calls`, `routes.waitMs`, `routes.bodyLimitMb`, `routes.streamLimitMb`, `routes.streamLimitMs`, `fetch.allowCidr` (repeat), `fetch.calls`, `fetch.connections`, and `serverCode.migrationStepLimitMs`, each `Place::Deployment`, with a failing test first in `serve_settings.rs` (`s6_the_route_and_fetch_keys`: a file with `[routes]\ncalls = 4` and `fetch.allowCidr = ["10.0.0.0/8"]` gives those values; the count of S3 grows by 9). When not merged: write in the spec's section "Changes made during the build" that the keys of 3b are added at the merge of 3b, by the branch that merges second, and do nothing else here.

- [ ] **Step 2: Write the failing README test** in `readme.rs`, run `cargo test -p ferrobase --test readme` — Expected: FAIL on the assertion. Write the README section and the spec changes. Run again — Expected: PASS.

- [ ] **Step 3: The full suites, one time.** `cargo test --workspace` and `cargo test --workspace --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support`, then the three clippy commands and `cargo fmt --all --check` of the Global Constraints. Each must pass. A failure is fixed at its root cause (Global Constraints).

- [ ] **Step 4: Commit:**

```bash
git add README.md crates docs
git commit -m "docs: the configuration file and the secrets of part 1e-1"
```

## After the last task

Report to the owner: what is proved (the tests of each task), and what is not: a real secret key of a service (the first comes with 1e-3), the watch of a service that makes its client again (1e-3 and later), and the keys of 3b when 3b was not merged at Task 12.

## Self-review record

- Spec coverage: section 5.1 (Tasks 1 to 7, 10), 5.2 (Task 4, 6), 5.3 (Task 3), 5.4 (Tasks 2, 4, 5), 5.5 table (Task 8), service (Task 9), ops and CLI (Task 10, 11), 5.6 (Tasks 3, 9, 10), 5.7 (each row: `sources_in_order` L1; `secret_in_wrong_source` L3; `config_file_rules` C2 to C5; `unknown_env_name` L5 and S4 of Task 6; `secret_is_sealed` S3 and K5; `raw_sql_cannot_read_secrets` K1; `rotate_master_key_keeps_secrets` K2; `reset_secrets_deletes_secrets` K3 and K4; `secret_change_is_seen` S7; `secret_values_never_logged` S6). Spec ruling 14: Task 12, step 1.
- Names: `Layers::raw(&self, registry, key)` takes the registry in each task and in spec 5.4. `AuthSettings::load(&Layers, &Registry)` in Tasks 5 to 7.
- The Review Focus lines each have a test: C3/C4, L3/L5, S4, K2/K3/K4, S6/X3.
