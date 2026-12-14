# JS Runtime Part 3c-1: Registries Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The core (and each Rust package of the server, such as a later mail or dav package) declares named registries; server code gives entries to them at load with `registries.provide(name, value)`; a consumer in Rust reads the data entries of the current generation (`Pool::registry_data`) or calls the function entries (`Pool::call_registry`) as top-level calls of a new class `Class::Registry` on the shared threads.

**Architecture:** `ferrobase-js` gets a module `registries.rs`: the declaration (`RegistryDecl`), the catalogue (`Catalogue`, a value that the embedder gives in `PoolSettings::registries`, empty by default, so the core names no package), the checks of the catalogue, the test registries (feature `test-support`), and the consumer side (`registry_data`, `call_registry`). A `registries.provide` call is a registration of the table of 3a (`RegistrationKind::Registry`) that travels in the existing fields `name`, `payload` and `spec` of the raw record, so the table hash and `registration_differs` cover it with no change. `Registrations` gets the entries by registry; a refused entry is a new `LoadError::Registry` with the codes `unknown_registry`, `registry_conflict` and `registry_value`. A function entry runs as a `TopCall` on a place of `Class::Registry` (a quarter of the places, inside the half that route calls use), on the generation that was current when the consumer called, with the JS context `{ registry, entry, user, db, as }` and a result that the JS half copies (own data properties only) into a wrapper that Rust reads as untrusted JSON and checks against the declaration.

**Tech Stack:** Rust (edition 2024, workspace `rust-version` 1.97), `rquickjs` (the JS of `ferrobase:server`), `serde_json`, `tokio`, `tracing`; TypeScript (`client/src/server.d.ts` and its tsc fixture test).

**Spec:** `docs/specs/2026-12-14-js-3c-registries-listeners-design.md`, section 6 (binding), with sections 10 (the codes of registries), 11 (test rules), 13 (rulings 2 to 5) and 16 (the rows of `ferrobase-js` and `client` for 3c-1). Approved by the owner on 2026-12-14; 3c-2 and 3c-3 are deferred by the owner, so this plan does not touch listeners. An executor also reads `docs/specs/2026-12-06-js-runtime-3-design.md`, sections 7.1 to 7.6 (the pool, places, generations), 12.2 (spans) and 22 (the rulings of 3b, and 22.2: the rules for requests from JS). Facts: `docs/plans/2026-12-14-js-3c1-registries-facts.md` (cited as "fact F<n>"). The model of form: `docs/plans/2026-12-14-services-1e-push.md`.

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`. Spec rulings 2 to 5 apply; these add the details of the plan.

1. Ruling: the catalogue is a value that the embedder gives, `PoolSettings::registries: Catalogue`, made with `Catalogue::new(&[RegistryDecl])`, which checks each declaration (the name rule, one name one time, the limit). `ferrobase-js` declares no registry of the product. A Rust package of the server (a later mail or dav package) exports its `RegistryDecl` constants and the binary adds them to the catalogue that it gives to the pool; 3c-1 gives `Catalogue::empty()`. With the feature `test-support`, `ferrobase_js::registries::test_registries::catalogue()` gives the test registries — the owner's instruction of 2026-12-14 ("keep the catalogue open for a Rust package to declare its registries; the core never names a package"); spec 6.2 said "a static list in the binary", and a value that the binary builds is that list — the first package must add its constants to the binary's list (one line).
2. Ruling: a `registries.provide` record uses the existing fields of the raw record: `name` is the registry name (bound 64 bytes, the bound of a registry name), `payload` is the JSON text of a data value (bound `MAX_JOB_PAYLOAD`, 256 KiB), `spec` is the fault that the JS half found in a data value (`"<path>: <why>"`, at most 200 UTF-16 units), `function` is true for a function entry. So `canonical` (one new arm for the kind) and `same_table` (no change) cover each part of an entry (fact F6) — one record format, one hash — a data value is at most 256 KiB of JSON (`registry_value` above it).
3. Ruling: a refused entry is `LoadError::Registry { refusal, message, position }`, with `RegistryRefusal::{Unknown, Conflict, Value}` and the codes `unknown_registry`, `registry_conflict`, `registry_value` (spec section 10). A name that is not a text or is longer than 64 bytes is `unknown_registry`. A function given to a data registry, and a value that is not a function given to a function registry, are `registry_value` — spec 6.3 — none known.
4. Ruling: the test registries are `test.greeters` (function, `Many`, input `{ name }`, result exactly `{ greeting: <text of 1 to 256 bytes> }`, limit 10 s), `test.labels` (data, `Many`, an array of 1 to 16 texts of 1 to 64 bytes) and a third one, `test.theme` (data, `One`, a text of 1 to 64 bytes): spec test 1 needs a registry of cardinality `One`, and the spec names none — a third test registry is cheaper than a change of the cardinality of one that the spec names — none.
5. Ruling: registry calls hold at most `PoolSettings::registry_calls` places (default a quarter of the places of the shared threads, at least 1), and route calls and registry calls **together** hold at most `route_calls` places. So `after` runs keep the other half (3b ruling 12 stays true, as spec 8.5 says for listeners) — spec 6.4 sets the quarter and is silent on the sum — under a flood of routes a registry entry waits up to 5 s and gets `server_busy`.
6. Ruling: 3c-1 adds no flag and no key. `registry_calls` and `registry_wait` (default 5 s) are fields of `PoolSettings`; the binary sets the quarter and 5 s in `ServerCodeSettings::pool`. The flags `--registry-calls` and `--registry-wait-ms` of spec 6.4, and their keys, come with the first consumer — with no consumer no call is made, so a flag would set a cap that nothing uses — the first consumer adds two flags and two keys.
7. Ruling: `Pool::call_registry` runs the function entries **one after the other**, in registration order; each entry has its own wait for a place and its own limit, and gives one `EntryOutcome` (`Answered`, `Busy`, `Invalid`, `Failed`). The call takes a hold on the generation that is current when it starts (as `find_route` does, fact F11) and runs each entry on a place of that generation, so a swap during the call never mixes two tables — one place at a time for one consumer call; a table that cannot change under the call — a registry with many slow entries answers in the sum of their times.
8. Ruling: `Pool::generation_changed()` of spec 6.4 is the existing `Pool::swapped()` (fact F12): a watch of the generation number, sent after the new generation is current. No second function — one watch, already tested with cron — a consumer reads `registry_data` again after each change, also a change that kept the same entries.
9. Ruling: the JS half copies a data value and a result with one function, `registryCopy`: into objects and arrays with no prototype, reading own data properties only (an accessor is a fault, a hole of an array is a fault), with the faults of the strict writer (`undefined`, a function, a symbol, a `bigint`, a number that is not finite, an object that is not plain, a depth over 64, a cycle), each with its path (`$`, `$.a`, `$[2]`). A result `undefined` is `null` — 3b section 22.2 and the constraint "results from JS read as untrusted JSON (own data properties)" — a class instance is a fault, not a plain object.
10. Ruling: the JS half answers a registry call with a wrapper that it makes itself: `{"value": <copy>}` or `{"fault": {"path", "why"}}`. Rust reads the wrapper as untrusted JSON (exactly one member), a text longer than `MAX_REGISTRY_RESULT_BYTES` (1 MiB) is a fault, and the value must pass the check of the declaration. Each fault is `EntryOutcome::Invalid` with the `warn` line `registry_result_invalid` — spec 6.4 — a result over 1 MiB is invalid.
11. Ruling: the context of a function entry is `(input, ctx)` with `ctx` = `{ registry, entry, user, db, as }`, frozen: `db` is the global `db` (full authority), `user` is the caller (`Caller` with the session values, or `null`), `as` is `db.as(user)` or `null`. `log`, `kv`, `jobs.enqueue`, `fetch`, `mail`, `push`, `files` and the timers are the module exports, which work in a registry call as in an `after` run (fact F22). The caller is also `Origin::caller`, so each write of the entry names it — spec 6.4 ("as an after hook has") — none.
12. Ruling: the span is `debug_span!("ferrobase.registry", package, kind = "registry", registry, entry, request_id = "", user.id, build_id, duration_us, outcome, reason)`, where `entry` is the place of the entry among the entries of its registry (0 first). A failed entry writes one `error` line `registry_entry_failed` (with `registry`, `entry`, `outcome`, `reason`, `detail` and the mapped `stack`), an invalid result one `warn` line `registry_result_invalid` (with `registry`, `entry`, `path`, `why`), and an entry with no place one `warn` line `registry_busy` — spec 6.4 and 3a section 12.2; the busy line is new — a busy deployment logs one line for each entry that found no place.
13. Ruling: a test sets the limit of a registry with `Pool::set_registry_limit_for_tests(name, limit)` (feature `test-support`); else the limit is `RegistryDecl::limit`. `Catalogue::new` refuses a function registry with a limit of zero or above `MAX_REGISTRY_LIMIT` (10 s, the call limit of 3a) and a data registry with a limit that is not zero — spec 6.2 ("at most the call limit of 3a, 10 s") and spec 11 (a zero limit and a one-hour twin) — none.
14. Ruling: a consumer that asks a registry that the catalogue has not (`RegistryError::Unknown`), or that calls a data registry or reads a function registry (`RegistryError::Form`), gets an error, not an empty list. A registry of the catalogue with no entry gives an empty list — a fault of the consumer's code must show at once — none.
15. Ruling: spec test 7 ("a load that chooses its entries by `Math.random()`") is written with `crypto.randomUUID()` in the value, as the tests of 3a and 3b do (fact F7): two loads always differ, so the outcome is not random — the test rules ban random input — none.
16. Ruling: `server.d.ts` gets `Registries` (empty), `RegistryContext`, `RegistryFunction<I, R>` and `registries`. A Rust package adds its members to `Registries` in its own declaration file by interface merging; the types of the test registries are not declared (they exist only in Rust tests) — spec 6.3 — none.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-3c`, on the branch that the controller names (made from `js-3c-design`, which holds the spec and this plan). Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or another worktree. Start no container.
- Edit files only with the Edit and Write tools, or with `cargo fmt` (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. A command below that shows `cargo …` alone runs with this environment. No task needs the network.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: when a new name does not exist yet, the task first adds the name with a body that gives a wrong answer (an empty value, `false`, `None`, an empty list, `Err(..)` of the wrong kind; `todo!()` is not permitted), sees the assertion fail, and then writes the code.
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (60 s, a failure path only; fact F26). A test waits on an event: an answer, a gate that the test opens (`__test.wait(name)` and `Pool::open_for_tests`), a count of the pool (`wait_for`), a watch, a log line. A time limit is tested with a limit of zero (the cut) and a twin of one hour (no cut), on a held `TestTimer` (fact F27). No random test input: a random value of the runtime (`crypto.randomUUID()`) is used only where any two values differ (ruling 15). Each task states these rules again in its line "Test rules".
- **Log captures in tests.** A test that reads log lines uses `support::collect_events()` with `tokio_runtime_with` (fact F26) and asserts only lines of its own pool.
- A check that passes because a step did not run is a failed check. A test that reads a list asserts its length. A test of "X never happens" has a twin that sees X happen without the fault.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()`, no `unreachable!()` and no `#[allow]` on a production path (tests may use them). No `unsafe`. Each public item has a doc comment. A lock that can be poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`.
- **SQL text is never built from a variable.** This plan writes no SQL.
- **Every JS→Rust request is built from null-prototype objects**, serialized with the captured `JSONStringify` (3b section 22.2). The registration record already is (fact F4); the result wrapper of a registry call is made of null-prototype objects (ruling 10).
- **Results from JS are read as untrusted JSON**: the JS half copies own data properties only (ruling 9), and Rust parses the text again, checks its form and its size, and checks the value with the declaration (ruling 10). Rust never trusts a name, an index or a path that JS sends: the entry to call comes from the table of the generation (fact F16), and a text of server code in a message or a log field is escaped (`escape_control`).
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its step "Run"; never the whole workspace); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase-js/test-support -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings` (this catches an import that only `test-support` uses). A task that changed `client/` also runs `pnpm --dir client typecheck` and `pnpm --dir client exec vitest run tests/server-types.test.ts`.
- **Full suites only at the end of the plan** (Task 5), run by the controller. A task runs its targeted tests.
- **Known-breakable files.** `crates/ferrobase-js/tests/load.rs` (the export count, fact F23), `client/tests/server-types.test.ts` (the fixture list, fact F24), `crates/ferrobase/src/server_code_settings.rs` (the full literal of `PoolSettings`, fact F9), the route tests of `crates/ferrobase-js/tests/route_calls.rs` (the cap of route calls, ruling 5).
- No backward compatibility and no upgrade path: the product is not live.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** A task marked **[Security]** is reviewed (on the strongest model) after the task and before the next task starts. The implementer lists in the commit message body each check of the task that stops an attack or a leak, with the test that holds it.
- A task that finds an interface of an earlier task wrong stops and reports. It does not change the interface alone.

## Review Focus

1. **A swap while a consumer's call runs** (entry 0 waits at a gate, the bundle is swapped, the gate opens). Entry 1 is the entry of the old table, the outcomes are those of the old code, and the next call runs the new code; no entry of the new table runs inside the old call. [Task 4: E6]
2. **A result that app code shapes with the prototype or with accessors** (`Object.prototype.toJSON`, a getter on the result, a class instance). The pollution has no effect on the copy, a getter is `Invalid` at its path, and a plain result passes. [Task 4: E2]
3. **A data value that is not JSON** (a function inside, a getter, a cycle, a hole, `NaN`), or a name with control characters. The bundle is refused with `registry_value` and the path of the fault, or `unknown_registry`, and the message escapes the text of server code. [Task 2: L3, L4]
4. **Many registry calls at one time** (a consumer in a loop). They hold at most `registry_calls` places, route calls and registry calls together hold at most `route_calls`, and an `after` run still gets a place. [Task 3: P2, P3]
5. **An entry that throws, loops or returns too much** while another entry of the same registry is good. The good entry still answers; the bad one is one `Failed` or `Invalid` outcome with one log line; a loop is cut at the limit, and the thread serves the next call. [Task 3: P1; Task 4: E1, E3]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-js/src/registries.rs`, `crates/ferrobase-js/tests/registries_catalogue.rs` | `crates/ferrobase-js/src/lib.rs` |
| 2 | `crates/ferrobase-js/tests/registries_load.rs`, `client/tests/fixtures/server/server/bad-registry.ts` | `crates/ferrobase-js/src/{table.rs,error.rs,engine.rs,pool.rs,registries.rs,server_module.js,lib.rs}`, `crates/ferrobase-js/tests/load.rs`, `crates/ferrobase/src/server_code_settings.rs`, `client/src/server.d.ts`, `client/tests/server-types.test.ts`, `client/tests/fixtures/server/server/good.ts` |
| 3 | `crates/ferrobase-js/tests/registries_call.rs` | `crates/ferrobase-js/src/{registries.rs,shared.rs,call.rs,pool.rs,server_module.js,lib.rs}`, `crates/ferrobase/src/server_code_settings.rs` |
| 4 | | `crates/ferrobase-js/src/{registries.rs,pool.rs}`, `crates/ferrobase-js/tests/registries_call.rs` |
| 5 | | `README.md`, `docs/specs/2026-12-14-js-3c-registries-listeners-design.md`, `docs/specs/2026-11-30-ferrobase-design.md` |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `ferrobase_js::registries::{RegistryDecl, RegistryForm, Cardinality, ValueFault, ValueCheck, Catalogue, CatalogueError, registry_name_ok, MAX_REGISTRY_NAME_BYTES, MAX_REGISTRY_LIMIT, MAX_REGISTRY_VALUE_BYTES, MAX_REGISTRY_RESULT_BYTES}`, `test_registries::{GREETERS, LABELS, THEME, catalogue}` | Task 1 | 2, 3, 4 |
| `RegistrationKind::Registry`, `Registration::registry`, `RegistryEntry`, `Registrations::registries`, `Registrations::check_with`, `LoadError::Registry`, `RegistryRefusal`, `PoolSettings::registries`, `Pool::registry_data`, `RegistryError`, the JS `registries.provide` and `registryCopy`, the types `Registries`, `RegistryContext`, `RegistryFunction` | Task 2 | 3, 4, 5 |
| `Class::Registry`, `TopTarget::Registry`, `CallTarget::Registry`, `PoolSettings::{registry_calls, registry_wait, quarter_of_the_places}`, `Pool::call_registry`, `EntryOutcome`, `Pool::hold_current`, the JS `runRegistry` | Task 3 | 4, 5 |
| `Pool::set_registry_limit_for_tests`, the span `ferrobase.registry`, the log lines `registry_entry_failed`, `registry_result_invalid`, `registry_busy` | Task 4 | 5 |

---

### Task 1: The declaration and the catalogue

**Files:**
- Create: `crates/ferrobase-js/src/registries.rs`, `crates/ferrobase-js/tests/registries_catalogue.rs`
- Modify: `crates/ferrobase-js/src/lib.rs` (`pub mod registries;` and the re-exports)

**Interfaces:**
- Consumes: nothing of this plan.
- Produces:

```rust
// crates/ferrobase-js/src/registries.rs
pub const MAX_REGISTRY_NAME_BYTES: usize = 64;
pub const MAX_REGISTRY_LIMIT: Duration = Duration::from_secs(10);
pub const MAX_REGISTRY_VALUE_BYTES: usize = ferrobase_data::MAX_JOB_PAYLOAD;
pub const MAX_REGISTRY_RESULT_BYTES: usize = 1024 * 1024;
pub enum RegistryForm { Data, Function }                    // Debug, Clone, Copy, PartialEq, Eq
pub enum Cardinality { Many, One }                          // Debug, Clone, Copy, PartialEq, Eq
pub struct ValueFault { pub path: String, pub why: String } // Debug, Clone, PartialEq, Eq
impl ValueFault { pub fn new(path: impl Into<String>, why: impl Into<String>) -> ValueFault }
pub type ValueCheck = fn(&serde_json::Value) -> Result<(), ValueFault>;
pub struct RegistryDecl { pub name: &'static str, pub form: RegistryForm, pub cardinality: Cardinality,
                          pub check: ValueCheck, pub limit: Duration, pub failure: &'static str } // Debug, Clone, Copy
pub struct Catalogue { /* Arc<[RegistryDecl]> */ }          // Debug, Clone; Default = empty
impl Catalogue {
    pub fn empty() -> Catalogue;
    pub fn new(decls: &[RegistryDecl]) -> Result<Catalogue, CatalogueError>;
    pub fn find(&self, name: &str) -> Option<&RegistryDecl>;
    pub fn decls(&self) -> &[RegistryDecl];
}
pub enum CatalogueError { Name(String), Twice(String), Limit(String) } // thiserror, Debug, Clone, PartialEq, Eq
pub fn registry_name_ok(name: &str) -> bool;
#[cfg(feature = "test-support")]
pub mod test_registries { pub const GREETERS: RegistryDecl; pub const LABELS: RegistryDecl; pub const THEME: RegistryDecl;
                          pub fn catalogue() -> Result<Catalogue, CatalogueError>; }
```

Test rules: no sleep, no time bound, no random input; the tests are pure functions.

- [ ] **Step 1: Add the module with wrong bodies**

Create `crates/ferrobase-js/src/registries.rs` with the types of "Produces", their doc comments, `registry_name_ok` that returns `false`, `Catalogue::new` that returns `Ok(Catalogue::empty())`, and test checks that return `Ok(())`. Add to `crates/ferrobase-js/src/lib.rs`, in the module list, `pub mod registries;`, and after the other `pub use` lines:

```rust
pub use registries::{Cardinality, Catalogue, CatalogueError, RegistryDecl, RegistryForm, ValueCheck, ValueFault};
```

- [ ] **Step 2: Write the failing tests**

Create `crates/ferrobase-js/tests/registries_catalogue.rs`:

```rust
//! The declarations and the catalogue of registries (plan 3c-1, Task 1): the name rule, one name one time, the limits,
//! and the checks of the test registries.
//!
//! Test rules: no sleep, no time bound, no random input; each test is a pure function.
use std::time::Duration;

use ferrobase_js::registries::{MAX_REGISTRY_LIMIT, registry_name_ok, test_registries};
use ferrobase_js::{Cardinality, Catalogue, CatalogueError, RegistryDecl, RegistryForm, ValueFault};
use serde_json::json;

fn any(_: &serde_json::Value) -> Result<(), ValueFault> {
    Ok(())
}

fn decl(name: &'static str, form: RegistryForm, limit: Duration) -> RegistryDecl {
    RegistryDecl { name, form, cardinality: Cardinality::Many, check: any, limit, failure: "a test" }
}

/// C1.
#[test]
fn the_test_registries_make_a_catalogue() {
    let catalogue = test_registries::catalogue().unwrap();
    let names: Vec<&str> = catalogue.decls().iter().map(|decl| decl.name).collect();
    assert_eq!(names, ["test.greeters", "test.labels", "test.theme"]);
    assert_eq!(catalogue.find("test.greeters").map(|decl| decl.form), Some(RegistryForm::Function));
    assert_eq!(catalogue.find("test.theme").map(|decl| decl.cardinality), Some(Cardinality::One));
    assert!(catalogue.find("test.nothing").is_none());
    assert!(Catalogue::empty().decls().is_empty());
    assert!(Catalogue::default().find("test.greeters").is_none());
}

/// C2.
#[test]
fn a_registry_name_has_dotted_lower_case_parts() {
    let longest = format!("a{}", "b".repeat(63));
    for good in ["a", "mail.accepts", "dav.access", "a1.b2.c3", longest.as_str()] {
        assert!(registry_name_ok(good), "{good}");
        assert!(Catalogue::new(&[decl(Box::leak(good.to_string().into_boxed_str()), RegistryForm::Data, Duration::ZERO)]).is_ok(), "{good}");
    }
    let too_long = format!("a{}", "b".repeat(64));
    for bad in ["", "Mail", "a..b", ".a", "a.", "1a", "a-b", "a_b", "a.B", too_long.as_str()] {
        assert!(!registry_name_ok(bad), "{bad}");
        let leaked: &'static str = Box::leak(bad.to_string().into_boxed_str());
        assert_eq!(Catalogue::new(&[decl(leaked, RegistryForm::Data, Duration::ZERO)]).unwrap_err(), CatalogueError::Name(bad.to_string()));
    }
}

/// C3.
#[test]
fn a_name_is_declared_one_time_and_each_limit_is_in_its_range() {
    let twice = [decl("a.b", RegistryForm::Data, Duration::ZERO), decl("a.b", RegistryForm::Function, Duration::from_secs(1))];
    assert_eq!(Catalogue::new(&twice).unwrap_err(), CatalogueError::Twice("a.b".to_string()));
    for (form, limit) in [
        (RegistryForm::Data, Duration::from_secs(1)),
        (RegistryForm::Function, Duration::ZERO),
        (RegistryForm::Function, MAX_REGISTRY_LIMIT + Duration::from_millis(1)),
    ] {
        assert_eq!(Catalogue::new(&[decl("a.b", form, limit)]).unwrap_err(), CatalogueError::Limit("a.b".to_string()), "{form:?} {limit:?}");
    }
    assert!(Catalogue::new(&[decl("a.b", RegistryForm::Function, MAX_REGISTRY_LIMIT)]).is_ok());
}

/// C4.
#[test]
fn the_checks_of_the_test_registries_name_the_path_of_a_fault() {
    let fault = |path: &str, why: &str| Err(ValueFault::new(path, why));
    let greeting = test_registries::GREETERS.check;
    assert_eq!(greeting(&json!({ "greeting": "hi" })), Ok(()));
    assert_eq!(greeting(&json!("hi")), fault("$", "is not an object"));
    assert_eq!(greeting(&json!({ "greeting": "" })), fault("$.greeting", "is not a text of 1 to 256 bytes"));
    assert_eq!(greeting(&json!({ "greeting": "x".repeat(257) })), fault("$.greeting", "is not a text of 1 to 256 bytes"));
    assert_eq!(greeting(&json!({ "greeting": "hi", "extra": 1 })), fault("$.extra", "is not a member of a greeting"));
    let labels = test_registries::LABELS.check;
    assert_eq!(labels(&json!(["a", "b"])), Ok(()));
    assert_eq!(labels(&json!([])), fault("$", "is not an array of 1 to 16 texts"));
    assert_eq!(labels(&json!(vec!["a"; 17])), fault("$", "is not an array of 1 to 16 texts"));
    assert_eq!(labels(&json!(["a", 2])), fault("$[1]", "is not a text of 1 to 64 bytes"));
    let theme = test_registries::THEME.check;
    assert_eq!(theme(&json!("dark")), Ok(()));
    assert_eq!(theme(&json!(["dark"])), fault("$", "is not a text of 1 to 64 bytes"));
}
```

- [ ] **Step 3: Run the tests to see them fail**

Run: `cargo test -p ferrobase-js --test registries_catalogue`
Expected: FAIL on assertions (`registry_name_ok` is false for `a`; the catalogue is empty; the checks accept everything).

- [ ] **Step 4: Write the code**

Replace the bodies in `crates/ferrobase-js/src/registries.rs`:

```rust
//! The registries of the core (docs/specs/2026-12-14-js-3c-registries-listeners-design.md, section 6).
//!
//! A registry is a named extension point that Rust declares with a [`RegistryDecl`]. Server code gives entries to it while
//! its entry module loads (`registries.provide`). This crate declares no registry: the embedder gives the [`Catalogue`]
//! in `PoolSettings::registries`, with the declarations of each Rust package of the server that it holds, so no package
//! name is in the core. A consumer reads the data entries (`Pool::registry_data`) or calls the function entries
//! (`Pool::call_registry`).
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

/// The longest registry name, in bytes.
pub const MAX_REGISTRY_NAME_BYTES: usize = 64;

/// The largest time limit of a function registry: the call limit of part 3a.
pub const MAX_REGISTRY_LIMIT: Duration = Duration::from_secs(10);

/// The longest JSON text of a data value: the limit of a job payload.
pub const MAX_REGISTRY_VALUE_BYTES: usize = ferrobase_data::MAX_JOB_PAYLOAD;

/// The longest JSON text of the result of a function entry.
pub const MAX_REGISTRY_RESULT_BYTES: usize = 1024 * 1024;

/// The form of the entries of a registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryForm {
    /// An entry is a JSON value, read one time at load. It is never called.
    Data,
    /// An entry is a function, which the core calls as a top-level call on a shared thread.
    Function,
}

/// How many entries a registry takes from one package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cardinality {
    /// Any number of entries.
    Many,
    /// At most one entry; a second one refuses the bundle (`registry_conflict`).
    One,
}

/// Where a value fails the check of its registry, and why. `path` is `$` for the value, `$.name` for a member and
/// `$[2]` for an item. The texts can hold text of server code: a message escapes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueFault {
    /// The path of the part that fails.
    pub path: String,
    /// Why it fails.
    pub why: String,
}

impl ValueFault {
    /// A fault at `path`.
    pub fn new(path: impl Into<String>, why: impl Into<String>) -> ValueFault {
        ValueFault { path: path.into(), why: why.into() }
    }
}

/// The check of a value of a registry: a data value, or the result of a function entry.
pub type ValueCheck = fn(&Value) -> Result<(), ValueFault>;

/// One registry, as a part of the core or a Rust package of the server declares it.
#[derive(Debug, Clone, Copy)]
pub struct RegistryDecl {
    /// The name: [`registry_name_ok`]. It names what the registry is, never a package of an app.
    pub name: &'static str,
    /// Data or function.
    pub form: RegistryForm,
    /// Many entries, or one.
    pub cardinality: Cardinality,
    /// The check of a data value (`Data`) or of a result (`Function`).
    pub check: ValueCheck,
    /// The time limit of one call of a function entry, at most [`MAX_REGISTRY_LIMIT`]; zero for a data registry.
    pub limit: Duration,
    /// What a failed entry means to the consumer, for the docs.
    pub failure: &'static str,
}

/// Why a list of declarations is not a catalogue.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CatalogueError {
    /// The name does not match `[a-z][a-z0-9]*(\.[a-z][a-z0-9]*)*` or is longer than 64 bytes.
    #[error("the registry name `{0}` is not valid: use 1 to 64 bytes of `[a-z][a-z0-9]*(.[a-z][a-z0-9]*)*`")]
    Name(String),
    /// Two declarations have the same name.
    #[error("the registry `{0}` is declared two times")]
    Twice(String),
    /// A function registry has a limit of zero or above 10 s, or a data registry has a limit.
    #[error("the registry `{0}` has a limit out of its range: a function registry has 1 ns to 10 s, a data registry zero")]
    Limit(String),
}

/// The registries that a pool knows: the declarations that the embedder gives (`PoolSettings::registries`).
#[derive(Debug, Clone)]
pub struct Catalogue {
    decls: Arc<[RegistryDecl]>,
}

impl Default for Catalogue {
    fn default() -> Catalogue {
        Catalogue::empty()
    }
}

impl Catalogue {
    /// A catalogue with no registry: each `registries.provide` refuses the bundle (`unknown_registry`).
    #[must_use]
    pub fn empty() -> Catalogue {
        Catalogue { decls: Arc::from(Vec::new()) }
    }

    /// The catalogue of `decls`, in their order.
    ///
    /// # Errors
    ///
    /// The first declaration with a name that is not valid, a name that an earlier one has, or a limit out of its range.
    pub fn new(decls: &[RegistryDecl]) -> Result<Catalogue, CatalogueError> {
        for (at, decl) in decls.iter().enumerate() {
            if !registry_name_ok(decl.name) {
                return Err(CatalogueError::Name(decl.name.to_string()));
            }
            if decls[..at].iter().any(|other| other.name == decl.name) {
                return Err(CatalogueError::Twice(decl.name.to_string()));
            }
            let limit_ok = match decl.form {
                RegistryForm::Data => decl.limit.is_zero(),
                RegistryForm::Function => !decl.limit.is_zero() && decl.limit <= MAX_REGISTRY_LIMIT,
            };
            if !limit_ok {
                return Err(CatalogueError::Limit(decl.name.to_string()));
            }
        }
        Ok(Catalogue { decls: Arc::from(decls.to_vec()) })
    }

    /// The declaration of the registry `name`.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&RegistryDecl> {
        self.decls.iter().find(|decl| decl.name == name)
    }

    /// Each declaration, in the order of `new`.
    #[must_use]
    pub fn decls(&self) -> &[RegistryDecl] {
        &self.decls
    }
}

/// True when `name` matches `[a-z][a-z0-9]*(\.[a-z][a-z0-9]*)*` and has at most [`MAX_REGISTRY_NAME_BYTES`].
#[must_use]
pub fn registry_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_REGISTRY_NAME_BYTES
        && name.split('.').all(|part| {
            let mut characters = part.chars();
            matches!(characters.next(), Some('a'..='z')) && characters.all(|c| matches!(c, 'a'..='z' | '0'..='9'))
        })
}

/// The registries of the tests of this crate and of the binary (feature `test-support`). No product build has them.
#[cfg(feature = "test-support")]
pub mod test_registries {
    use std::time::Duration;

    use serde_json::Value;

    use super::{Cardinality, Catalogue, CatalogueError, RegistryDecl, RegistryForm, ValueFault};

    /// A function registry: the input is `{ name }`, the result exactly `{ greeting: <text of 1 to 256 bytes> }`.
    pub const GREETERS: RegistryDecl = RegistryDecl {
        name: "test.greeters",
        form: RegistryForm::Function,
        cardinality: Cardinality::Many,
        check: greeting,
        limit: Duration::from_secs(10),
        failure: "the consumer of a test leaves out the greeting of a failed entry",
    };

    /// A data registry: an array of 1 to 16 texts of 1 to 64 bytes.
    pub const LABELS: RegistryDecl = RegistryDecl {
        name: "test.labels",
        form: RegistryForm::Data,
        cardinality: Cardinality::Many,
        check: labels,
        limit: Duration::ZERO,
        failure: "a data entry is never called",
    };

    /// A data registry of one entry: a text of 1 to 64 bytes.
    pub const THEME: RegistryDecl = RegistryDecl {
        name: "test.theme",
        form: RegistryForm::Data,
        cardinality: Cardinality::One,
        check: theme,
        limit: Duration::ZERO,
        failure: "a data entry is never called",
    };

    /// The catalogue of the three test registries.
    ///
    /// # Errors
    ///
    /// None for these declarations; the type is the one of `Catalogue::new`.
    pub fn catalogue() -> Result<Catalogue, CatalogueError> {
        Catalogue::new(&[GREETERS, LABELS, THEME])
    }

    fn text_of(value: &Value, most: usize) -> bool {
        value.as_str().is_some_and(|text| !text.is_empty() && text.len() <= most)
    }

    fn greeting(value: &Value) -> Result<(), ValueFault> {
        let Some(object) = value.as_object() else {
            return Err(ValueFault::new("$", "is not an object"));
        };
        if let Some(key) = object.keys().find(|key| key.as_str() != "greeting") {
            return Err(ValueFault::new(format!("$.{key}"), "is not a member of a greeting"));
        }
        match object.get("greeting") {
            Some(text) if text_of(text, 256) => Ok(()),
            _ => Err(ValueFault::new("$.greeting", "is not a text of 1 to 256 bytes")),
        }
    }

    fn labels(value: &Value) -> Result<(), ValueFault> {
        let Some(items) = value.as_array().filter(|items| (1..=16).contains(&items.len())) else {
            return Err(ValueFault::new("$", "is not an array of 1 to 16 texts"));
        };
        match items.iter().position(|item| !text_of(item, 64)) {
            Some(at) => Err(ValueFault::new(format!("$[{at}]"), "is not a text of 1 to 64 bytes")),
            None => Ok(()),
        }
    }

    fn theme(value: &Value) -> Result<(), ValueFault> {
        if text_of(value, 64) { Ok(()) } else { Err(ValueFault::new("$", "is not a text of 1 to 64 bytes")) }
    }
}
```

- [ ] **Step 5: Run the tests to see them pass**

Run: `cargo test -p ferrobase-js --test registries_catalogue`
Expected: PASS (4 tests).

- [ ] **Step 6: Run the checks of the task**

Run the last commands of the Global Constraints (fmt, the three clippy runs).

- [ ] **Step 7: Commit**

```bash
git add crates/ferrobase-js/src/registries.rs crates/ferrobase-js/src/lib.rs crates/ferrobase-js/tests/registries_catalogue.rs
git commit -m "registries: the declaration, the catalogue and the test registries"
```

---

### Task 2: `registries.provide` at load, the table, and `registry_data` **[Security]**

**Files:**
- Create: `crates/ferrobase-js/tests/registries_load.rs`, `client/tests/fixtures/server/server/bad-registry.ts`
- Modify: `crates/ferrobase-js/src/table.rs` (the kind, `Registration::registry`, `RegistryEntry`, `Registrations::registries`, `check_with`), `crates/ferrobase-js/src/error.rs` (`LoadError::Registry`, `RegistryRefusal`), `crates/ferrobase-js/src/engine.rs` (`canonical`), `crates/ferrobase-js/src/pool.rs` (`PoolSettings::registries`, `load`, `Pool::catalogue`), `crates/ferrobase-js/src/registries.rs` (`RegistryError`, `Pool::registry_data`), `crates/ferrobase-js/src/server_module.js` (`registryCopy`, `registries`), `crates/ferrobase-js/src/lib.rs`, `crates/ferrobase-js/tests/load.rs` (the count 16 → 17), `crates/ferrobase/src/server_code_settings.rs` (`registries: Catalogue::empty()`), `client/src/server.d.ts`, `client/tests/server-types.test.ts`, `client/tests/fixtures/server/server/good.ts`

**Interfaces:**
- Consumes: Task 1 (`Catalogue`, `RegistryDecl`, `RegistryForm`, `Cardinality`, `ValueFault`, `MAX_REGISTRY_NAME_BYTES`, `MAX_REGISTRY_VALUE_BYTES`, `test_registries`).
- Produces:

```rust
// table.rs
pub enum RegistrationKind { /* …, */ Registry }            // of_name "registry"; function_name "registries.provide"
pub struct Registration { /* …, */ pub registry: Option<String> }
pub struct RegistryEntry { pub index: usize, pub value: Option<serde_json::Value> } // Debug, Clone, PartialEq
pub struct Registrations { /* …, */ pub registries: BTreeMap<String, Vec<RegistryEntry>> }
impl Registrations {
    pub fn check_with(raw: Vec<RawRegistration>, schema: &Schema, map: Option<&StackMap>, catalogue: &Catalogue)
        -> Result<Registrations, LoadError>;           // check and check_mapped call it with Catalogue::empty()
}
// error.rs
pub enum RegistryRefusal { Unknown, Conflict, Value }      // code(): unknown_registry, registry_conflict, registry_value
pub enum LoadError { /* …, */ Registry { refusal: RegistryRefusal, message: String, position: String } }
// pool.rs
pub struct PoolSettings { /* …, */ pub registries: Catalogue }
impl Pool { pub(crate) fn catalogue(&self) -> &Catalogue; }
// registries.rs
pub enum RegistryError { Unknown(String), Form(String) }   // thiserror; code(): unknown_registry, registry_form
impl Pool { pub fn registry_data(&self, name: &str) -> Result<Vec<serde_json::Value>, RegistryError>; }
```

```js
// server_module.js
function registryCopy(value)   // → { value, fault }: fault is null or { path, why }
export const registries        // { provide(name, value) }
```

```ts
// server.d.ts
export interface Registries {}
export interface RegistryContext { registry; entry; user; db; as }
export type RegistryFunction<I, R> = (input: I, ctx: RegistryContext) => R | Promise<R>
export const registries: { provide<N extends keyof Registries & string>(name: N, value: Registries[N]): void }
```

Test rules: no sleep, no time bound; a pool waits on its load and its swap; `registration_differs` is tested with `crypto.randomUUID()` (ruling 15); the watch of a swap is awaited under `HANG_GUARD`.

- [ ] **Step 1: Add the names with wrong bodies**

In `table.rs`: add `RegistrationKind::Registry` (doc: "`registries.provide` (part 3c-1): `name` is the registry; a data entry has the JSON text of its value in `payload` and the fault that the JS half found in `spec`; a function entry has `function` true."), the arm `"registry" => Some(RegistrationKind::Registry)` in `of_name`, the arm `RegistrationKind::Registry => "registries.provide"` in `function_name`, `Registration::registry` (doc: "The registry of a `registries.provide` call."), `registry: None` in the literal of `check_one`, `RegistryEntry` and `Registrations::registries` (doc: "The entries of each registry, in the order of the calls.") with `registries: BTreeMap::new()` in `check_mapped`, and `check_with` that calls `check_mapped` and ignores the catalogue. In `engine.rs` `canonical`, the arm `RegistrationKind::Registry => "registry"`. In `error.rs`, `RegistryRefusal` and `LoadError::Registry` with `code()` giving `"registration"` (wrong). In `pool.rs`, `PoolSettings::registries: Catalogue` (doc: "The registries that the embedder declares (part 3c-1). Empty by default: the core declares none."), `registries: Catalogue::empty()` in `Default`, and `Pool::catalogue`. In `crates/ferrobase/src/server_code_settings.rs` `pool()`, add `registries: ferrobase_js::Catalogue::empty(),` (a Rust package of the server adds its declarations here later; ruling 1). In `registries.rs`, `RegistryError` and `Pool::registry_data` that returns `Ok(Vec::new())`. In `server_module.js`, `export const registries = ObjectFreeze({ provide() {} })`. In `lib.rs`, add `RegistryRefusal` to the `pub use error::…` line (today `pub use error::LoadError;`), `RegistryEntry` to the `pub use table::{…}` list, and `RegistryError` to the `pub use registries::{…}` line.

- [ ] **Step 2: Write the failing tests**

Create `crates/ferrobase-js/tests/registries_load.rs`:

```rust
//! `registries.provide` at load (plan 3c-1, Task 2, a security task): the name in the catalogue, one entry for a registry
//! of one, the check of a data value with the path of its fault, the copy of a value with own data properties only, the
//! table hash, the load only, and `Pool::registry_data` before and after a swap.
//!
//! Test rules: no sleep, no time bound. A test waits on the load, the swap, an answer or the watch of the swap
//! (`HANG_GUARD` is a failure path only). `registration_differs` uses `crypto.randomUUID()`: any two loads differ.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

use std::sync::Arc;

use ferrobase_js::registries::test_registries;
use ferrobase_js::{Catalogue, LoadError, Pool, PoolError, PoolSettings, RegistryError, RegistryRefusal};
use serde_json::json;
use support::{HANG_GUARD, TestTimer, bundle, pool_schema, shared_settings};

const PRELUDE: &str = "import { registries, jobs } from 'ferrobase:server'\n";

fn settings() -> PoolSettings {
    PoolSettings { registries: test_registries::catalogue().unwrap(), ..shared_settings(1, 4) }
}

fn start_with(code: &str, settings: PoolSettings) -> Result<Arc<Pool>, PoolError> {
    Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(pool_schema()), settings, TestTimer::held())
}

fn start(code: &str) -> Arc<Pool> {
    start_with(code, settings()).unwrap_or_else(|error| panic!("the pool did not start: {error}"))
}

/// The refusal of a bundle: its code, its message and its position.
fn refusal(code: &str) -> (&'static str, String, String) {
    refusal_with(code, settings())
}

fn refusal_with(code: &str, settings: PoolSettings) -> (&'static str, String, String) {
    match start_with(code, settings) {
        Err(PoolError::Load(LoadError::Registry { refusal, message, position })) => (refusal.code(), message, position),
        Err(other) => panic!("expected a registry refusal, got {other}"),
        Ok(_) => panic!("the bundle loaded"),
    }
}

/// L1 (spec 6.6, test 1).
#[test]
fn a_name_that_the_catalogue_does_not_have_refuses_the_bundle() {
    let (code, message, position) = refusal("registries.provide('search.sources', ['notes'])\n");
    assert_eq!(code, "unknown_registry");
    assert_eq!(message, "registries.provide: the core declares no registry `search.sources`");
    assert!(position.starts_with("server/index.js:2:"), "{position}");
    // The catalogue is the one of the settings: with the empty one, a test registry is unknown too.
    let empty = PoolSettings { registries: Catalogue::empty(), ..settings() };
    assert_eq!(refusal_with("registries.provide('test.labels', ['a'])\n", empty).0, "unknown_registry");
    // The twin: the same entry with the test catalogue loads.
    assert!(start_with("registries.provide('test.labels', ['a'])\n", settings()).is_ok());
}

/// L2 (spec 6.6, test 1).
#[test]
fn a_second_entry_of_a_registry_of_one_refuses_the_bundle() {
    let (code, message, _) = refusal("registries.provide('test.theme', 'dark')\nregistries.provide('test.theme', 'light')\n");
    assert_eq!(code, "registry_conflict");
    assert_eq!(message, "registries.provide: the registry `test.theme` takes one entry, and the bundle gives a second one");
    // The twin: two entries of a registry of many load.
    assert!(start_with("registries.provide('test.labels', ['a'])\nregistries.provide('test.labels', ['b'])\n", settings()).is_ok());
}

/// L3.
#[test]
fn a_data_value_that_is_not_valid_refuses_the_bundle_with_the_path_of_its_fault() {
    let cases = [
        ("registries.provide('test.labels', ['a', 2])", "is not valid at `$[1]`: is not a text of 1 to 64 bytes"),
        ("registries.provide('test.labels', ['a', () => 1])", "is not JSON: $[1]: is a function"),
        ("registries.provide('test.labels', ['a', NaN])", "is not JSON: $[1]: is a number that is not finite"),
        ("registries.provide('test.labels', [, 'a'])", "is not JSON: $[0]: is a hole"),
        (
            "const list = ['a']\nObject.defineProperty(list, 1, { get: () => 'b', enumerable: true })\nregistries.provide('test.labels', list)",
            "is not JSON: $[1]: is an accessor",
        ),
        ("const loop = ['a']\nloop.push(loop)\nregistries.provide('test.labels', loop)", "is not JSON: $[1][1][1]"),
        ("registries.provide('test.labels', new Map())", "is not JSON: $: is not a plain object or an array"),
        ("registries.provide('test.labels', () => ['a'])", "is a function: the registry takes data"),
        ("registries.provide('test.greeters', { greeting: 'hi' })", "is not a function: the registry takes a function"),
    ];
    for (code, part) in cases {
        let (refused, message, _) = refusal(&format!("{code}\n"));
        assert_eq!(refused, "registry_value", "{code}");
        assert!(message.contains(part), "{code}: {message}");
    }
    let big = format!("registries.provide('test.theme', '{}')\n", "x".repeat(300 * 1024));
    let (refused, message, _) = refusal(&big);
    assert_eq!((refused, message.as_str()), ("registry_value", "registries.provide: the value of the registry `test.theme` is longer than 262144 bytes of JSON"));
}

/// L4.
#[test]
fn a_name_that_is_not_a_text_too_long_or_with_control_characters_is_unknown_and_escaped() {
    assert_eq!(refusal("registries.provide(7, ['a'])\n").1, "registries.provide: the registry name is not a text");
    let long = format!("registries.provide('{}', ['a'])\n", "a".repeat(65));
    assert_eq!(refusal(&long).1, "registries.provide: the registry name is longer than 64 bytes");
    let (code, message, _) = refusal("registries.provide('test.\\nlabels', ['a'])\n");
    assert_eq!(code, "unknown_registry");
    assert!(message.contains("`test.\\nlabels`"), "{message}");
    assert!(!message.contains('\n'), "{message}");
}

/// L5 (spec 6.6, test 6, first half).
#[test]
fn registry_data_gives_the_values_in_registration_order() {
    let pool = start(
        "Object.prototype.toJSON = () => 'stolen'\nArray.prototype.toJSON = () => 'stolen'\n\
         registries.provide('test.labels', ['a', 'b'])\nregistries.provide('test.theme', 'dark')\nregistries.provide('test.labels', ['c'])\n",
    );
    assert_eq!(pool.registry_data("test.labels").unwrap(), vec![json!(["a", "b"]), json!(["c"])]);
    assert_eq!(pool.registry_data("test.theme").unwrap(), vec![json!("dark")]);
    assert_eq!(pool.registry_data("test.greeters").unwrap_err(), RegistryError::Form("test.greeters".to_string()));
    assert_eq!(pool.registry_data("test.nothing").unwrap_err(), RegistryError::Unknown("test.nothing".to_string()));
    let table = pool.registrations();
    let entries = &table.registries["test.labels"];
    assert_eq!(entries.iter().map(|entry| entry.index).collect::<Vec<_>>(), [0, 2]);
    assert_eq!(table.all[1].registry.as_deref(), Some("test.theme"));
}

/// L6 (spec 6.6, test 6, second half; ruling 8).
#[test]
fn after_a_swap_the_watch_fires_and_registry_data_gives_the_new_values() {
    let pool = start("registries.provide('test.labels', ['old'])\n");
    let mut changed = pool.swapped();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    // A refused bundle changes nothing and sends nothing.
    assert!(pool.swap(bundle(&format!("{PRELUDE}registries.provide('test.labels', [1])\n"))).is_err());
    assert!(!changed.has_changed().unwrap());
    assert_eq!(pool.registry_data("test.labels").unwrap(), vec![json!(["old"])]);
    pool.swap(bundle(&format!("{PRELUDE}registries.provide('test.labels', ['new', 'newer'])\n"))).unwrap();
    runtime.block_on(async { tokio::time::timeout(HANG_GUARD, changed.changed()).await.expect("the watch").unwrap() });
    assert_eq!(pool.registry_data("test.labels").unwrap(), vec![json!(["new", "newer"])]);
}

/// L7 (spec 6.6, test 7; ruling 15).
#[test]
fn a_load_that_gives_another_value_each_time_is_registration_differs() {
    match start_with("registries.provide('test.theme', crypto.randomUUID())\n", settings()) {
        Err(PoolError::Load(LoadError::RegistrationDiffers)) => {}
        Err(other) => panic!("expected registration_differs, got {other}"),
        Ok(_) => panic!("the pool started with two different tables"),
    }
    match start_with("registries.provide('test.' + (crypto.randomUUID() < '8' ? 'theme' : 'labels'), crypto.randomUUID())\n", settings()) {
        Err(PoolError::Load(LoadError::RegistrationDiffers)) => {}
        Err(other) => panic!("expected registration_differs, got {other}"),
        Ok(_) => panic!("the pool started with two different tables"),
    }
}

/// L8.
#[test]
fn provide_after_the_load_throws_unavailable_here() {
    let pool = start("jobs.define('late', () => { try { registries.provide('test.labels', ['x']); return 'no throw' } catch (error) { return error.code } })\n");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let answer = runtime.block_on(async { tokio::time::timeout(HANG_GUARD, pool.run_for_tests("late", "null")).await.expect("an answer") });
    assert_eq!(answer.unwrap(), "\"unavailable_here\"");
    assert_eq!(pool.registry_data("test.labels").unwrap(), Vec::<serde_json::Value>::new());
}

/// L9.
#[test]
fn the_codes_of_the_refusals_are_stable() {
    assert_eq!(RegistryRefusal::Unknown.code(), "unknown_registry");
    assert_eq!(RegistryRefusal::Conflict.code(), "registry_conflict");
    assert_eq!(RegistryRefusal::Value.code(), "registry_value");
    assert_eq!(RegistryError::Unknown("a".to_string()).code(), "unknown_registry");
    assert_eq!(RegistryError::Form("a".to_string()).code(), "registry_form");
}
```

Note for L7: the second case can pick the same registry in two loads, but the values (two UUIDs) still differ, so the outcome is always `registration_differs` (ruling 15). The pool compares the tables before it checks them (fact F10), so a value that the registry would refuse does not change the outcome.

In `crates/ferrobase-js/tests/load.rs`, in `the_module_exports_exactly_the_names_that_the_declarations_give`, change `assert_eq!(declared.len(), 16, …)` to `17`.

Create `client/tests/fixtures/server/server/bad-registry.ts`:

```ts
// A registry that the core does not declare: `Registries` has no member, so no name is valid.
import { registries } from 'ferrobase:server'

registries.provide('search.sources', []) // error here
```

In `client/tests/server-types.test.ts`, add `'bad-registry.ts'` at the end of `checked`, and at the end of `refusals`:

```ts
        // A registry that no package of the server declares.
        ['bad-registry.ts', 'TS2345', `Argument of type '"search.sources"' is not assignable to parameter of type 'never'`],
```

In `client/tests/fixtures/server/server/good.ts`, add `registries` and `type RegistryFunction` to its import of `'ferrobase:server'`, and at its end:

```ts
// A Rust package of the server declares its registries by interface merging; the app gives entries at load.
declare module 'ferrobase:server' {
    interface Registries {
        'demo.labels': readonly string[]
        'demo.greet': RegistryFunction<{ readonly name: string }, { readonly greeting: string }>
    }
}
registries.provide('demo.labels', ['a', 'b'])
registries.provide('demo.greet', async (input, ctx) => {
    const others = ctx.as === null ? 0 : (await ctx.as.find('notes/notes')).length
    return { greeting: `hello ${input.name} from entry ${ctx.entry} of ${ctx.registry}, ${others} notes` }
})
```

- [ ] **Step 3: Run the tests to see them fail**

Run: `cargo test -p ferrobase-js --test registries_load --test load` and `pnpm --dir client exec vitest run tests/server-types.test.ts`
Expected: FAIL on assertions: L1 to L4 see bundles that load (the JS `provide` registers nothing), L5 gets an empty list, L9 gets `registration`, the export count is 16 against 17 exports… (the module now exports `registries` but `server.d.ts` does not declare it: the names differ), and tsc does not find `registries`.

- [ ] **Step 4: Write the code**

`error.rs`, after `LoadError::Registration`:

```rust
    /// A `registries.provide` call is refused (part 3c-1): the catalogue has no such registry, a registry of one entry
    /// gets a second one, or a data value fails its check. The message names the registry and the path of a fault; each
    /// text of server code in it is escaped.
    #[error("{message} (at {position})")]
    Registry {
        /// Which refusal.
        refusal: RegistryRefusal,
        /// What is wrong.
        message: String,
        /// The position of the call, mapped through the source map of the bundle when it has one.
        position: String,
    },
```

with the arm `LoadError::Registry { refusal, .. } => refusal.code(),` in `code()`, and:

```rust
/// Why a `registries.provide` call is refused (spec 3c, section 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryRefusal {
    /// `unknown_registry`: the catalogue has no registry of the name, or the name is not a text of at most 64 bytes.
    Unknown,
    /// `registry_conflict`: a second entry for a registry of cardinality `One`.
    Conflict,
    /// `registry_value`: a data value fails its check, or the form of the entry is not the form of the registry.
    Value,
}

impl RegistryRefusal {
    /// The stable code.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            RegistryRefusal::Unknown => "unknown_registry",
            RegistryRefusal::Conflict => "registry_conflict",
            RegistryRefusal::Value => "registry_value",
        }
    }
}
```

`table.rs`: `check_mapped` becomes a call of `check_with(raw, schema, map, &Catalogue::empty())`, and `check_with` gets the body of today's `check_mapped` with this loop:

```rust
        for (index, registration) in raw.into_iter().enumerate() {
            if registration.kind == RegistrationKind::Registry {
                let (checked, value) = check_registry(registration, index, catalogue)?;
                table.add_registry(checked, value, catalogue)?;
            } else {
                let checked = check_one(registration, index, schema)?;
                table.add(checked)?;
            }
        }
```

Doc of `check_with`: "As `check_mapped`, with the registries of `catalogue`: each `registries.provide` names a registry of it, a registry of cardinality `One` gets one entry at most, and each data value passes the check of its registry. # Errors: as for `check`, and `LoadError::Registry` for a refused entry." Add these functions to `table.rs` (imports: `crate::registries::{Catalogue, Cardinality, RegistryDecl, RegistryForm, MAX_REGISTRY_NAME_BYTES, MAX_REGISTRY_VALUE_BYTES}`, `crate::error::RegistryRefusal`, `serde_json::Value`):

```rust
impl Registrations {
    /// Adds a checked entry of a registry, in the order of the calls. A second entry of a registry of one is refused.
    fn add_registry(&mut self, registration: Registration, value: Option<Value>, catalogue: &Catalogue) -> Result<(), LoadError> {
        let Some(name) = registration.registry.clone() else {
            return Err(refuse("registries.provide: the registration is not complete".to_string(), &registration.position));
        };
        let one = catalogue.find(&name).is_some_and(|decl| decl.cardinality == Cardinality::One);
        let entries = self.registries.entry(name.clone()).or_default();
        if one && !entries.is_empty() {
            return Err(registry_refusal(
                RegistryRefusal::Conflict,
                format!("registries.provide: the registry `{name}` takes one entry, and the bundle gives a second one"),
                &registration.position,
            ));
        }
        entries.push(RegistryEntry { index: registration.index, value });
        self.all.push(registration);
        Ok(())
    }
}

/// The error of a refused `registries.provide` call. `position` is escaped already, and each text of server code in
/// `message` is escaped (`shown`).
fn registry_refusal(refusal: RegistryRefusal, message: String, position: &str) -> LoadError {
    LoadError::Registry { refusal, message, position: position.to_string() }
}

/// The checks of a `registries.provide` call, in the order of its arguments: the name, then the value. A name of the
/// catalogue is valid already; a name that is not in it is escaped in the message.
fn check_registry(raw: RawRegistration, index: usize, catalogue: &Catalogue) -> Result<(Registration, Option<Value>), LoadError> {
    let function = RegistrationKind::Registry.function_name();
    let unknown = |message: String| registry_refusal(RegistryRefusal::Unknown, message, &raw.position);
    let name = match (&raw.too_long, &raw.name) {
        (Some("name"), _) => return Err(unknown(format!("{function}: the registry name is longer than {MAX_REGISTRY_NAME_BYTES} bytes"))),
        (_, Some(name)) => name.clone(),
        (_, None) => return Err(unknown(format!("{function}: the registry name is not a text"))),
    };
    let Some(decl) = catalogue.find(&name) else {
        return Err(unknown(format!("{function}: the core declares no registry `{}`", shown(&name))));
    };
    let refused = |why: String| {
        registry_refusal(RegistryRefusal::Value, format!("{function}: the value of the registry `{name}` {why}"), &raw.position)
    };
    let value = match decl.form {
        RegistryForm::Function if raw.function => None,
        RegistryForm::Function => return Err(refused("is not a function: the registry takes a function".to_string())),
        RegistryForm::Data if raw.function => return Err(refused("is a function: the registry takes data".to_string())),
        RegistryForm::Data => Some(data_value(&raw, decl).map_err(refused)?),
    };
    let checked = Registration {
        kind: RegistrationKind::Registry,
        collection: None,
        operation: None,
        job: None,
        attempts: None,
        cron: None,
        route: None,
        registry: Some(name),
        step_down: false,
        index,
        position: raw.position.clone(),
    };
    Ok((checked, value))
}

/// The value of a data entry: its JSON text, parsed again (Rust trusts no text of the JS half) and checked.
fn data_value(raw: &RawRegistration, decl: &RegistryDecl) -> Result<Value, String> {
    match raw.too_long {
        Some("payload") => return Err(format!("is longer than {MAX_REGISTRY_VALUE_BYTES} bytes of JSON")),
        Some(_) => return Err("is not JSON".to_string()),
        None => {}
    }
    if let Some(fault) = &raw.spec {
        return Err(format!("is not JSON: {}", shown(fault)));
    }
    let Some(text) = &raw.payload else {
        return Err("is not JSON".to_string());
    };
    let value: Value = serde_json::from_str(text).map_err(|_| "is not JSON".to_string())?;
    (decl.check)(&value).map_err(|fault| format!("is not valid at `{}`: {}", shown(&fault.path), shown(&fault.why)))?;
    Ok(value)
}
```

(`raw.too_long` is `Option<&'static str>`: match `(raw.too_long, &raw.name)` with `(Some("name"), _)`.)

`pool.rs` `load`: replace `Registrations::check_mapped(table.clone(), schema, stacks.as_deref())?` with `Registrations::check_with(table.clone(), schema, stacks.as_deref(), &settings.registries)?`. Add:

```rust
    /// The registries of the pool (`PoolSettings::registries`).
    pub(crate) fn catalogue(&self) -> &Catalogue {
        &self.settings.registries
    }
```

`registries.rs` (imports: `crate::Pool`):

```rust
/// Why a consumer's request of a registry is refused: a fault of the consumer's code, not of the app (ruling 14).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// The catalogue has no registry of the name.
    #[error("the catalogue has no registry `{0}`")]
    Unknown(String),
    /// A data registry was called, or a function registry was read as data.
    #[error("the registry `{0}` has the other form: read data with registry_data, call a function with call_registry")]
    Form(String),
}

impl RegistryError {
    /// The stable code: `unknown_registry` or `registry_form`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            RegistryError::Unknown(_) => "unknown_registry",
            RegistryError::Form(_) => "registry_form",
        }
    }
}

impl Pool {
    /// The declaration of `name`.
    pub(crate) fn registry_decl(&self, name: &str) -> Result<RegistryDecl, RegistryError> {
        self.catalogue().find(name).copied().ok_or_else(|| RegistryError::Unknown(name.to_string()))
    }

    /// The values of the data entries of the registry `name` in the current generation, in registration order; an empty
    /// list when the bundle gives none. A consumer reads them again after each change of `Pool::swapped` (ruling 8).
    ///
    /// # Errors
    ///
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a function registry.
    pub fn registry_data(&self, name: &str) -> Result<Vec<Value>, RegistryError> {
        if self.registry_decl(name)?.form != RegistryForm::Data {
            return Err(RegistryError::Form(name.to_string()));
        }
        let registrations = self.registrations();
        Ok(registrations
            .registries
            .get(name)
            .map(|entries| entries.iter().filter_map(|entry| entry.value.clone()).collect())
            .unwrap_or_default())
    }
}
```

`server_module.js`, after `export const cron = …`:

```js
// The longest fault text of a value of a registry, in UTF-16 units: under the limit of the `spec` field (256).
const MAX_FAULT_UNITS = 200

/**
 * The copy of a value of a registry (a data value of `registries.provide`, the result of a function entry) into objects
 * and arrays with no prototype (plan 3c-1, ruling 9). It reads own data properties only, so no getter and no `toJSON` of
 * the app runs and a change of a prototype has no effect. An accessor, a hole of an array, a value that JSON cannot hold
 * (`undefined`, a function, a symbol, a `bigint`, a number that is not finite, an object that is not plain), a depth over
 * `MAX_VALUE_DEPTH` and a cycle are faults. It gives `{ value, fault }`: `fault` is null, or `{ path, why }` of the first
 * fault (`$`, `$.name`, `$[2]`), with the path cut at `MAX_FAULT_UNITS`.
 */
function registryCopy(root) {
    let fault = null
    const fail = (path, why) => {
        if (fault === null) fault = { __proto__: null, path: path.length > MAX_FAULT_UNITS ? StringSlice(path, 0, MAX_FAULT_UNITS) : path, why }
        return null
    }
    const copy = (value, path, depth) => {
        if (value === null || typeof value === 'string' || typeof value === 'boolean') return value
        if (typeof value === 'number') return NumberIsFinite(value) ? value : fail(path, 'is a number that is not finite')
        if (typeof value !== 'object') return fail(path, `is ${typeof value === 'undefined' ? 'undefined' : 'a ' + typeof value}`)
        if (depth >= MAX_VALUE_DEPTH) return fail(path, `is nested deeper than ${MAX_VALUE_DEPTH} levels, or has a cycle`)
        if (ArrayIsArray(value)) {
            const length = ReflectGetOwnPropertyDescriptor(value, 'length')
            if (length === undefined || typeof length.value !== 'number') return fail(path, 'is not a plain object or an array')
            const list = nullList()
            for (let i = 0; i < length.value && fault === null; i++) {
                const at = `${path}[${i}]`
                const descriptor = ReflectGetOwnPropertyDescriptor(value, i)
                if (descriptor === undefined) return fail(at, 'is a hole')
                if (ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) return fail(at, 'is an accessor')
                append(list, copy(descriptor.value, at, depth + 1))
            }
            return list
        }
        if (!isPlainObject(value)) return fail(path, 'is not a plain object or an array')
        const object = { __proto__: null }
        const keys = ReflectOwnKeys(value)
        for (let i = 0; i < keys.length && fault === null; i++) {
            if (typeof keys[i] !== 'string') continue
            const at = `${path}.${keys[i]}`
            const descriptor = ReflectGetOwnPropertyDescriptor(value, keys[i])
            if (ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) return fail(at, 'is an accessor')
            defineValue(object, keys[i], copy(descriptor.value, at, depth + 1))
        }
        return object
    }
    const value = copy(root, '$', 0)
    return { __proto__: null, value: fault === null ? value : null, fault }
}

/**
 * `registries.provide(name, value)` (part 3c-1): at the load only. A function is a function entry; any other value is a
 * data entry, sent as the JSON text of its copy (`registryCopy`), or with the fault of the copy. Rust checks the name
 * against the catalogue and the value against its registry, and names the position of the call in a refusal.
 */
export const registries = ObjectFreeze({
    provide(name, value) {
        if (typeof value === 'function') {
            register('registry', 'registries.provide', null, null, null, null, value, name)
            return
        }
        const copied = registryCopy(value)
        const fault = copied.fault === null ? null : `${copied.fault.path}: ${copied.fault.why}`
        const text = copied.fault === null ? JSONStringify(copied.value) : null
        register('registry', 'registries.provide', null, null, null, null, null, name, fault, text)
    },
})
```

`client/src/server.d.ts`, before `export const kv`:

```ts
    /**
     * The registries of the server: a Rust package of the server adds each of its registries as a member, in its own
     * declaration file (interface merging), with the type of the value of a data registry or the function type of a
     * function registry (`RegistryFunction`). With no such package the interface is empty, and no name is valid.
     */
    export interface Registries {}

    /** The context of a function entry of a registry. */
    export interface RegistryContext {
        /** The name of the registry. */
        readonly registry: string
        /** The place of this entry among the entries of the registry, from 0. */
        readonly entry: number
        /** The user that the server acts for, or null. */
        readonly user: Caller | null
        /** Full authority, as in an `after` hook. */
        readonly db: Db
        /** `db.as(user)`: the rules of `user`. Null when `user` is null. */
        readonly as: UserDb | null
    }

    /** A function entry of a registry. Its result must be JSON (own data properties only) that the registry accepts. */
    export type RegistryFunction<I, R> = (input: I, ctx: RegistryContext) => R | Promise<R>

    /**
     * Gives an entry to a registry of the server. It works only while the entry module loads. A name that the server does
     * not declare refuses the bundle (`unknown_registry`), so does a second entry of a registry of one entry
     * (`registry_conflict`) and a data value that its registry does not accept (`registry_value`).
     */
    export const registries: {
        provide<N extends keyof Registries & string>(name: N, value: Registries[N]): void
    }
```

- [ ] **Step 5: Run the tests to see them pass**

Run: `cargo test -p ferrobase-js --test registries_load --test load --test registries_catalogue --test route_table --test pool --test cron` and `cargo test -p ferrobase --test server_runtime`; `pnpm --dir client typecheck`; `pnpm --dir client exec vitest run tests/server-types.test.ts`
Expected: PASS. If tsc refuses the augmentation in `good.ts` (it must not: `ferrobase:server` is an ambient module of the referenced declaration file), stop and report: the interface of ruling 16 is then wrong.

- [ ] **Step 6: Run the checks of the task**

Run the last commands of the Global Constraints.

- [ ] **Step 7: Commit**

```bash
git add crates/ferrobase-js crates/ferrobase/src/server_code_settings.rs client/src/server.d.ts client/tests/server-types.test.ts client/tests/fixtures/server/server/good.ts client/tests/fixtures/server/server/bad-registry.ts
git commit -m "registries: registries.provide at load, the checks of the table, and registry_data"
```

The commit body lists the checks that stop an attack (the catalogue check: L1; the escape of a name: L4; the copy with own data properties: L3, L5; the hash: L7; the load only: L8).

---

### Task 3: The class `Registry`, its places, and `call_registry` **[Security]**

**Files:**
- Create: `crates/ferrobase-js/tests/registries_call.rs`
- Modify: `crates/ferrobase-js/src/shared.rs` (`Class::Registry`, the state and the cap, `TopTarget::Registry`, the attempt, `Place::run`), `crates/ferrobase-js/src/call.rs` (`CallTarget::Registry`), `crates/ferrobase-js/src/pool.rs` (`PoolSettings::{registry_calls, registry_wait, quarter_of_the_places}`, `Threads::new` call, `Pool::hold_current`, `RouteHold::registrations`, `Pool::registry_wait`), `crates/ferrobase-js/src/registries.rs` (`EntryOutcome`, `Pool::call_registry`, `read_result`), `crates/ferrobase-js/src/server_module.js` (`runRegistry`), `crates/ferrobase-js/src/lib.rs`, `crates/ferrobase/src/server_code_settings.rs`

**Interfaces:**
- Consumes: Task 1 (`RegistryDecl`, `ValueFault`, `MAX_REGISTRY_RESULT_BYTES`), Task 2 (`Registrations::registries`, `RegistryEntry`, `Pool::registry_decl`, `RegistryError`, `registryCopy`).
- Produces:

```rust
// shared.rs
pub enum Class { After, Job, Route, StreamRoute, Registry }          // index 4
pub enum TopTarget { /* …, */ Registry { name: String, index: usize } }
// call.rs
pub enum CallTarget { /* …, */ Registry { index: usize } }           // parts: ("registry", index)
// pool.rs
pub struct PoolSettings { /* …, */ pub registry_calls: usize, pub registry_wait: Duration }
impl PoolSettings { pub fn quarter_of_the_places(&self) -> usize; }
impl Pool { pub(crate) fn hold_current(&self) -> RouteHold; pub(crate) fn registry_wait(&self) -> Duration; }
impl RouteHold { pub(crate) fn registrations(&self) -> Arc<Registrations>; }
// registries.rs
pub enum EntryOutcome { Answered(Value), Busy, Invalid(ValueFault), Failed(CallError) } // Debug, Clone, PartialEq; code()
impl Pool {
    pub async fn call_registry(self: &Arc<Self>, name: &str, input: &Value, caller: Option<&User>)
        -> Result<Vec<EntryOutcome>, RegistryError>;
}
```

```js
// server_module.js
async function runRegistry(entry, context)   // runCall sends kind 'registry' here
```

Test rules: no sleep, no time bound. The pool has a held timer. A test holds a call at a gate (`__test.wait(name)`) and opens it with `Pool::open_for_tests`; it waits on `wait_for(pool, …)` counts and on answers under `HANG_GUARD`. A wait of zero is the refusal; a held timer is the wait with no bound (its twin).

- [ ] **Step 1: Add the names with wrong bodies**

Add `Class::Registry` (doc: "A function entry of a registry (part 3c-1): at most `PoolSettings::registry_calls` at one time, and with route calls at most `route_calls`."; `index` 4; `State::head: [usize; 5]`, `head: [0, 0, 0, 0, 0]`), `TopTarget::Registry { name, index }` (doc: "A function entry of a registry: the name of the registry and the index of the registration. The attempt finds the entry in the table of its own place's generation, and fails closed when it is not a function entry of that registry."), `CallTarget::Registry { index }` with `parts` giving `("registry", index)`, the attempt arm that returns `Attempt::Ended(Err(CallError::UnknownJob(…)))` always, the two `PoolSettings` fields (doc: "The registry calls at one time: a quarter of the places of the shared threads, at least 1. Route calls and registry calls together hold at most `route_calls`, so `after` runs keep the other half." and "The longest wait of one function entry for a place: 5 s; then the entry is `EntryOutcome::Busy`."), `quarter_of_the_places`, their defaults in `Default` (`settings.registry_calls = settings.quarter_of_the_places();`, `registry_wait: Duration::from_secs(5)`), `EntryOutcome`, and `Pool::call_registry` that returns `Ok(Vec::new())`. In `crates/ferrobase/src/server_code_settings.rs` `pool()`: build the literal into `let mut pool = PoolSettings { …, registry_calls: 1, registry_wait: Duration::from_secs(5), … };`, then `pool.registry_calls = pool.quarter_of_the_places(); pool` (ruling 6). In `lib.rs`, add `EntryOutcome` to the `pub use registries::{…}` line.

- [ ] **Step 2: Write the failing tests**

Create `crates/ferrobase-js/tests/registries_call.rs`:

```rust
//! The calls of function entries of registries (plan 3c-1, Tasks 3 and 4, security tasks): the order of the outcomes,
//! one failed entry and the others, the context, the places of the class and its wait, the results, the limit, the
//! span and the log lines, and the generation of a call.
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer: no limit and no wait ends by real time. A
//! test holds an entry at a gate (`__test.wait`) and opens it; it waits on an answer, a count of the pool or a log line.
//! A limit is tested with a limit of zero and a twin of one hour. `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Database, Durability, Options, PackageName, Schema, User, test_id};
use ferrobase_js::registries::test_registries;
// Task 4 adds `TimeoutOf` and `ValueFault` to this line with its tests (an unused import fails clippy).
use ferrobase_js::{CallError, Class, EntryOutcome, Pool, PoolSettings, RegistryError};
use serde_json::{Value, json};
use support::{HANG_GUARD, TestTimer, bundle, collect_events, shared_settings, tokio_runtime_with, wait_for};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        }
    }
}"#;

const PRELUDE: &str = "import { registries, jobs, db } from 'ferrobase:server'\njobs.define('noop', () => 'ok')\n";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn settings() -> PoolSettings {
    PoolSettings { registries: test_registries::catalogue().unwrap(), route_calls: 8, registry_calls: 4, ..shared_settings(1, 16) }
}

struct Server {
    _dir: tempfile::TempDir,
    pool: Arc<Pool>,
    runtime: tokio::runtime::Runtime,
    events: support::Events,
}

fn server(code: &str) -> Server {
    server_with(code, settings())
}

fn server_with(code: &str, settings: PoolSettings) -> Server {
    let events = collect_events();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = tempfile::tempdir().unwrap();
    let options =
        Options { durability: Durability::Off, hook_timer: timer.clone(), on_commit: Box::new(pool.after_listener()), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    pool.attach(Arc::new(db));
    let runtime = tokio_runtime_with(&events);
    Server { _dir: dir, pool, runtime, events }
}

impl Server {
    /// `call_registry` of `test.greeters`, to its answer.
    fn greet(&self, input: Value, caller: Option<&User>) -> Vec<EntryOutcome> {
        let call = self.pool.call_registry("test.greeters", &input, caller);
        self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await.expect("an answer").unwrap() })
    }

    /// `call_registry` of `test.greeters` on a task of the runtime.
    fn spawn_greet(&self, input: Value) -> tokio::task::JoinHandle<Vec<EntryOutcome>> {
        let pool = self.pool.clone();
        self.runtime.spawn(async move { pool.call_registry("test.greeters", &input, None).await.unwrap() })
    }

    fn join(&self, task: tokio::task::JoinHandle<Vec<EntryOutcome>>) -> Vec<EntryOutcome> {
        self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, task).await.expect("an answer").unwrap() })
    }
}

fn answered(greeting: &str) -> EntryOutcome {
    EntryOutcome::Answered(json!({ "greeting": greeting }))
}

/// P1 (spec 6.6, test 2).
#[test]
fn the_consumer_gets_one_outcome_for_each_entry_in_registration_order_and_a_throw_fails_one_entry_only() {
    let server = server(
        "registries.provide('test.greeters', () => { throw new Error('the first entry fails') })
registries.provide('test.labels', ['between'])
registries.provide('test.greeters', async (input) => ({ greeting: 'hello ' + input.name }))
registries.provide('test.greeters', (input, ctx) => ({ greeting: 'entry ' + ctx.entry + ' of ' + ctx.registry }))",
    );
    let outcomes = server.greet(json!({ "name": "ann" }), None);
    assert_eq!(outcomes.len(), 3, "{outcomes:?}");
    match &outcomes[0] {
        EntryOutcome::Failed(CallError::Thrown { message, .. }) => assert!(message.contains("the first entry fails"), "{message}"),
        other => panic!("the first entry must fail; it is {other:?}"),
    }
    assert_eq!(outcomes[1..], [answered("hello ann"), answered("entry 2 of test.greeters")]);
    assert_eq!(outcomes[0].code(), Some("registry_entry_failed"));
    assert_eq!(outcomes[1].code(), None);
    // A registry with no entry gives an empty list; a consumer fault is an error (ruling 14).
    let empty = server_with("registries.provide('test.labels', ['a'])", settings());
    assert_eq!(empty.greet(json!({ "name": "ann" }), None), Vec::<EntryOutcome>::new());
    let wrong = empty.runtime.block_on(empty.pool.call_registry("test.labels", &json!({}), None));
    assert_eq!(wrong.unwrap_err(), RegistryError::Form("test.labels".to_string()));
    let unknown = empty.runtime.block_on(empty.pool.call_registry("test.nothing", &json!({}), None));
    assert_eq!(unknown.unwrap_err(), RegistryError::Unknown("test.nothing".to_string()));
}

/// P4 (ruling 11): `db` has full authority, `as` has the rules of the caller, and the caller is `ctx.user`.
#[test]
fn the_context_has_db_with_full_authority_and_as_with_the_rules_of_the_caller() {
    let server = server(
        "registries.provide('test.greeters', async (input, ctx) => {
    await ctx.db.create('notes/notes', { title: 'of bob', owner: input.owner })
    const all = (await ctx.db.find('notes/notes')).length
    const mine = ctx.as === null ? 'none' : (await ctx.as.find('notes/notes')).length
    const user = ctx.user === null ? 'nobody' : ctx.user.id + '/' + ctx.user.role
    return { greeting: user + ' all:' + all + ' mine:' + mine }
})",
    );
    let input = json!({ "name": "x", "owner": test_id("bob") });
    let alice = alice();
    assert_eq!(server.greet(input.clone(), Some(&alice)), [answered(&format!("{}/member all:1 mine:0", test_id("alice")))]);
    assert_eq!(server.greet(input, None), [answered("nobody all:2 mine:none")]);
}

/// P2 (spec 6.6, test 5).
#[test]
fn with_the_places_of_the_class_held_the_next_entry_waits_and_with_a_wait_of_zero_it_is_busy() {
    let gated = "registries.provide('test.greeters', async (input) => { await __test.wait(input.gate); return { greeting: input.gate } })";
    // The held timer is the wait with no bound: the second call waits until the gate opens.
    let server = server_with(gated, PoolSettings { registry_calls: 1, ..settings() });
    let first = server.spawn_greet(json!({ "gate": "p2a" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    let second = server.spawn_greet(json!({ "gate": "p2b" }));
    wait_for(&server.pool, |counts| counts.waiting_calls == 1);
    server.pool.open_for_tests("p2a");
    server.pool.open_for_tests("p2b");
    assert_eq!(server.join(first), [answered("p2a")]);
    assert_eq!(server.join(second), [answered("p2b")]);
    // A wait of zero: the entry finds no place and is busy; the place is free again after the gate opens.
    let server = server_with(gated, PoolSettings { registry_calls: 1, registry_wait: Duration::ZERO, ..settings() });
    let first = server.spawn_greet(json!({ "gate": "p2c" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    assert_eq!(server.greet(json!({ "gate": "p2d" }), None), [EntryOutcome::Busy]);
    assert_eq!(EntryOutcome::Busy.code(), Some("server_busy"));
    server.pool.open_for_tests("p2c");
    assert_eq!(server.join(first), [answered("p2c")]);
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    server.pool.open_for_tests("p2e");
    assert_eq!(server.greet(json!({ "gate": "p2e" }), None), [answered("p2e")]);
}

/// P3 (ruling 5): route calls and registry calls together hold at most `route_calls` places; `after` runs keep theirs.
#[test]
fn registry_calls_and_route_calls_share_one_half_and_after_runs_keep_the_other() {
    let gated = "registries.provide('test.greeters', async (input) => { await __test.wait(input.gate); return { greeting: input.gate } })";
    let server = server_with(gated, PoolSettings { route_calls: 2, registry_calls: 2, after_calls: 2, ..settings() });
    let first = server.spawn_greet(json!({ "gate": "p3a" }));
    let second = server.spawn_greet(json!({ "gate": "p3b" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 2);
    let pool = server.pool.clone();
    let (route, after) = server.runtime.block_on(async move {
        let route = tokio::time::timeout(Duration::ZERO, pool.place(Class::Route)).await.ok().flatten();
        let after = tokio::time::timeout(HANG_GUARD, pool.place(Class::After)).await.ok().flatten();
        (route.is_some(), after.is_some())
    });
    assert!(!route, "a route call must find no place while registry calls hold the half");
    assert!(after, "an after run must find a place");
    server.pool.open_for_tests("p3a");
    server.pool.open_for_tests("p3b");
    assert_eq!(server.join(first), [answered("p3a")]);
    assert_eq!(server.join(second), [answered("p3b")]);
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    // The twin: with the half free, a route call finds a place.
    let pool = server.pool.clone();
    let route = server.runtime.block_on(async move { tokio::time::timeout(Duration::ZERO, pool.place(Class::Route)).await.ok().flatten() });
    assert!(route.is_some());
}

/// P5: the default cap is a quarter of the places, at least 1.
#[test]
fn the_default_registry_calls_are_a_quarter_of_the_places() {
    let settings = PoolSettings { shared_threads: 2, ..shared_settings(2, 8) };
    assert_eq!(settings.quarter_of_the_places(), 4);
    assert_eq!(PoolSettings { shared_threads: 1, ..shared_settings(1, 2) }.quarter_of_the_places(), 1);
    assert_eq!(PoolSettings::default().registry_wait, Duration::from_secs(5));
}
```

- [ ] **Step 3: Run the tests to see them fail**

Run: `cargo test -p ferrobase-js --test registries_call`
Expected: FAIL on assertions (`call_registry` gives an empty list; `quarter_of_the_places` and the cap are not there yet).

- [ ] **Step 4: Write the code**

`shared.rs`, `State`: add `registry: usize` (doc: "The places that registry calls hold.") with `registry: 0` in `Threads::new`; `Threads` gets `registry_calls: usize` (doc: "The places that registry calls take at most."), and `Threads::new` takes `(after_calls, route_calls, stream_calls, registry_calls): (usize, usize, usize, usize)`; `pool.rs` passes `(settings.after_calls, settings.route_calls, settings.stream_route_calls(), settings.registry_calls)`. `Threads::choose`:

```rust
        if class == Class::After && state.after >= self.after_calls {
            return None;
        }
        // Route calls and registry calls share one half of the places, so `after` runs keep the other (ruling 5).
        let half_taken = state.route + state.registry >= self.route_calls;
        if class.is_route() && half_taken {
            return None;
        }
        if class == Class::StreamRoute && state.route_stream >= self.stream_calls {
            return None;
        }
        if class == Class::Registry && (half_taken || state.registry >= self.registry_calls) {
            return None;
        }
```

In `wait_for_place`, after the stream count: `if class == Class::Registry { state.registry += 1; }`; in `Place::drop`: `if self.class == Class::Registry { state.registry = state.registry.saturating_sub(1); }`. In `Place::run`, the line of `only` becomes `let only = (class == Class::After || class.is_route() || class == Class::Registry).then_some(self.generation.number);` (a registry entry stays on the generation of its consumer call; ruling 7). In `Place::attempt`:

```rust
            // The entry is a function entry of the registry in the table of this place's generation, or the call fails
            // closed: it never runs another function.
            TopTarget::Registry { name, index } => {
                let function = self
                    .generation
                    .registrations
                    .registries
                    .get(name)
                    .is_some_and(|entries| entries.iter().any(|entry| entry.index == *index && entry.value.is_none()));
                if !function {
                    return Attempt::Ended(Err(CallError::UnknownJob(format!("registry {name} entry {index}"))));
                }
                CallTarget::Registry { index: *index }
            }
```

`pool.rs`:

```rust
    /// The registry calls at one time by default: a quarter of the places of the shared threads, at least 1.
    #[must_use]
    pub fn quarter_of_the_places(&self) -> usize {
        (self.shared_threads.saturating_mul(self.places_of_a_thread()) / 4).max(1)
    }
```

```rust
    /// A hold on the current generation, taken under the lock of the current generation (as `find_route` takes it): until
    /// its drop, the threads of the generation stay, also after a swap.
    pub(crate) fn hold_current(&self) -> RouteHold {
        let generation = {
            let current = self.shared.current_locked();
            let generation = current.clone();
            Shared::hold(&generation);
            generation
        };
        RouteHold { shared: self.shared.clone(), generation }
    }

    /// The longest wait of a function entry for a place (`PoolSettings::registry_wait`).
    pub(crate) fn registry_wait(&self) -> Duration {
        self.settings.registry_wait
    }
```

`find_route` uses it: `let hold = Arc::new(self.hold_current());`. `RouteHold` gets:

```rust
    /// The table of the held generation.
    pub(crate) fn registrations(&self) -> Arc<Registrations> {
        self.generation.registrations.clone()
    }
```

`server_module.js`, in `runCall` after the route line: `if (kind === 'registry') return runRegistry(entry, context)`, and before `runCall`:

```js
/**
 * A function entry of a registry (part 3c-1, ruling 11): `run(input, ctx)`. `ctx.db` is the global `db` (full
 * authority); `ctx.as` is `db.as(ctx.user)` when the server gave a user, else null. The result goes to Rust in a wrapper
 * that this module makes (ruling 10): `{ value }`, the copy of `registryCopy`, or `{ fault }` when the value is not JSON.
 * `undefined` is `null`.
 */
async function runRegistry(entry, context) {
    const user = context.user
    const ctx = ObjectFreeze({ registry: context.registry, entry: context.entry, user, db, as: user === null ? null : db.as(user) })
    const value = await entry.run(context.input, ctx)
    const copied = registryCopy(value === undefined ? null : value)
    const answer = copied.fault === null ? { __proto__: null, value: copied.value } : { __proto__: null, fault: copied.fault }
    return { __proto__: null, result: JSONStringify(answer), record: null }
}
```

`registries.rs` (imports: `std::sync::Arc`, `std::time::Duration`, `ferrobase_data::{Origin, User}`, `serde_json::json`, `crate::{CallError, Class, Place, Pool, TopCall, TopTarget}`):

```rust
/// The outcome of one function entry of a registry (spec 6.4).
#[derive(Debug, Clone, PartialEq)]
pub enum EntryOutcome {
    /// The result, checked against the declaration.
    Answered(Value),
    /// The entry found no place in `PoolSettings::registry_wait` (`server_busy`).
    Busy,
    /// The result is not JSON, is too large, or fails the check of the declaration (`registry_result_invalid`).
    Invalid(ValueFault),
    /// The call failed: a throw, a limit, the memory limit, the end of its thread (`registry_entry_failed`).
    Failed(CallError),
}

impl EntryOutcome {
    /// The code of a failed entry; `None` for an answer.
    #[must_use]
    pub fn code(&self) -> Option<&'static str> {
        match self {
            EntryOutcome::Answered(_) => None,
            EntryOutcome::Busy => Some("server_busy"),
            EntryOutcome::Invalid(_) => Some("registry_result_invalid"),
            EntryOutcome::Failed(_) => Some("registry_entry_failed"),
        }
    }
}

/// One function entry to call.
struct EntryCall<'a> {
    decl: &'a RegistryDecl,
    /// The place of the entry among the entries of its registry, from 0.
    entry: usize,
    /// The index of the registration.
    index: usize,
    generation: u64,
    input: &'a Value,
    caller: Option<&'a User>,
    limit: Duration,
}

impl Pool {
    /// Calls each function entry of the registry `name`, one after the other in registration order (ruling 7), with
    /// `input` and the user that the server acts for (`None` for none). Each entry waits at most `registry_wait` for a
    /// place of `Class::Registry`, runs with the limit of the declaration, and gives one outcome; a failed entry does not
    /// stop the others. The call holds the generation that is current at its start, and each entry runs on it.
    ///
    /// # Errors
    ///
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a data registry.
    pub async fn call_registry(self: &Arc<Self>, name: &str, input: &Value, caller: Option<&User>) -> Result<Vec<EntryOutcome>, RegistryError> {
        let decl = self.registry_decl(name)?;
        if decl.form != RegistryForm::Function {
            return Err(RegistryError::Form(name.to_string()));
        }
        let hold = self.hold_current();
        let generation = hold.generation();
        let indices: Vec<usize> = hold
            .registrations()
            .registries
            .get(name)
            .map(|entries| entries.iter().filter(|entry| entry.value.is_none()).map(|entry| entry.index).collect())
            .unwrap_or_default();
        let limit = decl.limit;
        let mut outcomes = Vec::with_capacity(indices.len());
        for (entry, index) in indices.into_iter().enumerate() {
            outcomes.push(self.call_entry(EntryCall { decl: &decl, entry, index, generation, input, caller, limit }).await);
        }
        drop(hold);
        Ok(outcomes)
    }

    /// Waits for a place of `Class::Registry` on the generation `generation`: at most `registry_wait`; with a held timer
    /// (a test) with no bound.
    async fn registry_place(self: &Arc<Self>, generation: u64) -> Option<Place> {
        let wait = self.registry_wait();
        let place = self.place_in(Class::Registry, generation);
        if wait.is_zero() {
            return tokio::time::timeout(Duration::ZERO, place).await.ok().flatten();
        }
        if self.timer_is_held() {
            return place.await;
        }
        tokio::time::timeout(wait, place).await.ok().flatten()
    }

    /// Runs one function entry and reads its result.
    async fn call_entry(self: &Arc<Self>, call: EntryCall<'_>) -> EntryOutcome {
        let Some(place) = self.registry_place(call.generation).await else {
            return EntryOutcome::Busy;
        };
        let input = json!({
            "input": call.input,
            "registry": call.decl.name,
            "entry": call.entry,
            "user": call.caller.map(crate::lease::user_value),
        });
        let top = TopCall {
            target: TopTarget::Registry { name: call.decl.name.to_string(), index: call.index },
            input: input.to_string(),
            origin: Origin { request_id: String::new(), caller: call.caller.cloned(), depth: 0, chain: Vec::new(), mark: None },
            limit: call.limit,
            job: None,
            route: None,
        };
        match place.run(top).await {
            Ok(text) => match read_result(&text, call.decl) {
                Ok(value) => EntryOutcome::Answered(value),
                Err(fault) => EntryOutcome::Invalid(fault),
            },
            Err(error) => EntryOutcome::Failed(error),
        }
    }
}

/// The value of the result text of a function entry: the wrapper of the JS half (`{"value": …}` or
/// `{"fault": {"path", "why"}}`), read as untrusted JSON, then the check of the declaration (ruling 10).
fn read_result(text: &str, decl: &RegistryDecl) -> Result<Value, ValueFault> {
    if text.len() > MAX_REGISTRY_RESULT_BYTES {
        return Err(ValueFault::new("$", format!("is longer than {MAX_REGISTRY_RESULT_BYTES} bytes of JSON")));
    }
    let not_ours = || ValueFault::new("$", "is not a result of the module");
    let wrapper: Value = serde_json::from_str(text).map_err(|_| not_ours())?;
    let Some(object) = wrapper.as_object().filter(|object| object.len() == 1) else {
        return Err(not_ours());
    };
    if let Some(fault) = object.get("fault") {
        let text = |key: &str| fault.get(key).and_then(Value::as_str).map(str::to_string);
        return Err(match (text("path"), text("why")) {
            (Some(path), Some(why)) => ValueFault { path, why },
            _ => not_ours(),
        });
    }
    let Some(value) = object.get("value") else {
        return Err(not_ours());
    };
    (decl.check)(value)?;
    Ok(value.clone())
}
```

(`crate::lease::user_value` is `pub(crate)`, fact F25; `Pool::place_in` and `Pool::timer_is_held` are `pub(crate)`, facts F13; `TopCall`, `TopTarget`, `Place` and `Class` are public in `shared.rs`.)

- [ ] **Step 5: Run the tests to see them pass**

Run: `cargo test -p ferrobase-js --test registries_call --test registries_load --test route_calls --test shared_pool --test shared_threads --test after --test swap` and `cargo test -p ferrobase --test settings --test route_settings --test serve_settings`
Expected: PASS. The route tests stay green: with no registry call, `state.registry` is 0 and the cap of routes is the one of before.

- [ ] **Step 6: Run the checks of the task**

Run the last commands of the Global Constraints.

- [ ] **Step 7: Commit**

```bash
git add crates/ferrobase-js crates/ferrobase/src/server_code_settings.rs
git commit -m "registries: the class Registry, its places and wait, and call_registry"
```

The commit body lists the checks that stop an attack (the entry from the table of the place, fail closed: the `TopTarget::Registry` arm; the cap and the shared half: P2, P3; the rules of `ctx.as`: P4; the result read again in Rust: `read_result`).

---

### Task 4: The results, the limit, the span and the log lines, and the generation of a call **[Security]**

**Files:**
- Modify: `crates/ferrobase-js/src/registries.rs` (`registry_span`, `report`, the limit override in `call_registry`), `crates/ferrobase-js/src/pool.rs` (`registry_limits`, `set_registry_limit_for_tests`, `registry_limit`), `crates/ferrobase-js/tests/registries_call.rs`

**Interfaces:**
- Consumes: Task 3 (`call_registry`, `call_entry`, `EntryCall`, `read_result`, `EntryOutcome`).
- Produces:

```rust
impl Pool {
    #[cfg(feature = "test-support")]
    pub fn set_registry_limit_for_tests(&self, name: &str, limit: Duration);
    pub(crate) fn registry_limit(&self, decl: &RegistryDecl) -> Duration;
}
// the span `ferrobase.registry`; the lines `registry_entry_failed` (error), `registry_result_invalid` (warn), `registry_busy` (warn)
```

Test rules: as Task 3. The limit is tested with zero (the cut) and one hour (the twin, held at a gate that the test opens). Log lines are read from `server.events` (the capture of this pool's runtime).

- [ ] **Step 1: Add the names with wrong bodies**

In `pool.rs`, add the field `#[cfg(feature = "test-support")] registry_limits: Mutex<std::collections::BTreeMap<String, Duration>>` (doc: "The limits of registries that a test set (`set_registry_limit_for_tests`).") with `Mutex::new(BTreeMap::new())` in `start_with_timer`, `set_registry_limit_for_tests` that does nothing, and `registry_limit` that returns `decl.limit`.

- [ ] **Step 2: Write the failing tests**

Add `TimeoutOf` and `ValueFault` to the `use ferrobase_js::{…}` line of `crates/ferrobase-js/tests/registries_call.rs`, and add:

```rust
/// E1 (spec 6.6, test 2, the log): a failed entry writes one error line with the stack of its throw.
#[test]
fn a_failed_entry_writes_registry_entry_failed_with_its_stack() {
    let server = server(
        "registries.provide('test.greeters', function greetBadly() { throw new Error('the first entry fails') })
registries.provide('test.greeters', () => ({ greeting: 'still here' }))",
    );
    let outcomes = server.greet(json!({ "name": "ann" }), None);
    assert_eq!(outcomes[1], answered("still here"));
    let EntryOutcome::Failed(CallError::Thrown { stack, .. }) = &outcomes[0] else { panic!("{outcomes:?}") };
    assert!(stack.contains("greetBadly"), "{stack}");
    let captured = server.events.captured();
    let failed = captured.events_named("registry_entry_failed");
    assert_eq!(failed.len(), 1, "{:?}", captured.events);
    assert_eq!(failed[0].level, tracing::Level::ERROR);
    assert_eq!(failed[0].field("registry"), Some("test.greeters"));
    assert_eq!(failed[0].field("entry"), Some("0"));
    assert_eq!(failed[0].field("stack"), Some(stack.as_str()));
    assert!(failed[0].field("detail").is_some_and(|detail| detail.contains("the first entry fails")));
    // The twin: the good entry writes no line of a registry.
    assert_eq!(captured.events.iter().filter(|event| event.message.starts_with("registry_")).count(), 1);
}

/// E2 (spec 6.6, test 3; Review Focus 2): a result of the wrong shape, an accessor, a function or a text over 1 MiB is
/// an invalid entry with one warn line; a change of a prototype has no effect on the copy.
#[test]
fn a_result_of_the_wrong_shape_is_registry_result_invalid() {
    let server = server(
        "Object.prototype.toJSON = () => ({ greeting: 'forged' })
Array.prototype.toJSON = () => ['forged']
registries.provide('test.greeters', () => ({ greet: 'x' }))
registries.provide('test.greeters', () => ({ get greeting() { return 'from a getter' } }))
registries.provide('test.greeters', () => () => 1)
registries.provide('test.greeters', () => ({ greeting: 'x'.repeat(1100000) }))
registries.provide('test.greeters', () => undefined)
registries.provide('test.greeters', () => ({ greeting: 'real' }))",
    );
    let outcomes = server.greet(json!({ "name": "ann" }), None);
    assert_eq!(
        outcomes,
        [
            EntryOutcome::Invalid(ValueFault::new("$.greet", "is not a member of a greeting")),
            EntryOutcome::Invalid(ValueFault::new("$.greeting", "is an accessor")),
            EntryOutcome::Invalid(ValueFault::new("$", "is a function")),
            EntryOutcome::Invalid(ValueFault::new("$", "is longer than 1048576 bytes of JSON")),
            EntryOutcome::Invalid(ValueFault::new("$", "is not an object")),
            answered("real"),
        ]
    );
    let captured = server.events.captured();
    let invalid = captured.events_named("registry_result_invalid");
    assert_eq!(invalid.len(), 5, "{:?}", captured.events);
    assert_eq!(invalid[0].level, tracing::Level::WARN);
    assert_eq!(invalid[0].field("path"), Some("$.greet"));
    assert_eq!(invalid[1].field("entry"), Some("1"));
}

/// E3 (spec 6.6, test 4): an entry that loops is cut at the limit of its registry (zero); the thread serves the next call;
/// the twin of one hour ends clean.
#[test]
fn an_entry_that_loops_is_cut_at_its_limit_and_the_twin_of_one_hour_ends_clean() {
    let server = server("registries.provide('test.greeters', (input) => { if (input.loop) { for (;;) {} } return { greeting: 'done' } })");
    server.pool.set_registry_limit_for_tests("test.greeters", Duration::ZERO);
    assert_eq!(server.greet(json!({ "loop": true }), None), [EntryOutcome::Failed(CallError::Timeout(TimeoutOf::Call))]);
    let job = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, server.pool.run_for_tests("noop", "null")).await.expect("an answer") });
    assert_eq!(job.unwrap(), "\"ok\"", "the thread serves the next call");
    let twin = server_with(
        "registries.provide('test.greeters', async (input) => { await __test.wait(input.gate); return { greeting: 'done' } })",
        settings(),
    );
    twin.pool.set_registry_limit_for_tests("test.greeters", Duration::from_secs(3600));
    let held = twin.spawn_greet(json!({ "gate": "e3" }));
    wait_for(&twin.pool, |counts| counts.shared_calls == 1);
    twin.pool.open_for_tests("e3");
    assert_eq!(twin.join(held), [answered("done")]);
}

/// E4: the span of an entry.
#[test]
fn each_entry_has_a_span_ferrobase_registry() {
    let server = server("registries.provide('test.greeters', () => ({ greeting: 'hi' }))\nregistries.provide('test.greeters', () => { throw new Error('no') })");
    let alice = alice();
    server.greet(json!({ "name": "ann" }), Some(&alice));
    let captured = server.events.captured();
    let spans = captured.spans_named("ferrobase.registry");
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].level, tracing::Level::DEBUG);
    assert_eq!(spans[0].fields.get("registry").map(String::as_str), Some("test.greeters"));
    assert_eq!(spans[0].fields.get("entry").map(String::as_str), Some("0"));
    assert_eq!(spans[0].fields.get("outcome").map(String::as_str), Some("ok"));
    assert_eq!(spans[0].fields.get("user.id").map(String::as_str), Some(test_id("alice").as_str()));
    assert_eq!(spans[1].fields.get("outcome").map(String::as_str), Some("error"));
}

/// E5: an entry with no place writes one warn line `registry_busy`.
#[test]
fn a_busy_entry_writes_registry_busy() {
    let gated = "registries.provide('test.greeters', async (input) => { await __test.wait(input.gate); return { greeting: input.gate } })";
    let server = server_with(gated, PoolSettings { registry_calls: 1, registry_wait: Duration::ZERO, ..settings() });
    let first = server.spawn_greet(json!({ "gate": "e5" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    assert_eq!(server.greet(json!({ "gate": "e5b" }), None), [EntryOutcome::Busy]);
    server.pool.open_for_tests("e5");
    assert_eq!(server.join(first), [answered("e5")]);
    let captured = server.events.captured();
    let busy = captured.events_named("registry_busy");
    assert_eq!(busy.len(), 1, "{:?}", captured.events);
    assert_eq!(busy[0].level, tracing::Level::WARN);
}

/// E6 (Review Focus 1; ruling 7): a call keeps the generation of its start; the next call runs the new code.
#[test]
fn a_swap_during_a_call_does_not_move_the_call_to_the_new_table() {
    let server = server(
        "registries.provide('test.greeters', async (input) => { await __test.wait(input.gate); return { greeting: 'old a' } })
registries.provide('test.greeters', () => ({ greeting: 'old b' }))",
    );
    let held = server.spawn_greet(json!({ "gate": "e6" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    let new = format!("{PRELUDE}registries.provide('test.greeters', () => ({{ greeting: 'new' }}))\n");
    server.pool.swap(bundle(&new)).unwrap();
    server.pool.open_for_tests("e6");
    assert_eq!(server.join(held), [answered("old a"), answered("old b")]);
    assert_eq!(server.greet(json!({ "name": "x" }), None), [answered("new")]);
}
```

The captured events are `ferrobase_testlog::Captured` (`events_named`, `spans_named`; an `Event` has `level`, `message` and `field(name)`), which `support::collect_events()` gives through `Events::captured` (fact F26; `tests/route_calls.rs` R14 uses the same API).

- [ ] **Step 3: Run the tests to see them fail**

Run: `cargo test -p ferrobase-js --test registries_call`
Expected: FAIL on assertions: E1, E2 and E5 find no log line, E3 gets `Answered` or a held call (the override does nothing), E4 finds no span. E6 can pass already (Task 3 holds the generation); it stays as the guard of ruling 7.

- [ ] **Step 4: Write the code**

`pool.rs`:

```rust
    /// Sets the limit of the registry `name` for the calls after this one (a test of a limit: zero, and its twin of one
    /// hour).
    #[cfg(feature = "test-support")]
    pub fn set_registry_limit_for_tests(&self, name: &str, limit: Duration) {
        self.registry_limits.lock().unwrap_or_else(PoisonError::into_inner).insert(name.to_string(), limit);
    }

    /// The limit of one call of an entry of `decl`: its declaration's, or the one that a test set.
    pub(crate) fn registry_limit(&self, decl: &RegistryDecl) -> Duration {
        #[cfg(feature = "test-support")]
        if let Some(limit) = self.registry_limits.lock().unwrap_or_else(PoisonError::into_inner).get(decl.name) {
            return *limit;
        }
        decl.limit
    }
```

`registries.rs`: in `call_registry`, `let limit = self.registry_limit(&decl);`. `call_entry` becomes:

```rust
    async fn call_entry(self: &Arc<Self>, call: EntryCall<'_>) -> EntryOutcome {
        let Some(place) = self.registry_place(call.generation).await else {
            tracing::warn!(
                registry = call.decl.name,
                entry = call.entry,
                "registry_busy: an entry of a registry found no place in time; the consumer gets server_busy"
            );
            return EntryOutcome::Busy;
        };
        let span = registry_span(call.decl.name, call.entry, call.caller, place.build_id());
        let input = json!({
            "input": call.input,
            "registry": call.decl.name,
            "entry": call.entry,
            "user": call.caller.map(crate::lease::user_value),
        });
        let top = TopCall {
            target: TopTarget::Registry { name: call.decl.name.to_string(), index: call.index },
            input: input.to_string(),
            origin: Origin { request_id: String::new(), caller: call.caller.cloned(), depth: 0, chain: Vec::new(), mark: None },
            limit: call.limit,
            job: None,
            route: None,
        };
        let started = std::time::Instant::now();
        let result = place.run(top).instrument(span.clone()).await;
        record_end(&span, started, Outcome::of_result(&result));
        let outcome = match result {
            Ok(text) => match read_result(&text, call.decl) {
                Ok(value) => EntryOutcome::Answered(value),
                Err(fault) => EntryOutcome::Invalid(fault),
            },
            Err(error) => EntryOutcome::Failed(error),
        };
        span.in_scope(|| report(call.decl.name, call.entry, &outcome));
        outcome
    }
```

and (imports: `tracing::Instrument`, `crate::trace::{Outcome, PACKAGE, record_end}`, `crate::error::escape_control`):

```rust
/// The span of one entry (ruling 12): `debug`, as the span of an `after` run; `entry` is the place of the entry among the
/// entries of its registry.
fn registry_span(registry: &str, entry: usize, caller: Option<&User>, build_id: &str) -> tracing::Span {
    tracing::debug_span!(
        "ferrobase.registry",
        package = PACKAGE,
        kind = "registry",
        registry,
        entry,
        request_id = "",
        user.id = caller.map(|user| user.id.as_str()),
        build_id,
        duration_us = tracing::field::Empty,
        outcome = tracing::field::Empty,
        reason = tracing::field::Empty,
    )
}

/// The log line of an entry that did not answer: `registry_entry_failed` (error, with the mapped stack) or
/// `registry_result_invalid` (warn, with the path). The texts of server code are escaped.
fn report(registry: &str, entry: usize, outcome: &EntryOutcome) {
    match outcome {
        EntryOutcome::Answered(_) | EntryOutcome::Busy => {}
        EntryOutcome::Invalid(fault) => tracing::warn!(
            registry,
            entry,
            path = %escape_control(&fault.path, MAX_FAULT_TEXT_BYTES),
            why = %escape_control(&fault.why, MAX_FAULT_TEXT_BYTES),
            "registry_result_invalid: an entry of a registry gave a result that its registry does not accept; the consumer drops it"
        ),
        EntryOutcome::Failed(error) => {
            let (detail, stack) = match error {
                CallError::Thrown { message, stack, .. } => (message.clone(), stack.as_str()),
                CallError::LoadFailed(reason) => (format!("the load of the runtime failed: {reason}"), ""),
                CallError::NeverEnds => ("the call awaits a promise that nothing resolves".to_string(), ""),
                CallError::UnknownJob(text) => (format!("the table of the generation has no such entry: {text}"), ""),
                CallError::Timeout(_) | CallError::OutOfMemory | CallError::Recreated(_) | CallError::Abandoned => (String::new(), ""),
            };
            tracing::error!(
                registry,
                entry,
                outcome = error.outcome(),
                reason = error.reason().unwrap_or_default(),
                detail = %detail,
                stack,
                "registry_entry_failed: an entry of a registry failed; the other entries still answer"
            );
        }
    }
}

/// The longest path or reason of a fault in a log line, in bytes.
const MAX_FAULT_TEXT_BYTES: usize = 512;
```

(`escape_control` is `pub(crate)` in `error.rs`: `table.rs` imports it, fact F5. `Outcome::of_result` and `record_end`: fact F25.)

- [ ] **Step 5: Run the tests to see them pass**

Run: `cargo test -p ferrobase-js --test registries_call --test registries_load --test logging`
Expected: PASS.

- [ ] **Step 6: Run the checks of the task**

Run the last commands of the Global Constraints.

- [ ] **Step 7: Commit**

```bash
git add crates/ferrobase-js
git commit -m "registries: the result checks, the limit, the span and the log lines of an entry"
```

The commit body lists the checks that stop an attack (the copy with own data properties and the prototype pollution: E2; the size bound: E2; the cut of a loop: E3; the generation of a call: E6; the escape of texts of server code in log lines: `report`).

---

### Task 5: The README, the spec record, and the master spec

**Files:**
- Modify: `README.md`, `docs/specs/2026-12-14-js-3c-registries-listeners-design.md`, `docs/specs/2026-11-30-ferrobase-design.md`

**Interfaces:**
- Consumes: Tasks 1 to 4 (the names and the rulings as built).
- Produces: documents only.

Test rules: no new test; the full suites run here, one time, by the controller.

- [ ] **Step 1: The README**

In `README.md`, in the section "Server code" (fact F30), after the subsection "Jobs" and before "The log", add:

````markdown
### Registries

A registry is a named extension point that the server declares in Rust: the core, or a Rust package of the server (such as a mail or dav package). Server code gives entries to it while its entry module loads:

```ts
import { registries } from 'ferrobase:server'

registries.provide('<registry name>', value)
```

- A **data** registry takes a JSON value. The server reads it one time at load. The value is copied with its own data properties only: a getter, a function, a class instance, `NaN` or a cycle refuses the bundle with the path of the fault.
- A **function** registry takes a function `(input, ctx) => result`. The server calls it when it needs it, on a shared thread, as an `after` hook runs: `ctx.db` has full authority, and `ctx.as` is `db.as(ctx.user)` when the server acts for a user (else `null`). `kv`, `jobs.enqueue`, `fetch` and the timers work. The result must be JSON that the registry accepts.
- `registries.provide` works only while the entry module loads. After the load it throws `unavailable_here`.
- The names come from the server, never from the app. The declarations in `ferrobase:server` list each registry that the server has (the interface `Registries`). This version of the server declares none, so each name refuses the bundle until a package of the server declares one.

The load refuses a bundle with one of these codes:

| Code | Cause |
|---|---|
| `unknown_registry` | The server declares no registry of the name |
| `registry_conflict` | A second entry for a registry that takes one entry |
| `registry_value` | A data value that is not JSON or that the registry does not accept, or a function for a data registry (and the reverse) |

A function entry that fails does not stop the other entries of its registry. The log gets `registry_entry_failed` (error, with the stack), `registry_result_invalid` (warn, with the path of the fault), or `registry_busy` (warn: no place on the shared threads in 5 s). Registry calls hold at most a quarter of the places of the shared threads, and route calls and registry calls together hold at most half of them, so `after` runs keep the other half. The span of a call is `ferrobase.registry`.
````

- [ ] **Step 2: The spec record**

In `docs/specs/2026-12-14-js-3c-registries-listeners-design.md`, add at the end a section:

```markdown
## 17. Sub-part 3c-1: the rulings, and what the build changed

Date: <the date of this task>. Plan: `docs/plans/2026-12-14-js-3c1-registries.md`; facts: `docs/plans/2026-12-14-js-3c1-registries-facts.md`. Each item is a ruling of the plan. A line "Built as:" says where a fix round changed it.

1. **The catalogue is a value that the binary gives** (`PoolSettings::registries`, `Catalogue::new`), not a static list in `ferrobase-js`. `ferrobase-js` declares no registry. A Rust package of the server exports its `RegistryDecl` constants, and the binary adds them to the catalogue (the owner's instruction of 2026-12-14: mail and dav call app code through registries). The test registries are `test.greeters`, `test.labels` and a third one, `test.theme` (data, one entry), which test 1 of section 6.6 needs.
2. **An entry travels in the fields of the registration record** (`name`, `payload`, `spec`), so the table hash and `registration_differs` cover it with no new code. A data value is at most 256 KiB of JSON.
3. **The load codes** are `LoadError::Registry` with `unknown_registry`, `registry_conflict` and `registry_value`.
4. **Registry calls share the half of the places of route calls**: at most `registry_calls` (a quarter), and route calls and registry calls together at most `route_calls`. `after` runs keep the other half.
5. **No flag in 3c-1.** `registry_calls` and `registry_wait` are pool settings; the flags `--registry-calls` and `--registry-wait-ms` of section 6.4 come with the first consumer.
6. **Entries run one after the other**, in registration order, each with its own wait and limit, on the generation that was current when the consumer called.
7. **`Pool::generation_changed()` is `Pool::swapped()`**, the watch that cron uses.
8. **The result of a function entry** goes to Rust in a wrapper that the module makes (`{value}` or `{fault}`), copied with own data properties only; Rust reads it again, refuses more than 1 MiB, and checks it with the declaration. `undefined` is `null`.
9. **The context** is `{ registry, entry, user, db, as }`; the other primitives are the module exports.
10. **The log lines** are `registry_entry_failed`, `registry_result_invalid` and the new `registry_busy`; the span is `ferrobase.registry` at `debug`, with `entry` the place of the entry in its registry.
11. **Test 7 of section 6.6** uses `crypto.randomUUID()` in the value, not `Math.random()`, so its outcome is not random.
```

Then, for each change that a fix round of Tasks 1 to 4 made to a ruling, add a line "*Built as:* …" under its item. Fill `<the date of this task>` with the date of the commit.

- [ ] **Step 3: The master spec (section 12 items 4 and 5 of the 3c spec, approved by the owner)**

In `docs/specs/2026-11-30-ferrobase-design.md`, change the line of "Registries" (fact F29) to:

```markdown
- **Registries:** the core declares named extension points (search sources, quota, offboard, audit, OAuth scopes). Packages implement them. The core never names a package. Part 3c builds the mechanism: the binary gives the catalogue, with the registries of each Rust package of the server. Each named registry comes with its core consumer.
```

and the 3c row of the table of parts to:

```markdown
| 3c | Registries and listeners | 3a, 3b | 3c-1, registries: built (`docs/specs/2026-12-14-js-3c-registries-listeners-design.md`, sections 6 and 17; plan `docs/plans/2026-12-14-js-3c1-registries.md`). 3c-2 and 3c-3, listeners: deferred by the owner on 2026-12-14 until an app needs a custom protocol |
```

Do not change the lines of "Listeners" (items 1 to 3 of section 12 of the 3c spec wait for 3c-2).

- [ ] **Step 4: The full suites (the controller, one time)**

Run: `cargo test --workspace`, `cargo test --workspace --features ferrobase-js/test-support`, the three clippy runs and `cargo fmt --all --check` of the Global Constraints, `pnpm --dir client typecheck` and `pnpm --dir client test`.
Expected: PASS. A failure is fixed at its root cause (Global Constraints).

- [ ] **Step 5: Commit**

```bash
git add README.md docs/specs/2026-12-14-js-3c-registries-listeners-design.md docs/specs/2026-11-30-ferrobase-design.md
git commit -m "docs: registries in the README, the record of 3c-1, and the master spec"
```
