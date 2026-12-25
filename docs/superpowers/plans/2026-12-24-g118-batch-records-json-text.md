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

---

# Part G121 (folded in by the coordinator, 2026-12-24)

Owner accepted D1-D5 as recommended (D1 `{ record: false }`, the README names the difference from a batch op's `record`; D2 `written_not_sent`; D3 own `seq` property only for that code; D4 unknown write-option keys are a TypeError that names the key and the allowed keys; D5 `"seq": N` in every error body of a route call that committed, same rule as RPC `ErrorBody.seq`). The design (parseWritten with ctx.catch, the half-of-call-memory guard, the facts test first) is accepted. If the Task 4 facts test fails, STOP and bring the fallback to the coordinator before building it. Draft rulings R14-R22 are renumbered R16-R24 here (R14, R15 are taken by Task 1).


Draft plan tasks for the G118 plan (`docs/superpowers/plans/2026-12-24-g118-batch-records-json-text.md`). Checked on
commit 40af336c7 (Task 1 done). Line numbers are of that commit.

## Facts (checked on the code)

### a. The call memory limit and the reply of a write

- A call on a shared thread (job, route, RPC, `after` hook, registry function) has its own QuickJS runtime. Its limit is
  `shared_call_memory_bytes`, 16 MiB (`pool.rs:149`), or `routeMemoryMb` for a route or RPC call (`pool.rs:607-628`,
  `route_memory_of` `pool.rs:1844`). The engine sets it with `runtime.set_memory_limit(memory)` (`engine.rs:335`).
  A hook runs on the write runtime, 128 MiB (`runtime.rs:219`, `RuntimeKind::Write`).
- The same number is a second limit in Rust (the M5 ruling): the bytes that Rust holds for a call (answers in the
  mailbox, request texts not answered) (`Control::count_bytes`, `runtime.rs:479-492`; limit `runtime.rs:883-887`, per
  call `runtime.rs:948-951`). An answer that takes the call over it is not queued, and the call ends `OutOfMemory` at
  once (`runtime.rs:961-967`, `engine.rs:1605-1611`). No JS can catch this end.
- The reply of an outside write: `TxRequest::Write` (`primitives.rs:1967-1982`) → `write` → `before_session` /
  `with_session` → `Database::write_unless_gone` (`database.rs:9593`, `records: true` at `:9608`) or
  `write_job_unless_gone` (`:9747`, `records: true` at `:9764`) → `write_batch` (`:3013`) → `finish_batch` (`:3197`)
  commits, with `_writes.answer` = `job_answer` (`:3130`, the full rows for a job key). Then `outside.note_commit(seq)`
  (`primitives.rs:1980`), `TxReply::Written(records)` (the seq is dropped), `reply_text` (`primitives.rs:2229`;
  `serde_json::to_value` builds a Rust tree, Rust heap, not counted) gives `{"written":[…]}`.
- The text reaches JS in `Action::Resolve` (`engine.rs:597-604`): `resolve.call((text,))` makes a JS string of it. A
  failure there is `ran.failed`, and the call ends at once (`engine.rs:1428-1430`).
- The parse: `askVia` (`server_module.js:1880-1897`), `JSONParse(await send(JSONStringify(request)))` at `:1887`. The
  G121 text says `~1719`; that is wrong. It is the one parse site of every primitive answer.
- Why it cannot be caught: QuickJS-ng marks each `InternalError` as uncatchable (`JS_ThrowInternalError` →
  `js_set_uncatchable_error`, rquickjs-sys 0.15.0 `quickjs.c:8749`; `JS_ThrowOutOfMemory` `:8805`). A JS `catch` skips
  it; it rejects each awaiting async function up to the call, and `read_end` makes it `CallEnd::OutOfMemory`
  (`error.rs:242-245`). When QuickJS has no memory for the error object it throws `null`, which JS can catch; which
  form comes depends on the heap (facts test `the_null_form_of_the_memory_limit_can_be_caught`,
  `tests/quickjs_facts.rs:1265-1308`). So the end is uncatchable in most cases, and random in the rest.
- Rust can take the exception: `Ctx::catch()` (`JS_GetException`, rquickjs-core `ctx.rs:256`) removes it from the
  context, uncatchable or not, with no `unsafe`. `Ctx::json_parse` (`ctx.rs:279`) is `JS_ParseJSON`, the parser of
  `JSON.parse`. The partial tree of a failed parse is freed by reference count (no cycles).
- Memory use from Rust: `AsyncRuntime::memory_usage()` (`malloc_size`, used at `engine.rs:973`, `:1531`). It takes the
  runtime lock, so only the engine can call it between turns. A native function runs inside that lock; rquickjs has no
  safe memory-usage call on `Ctx`.

### b. Design options for (2)

| | Cost | Risk |
|---|---|---|
| (i) Engine checks `malloc_size` + an estimate of the parsed size before `Action::Resolve` | The engine must know which answer is a write reply (a new answer kind); a node count of the text; a per-node cost | The per-node cost is a guess per QuickJS version (G121's fail points give ~170 B per `{}`, ~2 B per text byte). `malloc_size` holds garbage until a GC; a `run_gc` before each large answer costs a full GC. Too low: a false error (data is stored, so it is safe but noisy). Too high: today's uncatchable end. |
| (ii) A native parse of the write reply that catches the memory error in Rust | One native function (`json_parse` + `catch`), one JS call site, one facts test | Exact: it fails only when the parse fails. The new error object must still fit: after the free it does. It does not cover the M5 limit or the JS string of the text. |
| (iii) A fixed byte cap on a write answer | One compare in `serve_outside` | The fail point differs by 25× with the shape of the row (`{}` 256 KiB, text 6 MiB). A cap low enough for `{}` refuses a 1 MiB text row that fits; a cap high enough for text does not stop the `{}` case. |

Recommendation: (ii) for the heap, plus (iii) only as a guard for the two paths that (ii) cannot reach: a reply text
longer than half the call memory (`Outside::memory_bytes`, `primitives.rs:155`) gets the new error from Rust and no
rows. Such a text cannot parse in the call (its JS string plus its parse are each about its size or more), and it
would also hit the M5 limit or the JS string. Not (i).

Existing error codes (for the style): `rejected`, `invalid_row`, `invalid_code`, `invalid_request`, `invalid_token`,
`token_expired`, `session_ended`, `rule_denied`, `insufficient_scope`, `not_found`, `conflict`, `too_large`,
`rate_limited`, `server_busy`, `hook_timeout`, `read_only`, `unavailable_here`, `key_reused`, `transaction_closed`,
`limit_exceeded`, `server_error`, `storage`, `pool_retired`, `seat_refused`, `audit_read_only`, `unknown_job`; the
outcome `out_of_memory`. Candidates: `written_not_sent` (recommended), `record_not_sent`, `committed_too_large`
(`too_large` and `record_too_large` read as a refusal: nothing stored).

### c. The job retry

- Every outside write of a job run has a key (an order number `n:<order>` or `{ key }`, `writeKeyOption`
  `server_module.js:1660`). The payload hash is of the authority and the ops only (`Keyed::job_write`,
  `write_key.rs:128`); `records` is not in it.
- A run again: `before_session` reads `stored_job_answer` (`database.rs:9818`), which gives the number only
  (`records: Vec::new()`, `:9826`); the replay then goes to the writer, and `write_batch` reads the key itself and
  returns `stored_answer_records` of `_writes.answer` (`database.rs:3024-3035`). That path ignores `records` today.
- So with (2) and no stored-answer change, a run again gets the same rows, the same native parse fails, and the call
  gets the same `written_not_sent` with the stored seq. Job code that caught it the first time catches it again and
  goes on. Job code that does not catch it fails again at the same place; the attempt error is now the message of the
  error (`jobs.rs:800-803`), not `out_of_memory`. The G121 text "a job retry then goes on past that write" holds only
  for code that catches.
- With `record: false`, `job_answer` stores `[]`, and a replay must give no rows whatever the key stores.

### d. Route and RPC after a commit

- RPC: `normalized` (`rpc.rs:196-201`) returns `OutOfMemory`, `Timeout`, `NeverEnds`, `Abandoned` with no `report`;
  `record_end` (`trace.rs:68`) only records span fields. So no log line (G121 is right). The seq: `CallSeq`
  (`rpc.rs:82`) in `Outside::seq`, `note_commit` (`primitives.rs:162`); the hub puts it in the error body
  (`calls_service.rs:219`, `ErrorBody::seq` `ferrobase-sync/src/protocol.rs:636`).
- Route: a route call has `seq: None` (`route_call.rs:698`), so no commit is recorded. The no-head failure answer is
  `answer_of` (`route_call.rs:504`) → `RouteResponse::Error` (`route_call.rs:219`, no seq), rendered as
  `{code, message, field?, reason?, retryAfter?}` (`routes_http.rs:1123-1137`). A route DOES write a log line for
  `OutOfMemory` (`report(error, Reported::Route)` at `route_call.rs:704-709`: `route_failed: the route ran out of
  memory`); G121's "route 500 with no sign of commit" is right for the answer only.
- "Shows the commit" for a route: the error body gets `"seq": N` (the same name as the RPC error body), on every error
  answer of a route call that made a commit.

### e. Views and paths

- Views of a request: `global`, `ctx`, `tx`, `route`, `admin` (`primitives.rs:600-606`; `makeViews`
  `server_module.js:2531-2540`; `web/route.js:83`, `web/listener.js:89`). `ctx.db` of a route is `route`, `ctx.admin.db`
  is `admin`, the module's `db` (jobs, `after` hooks, registry functions, `dbFor` `server_module.js:2567-2573`) is
  `global`. All three are outside only: `checkScope` refuses them while a transaction is open
  (`server_module.js:1924`). Each goes through `serve_outside` → the same `TxRequest::Write` outside path.
- `ctx` is the `db` of a `before`/`beforeCommit`/offboard hook (served by the lease, in the hook's transaction); `tx`
  is the handle of `db.transaction`. A failure there rolls back everything, as today.

### Other facts that differ from the G121 text

- `record: false` does not move the fail point of a large create much. The request side holds the app's value, the
  `safeCopy` copy (`askVia`, `server_module.js:1886`) and the JSON text; only the reply parse goes away.
- `writeKeyOption` ignores unknown keys: a typo such as `{ records: false }` is silently ignored and the record still
  comes back.

---

## Additions to Task 2 (G121-(1): `create`/`update` with `{ record: false }`)

**Files (add to Task 2's list):**
- Modify: `crates/ferrobase-js/src/server_module.js`: a new `recordOption(name, options)` beside `writeKeyOption`
  (`:1660`): `undefined` options or no `record` → `true`; `record: false` → `false`; `record: true` → `true`; any other
  value → `TypeError` that names `record`. Unknown keys in a write options object → `TypeError` (decision D4). `create`
  (`:2307-2312`) and `update` (`:2314-2318`) send `records: recordOption(...)`, and return `undefined` when it is
  `false`. `delete` (`:2319`) and `batch` (`:2324`) refuse `record` with a `TypeError` (ruling R18). `transactionOf`
  (`:2430`) refuses `record` (a transaction has no record).
- Modify: `crates/ferrobase-data/src/database.rs` `write_batch` Replayed path (`:3024-3035`): with `wanted == false`
  return no rows, whatever `_writes.answer` holds (ruling R19).
- Modify: `client/src/server.d.ts` (`WriteOptions` `:195-198`, `UserDb` `:199-204`): `CreateOptions`/`UpdateOptions`
  with `readonly record?: boolean`; overloads: `options: WriteOptions & { readonly record: false }` →
  `Promise<void>`, else `Promise<Rec<A>>`. `delete`/`batch` keep `WriteOptions` (no `record`).
- The R10 fix of Task 2 (ids of `_writes.created` from the insert ops) also covers `create(..., { record: false })`.

**Interfaces:** no new Rust interface (Task 2's `records: bool` carries it). JS: `recordOption(name, options) -> boolean`.

- [ ] **Step 1a (add to Task 2 Step 1), in `crates/ferrobase-js/tests/batch_records.rs`:**
  - `a_job_update_with_no_record_beside_large_json_then_a_create_passes` (G121 test 1): the schema of Task 2 with
    `data` (`json`); one row whose `data` is 1 MiB of `{}` objects (raw SQL, as Task 1's helper). A job runs
    `await db.update('notes', id, { title: 'x' }, { record: false })`, then `await db.create('notes', { title: 'y' })`.
    `run_job_for_tests` (harness of `tests/job_keys.rs:99-135`, default `PoolSettings`, 16 MiB) gives `Ok` on the first
    run; the row has `title == 'x'`; a row with `title == 'y'` exists.
  - `create_and_update_with_no_record_give_undefined`: in a route, outside and in no transaction: the two calls give
    `undefined`; the rows are written.
  - `the_stored_answer_of_a_job_update_with_no_record_is_empty`: `_writes.answer` of its key (SQL, as Task 2's batch
    test) is `[]`; for a create with `{ record: false }`, `_writes.created` holds `[collection, id]`.
  - `a_run_again_of_a_key_with_no_record_gives_no_rows`: same job twice with one job id; the second run writes nothing
    and its `update` gives `undefined`.
  - `the_record_option_is_checked`: `{ record: 0 }` → `TypeError` naming `record`; `{ records: false }` → `TypeError`
    (unknown key); `db.batch(ops, { record: false })` and `db.delete(c, id, { record: false })` → `TypeError`.
- [ ] **Step 2a:** the run of Task 2 Step 2 shows the job test red with `out_of_memory`.
- [ ] **Step 3a:** implement the Files items above. Run Task 2 Step 4 commands, and the type test of `server.d.ts`
  (name it in the commit).

---

### Task 4: a committed row that does not fit in the call gives a catchable error (G121-(2))

**Files:**
- Test first: `crates/ferrobase-js/tests/quickjs_facts.rs` (beside `:1265`): the facts of the native parse.
- Modify: `crates/ferrobase-data/src/session.rs:623` (`TxReply::Written(Vec<Row>)` → `TxReply::Written { seq: u64,
  records: Vec<Row> }`); its builders: `primitives.rs:1979-1982` (outside), the transaction and hook builders that the
  compiler names (`tx.rs`, `lease.rs`), and the patterns at `primitives.rs:768`, `:794`, `:815`, `:852`, `:935`,
  `:952`, `:1585` if any binds the tuple.
- Modify: `crates/ferrobase-js/src/primitives.rs` `reply_text` (`:2229`): a write reply is `{"seq":N,"written":[…]}`,
  written with `serde_json::to_string` (no `Value` tree). `serve_outside` (`:1488-1527`): for a `Written` reply whose
  text is longer than `outside.memory_bytes / 2`, answer the error text of `written_not_sent` with the seq and no rows
  (ruling R17). The `diverged` insert (`:1521-1526`) keeps working on that text.
- Modify: `crates/ferrobase-js/src/runtime.rs` natives (`:1898-2017`): a new global native `parseWritten(text)`:
  `ctx.json_parse(text)`; on `Err(Exception)` it takes `ctx.catch()`; when `Thrown::read` (`error.rs:183`) is
  `OutOfMemory`, it returns a small frozen object `{ notSent: true, seq, diverged }`, with `seq` and `diverged` read in
  Rust from the text by a serde struct that ignores `written` (`IgnoredAny`); any other exception is thrown again as
  it was.
- Modify: `crates/ferrobase-js/src/server_module.js`: `write` in `makeView` (`:2280-2283`) for the views `global`,
  `route` and `admin` asks with a variant of `askVia` that parses with `native.parseWritten`; on `notSent` it sets
  `jobRunId = null` when `diverged`, and throws `FerrobaseError('written_not_sent', …, { seq })`. `FerrobaseError`
  (`:204-212`) takes `seq` (an own property, only when given). The views `tx` and `ctx` keep `JSONParse` (ruling R16).
- Modify: `client/src/server.d.ts`: the error code in the doc text of `create`/`update`; `seq?: number` on the error
  type.
- Create: tests in `crates/ferrobase-js/tests/batch_records.rs` (one file for G118/G121).

**Interfaces:**
- Produces: `TxReply::Written { seq: u64, records: Vec<Row> }`; native `parseWritten(text: string) -> object`; JS error
  `FerrobaseError { code: 'written_not_sent', seq: number }`; write reply text `{"seq":N,"written":[…]}`.
- Consumes: Task 2 (`records` flag), Task 1 (`StoredJson` rows).

- [ ] **Step 1: Write the facts test** `a_native_parse_that_runs_out_of_memory_can_be_taken_in_rust` in
  `quickjs_facts.rs`: a 16 MiB runtime with `ferrobase:server` loaded; a test native parses `[` + `{}` × 1,000,000
  joined by `,` + `]` with `ctx.json_parse`. Assert: the result is `Err(Exception)`; `ctx.catch()` reads as
  `Thrown::OutOfMemory`; `ctx.has_exception()` is false after it; `malloc_size` is at most half the limit after the
  native returns; JS then runs `try { throw new Error('x') } catch (e) { 'caught' }` and gives `'caught'`.
- [ ] **Step 2: Run; expect PASS** (it is a fact; record the `malloc_size` in the ledger). If it fails, stop and report:
  option (ii) does not hold. Run: `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-g118 -- env
  CARGO_BUILD_JOBS=16 cargo test -p ferrobase-js --test integration quickjs_facts::a_native_parse`.
- [ ] **Step 3: Write the tests** in `batch_records.rs`:
  - `a_job_catches_written_not_sent_and_creates_a_row` (G121 test 2): the row of Task 2 Step 1a (1 MiB of `{}`). The
    job runs `try { await db.update('notes', id, { title: 'x' }) } catch (e) { await db.create('notes', { title:
    e.code + ':' + typeof e.seq }) }`. First run `Ok`; `title == 'x'`; a row with `title == 'written_not_sent:number'`.
  - `a_run_again_gets_the_same_written_not_sent`: the same job body, then `throw new Error('again')` on the first run
    only (a `kv` flag); the second run with the same job id gives `Ok`, the row `x` is written once, and the created
    row exists once (its id comes from the run, Task 2's `_writes.created`).
  - `a_route_catches_written_not_sent_with_the_seq`: a route with `ctx.admin.db.update` of that row; it answers
    `e.code` and `e.seq`; the seq equals the `_meta` seq after the write.
  - `a_reply_longer_than_half_the_call_memory_is_not_sent`: a row with one text field of 9 MiB (raw SQL); a job
    update with no option catches `written_not_sent`; the call does not end `out_of_memory`.
  - `a_write_in_a_transaction_that_does_not_fit_still_rolls_back`: `db.transaction(tx => tx.update(...))` of the 1 MiB
    `{}` row in a job ends `out_of_memory` (or `never_ends`, as `primitives.rs` test `:1166` allows) and the title is
    unchanged (ruling R16).
- [ ] **Step 4: Run; expect FAIL** (the job ends `out_of_memory`). Run: `buri-run … -- env CARGO_BUILD_JOBS=16 cargo
  test -p ferrobase-js --test integration batch_records::`. Record the first red.
- [ ] **Step 5: Implement** the Files items.
- [ ] **Step 6: Run** Step 3 tests, `cargo test -p ferrobase-js --test integration job_keys::`, `… primitives::`,
  `cargo test -p ferrobase-data --lib tx::`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D
  warnings` (`TxReply` is a shared type). Expected: PASS.
- [ ] **Step 7: Commit** `feat(js): a committed write whose record does not fit gives written_not_sent`.

### Task 5: a failed route shows its commit; an RPC that runs out of memory logs (G121-(3))

**Files:**
- Modify: `crates/ferrobase-js/src/route_call.rs`: `TopCall` of a route (`:691-700`) gets `seq:
  Some(Arc::new(CallSeq::new()))`; `RouteResponse::Error` (`:219-232`) gets `seq: Option<u64>`; the no-head failure
  path (`:729-737`) sets it from the call's `CallSeq`. Other constructors (29 sites in all crates) give `None`.
- Modify: `crates/ferrobase/src/routes_http.rs:1123-1137`: `"seq": N` in the error body when `Some`.
- Modify: `crates/ferrobase-js/src/rpc.rs` `normalized` (`:196-201`): `report(&error, Reported::Function)` for
  `OutOfMemory` before it returns (ruling R21).
- Modify: the route docs (find with `grep -rn "retryAfter" docs client/src`).

**Interfaces:** `RouteResponse::Error { …, seq: Option<u64> }` (public type of `ferrobase-js`); the route error body
field `seq`.

- [ ] **Step 1: Write the tests:**
  - `crates/ferrobase-js/tests/route_calls.rs`: `a_route_that_fails_after_a_commit_answers_its_seq`: a route that
    writes with `ctx.admin.db.create`, then throws `new Error('x')`: the answer is `Error { status: 500, code:
    "server_error", seq: Some(n) }` with `n` the seq of the create; a route that throws before any write has `seq:
    None`; a route that throws `rejected` after a write keeps 400 and has the seq.
  - `crates/ferrobase/tests/…` (the HTTP route tests; find with `grep -rln "retryAfter" crates/ferrobase/tests`): the
    body holds `"seq"` for the first case and no `seq` key for the second.
  - `crates/ferrobase-js/tests/rpc.rs`: `an_rpc_that_runs_out_of_memory_logs_rpc_failed`: a function that fills its
    heap (`const a = []; for (;;) a.push({ i: a.length })`) after one write: `RpcFailure` with `OutOfMemory` and the
    seq, and one `error` event `rpc_failed: the function ran out of memory` (the `events` helper of the tests).
- [ ] **Step 2: Run; expect FAIL** (no seq; no event). Run: `buri-run … -- env CARGO_BUILD_JOBS=16 cargo test -p
  ferrobase-js --test integration route_calls::a_route_that_fails rpc::an_rpc_that` (two runs if the filter does not
  take two), and `cargo test -p ferrobase --test <name of the HTTP test binary> <filter>`.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** Step 1 tests, `cargo test -p ferrobase-js --lib route_call::tests::`, `cargo fmt --all --check`,
  `cargo clippy --workspace --all-targets -- -D warnings`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(js): a route that fails after a commit answers its seq; rpc_failed for out of memory`.

Task 3 (docs) adds: the `record` option, `written_not_sent` with `seq`, the route error `seq`.

---

## Decisions for the owner (hard to reverse: public names and wire fields)

| # | Decision | Options | Recommendation |
|---|---|---|---|
| D1 | Name of the option of (1) | (a) `record: false` (TinyCld's proposal; matches "the record" that `create`/`update` return; but a batch op also has a key `record`, the row); (b) `returning: false` (SQL `RETURNING`); (c) `readBack: false` | (a) `record: false`, with D4 so that a typo fails. |
| D2 | Error code of (2) | (a) `written_not_sent`; (b) `record_not_sent`; (c) `committed_too_large` | (a): it says the write is stored; `too_large` already means a refusal (413). |
| D3 | Where the seq goes in the JS error | (a) a new own property `seq` (number) of `FerrobaseError`, only on this code; (b) the text of `reason`; (c) the message only | (a): typed, and the RPC/route answers already call it `seq`. |
| D4 | Unknown keys in the options of a write | (a) `TypeError` (new); (b) ignored, as today | (a): a later change to strict breaks apps; today a typo of `record` silently brings the OOM back. Cost: an app that passes extra keys today breaks now (none known). |
| D5 | The commit of a failed route | (a) `"seq": N` in the error body, on each error answer of a route call that committed; (b) a header `Ferrobase-Seq`; (c) only for `server_error` | (a): the same name and rule as the RPC error body (`ErrorBody::seq`). |

## Proposed rulings (with cost if wrong)

| # | Ruling | Cost if wrong |
|---|---|---|
| R16 | `written_not_sent` only for the views `global`, `route`, `admin` (outside, committed). In `tx` and `ctx` (a transaction or a hook) the memory end stays as today, and everything rolls back. | A tx author gets no catchable error; but a catchable one there would invite a commit of a write whose answer was lost. |
| R17 | A write reply text longer than half the call memory gets `written_not_sent` from Rust, with no rows. | A row of mostly escaped control characters that would just fit gets the error: data stored, record not given. |
| R18 | `record` on `delete`, `batch` and `db.transaction` is a `TypeError`. | Easy to loosen later. |
| R19 | A replay with `records: false` gives no rows, whatever the key stores; `records` is not in the payload hash. | A job that changes its option between runs gets `undefined` (or the stored rows go unused); no divergence. |
| R20 | The stored job answer does not change for (2): a run again gets the same `written_not_sent` with the stored seq. | `_writes.answer` keeps large rows on disk; a cap would change the column's meaning. |
| R21 | `normalized` reports `OutOfMemory` as `rpc_failed`; `NeverEnds` and `Abandoned` stay as they are (not asked). | Two silent ends remain; a later one-line change. |
| R22 | The native parse uses only safe rquickjs calls (`json_parse`, `catch`); no `unsafe`, no `JS_ResetUncatchableError`. | None if the facts test passes; if it fails, (ii) is dropped and the owner picks (i) or a cap. |
| R23 | `create`/`update` with `record: false` give `undefined`, as `delete`/`batch` do. | A later wish for `{ id }` is an additive change. |
| R24 | A write reply carries `seq` (`{"seq":N,"written":[…]}`); the text of the embedded module only, not a client wire. | None outside the binary. |

---

### Task 6: the stored-json scan uses the untrusted_json boundary of lane rawvalue-guard (coordinator, 2026-12-24)

Starts only after the rawvalue-guard PR merges into main. `raw_value` stays on in the product (swc_sourcemap asks for it unconditionally); R14 stays (we do not add the feature), and no code relies on it being off.

- [ ] **Step 1:** merge origin/main into the branch (one merge commit, both sides kept). After G123 (#164) is in main: its `value_problem` check expects `Value::Text` for json text. Make it see a `Value::StoredJson` as that text (match both variants), and add a test with a StoredJson value that shows the check still fires (red first if the types differ).
- [ ] **Step 2: Write the tests (red first):** one per stored-json read path that the scan serves (`Value::from_stored` for a `json` field; the capture conversion `capture::convert_row`; `read_row` of the write path): a stored object whose first key is `$serde_json::private::Number` or `$serde_json::private::RawValue` gives the storage error of the untrusted_json refusal (from_stored `Err(StoredValueError::Json(_))`-equivalent; `read_row` a `storage` WriteError; `to_changes` an unreadable row).
- [ ] **Step 3:** move the `Checked` scan and the R15/R25 fallbacks to the untrusted_json API (the token keys are refused there, so the fallbacks go). Keep the no-value scan and B2.
- [ ] **Step 3b (RV12):** the guard crate is `ferrobase-json` (from_str/from_slice/from_reader/from_value, check_text/check_value). Move database.rs `job_answers_hold` onto it, with a red test, and remove its allowlist entry in tools/check-json-boundary.sh; that script must pass.
- [ ] **Step 4:** run the new tests, `reassign_memory`, scalar/field_write tests, fmt, workspace clippy. Commit.

---

# Part G120 (folded in by owner order, 2026-12-24)

Owner accepted D6-D11 as recommended: D6 `jsonBytes(record, field)` from ferrobase:server; D7 stored-text bytes while unread, else JSON.stringify bytes, 0 for a missing key, TypeError for bad arguments; D8 `ctx.record = {...}` stays allowed and sends the whole record; D9 accessor property; D10 (a); D11 compare the text and send nothing when equal. The README states that an unread json field keeps its exact stored text as a fix, with examples 1.50 and an integer above 2^53. Order: Task 5, Tasks 7-8, Task 3, Task 6.


Draft plan tasks for the G118 plan (`docs/superpowers/plans/2026-12-24-g118-batch-records-json-text.md`). Checked on
commit ca6b7e872. Line numbers are of that commit. Owner order: after Task 5, before Task 3. Spec: TinyCld G120
(`tinycld-v1-reports/tinycld/FERROBASE-GAPS.md:165`).

## Spec text (binding, from G120)

- A `json` field comes to a hook as its text and is parsed at its first read.
- The answer of a `before` hook has only the fields that the hook set. A `json` value that no code read or changed goes
  back as its text, with no copy and no parse. A change inside a value that was read still works
  (`record.data.items.push(x)` is stored).
- A hook can get the size in bytes of a `json` field with no parse.
- The hook input is built from `StoredJson::text()`, never from `serde_json::to_value(row)`.
- Tests (red first): with a 20 ms hook limit, an empty `before` hook passes a create and a rename of a record with
  512 KB of `{}` objects; a hook that changes a value inside the field stores it; a record with 9,000 small actions
  under a 20 ms limit.
- TinyCld facts: the cost follows the number of JSON values, not the bytes (24-28k values stop a 33 ms limit;
  1k/5k/9k small actions = 4.3/20/38 ms on an M4 Pro; CI runners are 1.6-2x slower). Today, 512 KB of `{}`: create
  180 ms, update 240 ms; one text of 512 KB: 5 ms.

## Facts (checked on the code)

### a. The hook input and answer today

- Rows reach JS in these inputs (`HookInput`, `crates/ferrobase-data/src/session.rs:222-254`):
  - Guard: `values` (create: the row sent; update: the `set`), `old` (from `Database::stored_rows`,
    `server_read.rs:395`, so `StoredJson`). Built at `lease.rs:647-655`.
  - Before: `record` (create: the row sent, `Value::Json`; update: `new` = `old` merged with `set` by
    `prepare_update`, so the unchanged json field is the same `StoredJson` as in `old`; delete: the stored row),
    `old` (update only). Built at `lease.rs:656-662` (`serde_json::to_value(record)` at `:657`, `row_value` at
    `:631-633`).
  - BeforeCommit: `changes[i].record` / `.old` (`RecordChange`, `session.rs:185-194`). Built at `lease.rs:663-676`.
  - After: `record`, `old` (`AfterRun`, `after.rs:32-47`). Built at `after.rs:557-569` (`to_value` at `:559`, `:561`).
  - Seat (`lease.rs:724-753`) and offboard (`lease.rs:687-699`) inputs hold fixed scalar user fields only: no row, no
    json. No change.
- `input_text` (`lease.rs:638-682`) builds a `serde_json::Value` tree of the whole context, then `to_string`. Under
  R14, `StoredJson`'s `Serialize` parses its text into a transient tree (`scalar.rs:217-222`), so `to_value` parses
  every stored json field. This runs on the writer thread before `begin`: not in the hook CPU budget, but in the write.
- JS (`server_module.js`): `runCall` (`:2853-2902`) does `JSONParse(input)` (`:2861`). For a create/update `before`
  hook, after `entry.run(context)` it does `JSONStringify(recordValue('the record of a before hook', context.record))`
  (`:2899`). `recordValue` (`:1795-1803`) calls `plainValue` → `safeCopy` (`:1757-1792`), a deep copy of every value.
  The engine reads `{ result, record }` (`engine.rs:654-655`, `CallEnd::Done { result, record }`).
- Rust answer: `result_of` (`lease.rs:568-599`) → `parse_row` (`:613-618`): `serde_json::from_str` into a `Map`, then
  `RowValue::from_json` per field. `HookReply::Record(Row)` (`session.rs:278-285`) is the whole row.
  `run_before_hooks` (`database.rs:2559-2597`) replaces the row with it (`:2590`). Then `normalize` and
  `check_types(.., true)` (`database.rs:2415-2416` create, `:2452-2453` update), `update_row` (`:2462`).
- The contract: a create/update `before` hook changes `record` in place and returns nothing (spec
  `docs/specs/2026-12-06-js-runtime-3-design.md:930`, decision 7 at `:1402`; `client/src/server.d.ts:507-533`,
  `readonly record: Rec<A>`). At run time `context` is not frozen, so `ctx.record = {...}` today replaces the record
  (`runCall` reads `context.record` after the call). A key that the hook deletes is missing from today's answer.
- The hook CPU budget is the CPU time of the runtime thread from the first turn (`engine.rs:1351`, `:1520-1556`). It
  holds the JS string of `input`, `JSONParse`, the hook, `recordValue` and `JSONStringify`. It does not hold Rust's
  `input_text` or `parse_row`.
- Where CPU goes today for 512 KB of `{}` (about 174,700 values; 3 bytes each):

  | Step | Where | Passes over 174,700 values | In hook budget |
  |---|---|---|---|
  | `to_value` (R14 parse of `StoredJson`) | Rust, `lease.rs:657`, `:632` | 1 create, 2 update | no |
  | `to_string` of the context | Rust, `lease.rs:681` | 1 / 2 | no |
  | `JSONParse(input)` | JS, `server_module.js:2861` | 1 / 2 | yes |
  | `recordValue` / `safeCopy` | JS, `:2899` | 1 | yes (the largest: G120 "most of the cost is the copy back") |
  | `JSONStringify` of the answer | JS, `:2899` | 1 | yes |
  | `parse_row` | Rust, `lease.rs:615` | 1 | no |
  | `check_types` walk of `Value::Json` | Rust, `database.rs:2453` | 1 | no |
  | `update_row` compare `StoredJson` vs `Json` (R9: parse) | Rust, `database.rs:2462`, `:1561-1576` | 1 | no |

### b. Design of the lazy parse (recommendation)

- Rust sends each `Value::Json` and each `Value::StoredJson` of a row as text. A row on the wire keeps its key order;
  a json field's value is a marker object `{"t": <index>}` into a top-level `texts` array of JSON strings (the
  `StoredJson::text()`; for `Value::Json`, `serde_json::to_string` of it). Rust never sends another object or array as
  a top-level row value (`Value::from_json` makes a scalar of every scalar, `scalar.rs:389-391`), so a marker cannot
  be confused with data. Equal texts in one input are sent once (the `old` and `record` of an update share the text of
  an unchanged field). This is an internal wire of the embedded module: not hard to reverse.
- `JSONParse` of the input then reads one string per text: a scan of bytes, no value nodes.
- JS: `hookRecord(wire, texts)` makes the record object. Each scalar field is a data property, as today. Each json
  field is an accessor (enumerable, configurable) whose getter parses the text at the first read with `JSONParse` and
  keeps the value in a closure; later reads give the same object. Its setter keeps the new value and marks the field
  set. The state lives in a closure table, not in the descriptor, so `Object.freeze(record)`, `Reflect.get` with
  another receiver and `delete` keep working.
- Change detection, options:
  - (i) A read field is always sent back (stringified). Cost: only when read; one parse + one stringify.
  - (ii) Deep proxies. Cost on every access and every nested object; rejected.
  - (iii) A read field is stringified and compared with its text; equal → not sent (Rust keeps its own value, the
    same `StoredJson`), else sent. Same JS cost as (i) plus one string compare; it saves Rust `parse_row`,
    `check_types`, the `update_row` parse, and keeps the stored text byte-equal.
  - Recommendation: (i)+(iii). Each case where the texts differ (number text such as `1.50`, whitespace of a
    raw-SQL text, an integer above 2^53) falls back to today's behavior (the JS value is stored).
- The answer (in the `record` slot of `CallEnd::Done`, internal): `{"set": {name: value}, "removed": [name]}`.
  - A json field with our accessor in place: not read → omitted; read → (iii); set → sent.
  - A json field whose descriptor is no longer ours (`Object.defineProperty`, `delete` then a new value): sent as the
    value it has now.
  - A scalar field: sent when its value is not `===` the value of the input (all are primitives).
  - A key the input did not have: sent. A key of the input that the record no longer has: in `removed`.
  - `ctx.record` replaced with another plain object (today allowed at run time): the whole new record is sent in
    `set`, and each input key it lacks in `removed` (today's answer exactly). See D8.
  - Each sent value goes through `plainValue` (strict writer, `invalid_row` with its field), as today.
- Rust merge: in `Lease::call_now` (`lease.rs:328-354`), which still owns `call.input` (`HookInput::Before { record,
  .. }`): clone the input row (an `Arc` clone per `StoredJson`), apply `set` with `RowValue::from_json` (as
  `parse_row`), remove `removed`, and give `HookReply::Record(full_row)`. `ferrobase-data` and `HookReply` do not
  change; `normalize` and `check_types(.., true)` run on the merged row as today (a `StoredJson` fits with no walk, R1).
- An `old` (update, guard), a guard's `values`, the `changes` of `beforeCommit`, and the rows of an `after` hook are
  lazy too (same builder, nothing sent back). Guard input comes from `stored_rows` (`StoredJson`) and the client's
  `set` (`Value::Json`): both go as text.

### c. The size in bytes

- No size API exists in `client/src/server.d.ts` (checked: `bytes`/`size` appear only for files, channels, kv,
  listeners). TinyCld asks for it to replace its interim limit (one report definition at most 128 KiB and 16,000
  parts).
- `native.utf8Length` exists (`server_module.js:877-883`; a native count, no JS loop). For a field not read and not
  set, the size is `native.utf8Length(text)`: the stored text's UTF-8 bytes (no parse; no new wire field). For a field
  read or set (or a plain object that is not a hook record), the size is `native.utf8Length(JSONStringify(value))`.
- Options for the public name (D6): (a) `jsonBytes(record, field)`, a function exported from `ferrobase:server`;
  works on `record`, `old`, `values`, `changes[i].record`, an `after` record, and any plain object. (b)
  `ctx.jsonBytes(field)` on `before` and guard contexts, for `record` only. (c) `sizeOf(record, field)`.
  Recommendation: (a). (c) reads as memory size; (b) does not reach `old` or `changes`.

### d. The 9,000 small actions test

- "Actions" (TinyCld automation rules): a `json` array of small objects. Shape for the test: `actions` = 9,000
  objects `{"op":"set","field":"status","value":"done"}` (4 values each, 36,000 values; about 380 KB). Today about
  38 ms on an M4 Pro for an empty hook, so red at 20 ms.
- What G120 improves: an unread field costs no parse; a read field costs one parse (and, with (iii), one stringify).
  Only the unread case has a margin that holds on CI at 20 ms (estimate after: about 1-2 ms for the string scan; CI 2x).
  A reading hook at 20 ms is not safe: parse + stringify of 36,000 values is about 2 of today's 3-4 passes (estimate
  19-25 ms on an M4 Pro). So the reading cases are tested by what they store and by identity
  (`record.actions === record.actions`), not by time (D10).
- Limits in tests: `HookLimits` (`session.rs:410-447`): `record` (the `before` hooks of one op), `commit`
  (`beforeCommit`), `guard`. The database reads `Options::hook_limits` (`database.rs:310`); the guard limit is
  `PoolSettings::guard_limits.guard` (`tests/hook_cpu.rs:306`). A CPU test uses `SystemTimer` for the pool and for
  `Options::hook_timer` (the rule of `tests/hook_cpu.rs:6-8`); the harness of `tests/after.rs:124-147` uses a held
  timer, so the new file copies it with `SystemTimer`.

### e. Guards, the seat check and `old`

- Guards: `Pool::guard` (`tests/hook_cpu.rs:290-301` shows the call) runs the guard through `Lease::call`, so through
  `input_text`: the same lazy builder serves `values` and `old`. A guard answers nothing.
- Seat check (`database.rs:2423-2425`, `:2457-2459`): runs after the `before` hooks on the merged row. `SeatInput`
  holds scalar user fields only (`lease.rs:745-755`). No change.
- `old` of an update: lazy, with the same text as `record` for an unchanged field (sent once); a separate cache, so a
  change to `record.data` does not show in `old.data`. A change to `old` is ignored, as today.
- Out of scope, for the coordinator: spec 9.1 says a guard's `values` and `old` are frozen
  (`docs/specs/2026-12-06-js-runtime-3-design.md:917`); `runCall` does not freeze them today.

### f. Observable changes for app code

- A json field of a hook record is an accessor property (`Object.getOwnPropertyDescriptor` shows `get`/`set`).
  `JSON.stringify(record)`, spread, `Object.keys`, `structuredClone` work as before (they read, so they parse).
- An unread json field keeps its stored text exactly through a `before` hook (whitespace of a raw-SQL text, `1.50`,
  integers above 2^53). Today the round trip through JS rewrites them. This is a fix; Task 3 documents it.

---

### Task 7: hook rows come to JS as text, parsed at the first read (G120 input, size)

**Files:**
- Create: `crates/ferrobase-js/src/hook_input.rs` (the writer of a hook row: scalars as today, each `Value::Json` /
  `Value::StoredJson` as a `{"t":i}` marker; the `texts` table with equal texts once; writes with
  `serde_json::Serializer` straight to a `String`, no `serde_json::Value` of a row). Add `mod hook_input;` to
  `crates/ferrobase-js/src/lib.rs`.
- Modify: `crates/ferrobase-js/src/lease.rs` `input_text` (`:638-682`): guard `values`/`old`, before `record`/`old`,
  beforeCommit `changes[i].record`/`.old` through `hook_input`; remove `row_value` (`:631-633`) when no caller is left.
  `input_text` stays the one place that builds the text.
- Modify: `crates/ferrobase-js/src/after.rs` `input_text` (`:557-569`): `record`, `old` through `hook_input`.
- Modify: `crates/ferrobase-js/src/server_module.js`: `hookRecord(wire, texts)` beside `recordValue` (`:1795`);
  `runCall` (`:2853-2902`) turns the rows of the contexts of `guard`, `before`, `beforeCommit` and `after` into hook
  records after `JSONParse(input)` (`:2861`), only when the input has `texts` (a test input such as
  `{"record":{}}`, `tests/hook_cpu.rs:116`, stays valid). New export `jsonBytes` in the export object (`:3014-3016`).
  Task 7 keeps today's answer (`recordValue` of the whole record): it reads every json field, so it parses them.
- Modify: `client/src/server.d.ts`: `export function jsonBytes(record: object, field: string): number` beside
  `newId` (`:1607`), with its doc text (D6, D7).
- Not touched: `runtime.rs`, `error.rs`, `web_natives.rs` (another agent edits them). `native.utf8Length` is only
  called.
- Create: `crates/ferrobase-js/tests/hook_json_text.rs`; add `mod hook_json_text;` to `crates/ferrobase-js/tests/main.rs`.

**Interfaces:**
- Consumes: `StoredJson::text()` (`scalar.rs:199`), `Value::Json`, `Row`.
- Produces (internal): `hook_input::write_row(row, &mut Texts) -> serde_json::Result<...>` (shape for the
  implementer); input wire: rows with `{"t":i}` markers and a top-level `texts: [string]`. JS: `hookRecord`.
- Produces (public, D6/D7): `jsonBytes(record, field): number` from `ferrobase:server`.

- [ ] **Step 1: Write the tests** in `tests/hook_json_text.rs`. Harness: a copy of `server_with` of `tests/after.rs:124-147`
  with `SystemTimer` (pool and `Options::hook_timer`), a schema `notes/notes` with `title` (text), `data` (json),
  `actions` (json), `count` (int); seeds by raw SQL on the writer (`Database::with_writer`), as
  `tests/batch_records.rs:268` (`large_json`). Writes as a client user, as `after.rs` `Server::write`.
  - `a_before_commit_hook_passes_a_rename_beside_512_kb_of_objects_at_20_ms`: `HookLimits { commit: 20 ms, .. }`, an
    empty `hooks.beforeCommit('notes/notes', () => {})`; a rename of a row whose `data` is 512 KB of `{}`: `Ok`, the
    title changed. Red today (G120: 16 ms at 256 KB, record and old both parsed).
  - `a_guard_passes_an_update_beside_1_mib_of_objects_at_20_ms`: `PoolSettings::guard_limits.guard = 20 ms`, an empty
    guard on update; `old.data` is 1 MiB of `{}`: `Ok`. Red today (one parse of about 350,000 values).
  - `a_json_field_is_parsed_once_and_old_is_its_own_copy`: a `before` update hook sets
    `record.title = String(record.data === record.data) + ':' + String(record.data !== old.data)`; stored title is
    `true:true`.
  - `json_bytes_gives_the_size_with_no_read`: stored `data` = `{ "a" : "é" }` (raw SQL, 15 bytes); a `before` update
    hook sets `record.count = jsonBytes(record, 'data')`; stored `count == 15`. Then a hook that sets
    `record.data = { b: 2 }` and `record.count = jsonBytes(record, 'data')`: `count == 7`. `jsonBytes(old, 'data')`
    in the same hook gives 15. `jsonBytes({ x: [1] }, 'x') == 3` (a plain object).
  - `json_bytes_checks_its_arguments`: per D7 (`jsonBytes(null, 'a')` and `jsonBytes(record, 1)` throw `TypeError`;
    a missing key gives the value of D7).
  - `an_after_hook_of_a_row_with_512_kb_of_objects_runs`: an `after` update hook that writes `kv` a mark; the shared
    call memory of the test settings (`support::CALL_MEMORY`, 16 MiB, `tests/support/mod.rs:841`); the mark is set. Red expected today (the parse
    of 174,700 `{}` in JS is above 16 MiB, estimate). If it is green before the change, report it to the controller and
    keep it as a guard test.
  - `the_module_exports_exactly_the_names_that_the_declarations_give` (`tests/load.rs:554`): it fails once `jsonBytes`
    is in only one of the two places; it is the check of the export.
- [ ] **Step 2: Run; expect FAIL** (the two time tests end `HookTimeout`; `jsonBytes` is not exported). Run:
  `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-g118 -- env CARGO_BUILD_JOBS=16 cargo test -p ferrobase-js --test integration hook_json_text::`.
  Record the first red.
- [ ] **Step 3: Implement** the Files items. No `serde_json::to_value` of a row remains in `lease.rs` or `after.rs`
  (a `grep -n "to_value" crates/ferrobase-js/src/lease.rs crates/ferrobase-js/src/after.rs` in the report; `user_value`
  and offboard/seat contexts keep `json!`).
- [ ] **Step 4: Run** the Step 1 tests, `cargo test -p ferrobase-js --test integration hook_cpu:: after:: offboard:: seat:: load::`,
  `cargo test -p ferrobase-js --lib lease::`, `cargo fmt --all --check`, `cargo clippy -p ferrobase-js --all-targets -- -D warnings`.
  Expected: PASS.
- [ ] **Step 5: Commit** `feat(js): a json field comes to a hook as its text and is parsed at its first read`.

### Task 8: the answer of a `before` hook has only the fields that it set (G120 answer)

**Files:**
- Modify: `crates/ferrobase-js/src/server_module.js` `runCall` (`:2896-2901`): for a create/update `before` hook, the
  `record` text is the patch `{"set":{…},"removed":[…]}` of section b (each sent value through `plainValue`), not
  `JSONStringify(recordValue(...))`. `ctx.record` replaced: per D8.
- Modify: `crates/ferrobase-js/src/lease.rs`: `result_of` (`:568-599`) gives the patch for `HookKind::Before` +
  create/update; `call_now` (`:328-354`) merges it into the row of `call.input` (`HookInput::Before { record, .. }`)
  and gives `HookReply::Record(row)`; `parse_row` (`:613-618`) reads `set` (same per-value read,
  `RowValue::from_json`). A patch that is not `{"set": object, "removed": [string]}` is
  `HookError::Failed("the record of a create or update hook is not a JSON object")` (today's text).
- No change in `ferrobase-data` (`HookReply` and `run_before_hooks` keep the full row).
- Test: `crates/ferrobase-js/tests/hook_json_text.rs`.

**Interfaces:**
- Consumes: Task 7 (hook records, `texts`).
- Produces (internal): the patch text of the `record` slot of `CallEnd::Done`.

- [ ] **Step 1: Write the tests** in `tests/hook_json_text.rs`:
  - `an_empty_before_hook_passes_a_create_and_a_rename_of_512_kb_of_objects_at_20_ms` (the G120 bar):
    `HookLimits { record: 20 ms, .. }`, `hooks.before('notes/notes', 'create', () => {})` and the same for update.
    A create whose `data` is 512 KB of `{}` (sent as `Value::Json`): `Ok`. A rename of a row seeded by raw SQL with
    that `data`: `Ok`; the title changed; the stored `data` text is byte-equal to the seed.
  - `an_empty_before_hook_keeps_the_stored_json_text` (no time; the proof of "no copy, no parse"): stored `data` =
    `{ "a" : [ 1 , 2 ], "n": 12345678901234567890 }` (raw SQL); a rename with an empty hook; the stored text is
    byte-equal. Red today (the round trip rewrites it compact, and the integer loses precision).
  - `a_change_inside_a_json_value_is_stored`: stored `data` = `{"items":[1,2]}`; hook `record.data.items.push(3)` on
    update; stored value is `{"items":[1,2,3]}`. The same on create.
  - `a_read_json_field_that_did_not_change_is_stored_as_before`: hook reads `record.data.items.length` into
    `record.count`; the stored `data` equals the seed by value and `count == 2`.
  - `the_answer_keeps_set_delete_and_add_of_a_field`: hooks that (a) set `record.data = { b: 1 }`, (b)
    `delete record.title` on create (the type check then decides, as today: assert the same outcome as a write with no
    `title`), (c) add `record.count = 5`, (d) `Object.freeze(record)` after a read (no error), (e) replace a json field
    with `Object.defineProperty(record, 'data', { value: [1], enumerable: true })`. Each stored result as named.
  - `a_replaced_record_is_stored_whole` (per D8a): `ctx.record = { ...ctx.record, title: 'x' }` on update stores
    `title == 'x'` and the same `data` by value. (Per D8b instead: the assignment throws a `TypeError`, the write fails
    with `server_error`.)
  - `two_before_hooks_see_the_record_as_the_first_left_it`: hook 1 changes `record.data.items.push(3)`, hook 2 reads
    `record.data.items.length` into `record.count`: `count == 3`.
  - `a_before_hook_passes_a_rename_and_a_create_of_9000_small_actions_at_20_ms`: `HookLimits { record: 20 ms, .. }`,
    empty `before` hooks on create and update; `actions` = 9,000 × `{"op":"set","field":"status","value":"done"}`
    (create sends it; the rename seeds it by raw SQL): both `Ok`; the stored `actions` has 9,000 entries.
  - `a_reading_hook_of_9000_small_actions_counts_them`: hook `record.count = record.actions.length` at the default
    record limit (100 ms): `count == 9000`. Not a time test (D10).
- [ ] **Step 2: Run; expect FAIL** (the time tests end `HookTimeout { limit: Record }`; the text test differs). Run:
  `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-g118 -- env CARGO_BUILD_JOBS=16 cargo test -p ferrobase-js --test integration hook_json_text::`.
  Record the first red.
- [ ] **Step 3: Implement** the Files items.
- [ ] **Step 4: Run** the Step 1 tests, `cargo test -p ferrobase-js --test integration hook_cpu:: after:: batch_records:: primitives:: seat::`,
  `cargo test -p ferrobase-js --lib lease::`, `cargo test -p ferrobase-data --test integration hook_session::`,
  `cargo fmt --all --check`, `cargo clippy -p ferrobase-js --all-targets -- -D warnings`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(js): a before hook answers only the fields that it set`.

Task 3 (docs) adds: a json field of a hook record is read lazily (an accessor); an unread json field keeps its stored
text; `jsonBytes`; the cost rule (a read costs one parse and one write-back check) in README "CPU time of the
`before` hooks of one record" (`README.md:5964`) and the hooks table (`README.md:5885-5893`); spec 9.2
(`docs/specs/2026-12-06-js-runtime-3-design.md:930`).

---

## Decisions for the owner (hard to reverse: public names and behavior)

| # | Decision | Options | Recommendation |
|---|---|---|---|
| D6 | Name of the size API | (a) `jsonBytes(record, field)` exported from `ferrobase:server`; (b) `ctx.jsonBytes(field)` on `before`/guard contexts; (c) `sizeOf(record, field)` | (a): one function for `record`, `old`, `values`, `changes`, `after` rows and plain objects; "bytes" says the unit. |
| D7 | What `jsonBytes` gives | Unread field: UTF-8 bytes of the stored text (a raw-SQL text counts its whitespace). Read or set field, or a plain object: UTF-8 bytes of `JSON.stringify` of the value now. A missing key or `undefined`: (a) 0; (b) `TypeError`; (c) `undefined` | (a) 0, and `TypeError` for a record that is not an object or a field that is not a string. |
| D8 | `ctx.record = {...}` in a `before` hook (allowed at run time today; the type says `readonly`) | (a) keep it: the whole new record is the answer, as today; (b) make `record` non-writable: the assignment throws `TypeError` | (a): no app breaks; only that rare case pays the full cost. (b) later is a break. |
| D9 | A json field of a hook record is an accessor property | (a) accept and document; (b) a `Proxy` record that shows data descriptors | (a): a Proxy costs on every access and adds a trap surface. |
| D10 | The 9,000-actions test | (a) empty hook at 20 ms (create and rename) + a reading hook checked by its stored count at the default limit; (b) also a reading hook at 20 ms | (a): a reading hook pays one parse and one write-back check (estimate 19-25 ms on an M4 Pro, more on CI), so (b) would flake. |
| D11 | A read field that did not change | (a) stringify and compare with the text; equal → Rust keeps its value; (b) always send it back | (a): same JS cost, keeps the stored text, saves the Rust parse, type walk and compare. |

## Proposed rulings (with cost if wrong)

| # | Ruling | Cost if wrong |
|---|---|---|
| R32 | Every `Value::Json` and `Value::StoredJson` of a hook row goes to JS as text, lazily parsed: guard `values`/`old`, `before` `record`/`old`, `beforeCommit` `changes`, `after` `record`/`old`. Seat and offboard inputs do not change (no row). | None: same values at the first read. |
| R33 | The row wire is internal: a `{"t":i}` marker per json field, in key order, and a top-level `texts` array; equal texts in one input are sent once (text compare, no new API on `StoredJson`). A test input with no `texts` is read as today. | A wire change later is internal to the binary. |
| R34 | The `before` answer is a patch `{set, removed}`, merged in `Lease::call_now` with the input row; `HookReply::Record` keeps the full row and `ferrobase-data` does not change. | A shared-type change later if another session needs the patch. |
| R35 | A scalar field is sent back when it is not `===` its input value; every non-json value of a hook row is a primitive. | A hook that sets a field to the same value sends nothing: the row is the same. |
| R36 | A field the hook deleted is in `removed`; the merged row is the row that today's whole-record answer gives. | None. |
| R37 | `jsonBytes` calls `native.utf8Length` (no size on the wire, no change in `runtime.rs`); a read or set field is stringified. | A read field's size costs one stringify. |
| R38 | Hook CPU tests at 20 ms are only for cases where no json value is parsed (margin of 10x or more on CI); cases that read are tested by what they store and by identity. | A slow regression of the read path is not caught by time. |
| R39 | An unread json field keeps its stored text exactly through a `before` hook (whitespace, number text, integers above 2^53); a read field whose JS text differs from its stored text is stored as JS wrote it (today's behavior). | A raw-SQL text with whitespace keeps it (as R2). |
| R40 | The `after` hook rows are in scope (same builder). If the 512 KB `after` test is green before the change, it stays as a guard test and the controller is told. | One more test file area; none in production. |

---

# Part G134 (folded in by the coordinator, 2026-12-24)

Measured before G118 (pin 6fcd7676): ONE job transaction that deletes 20 records, each with a 1 MiB json field of small objects, took 1.5 s and 865 MiB of process memory (about 40x the stored bytes). 3 records took 0.18-0.29 s.

Code reading on this branch (to be confirmed by the test):
- The capture holds the old rows as `Stored` (SQLite text, 1x). `to_changes` -> `convert_row` -> `Value::from_stored` now gives `StoredJson` (text, a scan, no value). Before Task 1 this was a full parse of each 1 MiB field: the likely source of the 40x.
- Audit: `recorded` truncates a StoredJson by its text length, with no parse (R3).
- A delete op returns no row (`Ok(None)`).
- Still a parse: hook rows (a `before` hook of a delete gets `old`; `after` / `beforeCommit` get the changes) are built as JS values; Task 7 makes them text. A serialize of a StoredJson (R14) is a transient parse of one field at a time (the wire to realtime clients, the change log, a job answer).
- Bounds today: the route body limit (`routes.bodyLimitMb`, default 1 MiB, max 256) and the sync message size bound what a client sends; the JS runtime memory (16 MiB call, 128 MiB hook/job) bounds the op list that server JS builds. Nothing bounds the op count of one batch from server JS, the rows that a cascade deletes, or the bytes that the capture holds for one transaction.

### Task 9: a delete of 20 x 1 MiB json rows, and a cascade of 20 such children, stays near the stored bytes (G134)

**Files:** new test binary `crates/ferrobase-js/tests/delete_memory.rs`: its own `[[test]]` with the `peak_alloc` dev-dependency and one binary-wide counting allocator (as R4); its tests run one at a time.

- [ ] **Step 1: Write the tests (red first):**
  - (a) One job `db.transaction` deletes 20 records, each with a 1 MiB json field of small objects (`{"a":1}` repeated). An `after` hook is registered on the collection, and if the harness has one, one realtime subscriber of the collection.
  - (b) One job delete of a parent row with 20 children (`onDelete: "cascade"`), each child with the same 1 MiB json field, with the same hooks.
  - Bar: added peak Rust heap < 5x the stored json bytes (100 MiB for 20 MiB). On Linux also print VmHWM before and after (for information, as B2). The measured window includes the commit and the change-log and realtime work of the commit (wait for the change at the subscriber by an event, not a sleep).
  - Run them on this branch. If they are green, run the same file on the base 02320e188 (a scratch worktree, removed after) to show the red and record the before numbers. A test with no red on any base is not accepted.
  - (c) The TinyCld case (coordinator numbers, pin 6fcd7676, replacing the 865 MiB): an **rpc** (call runtime, 16 MiB) runs `db.transaction(tx => tx.batch(ids.map(id => ({ delete, id }))))` on rows with a 1 MiB json of small objects that raw SQL wrote. 3 rows: 0.40 s, +257 MiB; 5: 1.3 s, +396 MiB; 10: 2.5 s, +703 MiB; 20: FAILS after 1.1 s with "the server could not answer this request". 20 rows of one 1 MiB string: 55 ms, +36 MiB. Client cascade of one parent with 2,000 children: 100 results x 500 chars each, 430 ms, +480 MiB; one 100 KB text each, 276 ms, +502 MiB; small children, 27 ms, +13 MiB. Add an rpc variant of (a) with 20 rows, and find the cause of the 20-row failure: fix it, or explain it with a test that names it.
- [ ] **Step 2:** If a test is red on this branch, find each copy of the old rows held as a parsed value and fix it at the source. A copy in hook rows belongs to Task 7: then Task 9 says so, and Task 7 turns the test green in its own run.
- [ ] **Step 3:** Run the new tests, `reassign_memory`, fmt and workspace clippy. Commit.
- [ ] **Step 4 (controller):** Build a macOS release binary of the branch. Run the copy of the TinyCld script (scratchpad `prune-size/run.sh delete-cost`, FERROBASE_BIN = that binary; never write in `tinycld-v1-automation/scratch/prune-size`). Report the numbers next to the ones above, and the peak memory per stored byte after the fix. Check the default of Task 10 (256 MiB) against that factor: if 256 MiB x factor is too much for one client op, propose a lower default with its cost (a parent that can no longer be deleted in one op) to the coordinator before Task 10 is built.

Task 3 adds a README section "What bounds the memory of one write": request size, batch op count, cascade size and capture bytes, with the facts above, and the cap of Task 10.

### Task 10: a cap on the change bytes of one transaction, `writes.maxChangeBytes` (P1, accepted by the coordinator 2026-12-24)

Approved names: config key `writes.maxChangeBytes`, default 256 MiB (268435456), and the error code `write_too_large`, with the count and the cap in its detail. No `writes.*` setting exists yet: ruling R45 makes `writes` a new key family, with the CLI flag `--writes-max-change-bytes` and the env name in the pattern of the other settings (`server_code_settings.rs`, `config_command.rs`), shown by `config` like `routes.bodyLimitMb`.

Behavior:
- The capture counts the stored bytes of the old and new values of each change it records (text and blob lengths, 8 for a number, 0 for null), for the whole transaction, raw SQL and foreign-key actions included.
- Over the cap, the writer stops after that statement and rolls the whole transaction back. The preupdate hook cannot fail a statement, so it sets a mark that the writer reads after each statement (and before the commit).
- A client write gets the error answer: HTTP 413 with code `write_too_large`, and the sync error code `write_too_large`. The client does not retry it (check `client/src` retry lists).
- Server JS gets a catchable `FerrobaseError` with code `write_too_large` and the count and cap in its detail. A job fails with that code unless its code catches it.
- A start-time check refuses a value under 1 MiB (1048576), with an error that names the key and the minimum.

- [ ] **Step 1: Write the tests (red first),** each with a test cap set small (for example 2 MiB) through the test settings:
  - a cascade delete whose children are over the cap: rolled back (parent and children still there), `write_too_large` with count and cap;
  - a server-JS batch over the cap: caught in JS, the code and the detail checked, nothing stored; and a job that does not catch it fails with that code;
  - a raw SQL delete over the cap: rolled back, `write_too_large`;
  - a client write over the cap: HTTP 413 and the sync error code; the client does not retry (a client test in `client/src` if the retry rule is there);
  - one write just under the cap: it commits;
  - start: a value under 1 MiB is refused; 1 MiB is accepted; `config` shows the key and the default.
  - (C, coordinator ruling 2026-12-24: A + C, the default stays 256 MiB) a client cascade delete of one parent with 2,000 children of about 100 KB each: added peak Rust heap at most 2x the stored bytes (counting allocator, own test binary as R4; VmHWM printed). Measured on the branch before C: about 3x (TinyCld rule-delete, +581 MiB for about 195 MiB).
- [ ] **Step 2:** Build it. No new process-wide state: the cap is part of the database options, the count is per transaction. For C, remove the extra copies of a cascade at the source: the capture's `Stored` text against the change rows that `to_changes` builds (move, do not copy), and the copies of the commit work (change log, realtime, audit). If 2x cannot be reached without a design change, stop and report the measured factor and its cause; do not lower the bar.
- [ ] **Step 3:** Run the new tests, `reassign_memory`, `delete_memory`, fmt and workspace clippy. Commit.

Task 3: the README states the cap, its default, its minimum, what it counts, the error on each surface, that it bounds a cascade, and the worst case of one write: the cap x the measured factor of Task 10 (C).
