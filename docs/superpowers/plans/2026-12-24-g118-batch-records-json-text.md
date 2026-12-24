# G118: batch without records, stored json stays text — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A server-code `db.batch` reads and returns no record, and a `json` value read from the database stays its JSON text (in the row that a write reads and in the change records) until code needs the value.

**Architecture:** (1) `TxRequest::Write` gets a `records: bool`; JS sends `false` for `batch` and `delete`, `true` for `create` and `update`; the flag reaches `Place::records` in a transaction, in a hook, and in the outside write and job-key paths. (2) A new `Value::StoredJson(StoredJson)` variant: `Value::from_stored` for a `json` field checks the text with a scan that builds no value (`serde::de::IgnoredAny`) and keeps the text. It serializes as raw JSON (`serde_json::value::RawValue`), compares by value with `Value::Json`, and is never re-checked for depth and numbers. `capture::to_changes`, `record_changes`, `audit_changes`, `read_row` and `stored_record` all get it through `from_stored` with no other change. Note (fact check): `from_stored` is also the conversion of every read (`select_rows` callers at `database.rs:5853`, `:6336`, `:6570`, `search_read.rs:340`), so snapshots, `find`/`get`, search and the sync feed all get `StoredJson` too. `aggregate.rs:449` and `end_value` (`database.rs:6669`) turn the value into a `Scalar`; a json value is `NotAScalar` there today and stays so.

**Tech Stack:** Rust (ferrobase-data, ferrobase-js, ferrobase-migrate, ferrobase-pkg-mailproto), serde_json (`preserve_order`, `arbitrary_precision`, add `raw_value`), QuickJS server JS (`server_module.js`).

**Spec:** TinyCld request G118 (FERROBASE-GAPS.md of tinycld v1-reports, commit 8cba2766) plus the controller's correction of part (2) of 2026-12-24 (copied in "Spec text" below).

## Spec text (binding)

- Part 1: the ops of `batch` run with `records: false` in a transaction, in a hook and outside both; the answer to JS has no rows; the stored answer of a job key has none. `create` and `update` still return the record.
- Part 2 (correction): a `json` value read from the database stays its JSON text — in the row a write reads and in the change records — until some code needs the value. An update that does not name the field, and the reassign, build no value of it and do not re-check its depth/numbers. Feed and hooks get the same JSON as today, made from that text. A stored text that is not valid JSON is still detected, by a scan that builds no value, with the same result as today. The audit log (`capture.rs` `audit_changes`) is covered. Rules and filters do not change (they cannot name a json field).
- Bars (stated before any measurement):
  - **B1 (batch):** in an offboard hook at the default runtime memory (128 MiB), `db.batch` of 20 updates of a small field on 20 rows that each hold 1 MiB of `json` text of `{"a":1}` objects passes. Today it fails at 4 updates.
  - **B2 (reassign):** a user delete with a new owner that reassigns 40 rows, each with 1 MiB of `json` text of `{"a":1}` objects, with no client following the collection, adds less than **500 MiB** of peak heap (counting allocator, from before the delete call to after the next write returns, which is after the publish of the delete). Today about 4.7 GiB of RSS.
  - **B3 (core/rules pattern):** the same hook as B1, but its ids come from `db.aggregate` (groupBy `id`) and it moves `owner`, as TinyCld's `offboardRules` does without its `find`, passes at 128 MiB.

## Global Constraints

- TDD: each test red on an assertion first; show the first red. No sleeps or time bounds except HANG_GUARD. No fixed ports. No unwrap/expect/unreachable on production paths. Never build SQL text from a variable (bind values). No new process-wide state in production code. Edit files with Edit/Write only. Stage named paths. Each commit compiles.
- Builds and tests only on brokkr: `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-g118 -- env CARGO_BUILD_JOBS=16 <cargo cmd>`. Foreground, Bash timeout 600000, never background. Locally (on brokkr) run only the task's own tests, `cargo fmt --all --check`, and `cargo clippy -p <changed crates> --all-targets -- -D warnings`. Task 1 changes a shared type (`Value`): run `cargo clippy --workspace --all-targets -- -D warnings` before the push.
- buri-run copies the tree late: for a red proof do not edit the tree until the run's output shows the build started.
- No mention of Claude or AI in commits. No attribution lines.
- Comments say why, not what; follow the house prose style of the file (short ASD-STE100 sentences).

## Security checklist (every implementer brief carries it; every review checks it)

1. **Scope and authority:** `records: false` must not change which rules, guards, field read rules or hooks run. A `create`/`update` must still return the record as `read_row` reads it (no read rule bypass, no field the caller may not see: the current answer is unchanged).
2. **Fail closed on the wire:** a `write` message with no boolean `records` is an `invalid_request`, not a default.
3. **Stored text trust:** `StoredJson` is only built after the no-value scan accepted the text (private constructor). A text that is not JSON gives the same `StoredValueError::Json` as today, so `read_row` fails with `storage` and `to_changes` marks the row unreadable as today. Serializing a `StoredJson` must never emit text that the scan did not accept (no JSON injection into a frame or a hook input).
4. **Limits on size, time and count:** no new unbounded buffer. A `StoredJson` holds one copy of the text; it adds no per-row copy beyond today's raw capture bytes. The scan must accept exactly what today's parse accepts. Fact check (serde_json 1.0.154, `de.rs:1102` `ignore_value`, `read.rs:1076` `ignore_escape`): `from_str::<IgnoredAny>` (and `from_str::<&RawValue>`) is iterative and has NO recursion limit, and does NOT check `\u` surrogate pairs. Today's `from_str::<serde_json::Value>` fails at depth 128 (`RecursionLimitExceeded`) and on a lone surrogate (`read.rs:964`, `:1010`). So an `IgnoredAny` scan accepts texts that fail today, and `serde_json::to_value` of such a `StoredJson` (hook inputs, JS replies, audit) then fails with a new error. Correction (design change, owner to confirm): the scan is a visitor that builds nothing but goes through `deserialize_any` (as `serde_json::Value`'s Deserialize does), so the recursion limit and the string check are the same as today; strings come as borrowed `&str` or through the reused scratch buffer.
5. **Threads and races:** no change to the writer thread order; publish still runs before the next write.
6. **Durability across restarts:** a job key's `_writes.answer` for `batch` is `[]`; a replay of a batch key returns no rows. Old stored answers (with rows) still parse (no format change of the column).
7. **Descriptors and temp files:** test tempdirs 0700 (existing helpers).
8. **Equality:** `StoredJson == Json` compares by value (parses only when a write names the field), so a field write rule and `update_row` keep today's decisions. Two equalities exist today and both must stay: `update_row` (`database.rs:1905`) uses `Value`'s `==` (under `arbitrary_precision` a number compares by its text: `1.0 != 1`); the field write rule uses `same_value` → `same_json` (`database.rs:1556-1580`: numbers by value, key order ignored). A `StoredJson` side of `same_value` must be parsed and compared with `same_json`, not with `Value`'s `==`.

## Review Focus

1. A Rust site that matches `Value::Json` with `if let`/`matches!`/a `_` arm silently skips `StoredJson` (for example `mailproto/src/http/parts.rs:321` reads stored `parts` and would fall to `unwrap_or_default`). Every site in the list of Task 1 Step 5 gets a test or a stated reason.
2. A stored json text written by raw SQL with whitespace (`{ "a" : 1 }`): the feed, hooks and `get` must give the same JSON value as today (bytes may keep the whitespace; ruling R2).
3. `update` that names the json field with the same value: no write-rule refusal and no column assignment change versus today (Task 1 test `an_update_that_sets_the_same_json_is_unchanged_for_a_write_rule`).
4. A job run again (replay) of a `batch` key, and of an `update` key, gives the same answer as the first run (Task 2 tests).
5. A stored json whose depth is above `MAX_JSON_DEPTH` (raw SQL): an update of another field now passes (ruling R1); an update that names it with a deep value is still refused.

---

### Task 1: `Value::StoredJson` — stored json stays text (part 2, bar B2)

**Files:**
- Modify: `Cargo.toml` (workspace `serde_json` features: add `"raw_value"`)
- Modify: `crates/ferrobase-data/src/scalar.rs` (type `StoredJson`, `Value::StoredJson`, `from_stored` (`:248`), manual `PartialEq` for `Value` (derive at `:176`), `Serialize`, `TryFrom<&Value> for Scalar` (`:281`), `impl ToSql for Value` (`:404`: borrow the text, no copy), the fit check at `scalar.rs:93`)
- Modify: `crates/ferrobase-data/src/database.rs` (`same_value` ~1556, the json normalize arms ~1665, any exhaustive match the compiler names)
- Modify: `crates/ferrobase-data/Cargo.toml` (the crate has `autotests = false` and one `[[test]] integration` = `tests/main.rs`: add `[[test]] name = "reassign_memory" path = "tests/reassign_memory.rs"`, or the file is never built)
- Modify: `crates/ferrobase-data/src/audit.rs` (`recorded`: a `StoredJson` longer than `MAX_VALUE_BYTES` gives `{"_truncated": text.len()}` with no parse)
- Modify: each site of Step 5 that the compiler or the audit names
- Create: `crates/ferrobase-data/tests/reassign_memory.rs` (its own test binary: it holds the counting `#[global_allocator]`)
- Test: unit tests in `scalar.rs`; `crates/ferrobase-data/tests/field_write.rs` (a module of the `integration` binary; it already has a json field `meta` with a write rule, `field_write.rs:30`); `crates/ferrobase-data/src/audit_tests.rs` (the `mod tests` of `audit.rs`, `audit.rs:968`)
- Fix: test code that destructures a stored json value with a `_`/`other` arm and so fails at run time, not at compile time: `crates/ferrobase-data/tests/read_fragment.rs:529` (audit rows: `Some(other) => panic!`), `crates/ferrobase-pkg-mailproto/tests/deliver.rs:280` (`let Some(Value::Json(parts)) = … else { panic! }`); exhaustive matches in `crates/ferrobase-migrate/tests/property/model.rs:139-163` fail at compile time.

**Interfaces:**
- Produces (in `ferrobase_data`, re-exported beside `Value`):
  - `pub struct StoredJson(Arc<str>)` — `Clone, Debug`; no public constructor except `StoredJson::checked(text: &str) -> Result<StoredJson, serde_json::Error>` (scan with `serde_json::from_str::<serde::de::IgnoredAny>`, then keep the text).
  - `StoredJson::text(&self) -> &str`; `StoredJson::value(&self) -> Result<serde_json::Value, serde_json::Error>` (parses on demand; callers map the error, no unwrap).
  - (Fact check of the scan: see Security item 4. `IgnoredAny` has no depth limit and no surrogate check; use a no-value visitor through `deserialize_any`.)
  - `Value::StoredJson(StoredJson)`; `Value` keeps `#[serde(untagged)]` Serialize; `StoredJson` serializes as raw JSON through `RawValue` (no tree). Fact check: serde_json has no public way to borrow a `&RawValue` from a `&str` (`RawValue::from_borrowed` is private, `raw.rs:122`). From `Arc<str>` each serialize must call `serde_json::from_str::<&RawValue>` (a new scan) or `RawValue::from_string` (a copy and a scan). Holding `Arc<RawValue>` (`Arc::from(Box<RawValue>)`) avoids both; `Box<RawValue>` alone is not cheap to clone (`Clone` copies the text), and rows are cloned (`merged_row`, `sync::matching::row_as_sent`, `after::parts`). serde's `rc` feature is off, so serialize through `&**arc`.
  - Fact check of `to_value`: with `raw_value` on, `serde_json::to_value` of a `RawValue` parses the text into a full tree (`value/ser.rs` `RawValueEmitter::serialize_str` → `crate::from_str`), numbers kept as text under `arbitrary_precision`. `to_string`/`to_writer` write the text as is.
  - `PartialEq for Value` by hand: `StoredJson` vs `StoredJson` equal when texts are equal, else by parsed value; `StoredJson` vs `Json` by parsed value; every other pair as the derive did. A parse failure compares unequal. "By parsed value" here is `serde_json::Value`'s `==` (as `update_row` needs); `same_value` keeps `same_json` (Security item 8).

- [ ] **Step 1: Write the reassign memory test (bar B2)** in `crates/ferrobase-data/tests/reassign_memory.rs`:
  - A counting allocator over `std::alloc::System` with `current` and `peak` (`AtomicUsize`) and `reset_peak()`; one `#[test]` only in this binary, so no other test allocates beside it. Comment: a global allocator is test-only state of this one binary (ruling R4).
  - This file is its own binary: it cannot call the helpers of `tests/offboard.rs` (a module of `tests/main.rs`). Copy what it needs: `USERS`, `GUARD`, `PRIVATE_DDL`, `open_at` (`offboard.rs:164`), `parties` (`:229`), `offboard` (`:313`, `fx.db.offboard_write(...)`), and declare `#[path = "support/mod.rs"] mod support;` for `support::ddl` (it has no `crate::` use).
  - Schema: copy the `notes` collection of `tests/offboard.rs` (`offboard.rs:69`: `title`, `owner` (`relation` to users, `offboard: "reassign"`)) and add `data` (`json`); it has no `data` field today. Seed users `leaver`, `heir`, and 40 rows owned by `leaver`; write each `data` text by raw SQL on the writer (`Database::with_writer`, `database.rs:8029`), text = `[` + `{"a":1}` repeated with `,` to at least 1,048,576 bytes + `]`, so no seed parse is counted. Use an `on_commit` that drops the commit (the `open_with` of `offboard.rs` keeps each commit in a `Vec`).
  - `let base = reset_peak();` run the delete with `to = heir` (as `tests/offboard.rs::offboard` does, `parties(Some("heir"))`, empty plan), then one small write of another row, then `let added = peak() - base;`. Fact check: `publish` runs on the writer thread in the `WriterCommand::Offboard` arm (`database.rs:5626-5636`) before `reply.send` (`:5658`), so the delete call itself returns after publish; the next write is not needed for that, but is harmless. The counting allocator does not see SQLite's own `malloc` (bundled SQLite does not use the Rust global allocator), nor work that `on_commit` listeners do later on other threads (sync hub, `after` runs).
  - `assert!(added < 500 * 1024 * 1024, "the reassign added {added} bytes of heap")`, and assert the 40 rows now have `owner == heir`.
- [ ] **Step 2: Run it; expect FAIL** with an `added` of several GiB. Run: `buri-run … -- env CARGO_BUILD_JOBS=16 cargo test -p ferrobase-data --test reassign_memory`. Record the number in the ledger.
- [ ] **Step 3: Write the unit tests** (scalar.rs `mod tests`):
  - `a_stored_json_text_stays_text`: `Value::from_stored(&FieldType::Json, ValueRef::Text(br#"{"b":[1,2]}"#))` is `Value::StoredJson(_)` with `text() == r#"{"b":[1,2]}"#`, and `serde_json::to_string(&value) == r#"{"b":[1,2]}"#`.
  - `a_stored_text_that_is_not_json_fails_as_before`: `from_stored(Json, b"not json")` is `Err(StoredValueError::Json(_))` (the existing case at `scalar.rs:459` keeps passing). Add (fact check, Security item 4): a text 200 levels deep (`[` × 200 + `]` × 200) and the text `"\ud800"` (a lone surrogate) are `Err(StoredValueError::Json(_))`, as today; both pass an `IgnoredAny` scan.
  - `stored_json_equals_the_parsed_value`: `StoredJson("{ \"a\" : 1 }") == Value::Json(json!({"a":1}))`, `StoredJson("[1]") != Value::Json(json!([2]))`, two `StoredJson` with texts `{"a":1}` and `{ "a":1 }` are equal.
  - `a_stored_json_is_no_rule_operand`: `Scalar::try_from(&stored)` is `Err(NotAScalar)`.
  - `a_deep_stored_json_fits_its_field`: a `StoredJson` 70 levels deep passes the fit check (`scalar.rs:93`), a `Value::Json` 70 deep still fails.
- [ ] **Step 4: Write the write-path tests** (beside the existing write-rule tests in `crates/ferrobase-data/tests/field_write.rs`, and audit tests in `audit_tests.rs`):
  - `an_update_of_another_field_keeps_a_deep_stored_json`: a row whose `data` was written by raw SQL 70 levels deep; a record update of `title` passes and leaves the `data` text byte-equal.
  - `an_update_that_sets_the_same_json_is_unchanged_for_a_write_rule`: a field write rule on `data` that refuses any change; an update that sends `data` equal by value to the stored text (different key spacing in storage) is allowed, as today. Also a stored `{"n":1.50}` and a sent `{"n":1.5}` are allowed (today's `same_json`; `Value`'s `==` would refuse it).
  - Run these with `cargo test -p ferrobase-data --test integration field_write::` and `cargo test -p ferrobase-data --lib audit::tests::` (the crate has one integration binary, `integration`).
  - `the_audit_log_truncates_a_large_stored_json_without_a_value`: a registered json field whose stored text is longer than `MAX_VALUE_BYTES`; a delete writes `{"_truncated": <text length>}` for it.
- [ ] **Step 5: Run all new tests; expect FAIL** (compile errors for the missing type count as the red of Step 3 only after Step 1's red is recorded).
- [ ] **Step 6: Implement.** `StoredJson`, the variant, `from_stored` (`(ValueRef::Text(t), FieldType::Json) => Value::StoredJson(StoredJson::checked(text(t)?).map_err(StoredValueError::Json)?)`), Serialize, PartialEq, TryFrom, the fit arm `(FieldType::Json, Value::StoredJson(_)) => true` (ruling R1), `same_value` (correction: a `StoredJson` side is parsed with `value()` and compared with `same_json`, as a `Json` pair is; `Value`'s `PartialEq` compares numbers by text and would change write-rule decisions), the `ToSql` arm (`scalar.rs:404`), the audit `recorded` arm (`audit.rs:961`). Then audit each site below; each gets an arm that keeps today's behavior (parse with `value()` only where the value is needed, map its error to the site's existing storage error):
  - `ferrobase-pkg-mailproto/src/http/parts.rs:321` (reads stored `parts`: must parse the `StoredJson`; add a test that a stored message's parts read back)
  - `ferrobase-data/src/write_key.rs:226` (hash of an op's value: a `StoredJson` hashes as its parsed value, so the hash equals today's; reachable when a Rust caller puts a value it read into an `Op`)
  - `ferrobase-migrate/src/sql.rs:57`, `ferrobase-migrate/src/decisions.rs:137` (exhaustive matches), `ferrobase-migrate/src/generate.rs:778` (a `matches!`-like arm `(_, Value::Null | Value::Json(Null))` in a match with `_ =>`) (schema defaults and backfill values: `StoredJson` never reaches them; give the arm `text()` and say why in one line)
  - `ferrobase-data/src/schema.rs:1185` (`matches!(default, Value::Null | Value::Json(Null))`). Correction: `schema.rs:979` is not a `matches!`; it builds `Value::Json` in `default_value`. A field default always comes from `default_value` (schema JSON), never from a stored row, so `StoredJson` never reaches `:1185`; no change, say why in one line.
  - Fact check of the sweep (non-test code, all crates, also the aliases `RowValue`, `DataValue`, `Data`, `Cell`): the only sites that match `Value::Json` are `scalar.rs:93,281,404`, `database.rs:1558,1665`, `write_key.rs:226`, `schema.rs:1185`, `migrate sql.rs:57`, `decisions.rs:137`, `generate.rs:778`, `mailproto http/parts.rs:321`. `ferrobase-js` (`lease.rs`, `after.rs`, `primitives.rs`), `ferrobase-sync`, `ferrobase-pkg-dav` and `ferrobase-pkg-fbtest` match no `Value::Json`; they serialize rows with serde.
  - every exhaustive `match` on `Value` that the compiler names in any crate (`cargo check --workspace --all-targets`), and a `grep -rn "Value::Json" crates` sweep for `if let`/`matches!`/`_ =>` sites in non-test code; list each in the commit message body.
- [ ] **Step 7: Run** `cargo test -p ferrobase-data --test reassign_memory`, the Step 3/4 tests, `cargo test -p ferrobase-data --test integration read_fragment::`, `cargo test -p ferrobase-pkg-mailproto` (the parts test and `deliver` by name), `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`. Expected: all pass; record `added` of B2 in the ledger.
- [ ] **Step 8: Commit** `feat(data): a stored json value stays its text until code needs it` (named paths).

### Task 2: `batch` reads and returns no record (part 1, bars B1 and B3)

**Files:**
- Modify: `crates/ferrobase-data/src/session.rs:530` (`TxRequest::Write { authority, ops, records: bool }`)
- Modify: `crates/ferrobase-data/src/tx.rs:151,185` (pass `records` into `Place`)
- Modify: `crates/ferrobase-data/src/database.rs`: `write_unless_gone` (fn `:9576`, command `records: true` at `:9591`) and `write_job_unless_gone` (fn `:9730`, command at `:9747`) take `records: bool` from the caller. Correction: `:9472` is the command of `write_checked_also` (fn `:9414`, client and Rust-API writes) and `:9706` of `write_unless_gone_marked` (fn `:9687`, Rust functions through `package_scope.rs:327`); both keep `records: true`. `WriteCommand`/`Run`/`Place` already have `records` (`database.rs:2344`, `:2816`, `:3660`); `write_batch` already uses it (`:3004`, `:3026`).
- Modify: `write_batch` (`database.rs:3040-3046`): today a create's `(collection, id)` goes into `created` (stored as `_writes.created` of a job key) only in the `Ok(Some(record))` arm. With `records: false`, `apply` gives `Ok(None)`, so a job `db.batch` of creates would store no `created`, and `job_answers_hold` / `creates_as_updates` (spec 11.4, `primitives.rs:2086`) would not find the run's rows after a divergence. Take the id from the insert op (`id_text` of its row, before `apply`) instead (correction; the plan missed it).
- Modify: `crates/ferrobase-js/src/primitives.rs:651-663` (parse a required boolean `records` of the `write` message), the outside path that builds `Target` (`:1968-1976`), `Target` (`:2066`), `Ready` (`:2138`), `before_session` (`:2153`) and `with_session` (`:2180-2226`, the call at `:2222-2223`) carry it. Other `TxRequest::Write { … }` patterns at `:768`, `:794`, `:815`, `:852`, `:935`, `:952`, `:1585` use `..` and need no change.
- Modify: `crates/ferrobase-js/src/server_module.js` (`write` at `:2282-2285`, `create` `:2307`, `update` `:2314`, `delete` `:2319`, `batch` `:2324-2330`: `write(fn, ops, key, records)`: `create`/`update` `true`, `delete`/`batch` `false`). `batch` already returns `undefined` (it does not return the `write` result).
- Modify: every other `TxRequest::Write` constructor the compiler names: `records: true`. Correction: `crates/ferrobase-pkg-fbtest/src/channels.rs` has none. They are: `tx.rs:837,862` (unit tests), 47 sites in `crates/ferrobase-data/tests/*.rs`, `crates/ferrobase-js/tests/seat.rs:530`, and the pattern `TxRequest::Write { ops, .. }` in `crates/ferrobase-js/tests/support/mod.rs:600` (no change).
- Create: `crates/ferrobase-js/tests/batch_records.rs`, add `mod batch_records;` to `crates/ferrobase-js/tests/main.rs` (the crate has `autotests = false` and one `[[test]] integration` = `tests/main.rs`).

**Interfaces:**
- Consumes: Task 1's `StoredJson` (rows seeded with stored json).
- Produces: `TxRequest::Write { authority: Authority, ops: Vec<Op>, records: bool }`; `Database::write_unless_gone(authority, origin, ops, session, records: bool, claim)` and `write_job_unless_gone(authority, origin, key, ops, session, records: bool, claim)` (keep the existing parameter order, `records` before `claim`).

- [ ] **Step 1: Write the tests** in `crates/ferrobase-js/tests/batch_records.rs`, with the harness of `tests/offboard.rs` (offboard hooks; `server()` at `offboard.rs:222`) and `tests/primitives.rs` (routes, jobs), default `RuntimeSettings` (128 MiB, `runtime.rs:219`). The `alpha/notes` collection of `tests/offboard.rs` has no json field: the test needs its own schema with `data` (`json`). Seed 20 `notes` rows, each `data` = 1 MiB of `{"a":1}` objects written by raw SQL, `owner = leaver`.
  - `a_batch_of_20_updates_beside_large_json_passes_in_an_offboard_hook` (B1): the main offboard hook runs `await db.batch(ids.map(id => ({ update: 'notes', id, set: { title: 'x' } })))` with ids from `db.aggregate('notes', { groupBy: ['id'] })`; the delete commits; all 20 titles are `x`.
  - `a_batch_moves_the_owner_as_offboard_rules_does` (B3): same, `set: { owner: to.id }`, the delete has a new owner; all 20 owners are the heir.
  - `batch_gives_undefined_and_create_gives_the_record`: in a route, outside a transaction and inside `db.transaction`: `await db.batch([...])` is `undefined`; `await db.create(...)` and `await db.update(...)` return the record with its fields as today.
  - `the_stored_answer_of_a_job_batch_key_has_no_rows`: a job that runs `db.batch([{create…}, {update…}])`; `_writes.answer` of its key is `[]`. Correction: `Database::stored_job_answer` (`database.rs:9801`) always gives `records: Vec::new()` (the number only), so it cannot show the answer; read the column by SQL (`SELECT answer, created FROM _writes WHERE user = '' AND key = ?1`, as `tests/job_keys.rs:182` reads `_writes`). Also assert `_writes.created` still holds the create of the batch (see the `write_batch` item in Files). A job run again with the same key returns and writes nothing new; a job `db.update` key still stores and replays the record.
  - `a_write_message_with_no_records_flag_is_refused`: a raw `write` message without `records` gets `invalid_request`. Correction: `tests/primitives.rs` has no raw-message path. Write it as a unit test in the `mod tests` of `crates/ferrobase-js/src/primitives.rs` (`:2309`), which builds raw JSON requests and calls `hook_request` / `parse` (`primitives.rs:597`); run it with `cargo test -p ferrobase-js --lib primitives::tests::`.
- [ ] **Step 2: Run; expect FAIL.** B1 fails with the memory error of the runtime; the job test fails on a non-empty answer. Run: `buri-run … -- env CARGO_BUILD_JOBS=16 cargo test -p ferrobase-js --test integration batch_records::` (correction: the test target is `integration`, not `main`). Record the first red.
- [ ] **Step 3: Implement** the flag through every layer listed in Files. JS sends `records` as an own property of the message. A missing or non-boolean `records` is `invalid(&name, "a write has a boolean records")`.
- [ ] **Step 4: Run** the Step 1 tests, `cargo test -p ferrobase-data --lib tx::`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(js): db.batch reads and returns no record` (named paths).

### Task 3: docs and the server API text

**Files:**
- Modify: the server API reference that documents `db.batch` and a `json` field's read (find with `grep -rn "db.batch" docs client/src`). Fact check: there is no `crates/ferrobase-js/*.d.ts`; the `ferrobase:server` types are `client/src/server.d.ts`, and `batch` there (`:204`) already returns `Promise<void>`. The spec that names `db.batch` is `docs/specs/2026-12-06-js-runtime-3-design.md`.
- [ ] **Step 1:** State in the docs: `batch` returns nothing and reads no record back; a stored `json` value is sent as its stored text; an update of another field does not re-check a stored json value (R1).
- [ ] **Step 2:** `cargo fmt --all --check`; if a `.d.ts` changed, the repo's type test for it (name it in the commit).
- [ ] **Step 3: Commit** `docs: batch returns no records; stored json stays text`.

## Rulings (SDD ledger)

| # | Ruling | Cost if wrong |
|---|---|---|
| R1 | A `StoredJson` is not re-checked for depth and numbers (TinyCld's exact request). An update of another field on a row whose stored json a raw write left too deep now passes. | A raw-SQL deep value stays readable and is sent; a client with a parser recursion limit below 64 could fail on it. Raw SQL is full-trust code. |
| R2 | Feed, hooks and replies send the stored text as is. Stored texts from the record path are serde_json's compact form, so bytes are as today; a raw-SQL text with whitespace keeps it. | Byte-level differences only for raw-SQL texts; the JSON value is the same. |
| R3 | The audit `_truncated` count of a `StoredJson` is its text length, not the length of a re-serialized value. | Equal for record-path texts; a raw-SQL text with whitespace gives a larger number. |
| R4 | The counting allocator is test-only state of one test binary; no production allocator change. | None in production. |
| R5 | `records` is a required boolean of the `write` message (fail closed). | A third-party bundle built against an old `server_module.js` cannot exist: the module is embedded in the binary. |
| R6 | No sharing of unchanged column bytes between old and new capture copies (B2 passes without it). | About 2× the stored bytes of a large reassign stay in memory until publish. |

## Ledger

(Task results, first reds, review rounds, rulings added during work.)

- Fact check 2026-12-24 (against origin/main 02320e188). Open for the owner: (a) the scan: a no-value `deserialize_any` visitor (same acceptance as today) in place of `IgnoredAny` (Security item 4); (b) `StoredJson` storage: `Arc<RawValue>` or `Arc<str>` with a scan per serialize; (c) `_writes.created` of a job `batch` with `records: false` (Task 2 Files); (d) B2 counts Rust heap only (no SQLite `malloc`, no listener threads) against an RSS baseline.

### Rulings after the fact check (controller, 2026-12-24)

- R7: the scan is a visitor that builds nothing and goes through `deserialize_any` (same recursion limit 128 and same surrogate check as today's parse), not `IgnoredAny` — the spec says "with the same result as today" — cost if wrong: CPU of one walk per read, no memory.
- R8: a `StoredJson` holds `Arc<RawValue>` (one copy, serialize writes it as is, clone is cheap) — cost if wrong: a later change of the holder type, internal only.
- R9: `same_value` keeps `same_json`: a `StoredJson` side is parsed and compared with `same_json` (write-rule decisions as today); `update_row` compares two `StoredJson` by text first — cost if wrong: an extra column assignment, no wrong data.
- R10: `_writes.created` keeps the creates of a job batch with `records: false` (the ids come from the ops, not from read-back records) — spec keeps replays and divergence as they are — cost if wrong: none; dropping it would break a run again.
- R11: B2 is measured as Rust heap (counting allocator), not RSS. SQLite's page cache is bounded by its own cache size, not by the row count — cost if wrong: RSS above heap by the page cache (a fixed amount).
- R12: `StoredJson` reaches every read path (snapshots, find/get, search, feed), as the spec asks ("a json value read from the database stays its JSON text") — cost if wrong: a site that needs the value parses it; Task 1 audits each.
