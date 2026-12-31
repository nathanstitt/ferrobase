# Lane git: package install from git sources — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development (the execution method is fixed). Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Install, upgrade and downgrade Ferrobase packages, and the npm dependencies of packages, from git sources (`github:`, `gitlab:`, `bitbucket:`, `git+https://`, and `owner/repo` in dependencies), with the protections of the npm path.

**Architecture:** A new module `crates/ferrobase-packages/src/npm/git/` reads the ref advertisement (`info/refs`, pkt-line) and one archive by commit SHA from the forge's archive endpoint, through the same reqwest + TLS + `EgressGuard` stack as `registry.rs`. The archive goes through the existing unpack (`tarball.rs`) with new git rules, gets a tree hash (`ftree-sha512-`), and lands in a new store namespace. `_package_lock` gets a `git` column (PK `(name, version, git)`); every lock map of the resolver, the module tree and the trim keys by `RowKey`. The binary (`crates/ferrobase`) adds the top-level spec, the forge in `NpmSource`, the settings keys, the start fill, upgrades and the README.

**Tech Stack:** Rust; reqwest 0.13.5, url, tar 0.4.46 (`Entry::pax_extensions` for the `g` header), flate2, sha2, data-encoding, subtle, ipnet, zeroize, axum (fake forge). No new crate. No vendored-crate change.

## Spec

`/Users/nas/code/ferrobase-lane-git/.superpowers/lane-git/spec.md` (full text in the appendix of this file). Section 13 overrides section 12; section 12 overrides sections 1-11. Security checklist: `/Users/nas/code/ferrobase-lane-git/.superpowers/lane-git/security-checklist.md` (items C1-C10 below are its items 1-10). Project rules: `/Users/nas/code/ferrobase-control/lane-brief.md`.

## Build environment (every cargo command)

```
CARGO_ENV="CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-lane-git/target FERROBASE_HERMESC=/Volumes/builds/cargo/hermesc/hermesc FERROBASE_REQUIRE_HERMESC=1"
```

Each command below is written `env $CARGO_ENV cargo …`. Run it in the foreground from `/Users/nas/code/ferrobase-lane-git`. Test targets: `ferrobase-packages` and `ferrobase-data` have one test binary `integration` (`tests/main.rs`; add each new test file as a `mod` line there). The `ferrobase` integration tests run with `cargo nextest run -p ferrobase --test integration -E 'test(/^<module>::/)'`. Per task, run only the task's own tests, `cargo fmt --all --check`, and `cargo clippy -p <changed crates> --all-targets -- -D warnings`. Task 1 and every task that changes a shared type run `cargo clippy --workspace --all-targets -- -D warnings` before its commit.

## Global Constraints

- TDD: each test is red on an assertion first, then green. No sleep and no time bound in a test except `HANG_GUARD`. No fixed port (fakes bind `127.0.0.1:0`). No real network. Temp dirs 0700 (`ferrobase_testlog::private_tempdir`). Tests that list keys, files or codes compare sets.
- No `unwrap`/`expect`/`unreachable` on a production path. Never build SQL text from a variable. No new process-wide state (permits, budgets and caches are fields of a value). Every task starts with `ferrobase_spawn::spawn` / `ferrobase_log::spawn_blocking`.
- Implementers edit with Edit/Write only. Stage named paths only. Each commit compiles. No `git stash`. No mention of AI in commits.
- `unsafe` forbidden. No new crate. No change to a vendored crate.
- Codes (exact): `git_spec`, `git_spec_unsupported`, `git_url_credentials`, `git_host_unknown`, `git_not_tls`, `git_refs`, `git_ref_not_found`, `git_ref_ambiguous`, `git_no_version`, `git_auth`, `git_not_found`, `git_fetch_failed`, `git_too_large`, `git_too_many`, `git_archive_mismatch`, `git_integrity_mismatch`, `git_package_json`, `git_name_mismatch`, `git_path`, `git_build_needed`. Warnings: `git_prepare_skipped`, `git_submodules_skipped`, `git_lfs_pointer`, `git_sha_unadvertised`, `git_tag_moved`. `upgrades.auto` left-out reason `git_moving_ref`. Reused: `tarball_entry`, `tarball_too_large`, `tarball_format`, `not_an_upgrade`, `npm_peer_conflict`, `npm_dependency_is_package`, `package_store_missing`, `operations_need_serve`.
- Limits (exact): refs body 16 MiB (16 777 216 bytes), 200 000 refs, ref name 1..=255 bytes; owner/repo/group part 1..=100 bytes `[A-Za-z0-9._-]`, not `.`/`..`, at most 20 group parts (gitlab: 2..=21 parts in all); subdir ≤ 1024 bytes, ≤ 64 parts; archive ≤ `packages.maxUnpackedMb` compressed and unpacked; 100 000 entries over the whole archive; 4 refs permits per forge client; archives share the 2 tarball permits of `HttpRegistry`; 30 s connect, 300 s request; ≤ 5 redirects; 64 repos per resolve (`git_too_many`); 600 s wall budget of git work per resolve (`git_too_large`, text "the git fetches took longer than 600 s").
- Integrity value: `ftree-sha512-<standard base64 of 64 bytes>`, exactly one value. Hash input: `"ferrobase-tree-v1\n"`, then for each item sorted by path bytes: file `f\0<path>\0<len decimal ASCII>\0<128 lower-case hex sha512 of content>`, link `l\0<path>\0<target>\0`. Paths relative to the `path:` dir, UTF-8. Directories and modes are not in it.
- Store namespace: `<data>/packages/store/ftree-sha512/<aa>/<bb>/<hex>/`.
- Lock identity text (`git` column): `<host>[:<port>]/<owner>/<repo>#<sha40>[::path:<p>]`; owner/repo lower case for kinds `github` and `bitbucket`; `''` for a registry row. `resolved` of a git row: `git+https://<identity>`. Module dir of a git row: `modules/<dir>@<version>-git-<first 16 hex of sha512(identity text)>/`.
- Edge JSON of a git edge: `{"range":"<spec text>","to":"<version>","git":"<identity>"}`; a registry edge has no `git` field.
- `_packages.source` of an operator git package: `{"git":"<spec with no committish>","ref":<committish text or null>,"path":<subdir or null>,"sha":"<40 hex>","integrity":"ftree-sha512-..."}`. Plan JSON: each `npm.packages` entry gets `git: {spec, sha} | null`; no plan and no `GET packages` answer holds a token or a `resolved` text.

## Rulings of this plan (reversible; recorded for the ledger)

- RL1 `RowKey::Registry` holds the version **text** (the PK text, as `Key = (String, String)` does today in `deps.rs:135`), not `NpmVersion` (whose `Eq` ignores build metadata). This is stricter than section 13 and keeps the registry behaviour of today byte for byte.
- RL2 `GitIdentity` lives in `ferrobase-data` (`package_lock.rs`), because `LockRow` is there and `ferrobase-data` does not depend on `ferrobase-packages`. It checks the text form only; `ferrobase-packages` builds it from parts that the spec grammar validated.
- RL3 The common-first-part check (R10) applies to git archives only; npm tarballs keep today's rules.
- RL4 `packages.gitHosts` is a `Place::Deployment` repeat key (it holds no secret, as `packages.npmScopes`); `packages.gitTokens` is a `Place::Secret` repeat key. Both are repeat keys, so `stored_settings::allow_entry` (line 117) refuses them on the settings route.
- RL5 A subdir part is `[A-Za-z0-9._@+-]`, stricter than the unpack part rules (fail closed; the identity text stays unambiguous).
- RL6 The npm name of an installed git operator package comes from the lock root row (`package = <name>`) or from `package.json` of its `sources/` link; the source JSON keeps the spec shape (no `npm` key).
- RL7 A loopback host of `packages.gitHosts` is fetched with `http`; every other host with `https`. `git+http://` is accepted only for such a host (R4).
- RL8 A git-form peer spec (`peerDependencies`) is refused `git_spec_unsupported` (R3 overrides P4's peer sentence). A pin never answers a git edge.
- RL9 Plan JSON additions: `npm.gitFetches: [{name, repo, sha, token}]` (R6 "token: true|false"), `fromSha` in the `git` object of an upgrade/downgrade entry, `sameVersion: true` on an equal-version git move.
- RL10 `peerSources` takes the top-level git forms only (a prefix is required, as S2).
- RL11 The trust of a git row (`token` and private origins, R6) is a pure function of the lock graph: `git_trust(rows)`; the resolver, the apply fetch and the start fill all use it.

## Forge rows of spec section 1 (checked from knowledge; no network)

Each row is what the code builds and what the fake forge serves, exactly. "Confirm" = record in the ledger and confirm against the forge docs before merge; the code does not change if confirmed.

| Kind | Refs URL | Archive URL | Refs auth | Archive auth | pax `comment` required | Status |
|---|---|---|---|---|---|---|
| `github` (github.com) | `https://github.com/<o>/<r>.git/info/refs?service=git-upload-pack` | no token: `https://codeload.github.com/<o>/<r>/tar.gz/<sha>`; token: `https://api.github.com/repos/<o>/<r>/tarball/<sha>` (302 to codeload with a signed `?token=`) | Basic `x-access-token:<t>` | `Authorization: Bearer <t>` | yes | URLs known good. Confirm: `x-access-token` user for a classic PAT (any user name is expected to work). Note: the top dir is `<r>-<sha>` (codeload) or `<o>-<r>-<sha7>` (API), not always `<o>-<r>-<sha>`; the code checks only that one common first part exists. |
| `github-enterprise` | `<base>/<o>/<r>.git/info/refs?service=git-upload-pack` | `<base>/api/v3/repos/<o>/<r>/tarball/<sha>` (redirect to `codeload.<host>` or `<host>/_codeload`) | as github | as github | yes | Confirm redirect target form per GHES version. |
| `gitlab` | `<base>/<g>/…/<r>.git/info/refs?service=git-upload-pack` | `<base>/api/v4/projects/<parts joined by %2F>/repository/archive.tar.gz?sha=<sha>` | Basic `oauth2:<t>` | `PRIVATE-TOKEN: <t>` | yes | Confirm `oauth2` user for a PAT (docs: any user for a PAT). Confirm the archive keeps the pax header (Gitaly runs `git archive`). |
| `bitbucket` (bitbucket.org) | `https://bitbucket.org/<o>/<r>.git/info/refs?service=git-upload-pack` | `https://bitbucket.org/<o>/<r>/get/<sha>.tar.gz` | Basic `x-token-auth:<t>` | Basic `x-token-auth:<t>` | **no** (checked when present) | Confirm: the `/get/` endpoint may want `Authorization: Bearer <t>` for an access token; confirm the pax header. |
| `gitea` (Gitea/Forgejo) | `<base>/<o>/<r>.git/info/refs?service=git-upload-pack` | `<base>/api/v1/repos/<o>/<r>/archive/<sha>.tar.gz` | `Authorization: token <t>` | `Authorization: token <t>` | yes | Confirm the git HTTP route takes `Authorization: token` (Basic `<t>:x-oauth-basic` is the fallback that Gitea's basic auth reads). |

`<base>` = `https://<host>[:<port>]` (RL7: `http` for a loopback `gitHosts` host). Built-in hosts (`github.com`, `gitlab.com`, `bitbucket.org`) have no explicit port; any other port is `git_host_unknown` (R4). Built-in forges need TLS, so the network tests use the configured kinds (`github-enterprise`, `gitlab`, `gitea`) on the loopback fake; the built-in URL rows and the github.com → api.github.com token pair are pinned by pure tests (Task 3).

## Review Focus

1. A branch that moves between the plan and a later refetch: the start fill and `package fetch` fetch the locked SHA, never the branch head (Task 13 test `the_refill_fetches_the_locked_sha_after_the_branch_moved`).
2. One repo in two cases or with and without `.git` (`github:Acme/CRM`, `git+https://github.com/acme/crm.git`): one identity, one row, reuse (Task 3 `one_repo_has_one_identity`, Task 7 `case_variants_reuse_one_row`).
3. An upgrade whose new commit has another `package.json` name: refused `git_name_mismatch`, nothing changes (Task 11 `an_upgrade_to_another_name_is_refused`).
4. An empty repo (advertisement with only `capabilities^{}`), and a default branch that the symref names but no ref lists: `git_ref_not_found` / `git_refs`, never a panic (Task 2 `an_empty_repo_has_no_default_branch`).
5. An install of a git package that is installed already (same npm name, by git or by npm): `package_installed`, naming the way to change it (Task 10 `a_second_install_of_one_package_is_refused`).

---

## File structure

Create (all in `crates/ferrobase-packages/src/npm/git/` unless named):
- `mod.rs` — re-exports; module doc.
- `spec.rs` — `GitSpec`, `Committish`, `Selector`, `Sha40`, `SubPath`, `ForgeForm`.
- `pktline.rs` — `Advertisement`, `parse_advertisement`.
- `pick.rs` — `Picked`, `PickedKind`, `pick`.
- `forge.rs` — `ForgeKind`, `GitSettings`, `GitRepo`, `Trust`, `GitRequest`, URL building, token scope, auth headers.
- `fetch.rs` — trait `Forge`, `HttpForge`.
- `tree.rs` — `TreeIntegrity`, `TreeDigest`, the canonical hash.
- `load.rs` — `GitWork`, `GitTree`, `check_build`, `git_trust`.
- `fake.rs` — `FakeForge` (feature `test-support`).
- Tests: `crates/ferrobase-packages/tests/npm_git_spec.rs`, `npm_git_refs.rs`, `npm_git_forge.rs`, `npm_git_fetch.rs`, `npm_git_tree.rs`, `npm_git_deps.rs`; `crates/ferrobase/tests/git_ops.rs`, `git_live.rs`.

Modify: `crates/ferrobase-data/src/package_lock.rs`; `crates/ferrobase-packages/src/npm/{mod.rs, edge.rs, deps.rs, modules.rs, store.rs, tarball.rs, rawtar.rs, integrity.rs, packument.rs, spec.rs, registry.rs}`; `crates/ferrobase-packages/src/{solve.rs, manifest.rs, plan.rs}`; `crates/ferrobase/src/{npm_settings.rs, npm_source.rs, app.rs, config_command.rs, prebuilt_inputs.rs}`; `crates/ferrobase/src/operation/{request.rs, npm.rs, steps.rs, base_set.rs}`; `crates/ferrobase/src/upgrades/{attempt.rs, ops.rs}`; `README.md`.

---

### Task 1: Lock schema, `GitIdentity` and the `RowKey` refactor

Checklist: C6 (durable identity), C10 (every map keys by `RowKey`), C8 (unparsable identity refuses).

**Files:**
- Modify: `crates/ferrobase-data/src/package_lock.rs` (DDL line 11-14, `LockRow` line 30, `row_of`, `lock_rows_on` line 102, `replace_lock_on` line 119, `LockChange`)
- Modify: `crates/ferrobase-packages/src/npm/edge.rs` (`Edge`, `edges_json`, `parse_edges`)
- Create: `crates/ferrobase-packages/src/npm/row_key.rs`; export from `npm/mod.rs`
- Modify: `crates/ferrobase-packages/src/npm/deps.rs` (`type Key` line 135, `sound_lock`, `lock_versions`, `chosen`, `insert_sorted`, `add_locked`, `lock_closure`, `out_edges`, `finish`, `add_kept`, `add_roots`, `version_for`)
- Modify: `crates/ferrobase-packages/src/npm/modules.rs` (`case_conflicts` line 124, `package_dir` line 308, `has_files_of` line 318 (its entry dir by `entry_dir_name`), `materialize` line 355, `plan` line 382, `trim` line 616)
- Modify: `crates/ferrobase/src/operation/npm.rs` `key_of` line 170 / `keys_json` (the `added`/`removed` keys of the plan JSON are `(name, version, git text)`; `keys_json` writes `[name, version]` for a registry row, as today, and `[name, version, "<identity>"]` for a git row) and `root_rows` line 345 (the root row of a chosen is the row with `package == Some(<package>)`, not the first row of its name and version)
- Modify every `LockRow { … }` constructor: `ferrobase-data/tests/package_lock.rs` (also its `pair` helper and the `LockChange` asserts: triples), `ferrobase-packages/tests/{npm_deps.rs, npm_modules.rs}`, `ferrobase/src/operation/npm.rs` (test `row`), `ferrobase/src/prebuilt_inputs.rs` (test `row`), `ferrobase/tests/npm_build.rs`; every `package_dir(` caller: `ferrobase/src/operation/npm.rs` (`link_roots` line 386, test line 558), `ferrobase/src/npm_source.rs` (`make_tree` line 439), `ferrobase-packages/tests/npm_modules.rs` (helper line 77), `ferrobase-packages/tests/npm_real.rs` (line 264), `ferrobase/tests/npm_build.rs` (helper line 97).
- Test: `crates/ferrobase-data/tests/package_lock.rs`, `crates/ferrobase-packages/tests/npm_deps.rs`, `crates/ferrobase-packages/tests/npm_modules.rs`

**Interfaces:**
- Produces (ferrobase-data, `package_lock.rs`):
  - `pub struct GitIdentity { host: String, repo: String, path: Option<String>, sha: String }` — derive `Clone, PartialEq, Eq, PartialOrd, Ord, Hash`; `Debug` prints the text.
  - `pub fn is_repo_part(part: &str) -> bool` (`[A-Za-z0-9._-]{1,100}`, not `.`/`..`) and `pub fn is_subdir_part(part: &str) -> bool` (`[A-Za-z0-9._@+-]`, not empty, not `.`/`..`): the one copy of the part rules; Task 2's `spec.rs` calls them (no second copy of the grammar).
  - `GitIdentity::new(host: &str, repo: &str, path: Option<&str>, sha: &str) -> Result<GitIdentity, String>`; `GitIdentity::parse(text: &str) -> Result<GitIdentity, String>`; `fn text(&self) -> String`; accessors `host() -> &str`, `repo() -> &str`, `path() -> Option<&str>`, `sha() -> &str`. Grammar of the text: section "Global Constraints" (host `[a-z0-9.-]+` or `[<ipv6>]`, optional `:<port 1-65535>`; repo 2..=21 parts of `[A-Za-z0-9._-]{1,100}` not `.`/`..`; `#` + 40 lower hex; optional `::path:` + 1..=64 parts of `[A-Za-z0-9._@+-]`, ≤ 1024 bytes, no `.`/`..`).
  - `LockRow` gains `pub git: Option<GitIdentity>` (column `''` ↔ `None`; a column text that does not parse is `FromSqlConversionFailure`).
  - DDL: `… libc TEXT NOT NULL, git TEXT NOT NULL DEFAULT '', PRIMARY KEY (name, version, git)) STRICT` (edited in place; no upgrade path, no backfill).
  - `LockChange { added: Vec<(String, String, String)>, removed: Vec<(String, String, String)> }` (name, version, git text), key order.
  - `lock_rows_on` orders `BY name, version, git`; `replace_lock_on` keys by the triple; DELETE/UPDATE bind `?1 ?2 ?3` for the triple (static SQL text).
- Produces (ferrobase-packages):
  - `Edge` gains `pub git: Option<GitIdentity>`; `edges_json` writes `,"git":"<text>"` after `to`; `parse_edges` accepts the field `git` (text that `GitIdentity::parse` takes, else `npm_metadata`), refuses `git` together with `name`.
  - `npm::row_key`: `pub enum RowKey { Registry(String), Git(GitIdentity) }` (derive `Clone, PartialEq, Eq, PartialOrd, Ord, Debug`); `pub type RowId = (String, RowKey);` `pub fn row_id(row: &LockRow) -> RowId`; `pub fn edge_id(key: &str, edge: &Edge) -> Option<RowId>` (`None` for `EdgeTarget::App`; `Git` when `edge.git` is set, else `Registry(to)`); `pub fn entry_dir_name(name: &NpmName, version: &str, git: Option<&GitIdentity>) -> String` (`<dir_part>@<version>` or `<dir_part>@<version>-git-<16 hex>`).
  - `Modules::package_dir(&self, name: &NpmName, version: &NpmVersion, git: Option<&GitIdentity>) -> PathBuf`.
  - In `deps.rs`: `type Key = RowId`. `lock_versions` and `chosen` hold registry rows only (a git row never enters them: R3/P4). `add_roots` keys a root `Registry(version)` (git roots: Task 7).

- [ ] **Step 1: Write the failing tests**

`ferrobase-data/tests/package_lock.rs`:
```rust
#[test]
fn a_git_row_and_a_registry_row_of_one_version_are_two_rows() {
    // rows ("lib","1.0.0",None) and ("lib","1.0.0",Some(identity "github.com/acme/lib#<40 a>")) both write and read back;
    // the set of (name, version, git text) read == the set written.
}
#[test]
fn two_rows_with_one_name_version_and_git_are_refused() {
    // replace_lock_on with two rows of one triple -> SQLITE_CONSTRAINT_PRIMARYKEY before any write.
}
#[test]
fn a_bad_git_text_does_not_read() {
    // a raw INSERT with git = 'not an identity' (bound value) -> lock_rows_on is Err(FromSqlConversionFailure).
}
#[test]
fn identity_text_round_trips_and_refuses_bad_forms() {
    // parse(text).text() == text for "github.com/acme/lib#<sha>", "git.example:8443/g/s/r#<sha>::path:packages/a";
    // refused: upper-case sha, 39 hex, no '#', "::path:../x", a part "..", 22 repo parts, host with '/'.
}
```
`ferrobase-packages/tests/npm_deps.rs`:
```rust
#[test]
fn a_range_edge_never_takes_a_locked_git_row() {
    // lock: root crm -> {"lib":{"range":"github:acme/lib","to":"1.0.0","git":"github.com/acme/lib#<sha>"}}, git row lib 1.0.0;
    // a new root that asks lib@^1 resolves lib 1.0.0 from the packument: the result has two lib rows,
    // set of (name, version, git.is_some()) == {(lib,1.0.0,false),(lib,1.0.0,true), ...}.
}
#[test]
fn a_kept_package_keeps_its_git_row() {
    // kept root with a git edge: the result holds the locked git row unchanged (git identity equal).
}
```
`ferrobase-packages/tests/npm_modules.rs`:
```rust
#[test]
fn a_git_row_has_its_own_entry_directory() {
    // entry_dir_name(lib,"1.0.0",None) != entry_dir_name(lib,"1.0.0",Some(a)) != entry_dir_name(lib,"1.0.0",Some(b));
    // the git form ends with "-git-" + 16 lower hex; Modules::trim keeps the dirs of a set of rows that holds all three.
}
#[test]
fn an_edge_json_with_git_round_trips() {
    // edges_json -> parse_edges keeps git; {"range":..,"name":..,"git":..} is npm_metadata.
}
```

- [ ] **Step 2: Run the tests to see them fail**

Run: `env $CARGO_ENV cargo test -p ferrobase-data --test integration package_lock::` and `env $CARGO_ENV cargo test -p ferrobase-packages --test integration -- npm_deps:: npm_modules::` (cargo takes one filter before `--`; more go after it)
Expected: FAIL to compile on `git` / `GitIdentity`, then (after stubs) FAIL on the asserts.

- [ ] **Step 3: Implement** the interfaces above. `materialize` keys its set and its `Duplicate` check by `row_id`; `plan` checks `EdgeMissing` by `edge_id` against the set; the link target dir uses `entry_dir_name` of the target; `case_conflicts` folds `entry_dir_name`; `trim` keeps `entry_dir_name` of each row. `package_dir` callers pass the row's `git` (`link_roots`: the root row of each chosen; `make_tree`: `None` until Task 9). `prebuilt_inputs.rs` inputs JSON stays as is (the integrity names a git tree).

- [ ] **Step 4: Run the tests to see them pass**; then `env $CARGO_ENV cargo clippy --workspace --all-targets -- -D warnings`.

- [ ] **Step 5: Commit**
```bash
git add crates/ferrobase-data/src/package_lock.rs crates/ferrobase-data/tests/package_lock.rs crates/ferrobase-packages/src/npm/row_key.rs crates/ferrobase-packages/src/npm/mod.rs crates/ferrobase-packages/src/npm/edge.rs crates/ferrobase-packages/src/npm/deps.rs crates/ferrobase-packages/src/npm/modules.rs crates/ferrobase-packages/tests/npm_deps.rs crates/ferrobase-packages/tests/npm_modules.rs crates/ferrobase-packages/tests/npm_real.rs crates/ferrobase/src/operation/npm.rs crates/ferrobase/src/prebuilt_inputs.rs crates/ferrobase/src/npm_source.rs crates/ferrobase/tests/npm_build.rs
git commit -m "packages: a git column in the lock and RowKey identity"
```

---

### Task 2: Git grammar — specs, the pkt-line advertisement and the ref pick

Checklist: C3 (refs limits), C4 (R9 refusals, S1/R7/R8 grammar, sha40 only, no ref in a URL), C8 (unknown `::` attribute, ambiguous ref).

**Files:**
- Create: `npm/git/mod.rs`, `npm/git/spec.rs`, `npm/git/pktline.rs`, `npm/git/pick.rs`; `pub mod git;` in `npm/mod.rs`
- Test: `crates/ferrobase-packages/tests/npm_git_spec.rs`, `npm_git_refs.rs` (+ `mod` lines in `tests/main.rs`)

**Interfaces (produces):**
- `pub struct Sha40(String)`: `Sha40::parse(text) -> Result<Sha40, NpmError>` (40 lower hex, else `git_spec`); `as_str()`.
- `pub enum Selector { Default, Ref(String), Sha(Sha40), Semver(NpmRange) }`; `pub struct SubPath(Vec<String>)` (`parse`, `as_text() -> String`, `parts()`).
- `pub struct Committish { pub selector: Selector, pub path: Option<SubPath> }`; `Committish::parse(text: &str) -> Result<Committish, NpmError>` (`<attr>("::"<attr>)*`; at most one of ref/sha/semver; an attr of 7 to 39 lower-case hex digits is a short SHA → `git_spec` (S1; so a branch or tag of that form cannot be named); owner, repo and subdir parts use `ferrobase_data::package_lock::{is_repo_part, is_subdir_part}` (Task 1); an attr other than `semver:`/`path:` with `:` → `git_spec_unsupported`; `refs/pull/`, `refs/merge-requests/`, `refs/remotes/` → `git_spec_unsupported`); `fn text(&self) -> Option<String>` (the committish as stored in `ref`, `None` for the default branch with no path).
- `pub enum ForgeForm { Github, Gitlab, Bitbucket, Url { http: bool, host: String, port: Option<u16>, parts: Vec<String> } }`.
- `pub struct GitSpec { pub form: ForgeForm, pub parts: Vec<String>, pub committish: Committish, text: String }`:
  - `GitSpec::parse_top(text) -> Result<Option<GitSpec>, NpmError>`: `None` with no git prefix; prefixes in any case: `github:`, `gitlab:`, `bitbucket:`, `git+https://`, `git+http://`; refused `git_spec_unsupported`: `git+ssh://`, `ssh://`, `git@`, `git://`, `git+file:`, `gist:`, `git:` (the message names the form).
  - `GitSpec::parse_dep(text) -> Result<Option<GitSpec>, NpmError>`: `parse_top`, plus `<owner>/<repo>[#…]` = `github:` (a text with one `/`, no `@` first, no `:` before the `/`).
  - URL form: no user/password (`git_url_credentials`), no query (`git_spec`), a `%` anywhere (`git_spec`), `git+http://` to a non-loopback host (`git_spec_unsupported`); `.git` stripped from the last part; parts by the S1 rules (owner/repo 2 parts; the kind decides gitlab's group parts in Task 3, so `parts` keeps 2..=21).
  - `fn text(&self) -> &str`; `fn without_committish(&self) -> String` (the `git` field of the source JSON).
- `pktline.rs`: `pub const MAX_REFS_BYTES: u64 = 16 * 1024 * 1024; pub const MAX_REFS: usize = 200_000;` `pub struct Advertisement { pub head: Option<String>, pub refs: BTreeMap<String, Sha40>, pub peeled: BTreeMap<String, Sha40> }`; `pub fn parse_advertisement(body: &[u8], content_type: Option<&str>) -> Result<Advertisement, NpmError>` (`git_refs` for every refusal of R9: length `0001`-`0003`, non-hex length, a length past the body, non-hex or upper-case SHA, a ref twice, a peeled line with no tag line before it, two `symref=HEAD:`, a symref to a ref not listed, a first line other than `# service=git-upload-pack`, a media type other than `application/x-git-upload-pack-advertisement`, a ref name of 0 or > 255 bytes, > 200 000 refs; the message never holds an advertised ref name). A zero SHA with `capabilities^{}` is an empty repo.
- `pick.rs`: `pub enum PickedKind { Default(String), Branch(String), Tag(String), Sha, Semver { tag: String, version: NpmVersion } }`; `pub struct Picked { pub sha: Sha40, pub kind: PickedKind, pub warnings: Vec<String> }`; `pub fn pick(adv: &Advertisement, committish: &Committish) -> Result<Picked, NpmError>`: `Default` → the symref target (else `HEAD`) or `git_ref_not_found`; `Ref(r)` → `refs/heads/<r>` / `refs/tags/<r>` / full `refs/…`; both a branch and a tag → `git_ref_ambiguous`; none → `git_ref_not_found`; a tag takes its peeled SHA; `Sha` not the tip (or peeled tip) of any ref → warning `git_sha_unadvertised: …`; `Semver(range)` → tags `v<semver>` and `<semver>` that `NpmVersion::parse` reads, highest that `range.satisfies`, two tags of one version with two SHAs → `git_ref_ambiguous`, none → `git_no_version`.

- [ ] **Step 1: Write the failing tests** — `npm_git_spec.rs`: `every_accepted_form_parses` (table: each S1 form, case-insensitive prefix, `#main`, `#<sha40>`, `#semver:^1.2`, `#v1::path:packages/a`, `#path:a` alone, gitlab 3-part path, `.git` stripped; assert form, parts, selector, path), `every_refused_form_has_its_code` (table of text → code: `git+ssh://h/r`→`git_spec_unsupported`, `git@h:r`, `git://h/r`, `gist:x`, `git+file:/x`, `git+http://example.com/a/b`, `git+https://u:p@h/a/b`→`git_url_credentials`, `git+https://h/a/b?x=1`→`git_spec`, `git+https://h/a%2Fb/c`→`git_spec`, `github:a/b#abc1234`→`git_spec`, `github:a/b#main::semver:^1`→`git_spec`, `github:a/b#refs/pull/1/head`→`git_spec_unsupported`, `github:a/b#x::depth:1`→`git_spec_unsupported`, `github:a/b#path:../x`→`git_spec`, ref with `..`/`//`/leading `-`/`.lock` end/256 bytes → `git_spec`, part `..` → `git_spec`, 101-byte part → `git_spec`), `owner_repo_is_github_in_a_dependency_only` (`parse_dep("a/b")` is `Github`; `parse_top("a/b")` is `None`). `npm_git_refs.rs`: `a_github_advertisement_reads` (fixture bytes with `symref=HEAD:refs/heads/main`, a peeled annotated tag), `each_r9_refusal_is_git_refs` (table of mutated bodies → `git_refs`, and the message holds no ref text: assert `!message.contains("refs/heads/secret-name")`), `an_empty_repo_has_no_default_branch` (`capabilities^{}` only → `pick(Default)` is `git_ref_not_found`), `a_symref_to_a_missing_ref_is_git_refs`, `the_pick_rules` (branch, tag peeled, ambiguous, not found, unadvertised SHA warning, semver highest in range, pre-release only when the range names it, `v1.0.0` and `1.0.0` on two SHAs → ambiguous), `the_limits` (200 001 refs → `git_refs`; a 256-byte ref name → `git_refs`).

- [ ] **Step 2: Run them to see them fail**: `env $CARGO_ENV cargo test -p ferrobase-packages --test integration -- npm_git_spec:: npm_git_refs::` — FAIL.
- [ ] **Step 3: Implement** the interfaces. The parser reads lengths as 4 ASCII hex digits; `0000` is a flush.
- [ ] **Step 4: Run them to see them pass**; clippy on `ferrobase-packages`.
- [ ] **Step 5: Commit** `git add crates/ferrobase-packages/src/npm/mod.rs crates/ferrobase-packages/src/npm/git/ crates/ferrobase-packages/tests/main.rs crates/ferrobase-packages/tests/npm_git_spec.rs crates/ferrobase-packages/tests/npm_git_refs.rs` — `packages: the git spec grammar, the ref advertisement and the ref pick`

---

### Task 3: Forge kinds, URLs, token scope and `GitSettings`

Checklist: C2 (token scope, R5, host check before any request), C4 (URLs only from validated parts; a ref never in a URL), C8 (unknown host/kind), C9 (no token in `Debug`).

**Files:**
- Create: `npm/git/forge.rs`
- Modify: `npm/registry.rs` — make `is_loopback` (line 209), `host_item` (220), `host_key` (234), `same_origin` (254) `pub(crate)`; no other change.
- Test: `crates/ferrobase-packages/tests/npm_git_forge.rs`

**Interfaces (produces):**
- `pub enum ForgeKind { Github, GithubEnterprise, Gitlab, Bitbucket, Gitea }`; `ForgeKind::parse_configured(text) -> Option<ForgeKind>` (only `github-enterprise`, `gitlab`, `gitea`); `fn requires_pax_comment(self) -> bool` (false for `Bitbucket` only); `fn folds_case(self) -> bool` (`Github`, `Bitbucket`).
- `pub enum Trust { Trusted, Untrusted }`; `pub enum GitRequest { Refs, Archive }`.
- `pub struct GitSettings` (fields private: `hosts: BTreeMap<String, ForgeKind>` by `host_key`, `tokens: BTreeMap<String, Zeroizing<String>>`, `allow: Vec<IpNet>`, `max_archive_bytes: u64`, test hosts under `test-support`). `Debug` lists hosts, kinds and token host keys only. `GitSettings::new(max_archive_bytes: u64) -> GitSettings`; `with_host(self, item: &str, kind: &str) -> Result<GitSettings, NpmError>` (`invalid_config`: not a host, a host twice, a built-in host, an unknown kind); `with_token(self, host: &str, token: Zeroizing<String>) -> Result<GitSettings, NpmError>` (`invalid_config` twice / not a host); `with_allow(self, Vec<IpNet>)`; `with_test_hosts` (feature).
- `pub struct GitRepo { kind, scheme_http: bool, host: String, port: Option<u16>, parts: Vec<String> }`:
  - `GitRepo::of_spec(spec: &GitSpec, settings: &GitSettings) -> Result<GitRepo, NpmError>` and `GitRepo::of_identity(identity: &GitIdentity, settings: &GitSettings) -> Result<GitRepo, NpmError>` (R1: the fetch is rebuilt from the parts with the settings in force). R4 order: a built-in host with any explicit port → `git_host_unknown`; a host neither built-in nor in `gitHosts` → `git_host_unknown` (a `git+http` spec reaches here only with a loopback host, as `parse_top` refuses any other with `git_spec_unsupported`; so RL7 needs no rule of its own here, and `git_not_tls` is a hop refusal of Task 4 only); part counts by kind (2 for all but gitlab; gitlab 2..=21) → `git_spec`. Lower-cases parts for `folds_case` kinds.
  - `fn identity(&self, sha: &Sha40, path: Option<&SubPath>) -> GitIdentity`; `fn label(&self) -> String` (`<host>/<repo>`, the only text of the repo in an error).
  - `fn refs_url(&self) -> Url`; `fn archive_url(&self, sha: &Sha40, with_token: bool) -> Url` (table "Forge rows"); `fn origins(&self) -> Vec<(scheme, host, port)>` (the repo origin; for `Github` also `https api.github.com 443`).
  - `fn token_for_hop(&self, settings: &GitSettings, hop: &Url, trust: Trust) -> Option<&Zeroizing<String>>`: `Trusted` and the hop origin ∈ `origins()` → the token of the repo's own host key; else `None`.
  - `pub(crate) fn auth_header(kind: ForgeKind, request: GitRequest, token: &str) -> Result<(HeaderName, HeaderValue), NpmError>` (value built in a `Zeroizing<String>`, `set_sensitive(true)`; table "Forge rows").
  - `fn is_open_origin(&self, settings: &GitSettings, url: &Url) -> bool` (exact scheme+host+port of a `gitHosts` host).

- [ ] **Step 1: Write the failing tests** (`npm_git_forge.rs`): `the_urls_of_each_kind` (exact URL text per row of the table for one spec each, incl. gitlab `a%2Fb%2Fc`, codeload vs api for github with/without token), `one_repo_has_one_identity` (`github:Acme/CRM`, `git+https://github.com/acme/crm.git`, `acme/crm` → one identity text; gitlab keeps case), `the_host_check_runs_first` (`git+https://github.com:8443/a/b`, `git+https://unknown.example/a/b`, `git+http://127.0.0.1:9/a/b` not in gitHosts → `git_host_unknown`; `git+http://git.example/a/b` with `git.example=gitea` configured → `git_spec_unsupported` from the parse, before any host check), `the_token_goes_only_to_its_forge` (a `Github` repo: hop `https://api.github.com/...` → token; `https://codeload.github.com/...` → none; `http://github.com/...` → none; an `Untrusted` fetch → none; a GHE repo hop to `https://github.com/...` → none; the token of host A never on host B), `the_headers_of_each_kind` (name and value form per kind and request; `is_sensitive()`), `settings_refuse_bad_items` (twice, built-in `github.com=gitea`, kind `github`, bad host; the message holds no token text), `debug_shows_no_token` (`format!("{settings:?}")` holds the host and not the token).
- [ ] **Step 2: Run to fail**: `env $CARGO_ENV cargo test -p ferrobase-packages --test integration npm_git_forge::`.
- [ ] **Step 3: Implement.** Build every URL with `format!` from validated parts and `Url::parse`; a SHA passes `Sha40` first (R8).
- [ ] **Step 4: Run to pass**; clippy.
- [ ] **Step 5: Commit** `git add crates/ferrobase-packages/src/npm/git/forge.rs crates/ferrobase-packages/src/npm/git/mod.rs crates/ferrobase-packages/src/npm/registry.rs crates/ferrobase-packages/tests/main.rs crates/ferrobase-packages/tests/npm_git_forge.rs` — `packages: forge kinds, archive URLs and the token scope of git`

---

### Task 4: The HTTP fetcher of git and the fake forge

Checklist: C1 (permits: 4 refs, archives share the 2 tarball permits; tasks via `ferrobase_spawn`), C2 (per-hop token, R6 no private origin for `Untrusted`), C3 (16 MiB, archive cap, ≤ 5 redirects), C7 (no fd past a fetch), C9 (no token, no signed URL in errors/logs).

**Files:**
- Create: `npm/git/fetch.rs`, `npm/git/fake.rs` (`#[cfg(feature = "test-support")]`)
- Modify: `npm/registry.rs` — `tarball_permits: Arc<Semaphore>` (line 313/342) and `pub fn tarball_permits(&self) -> Arc<Semaphore>`; make `http_client` (463), `transport` (480), `read_body` (499) `pub(crate)` with the code of each error a parameter (`npm_*` callers keep their codes); `npm/rawtar.rs` — `RawEntry::PaxGlobal(Vec<(String, Vec<u8>)>)` (type `g`, records `"<len> <key>=<value>\n"`) and `pub fn git_archive_tgz(top: &str, files: &[(String, Vec<u8>)], comment: Option<&str>) -> Vec<u8>`.
- Test: `crates/ferrobase-packages/tests/npm_git_fetch.rs`

**Interfaces:**
- Consumes: Task 2 `Advertisement`, `parse_advertisement`, `Sha40`; Task 3 `GitRepo`, `GitSettings`, `Trust`, `GitRequest`, `auth_header`, `token_for_hop`, `is_open_origin`.
- Produces:
  - `pub trait Forge: Send + Sync { fn refs<'a>(&'a self, repo: &'a GitRepo, trust: Trust) -> BoxFuture<'a, Result<Advertisement, FetchError>>; fn archive<'a>(&'a self, repo: &'a GitRepo, sha: &'a Sha40, trust: Trust) -> BoxFuture<'a, Result<Vec<u8>, FetchError>>; }`
  - `pub struct HttpForge`; `HttpForge::new(settings: GitSettings, archive_permits: Arc<Semaphore>) -> Result<HttpForge, NpmError>` (two clients as `HttpRegistry::new`: the open client's guard opens the `gitHosts` hosts; the open client is used only for `Trusted` and `is_open_origin`); `pub fn settings(&self) -> &GitSettings`.
  - Hop rule per hop: `https`, or `http` only for an open loopback origin (else `git_not_tls`); no user/password; guard as `HttpRegistry::check_hop`; an `Untrusted` hop to an address that is not public → `git_host_unknown` ("a git dependency of a registry package may not reach a private host").
  - Status: 2xx read (refs cap `MAX_REFS_BYTES`, archive cap `max_archive_bytes`, over → `git_too_large`); 401/403 → `git_auth`; 404 → `git_not_found` (text: "… no such repo or commit, or it is private: set packages.gitTokens"); 301/302/303/307/308 → next hop (≤ 5, else `git_fetch_failed`); else `git_fetch_failed`. Refs requests send no `Git-Protocol` header and read the body as a stream.
  - Every message: `the refs of <label>` / `the archive of <label>` + reason; never a hop URL, a query or a header value. Log line `tracing::debug!(repo = label, kind, bytes, "git_fetch")`.
  - `FakeForge` (feature `test-support`): `pub struct FakeRepo { pub parts: Vec<String>, pub refs: Vec<(String, String)>, pub peeled: Vec<(String, String)>, pub head: Option<String>, pub commits: Vec<FakeCommit> }`, `pub struct FakeCommit { pub sha: String, pub files: Vec<(String, Vec<u8>)>, pub comment: FakeComment }`, `pub enum FakeComment { Sha, Missing, Other(String) }`, `pub enum FakeKind { GithubEnterprise, Gitlab, Gitea }`. `FakeForge::start(kind, repos) -> FakeForge`; `start_private(kind, repos, token: &str)` (401 with no or a wrong token, auth checked by the exact header form of the table); `host_item() -> String` (`127.0.0.1:<port>`); `requests() -> Vec<FakeGitRequest { path: String, authorized: bool, any_authorization: bool }>`; `answer(path, status)`; `set_ref(name, sha)`; `replace_archive(sha, bytes)`; `refs_body(bytes, content_type)`; `redirect_archives(to: &str, signed_query: &str)` (302 to `<to>/codeload/<path>?<signed_query>`); `serve_codeload()` (answers any `/codeload/…` path with the archive of the SHA in it); `hold(path) -> HoldGate` (reuse `npm::fake::HoldGate`). Server via `ferrobase_spawn::spawn`; stops on drop; never logs a header value.

- [ ] **Step 1: Write the failing tests** (`npm_git_fetch.rs`, each on fakes bound to port 0): `refs_and_an_archive_of_each_kind` (GHE, gitlab, gitea: bytes equal the fake's), `a_private_repo_gets_its_token_on_its_own_origin_only` (start_private; requests to the forge `authorized`; a redirect to a second configured fake (another forge) has `!any_authorization`), `an_untrusted_fetch_sends_no_token_and_reaches_no_private_origin` (`Trusted` ok; `Untrusted` → `git_host_unknown`; the fake recorded no request with `any_authorization`), `a_redirect_to_http_or_a_private_address_is_refused` (to an unconfigured loopback port → `git_fetch_failed` not public; to `http://example.test` mapped by test hosts → `git_not_tls`), `six_redirects_are_too_many`, `the_status_codes` (401 → `git_auth`, 404 → `git_not_found`, 500 → `git_fetch_failed`), `the_caps` (a refs body of 16 MiB + 1 → `git_too_large`; an archive of `max_archive_bytes + 1` → `git_too_large`; a bad content type → `git_refs`), `an_error_never_holds_the_signed_query` (redirect with `?token=signed-secret-x` to a 500: the message holds neither `signed-secret-x` nor `codeload`), `the_permits` (4 refs held by `hold`: a fifth waits — the 5th `reached()` does not fire until one release; archives and `HttpRegistry` tarballs share 2 permits).
- [ ] **Step 2: Run to fail**: `env $CARGO_ENV cargo test -p ferrobase-packages --test integration npm_git_fetch::`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run to pass**; also `npm_registry::` (the shared helpers); clippy.
- [ ] **Step 5: Commit** `git add crates/ferrobase-packages/src/npm/git/fetch.rs crates/ferrobase-packages/src/npm/git/fake.rs crates/ferrobase-packages/src/npm/git/mod.rs crates/ferrobase-packages/src/npm/registry.rs crates/ferrobase-packages/src/npm/rawtar.rs crates/ferrobase-packages/tests/main.rs crates/ferrobase-packages/tests/npm_git_fetch.rs` — `packages: the git fetcher and a fake forge`

---

### Task 5: The archive unpack, the tree hash and the git store namespace

Checklist: C4 (one common first part, `g` header, `comment=<sha>`, links stay in `path:`), C5 (one `ftree-sha512-` value; hash of the bytes written to `tmp/`; constant-time compare; then rename), C7 (0444/0555, tmp 0700), C8 (missing pax comment, unparsable integrity).

**Files:**
- Create: `npm/git/tree.rs`
- Modify: `npm/tarball.rs` (`read_plan` 202, `check_plan` 280, `write_plan` 352, `write_file` 398; new `pub(crate) fn unpack_git`), `npm/store.rs` (`open` 65, new `put_tree`, `tree_entry_dir`, `contains_tree`, `trim` 150), `npm/integrity.rs` (new `RowIntegrity`), `npm/modules.rs` (`has_files_of` 318, `plan` 382 use `RowIntegrity`), `ferrobase/src/operation/npm.rs` (`trim_npm` keep sets), `ferrobase/src/npm_source.rs` (the `missing` filter line 320 uses `RowIntegrity`)
- Test: `crates/ferrobase-packages/tests/npm_git_tree.rs`, `npm_store.rs`

**Interfaces (produces):**
- `pub struct TreeIntegrity([u8; 64])`: `parse(text) -> Result<TreeIntegrity, NpmError>` (exactly `ftree-sha512-<base64>`, one value, no space, 64 bytes, else `npm_metadata`); `to_text()`; `hex()`; `matches(&self, other: &TreeIntegrity) -> bool` (`subtle::ConstantTimeEq`); `Debug` short.
- `pub struct TreeDigest` (sorted items) and `fn integrity(&self) -> TreeIntegrity` with the canonical input of "Global Constraints".
- `pub enum RowIntegrity { Tarball(Integrity), Tree(TreeIntegrity) }`; `RowIntegrity::parse(text)` (prefix `ftree-sha512-` → `Tree`, else `Integrity::parse` unchanged — so an old binary refuses a tree value with `npm_integrity_missing`, R1); `RowIntegrity::of_row(row: &LockRow) -> Result<RowIntegrity, NpmError>` (a `git` row must hold a `Tree` value and a registry row a `Tarball` value, else `npm_metadata`).
- `tarball.rs`: `pub struct GitUnpack<'a> { pub subdir: Option<&'a SubPath>, pub sha: &'a Sha40, pub comment_required: bool }`, exported from `npm` (it is a parameter of the public `Store::put_tree`, and the integration tests of `npm_git_tree.rs` reach `unpack_git` only through `put_tree`); `pub(crate) fn unpack_git(tgz: &[u8], into: &Path, limits: &UnpackLimits, git: &GitUnpack<'_>) -> Result<(UnpackReport, TreeDigest), TarballError>`: all of today's rules; plus every written entry has one common first part (`tarball_entry`); the `g` entry's `comment` via `Entry::pax_extensions()`: missing (when required) or not equal to `sha` → code `git_archive_mismatch`; entries outside `subdir` are path-checked and counted but not written or hashed; a link that leaves the `subdir` dir → `tarball_entry`; no entry under `subdir`, or no `package.json` file at its top → code `git_path`; each file hashed as it is written (`write_file` feeds a `Sha512`).
- `store.rs`: `Store::open` also makes `store/ftree-sha512` (0700); `pub fn put_tree(&self, expected: Option<&TreeIntegrity>, tgz: &[u8], limits: &UnpackLimits, git: &GitUnpack<'_>) -> Result<(PathBuf, TreeIntegrity), StoreError>` (unpack into `tmp/<ulid>`, compute, compare with `expected` in constant time, mismatch → remove tmp, `StoreError::TreeMismatch` (`git_integrity_mismatch`, nothing written); an entry of that hex exists → remove tmp, seal, give it; else seal below, rename, seal top); `tree_entry_dir(&TreeIntegrity) -> PathBuf`; `contains_tree(&TreeIntegrity) -> bool`; `entry_of(&RowIntegrity) -> PathBuf`, `contains_of(&RowIntegrity) -> bool`; `trim(&self, keep: &BTreeSet<String>, keep_trees: &BTreeSet<String>) -> io::Result<TrimReport>` (both namespaces; `removed` lists `sha512/<hex>` and `ftree-sha512/<hex>`: a change of today's bare-hex form, so the existing trim test of `npm_store.rs` (line 395-398) asserts the prefixed form).
- `StoreError` gains `TreeMismatch`; `npm_source.rs::store_error` maps it to `git_integrity_mismatch`.

- [ ] **Step 1: Write the failing tests** (`npm_git_tree.rs`): `the_tree_hash_is_canonical` (one hand-computed vector: files `a` "x", `b/c` "yz", link `l`→`a`: assert the exact `ftree-sha512-…` text; order of entries in the archive does not change it; `gzip` level change does not change it), `the_pax_comment_binds_the_commit` (`FakeComment::Missing` with `comment_required` → `git_archive_mismatch`; `Other` → `git_archive_mismatch`; Missing with `!comment_required` → ok), `two_first_parts_are_refused` (`tarball_entry`), `path_writes_only_the_subdir` (set of written files == the subdir files; a link from the subdir to `../other` → `tarball_entry`; no `package.json` under it → `git_path`; entries outside still count: 100 001 entries outside → `tarball_too_large`), `every_tarball_rule_applies_to_git` (the hostile cases of `npm_store.rs` through `unpack_git` give their codes), `a_changed_archive_writes_nothing` (`put_tree(Some(a))` with other bytes → `TreeMismatch`; the set of dirs below `store/` is unchanged; `tmp/` empty), `the_namespaces_never_meet` (a tree hex equal to a tarball hex text is filed under `ftree-sha512/`; `trim` with only `keep_trees` keeps it and removes the tarball entry), `a_git_row_needs_a_tree_value` (`RowIntegrity::of_row` cases).
- [ ] **Step 2: Run to fail**: `env $CARGO_ENV cargo test -p ferrobase-packages --test integration -- npm_git_tree:: npm_store::`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run to pass** (also `npm_modules::`); clippy.
- [ ] **Step 5: Commit** `git add crates/ferrobase-packages/src/npm/git/tree.rs crates/ferrobase-packages/src/npm/git/mod.rs crates/ferrobase-packages/src/npm/tarball.rs crates/ferrobase-packages/src/npm/store.rs crates/ferrobase-packages/src/npm/integrity.rs crates/ferrobase-packages/src/npm/modules.rs crates/ferrobase-packages/src/npm/mod.rs crates/ferrobase-packages/tests/main.rs crates/ferrobase-packages/tests/npm_git_tree.rs crates/ferrobase-packages/tests/npm_store.rs crates/ferrobase/src/operation/npm.rs crates/ferrobase/src/npm_source.rs` — `packages: the git archive unpack, the tree hash and its store`

---

### Task 6: The git tree loader, the build checks and the budgets

Checklist: C1 (no new process-wide state: budgets are fields of `GitWork`), C3 (64 repos, 600 s), C5 (trust taken at plan time from the archive read for `package.json`), C10.

**Files:**
- Create: `npm/git/load.rs`
- Modify: `npm/packument.rs` — split the field reading of `read_version` (line 214) into `fn read_fields(entry: &Map<String, Value>, tarball: String, integrity: Option<String>) -> Result<VersionMeta, String>`; new `pub fn VersionMeta::from_package_json(bytes: &[u8], resolved: String, integrity: String) -> Result<VersionMeta, String>`
- Test: `crates/ferrobase-packages/tests/npm_git_tree.rs`

**Interfaces:**
- Consumes: Tasks 2-5.
- Produces:
  - `pub struct GitTree { pub name: NpmName, pub identity: GitIdentity, pub spec: GitSpec, pub picked: Picked, pub meta: VersionMeta, pub integrity: TreeIntegrity, pub dir: PathBuf, pub trust: Trust, pub token: bool, pub warnings: Vec<String> }` (`meta.tarball` = `git+https://<identity>`, `meta.integrity` = the tree text; `token` = the fetch was `Trusted` and `settings` hold a token for the repo's host key: the `token` of `npm.gitFetches`, R6).
  - `pub struct GitWork` (fields: `forge: Arc<dyn Forge>`, `budget: Duration`, `Mutex<{ deadline: Option<Instant>, repos: BTreeSet<String> }>`); `GitWork::new(forge: Arc<dyn Forge>, budget: Duration) -> GitWork`; `pub const GIT_BUDGET: Duration = Duration::from_secs(600); pub const MAX_REPOS: usize = 64;`
  - `pub async fn tree(&self, spec: &GitSpec, settings: &GitSettings, store: &Store, limits: &UnpackLimits, trust: Trust) -> Result<GitTree, NpmError>`: `GitRepo::of_spec` → count the repo (65th distinct → `git_too_many`) → `refs` → `pick` → `archive` → `store.put_tree(None, …)` (TOFU here) → `package.json` (missing name/version, bad `NpmName`/`NpmVersion` → `git_package_json`) → `check_build` → `GitTree`. Each forge call runs under `tokio::time::timeout_at(deadline)` (deadline set at the first call; elapsed → `git_too_large` "the git fetches took longer than 600 s").
  - `pub async fn refetch(&self, identity: &GitIdentity, expected: &TreeIntegrity, settings: &GitSettings, store: &Store, limits: &UnpackLimits, trust: Trust) -> Result<PathBuf, NpmError>` (R1/R11: `GitRepo::of_identity`, `archive` by the stored SHA, `put_tree(Some(expected))`).
  - `pub fn check_build(dir: &Path, package_json: &Value) -> Result<Vec<String>, NpmError>`: warnings `git_prepare_skipped` (`scripts.prepare|prepack|preinstall|install|postinstall`), `git_submodules_skipped` (`.gitmodules` file), `git_lfs_pointer` (a regular file whose first bytes are `version https://git-lfs.github.com/spec/v1`); refusal `git_build_needed` naming the field and the path when `main`, `module`, `browser` (string) or a literal `exports` target (a string starting `./` with no `*`, in any nesting of conditions) names no file of the tree.
  - `pub fn git_trust(rows: &[LockRow]) -> BTreeSet<RowId>`: the git rows reached from a root row with `package` set and `git` set through git rows only (RL11).

- [ ] **Step 1: Write the failing tests**: `a_tree_of_each_form` (fake GHE/gitlab/gitea; `name`, `identity.text()`, `meta.dependencies` equal the fake's `package.json`; the store holds `ftree-sha512/<hex>`), `a_bad_package_json_is_git_package_json` (no name; name `Bad Name`; version `x`), `the_build_checks` (each warning; `main: "dist/index.js"` absent → `git_build_needed` naming `main` and `dist/index.js`; `exports: {".": {"import": "./x.mjs"}}` absent → refused; `"./*"` pattern → not checked), `sixty_five_repos_are_too_many`, `the_budget_ends_the_git_work` (budget `Duration::ZERO` and a held refs path → `git_too_large`; no sleep: the hold keeps the future pending), `a_refetch_must_give_the_first_value` (`replace_archive` with other files → `git_integrity_mismatch`, nothing written), `trust_follows_git_rows_from_an_operator_git_root` (set equality of `git_trust` on a hand-made lock: operator git root → git dep (trusted) → registry row → git dep (not trusted)).
- [ ] **Step 2: Run to fail**: `env $CARGO_ENV cargo test -p ferrobase-packages --test integration npm_git_tree::`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run to pass** (also `npm_packument::`); clippy.
- [ ] **Step 5: Commit** `git add crates/ferrobase-packages/src/npm/git/load.rs crates/ferrobase-packages/src/npm/git/mod.rs crates/ferrobase-packages/src/npm/packument.rs crates/ferrobase-packages/tests/npm_git_tree.rs` — `packages: the git tree loader and its build checks`

---

### Task 7: Git edges in the resolver

Checklist: C2 (R6: below a registry row → `Untrusted`), C3 (git rows count in 2 000 / 10 000), C10 (R2/R3: peers and pins never take a git row).

**Files:**
- Modify: `npm/spec.rs` (`DepSpec` gains `Git(GitSpec)`; `DepSpec::parse` reads `GitSpec::parse_dep` after `npm:`; `UNSUPPORTED_PREFIXES` line 9 keeps the git prefixes for `Request::parse` only), `npm/deps.rs` (`Metadata`, `DepsRoot`, `Node::Fresh`, `resolve_edge`, `needs_packument`, `peer_entry`, `add_roots`, `finish`), `npm/mod.rs`; every `DepsRoot {` constructor: `ferrobase-packages/tests/{npm_deps.rs, npm_real.rs}`, `ferrobase/src/operation/npm.rs` (line 294)
- Test: `crates/ferrobase-packages/tests/npm_git_deps.rs`; update `npm_spec.rs::unsupported_specs_name_their_kind` (git rows of the table move to the git test; `u/r`, `github:u/r`, `git+https://h/r.git` are now `DepSpec::Git`; `git://`, `ssh://`, `git@`, `gist:` give `git_spec_unsupported`)

**Interfaces:**
- Consumes: Task 1 `RowKey`, `edge_id`; Task 6 `GitTree`, `Trust`.
- Produces:
  - `Metadata` gains `fn git_tree(&mut self, spec: &GitSpec, trust: Trust) -> Result<Arc<GitTree>, FetchError>` with a default body `Err(FetchError { code: "git_fetch_failed", message: "this resolve has no git source".into() })`.
  - `DepsRoot` gains `pub git: Option<Arc<GitTree>>` (a git root keys `RowKey::Git(identity)`, integrity = tree text, resolved = `git+https://<identity>`, `Trust::Trusted`).
  - `Node::Fresh` gains `git: Option<GitIdentity>`, `resolved: String`, `trust: Trust`; `finish` writes them into `LockRow`.
  - In `resolve_edge`: a `DepSpec::Git` edge never checks a pin; it reuses the locked identity of a locked edge with the same spec text whose row has the same repo and path (P4); else `meta.git_tree(spec, trust)` with `trust = Trusted` only when the `from` row is a trusted git row; `tree.name != entry` → `git_name_mismatch`; `tree.name ∈ package_npm_names` → `npm_dependency_is_package`; the edge is `Edge { range: spec text, name: None, to: Version(version), git: Some(identity) }`; tree warnings go into `warnings`; two git edges to one repo/path at two SHAs make two rows.
  - `peer_entry` with a `DepSpec::Git` spec → `Fail("git_spec_unsupported", "a peer takes a registry range")` (RL8).
  - `DepSpec::target` returns `Option<(&NpmName, Request)>`, `None` for `Git` (a git spec has no `Request`); `resolve_edge`, `peer_entry` and `needs_packument` (deps.rs 393, 478, 620) match `DepSpec::Git` first; the callers in `tests/npm_spec.rs` (318-330) and `tests/npm_real.rs` (181-184) take the `Some`.
  - `checked` (deps.rs 330) runs the platform rule for a git row too, but takes its integrity from `GitTree.integrity.to_text()`, never from `VersionMeta::integrity` (`Integrity::parse` refuses `ftree-sha512-` with `npm_integrity_missing`).
  - `Resolved` gains `pub git_fetches: Vec<(String, String, String, bool)>` (name, repo label, sha, `GitTree.token`) sorted — the plan list of R6: one item for each `GitTree` of this resolve, the git roots (`DepsRoot.git`) included; a reused locked git row is not fetched and has none.

- [ ] **Step 1: Write the failing tests** (`npm_git_deps.rs`, with a test `Metadata` that holds packuments and `GitTree`s made by Task 6 on a fake forge): `a_git_dependency_of_a_registry_package` (row with `git` set, edge JSON with `git`, `Untrusted` asked), `a_git_dependency_of_a_git_package_is_trusted`, `a_branch_dependency_keeps_its_locked_sha` (lock holds the edge; the fake's branch moved; the result keeps the locked identity; no `git_tree` call), `case_variants_reuse_one_row`, `two_shas_of_one_repo_are_two_rows`, `a_peer_or_a_pin_never_takes_a_git_row` (a pin of the same name and a git edge: the edge goes to the git row; a `peerDependencies` git spec → `git_spec_unsupported`), `the_key_must_be_the_package_name` (`git_name_mismatch`), `a_git_package_dependency_is_refused` (`npm_dependency_is_package`), `an_optional_git_dependency_that_fails_is_skipped` (the result has no row of it; one warning starts `npm_optional_skipped:` and holds the edge and the reason text of the `git_not_found` refusal "no such repo or commit" — `edge_failed` writes the reason, not the code).
- [ ] **Step 2: Run to fail**: `env $CARGO_ENV cargo test -p ferrobase-packages --test integration -- npm_git_deps:: npm_spec:: npm_deps:: npm_real::`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run to pass**; workspace clippy (shared types).
- [ ] **Step 5: Commit** `git add crates/ferrobase-packages/src/npm/spec.rs crates/ferrobase-packages/src/npm/deps.rs crates/ferrobase-packages/src/npm/mod.rs crates/ferrobase-packages/tests/main.rs crates/ferrobase-packages/tests/npm_git_deps.rs crates/ferrobase-packages/tests/npm_spec.rs crates/ferrobase-packages/tests/npm_deps.rs crates/ferrobase-packages/tests/npm_real.rs crates/ferrobase/src/operation/npm.rs` — `packages: git dependencies in the resolver`

---

### Task 8: The settings `packages.gitTokens` and `packages.gitHosts`

Checklist: C2, C9 (tokens `Zeroizing`, never in a message, not in backups, not writable by the route).

**Files:**
- Modify: `crates/ferrobase/src/npm_settings.rs` (`KEYS` line 25, `item_key_of` line 35, `NpmSecrets`, `NpmSettings`, `NpmSettings::resolve`, test `each_list_secret_key_has_a_host_key` line 182 → compare sets), `crates/ferrobase/src/npm_source.rs` (`npm_secrets` reads `packages.gitTokens` as `TOKENS_KEY` is read), `crates/ferrobase/src/config_command.rs` (default `"packages.gitHosts" => plain(json!([]))`, beside line 816)
- Test: `crates/ferrobase/tests/npm_settings.rs`, `config_secret_cli.rs`, `operator_settings_write.rs` (the key loop at line 531 adds `packages.gitTokens`, `packages.gitHosts`)

**Interfaces:**
- Produces: `KeySpec { key: "packages.gitHosts", place: Place::Deployment, repeat: true, level: Level::Org }`, `KeySpec { key: "packages.gitTokens", place: Place::Secret, repeat: true, level: Level::Org }`; `item_key_of("packages.gitTokens")` = `host_token_key`; `NpmSecrets.git_tokens: Vec<Zeroizing<String>>` (`Debug` shows the count); `NpmSettings.git: GitSettings` (resolved from `gitHosts` items `<host>[:<port>]=<kind>` split on `,` in env, and the token items; errors `invalid_config` naming the item up to `=` and never a token; same item rules as `packages.npmTokens`).

- [ ] **Step 1: Write the failing tests**: `git_settings_read_from_env_and_store` (env `FERROBASE_PACKAGES_GIT_HOSTS=127.0.0.1:1=gitea,git.example=gitlab`, `FERROBASE_PACKAGES_GIT_TOKENS=127.0.0.1:1=t1`; a stored item via `config secret set packages.gitTokens --value-stdin`; `remove packages.gitTokens <host>` removes one), `bad_git_items_are_invalid_config` (built-in host, twice, unknown kind, no token; stderr holds no token text), `the_route_writes_no_git_key` (403 `setting_not_writable` for both keys), unit test `each_list_secret_key_has_a_host_key` compares the set `{packages.npmTokens, packages.gitTokens}`.
- [ ] **Step 2: Run to fail**: `env $CARGO_ENV cargo test -p ferrobase --lib npm_settings::` and `env $CARGO_ENV cargo nextest run -p ferrobase --test integration -E 'test(/^(npm_settings|config_secret_cli|operator_settings_write)::/)'`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run to pass**; clippy `-p ferrobase`.
- [ ] **Step 5: Commit** `git add crates/ferrobase/src/npm_settings.rs crates/ferrobase/src/npm_source.rs crates/ferrobase/src/config_command.rs crates/ferrobase/tests/npm_settings.rs crates/ferrobase/tests/config_secret_cli.rs crates/ferrobase/tests/operator_settings_write.rs` — `settings: packages.gitTokens and packages.gitHosts`

---

### Task 9: The git source of `NpmSource`

Checklist: C1 (archive permits shared with the npm tarballs of the same source), C3 (one `GitWork` per operation), C5, C6 (refetch from the identity with the settings now).

**Files:**
- Modify: `crates/ferrobase/src/npm_source.rs` (`Inner` line 63, `NpmSource::new` 120, `with_registry` 129, `impl SolveIndex` 234, `impl Metadata` 266, `fetch_missing` 403, `make_tree` 434, `installed_npm` 381)
- Test: unit tests in `npm_source.rs` (`mod tests`)

**Interfaces:**
- Consumes: Tasks 4, 6, 7, 8.
- Produces:
  - `Inner` gains `forge: Arc<dyn Forge>`, `git_settings: GitSettings`, `git: GitWork`, `git_roots: Mutex<BTreeMap<String, Arc<GitTree>>>` (npm name → tree, for the solve).
  - `NpmSource::new` makes `HttpForge::new(settings.git, registry.tarball_permits())`; `NpmSource::with_sources(data, app, registry: Arc<dyn Registry>, forge: Arc<dyn Forge>, git_settings: GitSettings, limits) -> anyhow::Result<NpmSource>`; `with_registry` calls it with a forge whose calls give `git_fetch_failed`.
  - `pub fn git_tree(&self, spec: &GitSpec, trust: Trust) -> Result<Arc<GitTree>, SolveError>` (blocking through `self.fetch`; caches by identity).
  - `pub fn add_git_root(&self, tree: Arc<GitTree>)`; `SolveIndex::{candidates, pick, manifest}` answer a name of `git_roots` from its tree (one candidate; `manifest` loads `manifest.ts` from `tree.dir`).
  - `pub fn put_git_row(&self, row: &LockRow, trust: Trust) -> Result<PathBuf, SolveError>` (entry there → its dir; else `GitWork::refetch`).
  - `impl Metadata` adds `git_tree`.
  - `fetch_missing` and `make_tree` handle git rows (`RowIntegrity::of_row`; `trust` from `git_trust(lock)`; `make_tree` passes the root row's `git` to `package_dir`); `installed_npm` returns the operator git rows too (npm name from the lock root row, RL6).

- [ ] **Step 1: Write the failing tests**: `a_git_root_answers_the_solve` (fake gitea; `candidates` is the one version; `manifest` reads the tree's `manifest.ts`), `the_tree_is_read_once_per_identity` (fake `requests()` count of the archive path is 1 after two calls), `a_missing_git_row_is_fetched_again_by_its_sha` (store emptied; `put_git_row` fetches `/api/v1/repos/acme/crm/archive/<sha>.tar.gz` — the request path set equals that one path).
- [ ] **Step 2: Run to fail**: `env $CARGO_ENV cargo test -p ferrobase --lib npm_source::`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run to pass**; clippy `-p ferrobase`.
- [ ] **Step 5: Commit** `git add crates/ferrobase/src/npm_source.rs` — `npm: the git source of an operation`

---

### Task 10: Install from git (CLI, operation, source JSON, plan JSON, apply, trim, load)

Checklist: C2 (operator specs `Trusted`), C5 (TOFU at plan; apply gives the same value), C6, C9 (no token, no `resolved` in plan/source/errors).

**Files:**
- Modify: `crates/ferrobase/src/operation/request.rs` (`Spec` line 11, `Spec::parse` line 58 — order S3: `npm:` → git prefixes (`GitSpec::parse_top`, also refusals) → `@` → path → name; a git spec for a kind other than install → `invalid_spec` "an upgrade names the installed package by its package name"), `operation/npm.rs` (`git_of`, `is_operator_git`, `uses_lock`, `involves_npm` 46, `classify` 92, `plan_json` 179, `plan_blocking` 253, `link_roots` 383, `fetch_npm` 397, `trim_npm` 440, `changes_of`), `npm_source.rs` (`NpmPlan` gains `git_sources: BTreeMap<String, Value>`; `source_json` gives the git shape for those), `operation/steps.rs` (`files_gone` 302, `asked` 313, the `involves_npm` site 752), `app.rs` (`PackageSource::Npm` gains `git: Option<serde_json::Value>`; `operator_packages` 339 reads `source.git` and loads the package from the `sources/` link with the npm name from its `package.json`; `source_json` 82 gives the stored git value)
- Test: `crates/ferrobase/tests/git_ops.rs` (+ `mod git_ops;` in `tests/main.rs`); request unit tests in `request.rs`

**Interfaces:**
- Consumes: Task 9 (`git_tree`, `add_git_root`, `put_git_row`), Task 7 (`DepsRoot.git`, `Resolved.git_fetches`), Task 6 (`git_trust`).
- Produces:
  - `Spec::Git(GitSpec)` (`PartialEq` by `text()`).
  - `pub(crate) struct GitSource { pub spec: String, pub committish: Option<String>, pub path: Option<String>, pub sha: String, pub integrity: String }`; `pub(crate) fn git_of(row: &PackageRow) -> Option<GitSource>`; `is_operator_git`; `uses_lock(row) = npm_of(row).is_some() || git_of(row).is_some()` replaces the `npm_of(row).is_some()` tests of `involves_npm`, `steps.rs` 305/321 and the `keep_sources` of `trim_npm`.
  - `classify(request, installed, locked)`: `Spec::Git` → `source.git_tree(spec, Trusted)` → `package_installed` when a row of `installed` has that npm name (npm source, or a git row whose lock root row has it) → `add_git_root` → `Asked { npm, request: Range("=<version>"), package: None }`.
  - Plan JSON entries: `git: {"spec": <without committish>, "sha"} | null`; `npm.gitFetches` from `Resolved.git_fetches` (RL9); `integrity` the tree text; no `resolved`.
  - `fetch_npm`: a git row → `put_git_row(row, trust of git_trust(rows))`.
  - `trim_npm`: its `keep_sources` filter takes `uses_lock` rows (the `keep`/`keep_trees` split is Task 5's, which changes the `Store::trim` signature).

- [ ] **Step 1: Write the failing tests** (`git_ops.rs`, `common::npm_scene::Fixture`, a `FakeForge` of kind gitea serving `acme/crm` whose files are `npm_scene::crm_version("1.0.0").files` with `package.json` replaced by `{"name":"@acme/crm","version":"1.0.0","dependencies":{"debug":"^4","lib":"git+http://<host>/acme/lib#v1"}}` (the `package.json` of `crm_version` has no `dependencies`, as the fake registry serves them in the packument, and its `"main":"index.js"` names no file, which is `git_build_needed`), and `acme/lib` (tag `v1`; files `package.json` `{"name":"lib","version":"1.0.0"}` and `index.js`); env `FERROBASE_PACKAGES_GIT_HOSTS=<host>=gitea` and the registry env): `an_install_from_git_records_its_source_and_lock` (`install git+http://<host>/acme/crm#main`: `_packages.source` == the exact JSON of "Global Constraints" with the sha; the set of `(name, version, git != '')` of `_package_lock`; the module dir of each git row ends `-git-<16 hex>`; `GET`-free: `package list --json` shows the git source), `a_dry_run_lists_the_git_fetches` (`npm.gitFetches` set equality, `token` false with no token item; `npm.packages[0].git.sha`), `the_top_level_owner_repo_is_a_path` (`install acme/crm` → a local path refusal, no request on the fake), `the_cli_refuses_ssh_forms` (`git@h:a/b` → `git_spec_unsupported`, exit code, nothing written), `a_second_install_of_one_package_is_refused` (`package_installed`), `a_build_needed_package_is_refused` (`git_build_needed`, nothing written), `a_hostile_archive_leaves_nothing` (`tarball_entry`; `Fixture::database_digest` unchanged).
- [ ] **Step 2: Run to fail**: `env $CARGO_ENV cargo nextest run -p ferrobase --test integration -E 'test(/^git_ops::/)'` and `env $CARGO_ENV cargo test -p ferrobase --lib operation::request::`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run to pass** (also `-E 'test(/^npm_ops::/)'`, the npm path is touched); workspace clippy.
- [ ] **Step 5: Commit** `git add crates/ferrobase/src/operation/request.rs crates/ferrobase/src/operation/npm.rs crates/ferrobase/src/operation/steps.rs crates/ferrobase/src/npm_source.rs crates/ferrobase/src/app.rs crates/ferrobase/tests/main.rs crates/ferrobase/tests/git_ops.rs` — `packages: install from git`

---

### Task 11: Upgrade and downgrade of a git package

Checklist: C5, C10.

**Files:**
- Modify: `crates/ferrobase/src/operation/npm.rs` (`classify` upgrade/downgrade arms line 117-145, `plan_json`), `crates/ferrobase-packages/src/plan.rs` (`PlanInput` line 61 gains `pub same_version: &'a BTreeSet<String>`; `check_installed_change` line 216 (its version compare at line 240) lets an upgrade of a name in it keep its version); every `PlanInput {` constructor: `ferrobase/src/operation/steps.rs:773`, `ferrobase/src/operation/base_set.rs:260`, `ferrobase-packages/tests/plan.rs:71`, `ferrobase-packages/tests/grants.rs:73`
- Test: `crates/ferrobase/tests/git_ops.rs`, `crates/ferrobase-packages/tests/plan.rs`

**Interfaces:**
- Produces: for a git row, `upgrade <name>` resolves the stored committish (`Default`/branch: head now; `semver:`: highest in range; tag: the tag now, warning `git_tag_moved: <name>: the tag <t> moved from <sha12> to <sha12>` when the SHA differs; a SHA: `not_an_upgrade`); `upgrade <name>@<committish>` stores the new committish; with `keep_range` the text after `@` is read as `semver:<text>` and the stored committish stays; `downgrade <name>@<committish>` needs a SHA or a tag (else `git_spec`, "a downgrade of a git package names a commit SHA or a tag") and stores the SHA (unless `keep_range`). The new manifest version < installed → `not_an_upgrade`; equal version and another SHA → allowed (`same_version`), entry `sameVersion: true`; equal SHA → `not_an_upgrade`; another npm name → `git_name_mismatch`. The `git` object of the entry gains `fromSha`.

- [ ] **Step 1: Write the failing tests**: `an_upgrade_follows_the_branch` (fake `set_ref("refs/heads/main", sha2)` with version 1.1.0; `upgrade crm`: `_packages.source.sha` == sha2; lock root row identity has sha2; the git dependency row keeps its SHA), `an_equal_version_with_a_new_sha_is_same_version` (`sameVersion: true` in the dry run; the apply ends `done`), `a_pinned_sha_is_not_an_upgrade`, `a_moved_tag_warns` (`git_tag_moved` in `npm.warnings`), `a_downgrade_needs_a_sha_or_a_tag` (`downgrade crm@main` → `git_spec`; `downgrade crm@<sha1>` stores `ref` == sha1; a later `upgrade crm` → `not_an_upgrade`), `an_upgrade_to_another_name_is_refused` (`git_name_mismatch`, digest unchanged); `plan.rs`: `a_same_version_upgrade_passes_only_when_named`.
- [ ] **Step 2: Run to fail**: `env $CARGO_ENV cargo nextest run -p ferrobase --test integration -E 'test(/^git_ops::/)'`; `env $CARGO_ENV cargo test -p ferrobase-packages --test integration plan::`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run to pass**; workspace clippy.
- [ ] **Step 5: Commit** `git add crates/ferrobase/src/operation/npm.rs crates/ferrobase/src/operation/steps.rs crates/ferrobase/src/operation/base_set.rs crates/ferrobase-packages/src/plan.rs crates/ferrobase-packages/tests/plan.rs crates/ferrobase-packages/tests/grants.rs crates/ferrobase/tests/git_ops.rs` — `packages: upgrade and downgrade from git`

---

### Task 12: `peerSources` with a git spec (D6)

Checklist: C2 (a git peer source of a registry-fetched manifest is `Untrusted`), C8.

**Files:**
- Modify: `crates/ferrobase-packages/src/manifest.rs` (`check_peer_sources` line 631: a value is an `NpmName` or a `GitSpec::parse_top` spec (RL10); the duplicate check compares the value text), `crates/ferrobase-packages/src/solve.rs` (`SolveIndex` gains `fn git_source(&mut self, spec: &GitSpec, trusted: bool) -> Result<NpmName, SolveError>` with a default body `Err(SolveError { code: "git_spec_unsupported", text: … })`; `SolveInput` gains `pub git_trusted: &'a BTreeSet<PackageName>`; `source_of` line 391 reads a git value through `git_source(spec, git_trusted.contains(dependant))` and then `npm_candidates`), every `SolveInput {` constructor (`ferrobase/src/operation/npm.rs:282`, `ferrobase-packages/tests/solve.rs`), `crates/ferrobase/src/npm_source.rs` (`git_source`: `git_tree` + `add_git_root`), `crates/ferrobase/src/operation/npm.rs` (`git_trusted` = names of local packages, Rust packages and operator git packages of the set and of the command; `package_npm_names` keeps the npm names that the git sources gave)
- Test: `crates/ferrobase-packages/tests/manifest.rs`, `solve.rs`; `crates/ferrobase/tests/git_ops.rs`

- [ ] **Step 1: Write the failing tests**: `manifest.rs` `a_peer_source_may_be_a_git_spec` (accepted: `git+https://h/a/b#v1`, `github:a/b`; refused `manifest_peer_sources`: `a/b`, `git@h:a/b`); `solve.rs` `a_git_peer_source_is_solved` (fixture index with `git_source`; the chosen peer has the tree's version; `trusted` false for a registry dependant); `git_ops.rs` `a_missing_peer_comes_from_git` (a local operator package directory whose manifest has `peerVersions: { calendar: '^2' }` and `peerSources: { calendar: 'git+http://<host>/acme/calendar#v2' }`: calendar installs with a git source; `npm.gitFetches` shows `token: false` for it, as no token item is set) and `a_registry_peer_source_cannot_reach_a_private_forge` (a crm 2.0.0 of the fake registry with that `peerSources` value (a version built for the test: `crm_with` hard-codes `@acme/calendar`): the fetch is `Untrusted` (R6), the loopback fake is a private origin, so the install is refused `git_host_unknown`, the fake got no request, the database digest is unchanged). The fakes are on 127.0.0.1, so the success path needs a trusted dependant: an `Untrusted` fetch never reaches them (Task 4).
- [ ] **Step 2: Run to fail** (the three commands of the test files).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run to pass**; workspace clippy.
- [ ] **Step 5: Commit** `git add crates/ferrobase-packages/src/manifest.rs crates/ferrobase-packages/src/solve.rs crates/ferrobase-packages/tests/manifest.rs crates/ferrobase-packages/tests/solve.rs crates/ferrobase/src/npm_source.rs crates/ferrobase/src/operation/npm.rs crates/ferrobase/tests/git_ops.rs` — `packages: a git spec in peerSources`

---

### Task 13: Start fill, `package fetch`, live operations and the token-leak tests

Checklist: C2, C6 (R14 fail closed), C9 (also at `trace`, R15).

**Files:**
- Modify: `crates/ferrobase/src/npm_source.rs` (`refill_store` 306, `REFILL_CODES` 341: add every `git_*` code that a refetch gives), `crates/ferrobase/tests/common/npm_scene.rs` (`store_entries` lists both namespaces)
- Test: `crates/ferrobase/tests/git_live.rs` (+ `mod git_live;`), `git_ops.rs`

- [ ] **Step 1: Write the failing tests**: `the_refill_fetches_the_locked_sha_after_the_branch_moved` (install from a branch; `lose_the_store`; `set_ref` to a new SHA; `ferrobase package fetch`: the archive request path holds the locked SHA; the store hex equals the locked value), `a_changed_archive_stops_the_start` (`replace_archive` of the locked SHA with other files; `refused_start` → `package_store_missing` holding `git_integrity_mismatch`; nothing written), `a_deleted_repo_stops_the_start` (`answer(<archive path>, 404)` → `package_store_missing` holding `git_not_found`), `a_live_install_from_git` (`serve`, install through the control socket, `/hello` answers), `no_token_leaks_at_trace` (`start_private` with token `git-secret-token-1`; `redirect_archives(<second fake>, "token=signed-secret-2")`, the second fake a `gitHosts` host too (else the closed client refuses the hop as not public and the second fake gets no request); env `RUST_LOG=trace`; install, dry run, a failed install (404), `package fetch` after `lose_the_store`, `ferrobase backup` of the data dir: the stdout and stderr of each run, `_package_ops.plan || error`, `_packages.source`, every column of `_package_lock`, and every file of the backup set hold neither `git-secret-token-1` nor `signed-secret-2`; the forge got `authorized` requests and the second fake none with `any_authorization`).
- [ ] **Step 2: Run to fail**: `env $CARGO_ENV cargo nextest run -p ferrobase --test integration -E 'test(/^(git_live|git_ops)::/)'`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run to pass**; clippy `-p ferrobase`.
- [ ] **Step 5: Commit** `git add crates/ferrobase/src/npm_source.rs crates/ferrobase/tests/common/npm_scene.rs crates/ferrobase/tests/main.rs crates/ferrobase/tests/git_live.rs crates/ferrobase/tests/git_ops.rs` — `packages: the start fill of git rows, and token-leak tests`

---

### Task 14: Automatic upgrades of git packages and the README

Checklist: C10 (R12: auto never takes an equal version with a new SHA).

**Files:**
- Modify: `crates/ferrobase/src/upgrades/attempt.rs` (`Candidate` line 42 gains `pub git: Option<GitCandidate>`, `pub struct GitCandidate { pub semver: bool, pub moving: bool, pub sha: String }`; `Steps::candidates` line 435: `moving` → `leftOut` `{name, from, reason: "git_moving_ref"}`; a git candidate that is neither semver nor moving is skipped; `to == from` is skipped for every candidate; `Move` gains `back: String` — the way-back spec `<name>@=<from>` for npm, `<name>@<sha40>` for git; line 568 uses it), `crates/ferrobase/src/upgrades/ops.rs` (`candidates` adds operator git rows; `exact` keeps a `@<sha>` spec), `README.md`
- Test: `crates/ferrobase/tests/upgrade_attempt.rs`, `upgrade_scheduler.rs`

- [ ] **Step 1: Write the failing tests**: `upgrade_attempt.rs` `a_branch_package_is_left_out` (fake ops with a moving git candidate → `leftOut` holds `{name, from, reason: "git_moving_ref"}`), `an_equal_version_is_never_moved`, `the_way_back_of_a_git_move_names_its_sha` (the `dry_downgrade` specs == `["crm@<sha40>"]`); `upgrade_scheduler.rs` `a_semver_git_package_upgrades_in_its_window` (scene: install `…#semver:^1`, add tag `v1.1.0`; the attempt ends `done`; the source `ref` is still `semver:^1`).
- [ ] **Step 2: Run to fail**: `env $CARGO_ENV cargo nextest run -p ferrobase --test integration -E 'test(/^(upgrade_attempt|upgrade_scheduler)::/)'`.
- [ ] **Step 3: Implement** the code; then the README:
  - `README.md` line 2236: drop `git+...`, `git://`, `github:`, `user/repo` from the `npm_spec_unsupported` list; add "A git dependency is read as in "Packages from git"." Line 2293 (codes table): `npm_spec_unsupported` reads "(file, workspace, URL, alias of an alias)".
  - "### Automatic upgrades" (line 2096), step 1: add "A git package moves only when its committish is `semver:`; a branch is left out with `git_moving_ref`; an equal version with a new commit is never taken."
  - New `## Packages from git` before `## Seed data` (line 2308), ASD-STE100, sections: the forms (S1, the CLI prefix rule D1, parse order S3); pinning and the lock (P1, section 13 identity, module dir); integrity (D2, `ftree-sha512`, trust on first use, the known limits: no proof of the commit beyond the pax comment and TLS, `export-subst`); upgrades (U1-U3, R12); settings (table of `packages.gitTokens`, `packages.gitHosts` with env names `FERROBASE_PACKAGES_GIT_TOKENS`, `FERROBASE_PACKAGES_GIT_HOSTS`, the `config secret set|remove` commands, "not writable through the settings route"); what the server protects (section 6 table as prose, R4-R6, D7 cost); the build (B1); monorepos (M1, `workspace:` limit); names (M2); durability (R14: `package fetch` on a new machine; keep tags); codes (a table of every code and warning of "Global Constraints").
- [ ] **Step 4: Run to pass**; clippy `-p ferrobase`; then the one full suite of the lane: `env $CARGO_ENV cargo nextest run --workspace` (foreground; split by `-p` if it passes 10 min).
- [ ] **Step 5: Commit** `git add crates/ferrobase/src/upgrades/attempt.rs crates/ferrobase/src/upgrades/ops.rs crates/ferrobase/tests/upgrade_attempt.rs crates/ferrobase/tests/upgrade_scheduler.rs README.md` — `upgrades: git packages; README: packages from git`

---

## Self-review notes

- Spec coverage: S1-S3 (T2, T10), P1-P4 + §13 (T1, T5-T7), U1-U3 (T11, T14), B1 (T6), §6 table (T3-T5), M1-M2 (T5-T7), §8 settings/source/plan/codes (T8, T10, T14), §9 tests (each task), D6 (T12), R1-R16 (R1 T3/T5/T9; R2 T1; R3 T7; R4 T3; R5 T3/T4; R6 T4/T6/T7; R7 T2; R8 T2/T3; R9 T2; R10 T5; R11 T5/T6; R12 T11/T14; R13 T6; R14 T13/T14; R15 T13; R16 T3/T7). §10 (TinyCld, remote-cli-2): no code; report the new `source` shape after merge.
- The fake forge implements exactly the URL and header rows of "Forge rows".

## Owner items

- None blocking. No spec conflict that needs the owner: spec §1's "`<o>-<r>-<sha>/` top directory" is not exact for every forge (table above), and the plan checks only one common first part, as R10 asks.
- No vendored-crate change. No new crate (tar 0.4.46 has `Entry::pax_extensions` and yields `g` entries).
- To confirm before merge (ledger, not owner): the "Confirm" cells of "Forge rows" (GitHub/GitLab Basic user names, Bitbucket `/get/` auth and pax header, Gitea git-route header, GHES redirect form).

---

## Appendix: the approved spec (full text)

# Lane git: package install from git sources — design spec

Status: DRAFT for the design gate (2026-12-31). No code before the owner's "go".
Base: origin/main 5ce0e86db. Owner input: "add git support like npm"; sources `git+https://` and the short forms
(`github:`, `gitlab:`, `bitbucket:`, `user/repo`); a token per host; NOT ssh; git specs at the top level AND in the
dependencies of a package.

Each decision has: the choice, the reason, the cost if wrong, and **[hard]** when it is hard to reverse (stored data,
a public form, a security boundary).

## 0. What exists (facts of origin/main)

- `crates/ferrobase-packages/src/npm/spec.rs`: `UNSUPPORTED_PREFIXES` makes `git+`, `git://`, `git@`, `ssh://`,
  `github:`, `gitlab:`, `bitbucket:`, `gist:` and a text with `/` (`user/repo`) the error `npm_spec_unsupported`
  (kind `git`). `DepSpec` = `Range | Tag | Alias`. `InstallSpec` = npm name + request.
- `crates/ferrobase/src/operation/request.rs` `Spec::parse`: at the top level a text with `/` or a leading `.` is
  `Spec::Local` (a directory). So `user/repo` on the command line is a path today.
- `registry.rs`: `RegistrySettings::token_for(url)` (host:port item, else the default-registry token by origin),
  redirects by hand (5 hops, token again per hop), `EgressGuard` (no private address; configured registry origins
  open; `fetch.allowCidr`), permits 8 packument / 2 tarball, 30 s connect / 300 s request.
- `tarball.rs`: two-pass unpack of a gzip tar from bytes in memory; strips the first path part; all the hostile-tarball
  rules; `UnpackLimits {max_bytes, max_entries}`.
- `store.rs`: `store/sha512/<aa>/<bb>/<hex>/`, keyed by the SRI `sha512` of the tarball BYTES.
- `ferrobase-data/src/package_lock.rs`: `_package_lock` PK `(name, version)`; `integrity`, `resolved` (never printed),
  edge JSON `{"dep":{"range":"^1","to":"1.0.0"}}`.
- `modules.rs`: `modules/<name>@<version>/node_modules/...`.
- `_packages.source` of an operator npm package: `{"npm", "integrity", "range"}` (`npm_source.rs`).
- Automatic upgrades: npm operator packages only, the newest version in the stored range, same major.

## 1. How to fetch

**Decision F1 — the forge's archive endpoint for the tree, and the smart-HTTP ref advertisement for the refs.
No git client library, no git binary, no new crate.**

- Refs: `GET <repo>/info/refs?service=git-upload-pack` (protocol v0 advertisement, pkt-line). The same request works
  on GitHub, GitLab, Bitbucket, Gitea/Forgejo and any smart-HTTP host. The parser is ~150 lines in-house: pkt-line
  lengths, `# service=` line, `<sha> <ref>\0<caps>`, the `symref=HEAD:` capability (the default branch), peeled
  `^{}` lines of annotated tags. Limits: 16 MiB body, 200 000 refs, a ref name of at most 255 bytes (`git_refs`).
- Tree: one gzip tar from the forge, by commit SHA only (never by a ref name, so a ref text never goes into a URL):

  | Forge kind | Archive URL (by SHA) | Token header |
  |---|---|---|
  | `github` (github.com) | public: `https://codeload.github.com/<o>/<r>/tar.gz/<sha>`; with a token: `https://api.github.com/repos/<o>/<r>/tarball/<sha>` (302 to codeload, no token on that hop) | `Authorization: Bearer` (API), Basic `x-access-token:<t>` (info/refs) |
  | `github-enterprise` (configured) | `https://<host>/api/v3/repos/<o>/<r>/tarball/<sha>` | as github |
  | `gitlab` (gitlab.com or configured) | `https://<host>/api/v4/projects/<url-encoded path>/repository/archive.tar.gz?sha=<sha>` | `PRIVATE-TOKEN` (API), Basic `oauth2:<t>` (info/refs) |
  | `bitbucket` (bitbucket.org) | `https://bitbucket.org/<o>/<r>/get/<sha>.tar.gz` | Basic `x-token-auth:<t>` |
  | `gitea` (Gitea/Forgejo, configured) | `https://<host>/api/v1/repos/<o>/<r>/archive/<sha>.tar.gz` | `Authorization: token <t>` |

  The plan step verifies each row against the forge's docs before code and records it in the ledger.
- The archive goes through the existing unpack (`tarball.rs`) with all its rules. The archive has one top directory
  (`<o>-<r>-<sha>/`); an entry outside it is `tarball_entry`. The pax global header that `git archive` writes holds
  `comment=<sha>`: when it is there and differs from the asked SHA, the error is `git_archive_mismatch`.
- Reason: one HTTP stack (reqwest + the TLS of the workspace + `EgressGuard`), so every protection of npm applies with
  no new boundary. The git binary would lose the DNS guard, the per-hop token rule and the "no script" rule (config,
  filters, hooks of the host), and would put the token in a process environment. `gix` is ~100 crates and its own
  transport. A packfile reader (SHA-1 objects, deltas, zlib) is ~1 500 lines of new hostile-input code.
- Limit: a plain `git+https://` host that is not a known forge kind has no archive URL: `git_host_unknown`. The
  operator names its kind in `packages.gitHosts` (section 7).
- Cost if wrong: a self-hosted host with no archive endpoint (plain `git http-backend`) cannot be used. Adding a
  packfile fetch later is additive (a new forge kind `smart-http`); nothing stored changes. Not hard.
- New crates: none. Every crate needed is in the workspace (`reqwest`, `url`, `flate2`, `tar`, `sha2`,
  `data-encoding`, `subtle`, `ipnet`). base64 for Basic comes from `data-encoding`.

## 2. Specs (the grammar)

**Decision S1 — the accepted forms.**

```
github:<owner>/<repo>[#<committish>]
gitlab:<group>[/<subgroup>...]/<repo>[#<committish>]
bitbucket:<owner>/<repo>[#<committish>]
git+https://<host>[:<port>]/<path>[.git][#<committish>]
git+http://<loopback host>[:<port>]/<path>[#<committish>]       (tests only, as the registry rule)
<owner>/<repo>[#<committish>]                                   (dependencies only; = github:)

<committish> = <attr> ( "::" <attr> )*      (npm-package-arg syntax)
<attr>       = <ref> | <sha40> | "semver:" <npm range> | "path:" <subdir>
```

- At most one of `<ref>`, `<sha40>`, `semver:`. With none, the default branch (`HEAD` of the advertisement).
- `<sha40>` is 40 lower-case hex. A short SHA is `git_spec` (the advertisement cannot resolve it). SHA-256 repos are
  not supported (no forge of the table serves them).
- `<ref>`: `[A-Za-z0-9._/-]`, 1 to 255 bytes, no `..`, no `//`, no leading `/` or `-`, no `.lock` end. It is looked up
  as `refs/heads/<ref>`, `refs/tags/<ref>`, or a full `refs/...` name. A branch and a tag of one name is
  `git_ref_ambiguous` (git itself is not consistent: `rev-parse` takes the tag, `clone -b` the branch). Cost if wrong:
  an author renames one ref.
- `<owner>`, `<repo>`, gitlab groups: `[A-Za-z0-9._-]`, 1 to 100 bytes, not `.` or `..`; at most 20 group parts.
- `git+https` URL: no user or password part (`git_url_credentials`: a token in a spec would go into the source, the
  plan and the backups), no query. The path is kept as the url crate normalises it.
- Refused with `git_spec_unsupported`, naming the form: `git+ssh://`, `ssh://`, `git@host:`, `git://`, `git+file:`,
  `gist:`, `git+http://` to a host that is not loopback, a `::` attribute other than `semver:` and `path:`.
- A plain `https://...` (a tarball URL) stays `npm_spec_unsupported` (kind `url`).

**Decision S2 [hard] — the top level keeps `user/repo` as a local path.** The command line needs a prefix:
`ferrobase package install github:acme/crm`. Reason: `Spec::parse` reads a text with `/` as a directory today; to make
`acme/crm` a GitHub fetch would turn a typo of a local path into a network fetch of a stranger's repo. In a
`package.json` there are no local paths, so `user/repo` there is GitHub, as npm. Cost if wrong: one rule of the CLI
(changing it later breaks scripts). **Owner decision D1.**

**Decision S3 — top-level parse order** (`Spec::parse`): `npm:` → the git prefixes (`github:`, `gitlab:`,
`bitbucket:`, `git+`, and the refused `git:`/`ssh:`/`git@`) → `@` → path → name. A local directory whose name starts
with `github:` is written `./github:...`.

## 3. Pinning, integrity and the lock

**Decision P1 — resolve to a commit SHA at plan time.** The plan, the lock and `_packages.source` hold the SHA. A
branch, a tag and `semver:` are resolved from one advertisement. `semver:<range>` takes the tags `v<semver>` and
`<semver>` (peeled), and picks the highest version that fits the range (pre-release rule of npm). No tag fits:
`git_no_version`.

**Decision P2 [hard] — integrity is a SHA-512 of the unpacked tree, not of the archive bytes.** Forges do not keep
archive bytes stable (GitHub changed its gzip in 2023). So the integrity value is
`ftree-sha512-<base64>`: the SHA-512 of the canonical list of the files below the package directory, sorted by path
bytes: `"ferrobase-tree-v1\n"`, then per file `f\0<path>\0<len>\0<sha512 of content>` and per link
`l\0<path>\0<target>\0`. Directories and modes are not in it (the store writes 0444/0555). The first install takes
the value (trust on first use, as `npm install` of a git dependency); each later fetch (a start after a restore,
`package fetch`) must give the same value, compared in constant time, else `git_integrity_mismatch` and nothing is
written. The store keeps git entries in `store/ftree-sha512/<aa>/<bb>/<hex>/` (another namespace, so a tree value
can never name a tarball entry).
- What this does and does not prove: it proves the files are the files of the first install. It does not prove they
  are the commit (that needs the git objects, section 1). The pax `comment=<sha>` check and TLS to the forge are the
  binding to the commit. Recorded as a known limit in the README.
- `export-subst` in `.gitattributes` with a time-relative format (`%ar`) makes the tree differ at each fetch. Such a
  repo installs but cannot be fetched again (`git_integrity_mismatch`). Recorded in the README.
- Cost if wrong: stored lock rows and store paths. **Owner decision D2** (the format of the value).

**Decision P3 [hard] — the lock row of a git package, with no schema change.**
- `name` = the npm name (the `name` of its `package.json`), `version` = `<package.json version>+git.<sha40>` (an
  existing build part is replaced). So two commits of one version are two rows and two module directories, and the PK
  `(name, version)` stays.
- `integrity` = the `ftree-sha512-` value. `resolved` = the archive URL by SHA (section 1, never printed; it holds no
  token). The start fill and `package fetch` fetch it as today, with the token from its URL.
- An edge to a git row stores the spec text: `{"dep":{"range":"github:acme/lib#main","to":"1.2.0+git.<sha>"}}`.
- Alternative: a new nullable column `git` (JSON `{url, path, ref, sha}`) and the plain version. Cleaner reads, but a
  change of a `STRICT` table that exists in databases. **Owner decision D3** (recommend the build part: no migration).

**Decision P4 — reuse.** A range edge never resolves to a git row, and a git edge never to a registry row. A git edge
reuses a lock row when the row's repo, path and asked text are the edge's (a moving branch stays on its locked SHA, as
`package-lock.json`). Two git edges to one repo and path with two SHAs make two rows. For a peer (one version per
name) two different SHAs are `npm_peer_conflict`.

## 4. Upgrades

**Decision U1 — `package upgrade <name>`** of a git package resolves the stored committish again:
- branch / default branch: its head now; `semver:`: the highest tag in the range; a tag: the tag now (a moved tag
  moves; the plan shows the old and new SHA); a SHA: `not_an_upgrade`.
- The new manifest version must be >= the installed one, else `not_an_upgrade` (use `downgrade`). An equal version
  with another SHA is allowed and the plan says `sameVersion: true` (the migrations of the package can differ: the
  planner already compares the migration files).
- Git dependencies (lock rows below the root) keep their locked SHA unless the dependant's own spec text changed
  (P4). Cost if wrong: a stale branch dependency until its dependant moves. Not hard.

**Decision U2 — `upgrade <name>@<committish>`** stores the new committish (a git package takes a committish after
`@`, an npm package keeps its range). `downgrade <name>@<committish>` needs a SHA or a tag, and stores the SHA (as
`=<version>` for npm): a later `upgrade <name>` is `not_an_upgrade`.

**Decision U3 — `upgrades.auto`** moves only a git package whose stored committish is `semver:`, with the rules of
npm (same major, no pre-release). A branch is left out with `leftOut.reason` `git_moving_ref` (auto-run of unreviewed
code on a branch); a tag or a SHA has no new version. Cost if wrong: an operator who wants branch tracking runs
`package upgrade` by hand. Not hard.

## 5. Build (no scripts)

**Decision B1 — no script runs.** npm runs `prepare` for a git dependency (with its devDependencies). Ferrobase runs
none, as for npm (`npm_install_script_skipped`).
- A `package.json` with `prepare`, `prepack` or an install script gets the warning `git_prepare_skipped`.
- A package whose `main`, `module`, `browser` (string form) or an `exports` target names a file that the tree does not
  have is refused with `git_build_needed`, naming the field and the path. Then the operator asks the author for a
  committed build or a published version. Cost if wrong: a wrong refusal of an `exports` pattern; the check reads only
  literal targets, not `*` patterns.
- `.gitmodules` in the tree: warning `git_submodules_skipped` (archives have no submodule files). A file that starts
  with `version https://git-lfs.github.com/spec/v1`: warning `git_lfs_pointer` (the archive has the pointer, not the
  object).
- The native-addon refusal (`server_native_addon`) of the build applies unchanged.

## 6. Protections (equal to npm)

| npm rule | git rule |
|---|---|
| TLS only, loopback for tests | `git+https` only; `git+http` to loopback only; a hop to `http` that is not loopback is `git_not_tls`. |
| Token only to its own host, per redirect hop | Token items are keyed by forge host. A token goes only to the **origins of its forge**: the host itself, and for kind `github` its API origin (`api.github.com` for `github.com`; the same host for enterprise). Each of the ≤ 5 hops gets its token again from its own URL; a hop to any other origin (codeload, an S3 URL of an archive) has none. **Security review item.** |
| No private address, except configured origins and `fetch.allowCidr` | Same `EgressGuard`. Open origins: the hosts of `packages.gitHosts` (the operator configured them). Built-in forges are public. DNS rebinding is refused by the client's resolver, as today. |
| Size and entry limits | The archive stops at `packages.maxUnpackedMb` (compressed and unpacked), 100 000 entries (all entries of the archive count, also those outside `path:`). Advertisement: 16 MiB, 200 000 refs. |
| Hostile tarball rules | Same unpack. Plus: one top directory; `path:` entries only are written; a link that leaves the `path:` directory is refused as a link that leaves the package. |
| Integrity | P2 (`ftree-sha512`, constant-time compare at each refetch). |
| No install script, no native addon | B1. |
| Timeouts, concurrency | 30 s connect, 300 s request. At most 4 advertisement requests and 2 archive requests at one time; the archives share the 2 tarball permits of npm. |
| Tokens never in logs, plans, errors, backups | Tokens are `Zeroizing` in the secret store (not in backups), no `Debug` print; specs refuse credentials (S1); `resolved` holds no token and is never printed; a redirect URL with a signed query (GitHub's codeload `?token=`) is never stored, logged or put in an error (errors name the forge host and the repo only). |
| Budgets of the resolve | Git rows count in the 2 000 names / 10 000 rows; at most 64 distinct repos in one resolve (`git_too_many`). |

## 7. Monorepos and names

**Decision M1 — `::path:<subdir>`** (npm-package-arg's `gitSubdir`): a relative path, the part rules of the unpack
(no `..`, no empty part, ≤ 1024 bytes, ≤ 64 parts). The package is the tree below it; it must hold `package.json`.
Not found: `git_path`. `workspace:` specs inside it stay `npm_spec_unsupported`, so most pnpm monorepos cannot install
until their author publishes ranges. Recorded in the README.

**Decision M2 — names.**
- The tree must have a `package.json` with a valid npm `name` and a semver `version` (`git_package_json`).
- Top level: the npm name is that `name`; the package name is the manifest name, as npm installs.
- A dependency: the key must equal the `package.json` name, else `git_name_mismatch`. npm allows a mismatch (the key
  wins); Ferrobase refuses it so a module path never differs from the package's own name. Cost if wrong: a few
  packages need their key fixed; relaxing later is additive.
- A git dependency that is a Ferrobase package is `npm_dependency_is_package`, as today.

## 8. Settings, CLI, source JSON, codes

New keys (secret store, as `packages.npmTokens`):

| Key | What it is |
|---|---|
| `packages.gitTokens` | A secret: one item per forge host, `<host>[:<port>]=<token>`. Env `FERROBASE_PACKAGES_GIT_TOKENS` (`,`-split). |
| `packages.gitHosts` | Items `<host>[:<port>]=<kind>`, kind `github-enterprise`, `gitlab`, `gitea`. A host given twice, or a built-in host, is `invalid_config`. Env `FERROBASE_PACKAGES_GIT_HOSTS`. |

`ferrobase config secret set packages.gitTokens --value-stdin` and `remove packages.gitTokens <host>` work as for
npm. Neither key is writable through the operator settings route (as `packages.npm*`).

`_packages.source` of an operator git package: `{"git": "<spec with no committish>", "ref": "<asked committish or
null>", "path": "<subdir or null>", "sha": "<40 hex>", "integrity": "ftree-sha512-..."}`. The plan JSON: each entry of
`npm.packages` gets `git: {spec, sha} | null`. Plans and `GET packages` never hold a token or a `resolved` URL.

Codes (new): `git_spec`, `git_spec_unsupported`, `git_url_credentials`, `git_host_unknown`, `git_not_tls`,
`git_refs`, `git_ref_not_found`, `git_ref_ambiguous`, `git_no_version`, `git_auth`, `git_not_found`,
`git_fetch_failed`, `git_too_large`, `git_too_many`, `git_archive_mismatch`, `git_integrity_mismatch`,
`git_package_json`, `git_name_mismatch`, `git_path`, `git_build_needed`. Warnings: `git_prepare_skipped`,
`git_submodules_skipped`, `git_lfs_pointer`. Reused: `tarball_entry`, `tarball_too_large`, `tarball_format`,
`not_an_upgrade`, `npm_peer_conflict`, `package_store_missing`, `operations_need_serve` (dev and test-server).
`npm_spec_unsupported` for git forms goes away from the README's subset list.

## 9. Tests (red first; no real network)

- A fake forge on a loopback port (beside `npm/fake.rs`): `info/refs` advertisements, archive endpoints of each kind,
  redirects (to another origin, to `http`, to a private address), 401/404, oversize bodies, a hostile archive, a pax
  SHA mismatch, a changed archive at refetch.
- Unit tests: spec grammar (every form, every refusal), pkt-line parser (truncated, oversize, bad length, peeled tags,
  symref), tree hash (order, links, stability across gzip changes), ref pick and `semver:` pick.
- Integration: install top level, a git dependency of a registry package, a git dependency of a git package,
  `path:`, upgrade/downgrade/auto, the start fill after a restore, `package fetch`, token per hop, tokens absent from
  logs/plan/errors/backup (grep the outputs for the token text).

## 10. What TinyCld and other lanes need

- TinyCld: nothing asked. `GET packages` gets a new `source` shape (`git`); a screen that shows the source must
  accept it. Report to TinyCld as an API fact after merge.
- remote-cli-2: its remote `package install` must pass git specs to the same parser and must not echo a token. No
  change to its plan beyond that.
- Lane D (settings routes): no change; `packages.git*` are not writable through the route, as `packages.npm*`.

## 11. Owner decisions (hard to reverse)

- **D1** Top-level `user/repo` stays a local path; the CLI needs `github:` (S2). Recommend: yes.
- **D2** Integrity of a git package = `ftree-sha512` of the unpacked tree, trust on first use (P2). Recommend: yes.
- **D3** Lock rows: version `<v>+git.<sha>`, no schema change (P3); or a new `git` column. Recommend: build part.
- **D4** Fetch by forge archive endpoints + smart-HTTP refs; no git binary, no packfile reader, no new crate; unknown
  hosts need `packages.gitHosts` (F1). Recommend: yes.
- **D5** A GitHub token for `github.com` also goes to `api.github.com` (the forge's API origin), never to another host
  (section 6). Recommend: yes (else the operator sets two items for one token).
- **D6** Scope: should `peerSources` (the npm name of a missing Ferrobase peer) also take a git spec? Not in the
  owner's words. Recommend: yes, in this PR (a peer that lives only on git otherwise cannot be found by the solver).

## 12. Changes from the opus security review (this section overrides sections 1-11)

- **R1 (blocker) `resolved` is canonical, not a fetch URL.** A git lock row stores
  `resolved = git+https://<host>[:<port>]/<o>/<r>#<sha40>[::path:<p>]` (no token, no signed query). Each fetch (plan,
  start fill, `package fetch`) builds the archive URL and the token from the parts with the settings in force then. A
  row goes to the git fetcher only by the strict integrity prefix `ftree-sha512-` (one value, no other item); today's
  `Integrity::parse` refuses that prefix (`npm_integrity_missing`), so an old binary fails closed. The npm
  `check_hop`, `is_registry_origin` and `npmTokens` never apply to a git row.
- **R2 (blocker) identity is not semver equality.** `NpmVersion` ignores build metadata, so `1.2.0+git.A == 1.2.0+git.B`.
  The resolver keys every lock row by `RowKey = Registry(NpmVersion) | Git {host, owner/repo, path, sha}`; the plan
  names each place that keys or sorts by `NpmVersion` today (`deps.rs` `lock_versions`, `chosen`, `insert_sorted`;
  `modules.rs` `package_dir`; the lock reuse) and changes it. The `version` column text keeps `<v>+git.<sha40>` so the
  PK `(name, version)` and module directory names stay unique (D3 unchanged).
- **R3 peers and pins.** A peer edge and a framework pin never take a git row; a git edge never takes a pin; a range
  edge never takes a git row.
- **R4 SSRF order.** The host check (`git_host_unknown`, a non-default port on a built-in forge) runs before the first
  request. `git+http` and an `http` hop are allowed only for a loopback origin that `packages.gitHosts` names. The
  two-client split by origin of `registry.rs` stays: only the exact configured origins (scheme, host, port) use the
  open client.
- **R5 token scope (D5 narrowed).** A hop gets a token only when its origin belongs to the forge of the start URL.
  The one cross-host pair is https `github.com:443` → `api.github.com:443`, one way. A redirect from any host to
  another forge's origin carries nothing.
- **R6 confused deputy.** By default a git edge below a registry row (a public npm package that names
  `github:victim/private` or an internal host) gets no token and may not use a `packages.gitHosts` private origin
  (`git_auth` / `git_host_unknown`). Only git specs of the operator's command and git edges below operator git rows
  use tokens. The plan lists each git fetch with `token: true|false`. **Owner decision D7** (recommend this default;
  the cost is that a public npm package with a private git dependency fails to install).
- **R7 stranger refs.** `refs/pull/`, `refs/merge-requests/`, `refs/remotes/` are `git_spec_unsupported`. A `<sha40>`
  that is not the tip of an advertised ref gets the warning `git_sha_unadvertised` (GitHub serves fork commits under
  the parent's URL).
- **R8 URL parts.** Every `git+https` path is parsed into owner/repo (or gitlab groups + repo) with the S1 grammar; a
  percent-escape is `git_spec`. Every API URL is built only from validated parts; an advertised SHA passes the
  `sha40` grammar before it goes into a URL.
- **R9 pkt-line refusals** (`git_refs`): length `0001`-`0003`, a non-hex length, a non-hex or upper-case SHA, two SHAs
  for one ref, a peeled line with no tag before it, more than one `symref=HEAD`, a symref to a ref not listed, a
  content type other than `application/x-git-upload-pack-advertisement`. No `Git-Protocol` header. The body is read as
  a stream with the cap. An error never echoes an advertised ref name.
- **R10 archive binding fails closed.** `comment=<sha>` in the pax global header is required for each forge kind that
  the plan step confirms writes it (expected: GitHub, GitLab, Gitea); missing or different is `git_archive_mismatch`.
  The unpack checks that every entry has the same first part (new code; `tarball.rs` does not check it today) and
  reads the `g` header (new code).
- **R11 TOFU point and hash encoding.** Trust is taken at plan time, from the archive that the plan read for
  `package.json`; the apply must give that value. The hash is computed from the bytes as they are written to `tmp/`,
  then compared, then renamed. Encoding: paths relative to `path:` as UTF-8 bytes, `<len>` in decimal ASCII, each
  file digest as 128 lower-case hex.
- **R12 moved tags.** `upgrades.auto` never takes an equal version with a new SHA. A manual upgrade where a tag moved
  gives the warning `git_tag_moved`.
- **R13 limits.** One resolve has a wall-clock budget of 600 s for its git work (`git_too_large`, "the git fetches
  took longer than 600 s"). The archive stays held in memory as npm tarballs (2 permits × `maxUnpackedMb`).
- **R14 durability.** A force-push with GC, a deleted repo or a revoked token makes the start after a restore stop
  with `package_store_missing` (fail closed). The README says so and tells operators to run `package fetch` on a new
  machine and to keep tags.
- **R15 log test.** The token test also runs at `trace` (reqwest/hyper) and greps for the codeload `?token=` URL.
- **R16 case.** For github and bitbucket, owner and repo are compared after ASCII lower case for reuse and identity;
  the canonical `resolved` holds the lower-case form.
- New codes from this section: `git_sha_unadvertised`, `git_tag_moved` (warnings).

## 13. Owner rulings at the gate (2026-12-31; this section overrides sections 1-12)

- D1, D2, D4, D5, D6, D7: approved as recommended (D5 as narrowed by R5, D7 as R6).
- **D3 changed.** The version stays a clean npm version (the `version` of the tree's `package.json`); no `+git.` part
  anywhere. `_package_lock` gets one more column, edited in place (Ferrobase is not released: no upgrade path, no
  backfill, no reader of the old form):
  `git TEXT NOT NULL DEFAULT ''` — `''` for a registry row; for a git row the canonical identity
  `<host>[:<port>]/<owner>/<repo>#<sha40>[::path:<p>]` (owner/repo lower case for github and bitbucket, R16).
  The primary key becomes `(name, version, git)`. `resolved` of a git row is the canonical spec `git+https://<git>`
  (R1). `LockRow` gets `git: Option<GitIdentity>`.
- **R2 with the column.** The key of each row is `RowKey::Registry(NpmVersion)` (git = `''`) or
  `RowKey::Git(GitIdentity {host, repo, path, sha})`. Every map, set and sort of the resolver, the lock reuse, the
  module tree and the trim keys by `RowKey`, never by `NpmVersion` alone. Two git rows of one npm version and two
  SHAs are two keys; a git row and a registry row of one npm version are two keys. Edge JSON of a git edge:
  `{"range":"<spec text>","to":"<version>","git":"<identity>"}`; a registry edge has no `git` field.
- **Module tree.** A git row's directory is `modules/<name>@<version>-git-<first 16 hex of sha512(identity)>/`, so it
  never equals a registry directory or another git row's directory.
- **Lock checks.** `npm_lock_duplicate` is two rows with one `(name, version, git)`; `npm_lock_edge` is an edge whose
  `(to, git)` names no row.
