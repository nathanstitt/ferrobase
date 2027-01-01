# First-Touch Capture, One-Statement setNull and the setNull Drain Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One changed row costs about one row image in the change capture (today: four for an update with a version raise), a delete nulls its direct `setNull` rows with one statement for each child collection, and a delete with more `setNull` rows than one chunk nulls them in separate commits before it deletes the row (the drain).

**Architecture:** The preupdate hook keeps its ordered event log, so each reader keeps its view. The values of an image become shared (`Arc`): a value that is equal to the value of the image before it is not copied and does not count. The record delete runs its own set-based `UPDATE` for the direct `setNull` relations before the `DELETE`; the pass `version_set_null_rows` stays for the rows that a nested cascade nulls.

The drain (Part 2) is opt-in for each relation (`drain: true`). A delete that is over one chunk writes a row of `_drains` and leaves the target row. The writer thread then runs one chunk for each step, lets the waiting commands run between steps, and runs the usual atomic delete when less than one chunk is left.

**Tech Stack:** Rust, rusqlite 0.37 (`preupdate_hook`), SQLite foreign keys, `peak_alloc` for the memory bar.

**Spec:** `~/code/ferrobase-control/handoff-change-capture-cost.md` (ideas A-E; this plan builds the "merge at capture time" part of B and the set-based statement of B). Trigger: TinyCld G226.

## Global Constraints

- Branch from `origin/main` (`3569d9f67` or newer). The local `main` is 4795 commits behind: do not build on it.
- All line numbers in this plan are of `3569d9f67`.
- `unsafe_code = "forbid"` for the workspace.
- No change of the sync protocol, of `Commit`, `Change`, `OldRow`, or of the order of the changes of a commit.
- The error code `write_too_large`, its message text, the key `writes.maxChangeBytes` and its default (256 MiB) do not change.
- Test rules of the repository: no sleep, no poll, no time bound, no random input.
- Run only the targeted tests during the work. Run fmt, workspace clippy and the full suite one time, at the end (Task 6, Step 4).
- A failing check is fixed at its cause. Do not ask if it failed before the change.
- Commit messages and the PR text do not name an AI tool.
- Not in this plan: a drain for `cascade`, a drain in the user delete of the offboard (`Database::offboard_write`), a bulk-update primitive, the column mask (idea A), the coarse commit. Ask the user before any of them goes to a later PR.
- Part 1 (Tasks 1-3) and Part 2 (Tasks 4-6) are one branch. Ask the user before they become two PRs.
- The drain is not atomic. This is accepted (user, 2027-01-01): other clients see the rows nulled before the target row goes; the caller gets an answer before the delete is done; a `restrict` failure of the last step leaves the rows nulled.

## Review Focus

1. **Recording off between two changes of a row** (`Database::with_writer`): the next image must hold the stored values, not the values of the stale image. Test in Task 1.
2. **A savepoint rollback, then a new change of the same row:** the count and the shared image must be those of the state before the savepoint. Test in Task 1.
3. **Real memory for each counted byte goes up.** The capture holds one image for each row, but the `Commit` holds the old and the new `Row`. The memory bar of Task 2 pins the factor (3x). The implementer reports the measured factor.
4. **A child collection of another package, or `users` as the child:** the new `UPDATE` is a statement that the authorizer layers see; the foreign-key action was not. Test in Task 3.
5. **A row with two `setNull` fields that point to the deleted row:** one change, `_version` raised by 1. Test in Task 3.
6. **Drain: a client deletes a row and the row stays.** The write is answered with success, and the delete event comes later. The client must show the row again until then, with no error. Test in Task 6.
7. **Drain: the server stops between two steps.** The next open continues from `_drains`. Test in Task 5.
8. **Drain: new rows point to the target during the drain** (mail arrives for the address). The last step nulls them. Test in Task 5.
9. **Drain: server code deletes a row and then uses its unique value again in the same transaction.** The row is still there, so the insert fails with the usual unique error. The README states it (Task 6).
10. **Drain: the target's collection or the package goes (uninstall, schema swap) while a row of `_drains` names it.** The step removes the row of `_drains` and logs `drain_dropped`. Test in Task 5.

---

### Task 1: Shared images in the capture

**Files:**
- Modify: `crates/ferrobase-data/src/capture.rs` (`Stored`, `RawChange`, `Capture`, the hook at :172, `truncate` at :269, `to_row`/`merge`/`to_changes` for the new image type)
- Modify: the 4 sites outside `capture.rs` that build or match `Stored::Text`/`Stored::Blob` (`database.rs`, `stamp.rs`, `files/refs.rs`, `yjs/settle.rs`)
- Test: the `tests` module of `capture.rs`

**Interfaces:**
- Produces:
  - `Stored::Text(Arc<[u8]>)`, `Stored::Blob(Arc<[u8]>)`
  - `pub type Image = Arc<[Stored]>;`
  - `RawChange { table: String, old: Option<Image>, new: Option<Image>, by_record: bool, bytes: u64, prev: Option<usize> }` (`bytes`: what this event added to the count; `prev`: the index entry that this event replaced)
  - `Capture::counted(&self) -> u64` (the counted bytes of the transaction so far)
  - `recorded`, `visit_since`, `read`, `count_by_record`, `truncate`, `clear`, `take`, `check` keep their signatures.

**The rule of the hook** (the tests do not fully determine it):

- The capture keeps, under the lock of the buffer, an index `HashMap<(String, i64), usize>`: table and rowid to the last event of that row.
- The prior image of an event is the `new` image of the indexed event of `(table, old rowid)`; none when there is no entry or that event is a delete.
- The index is a hint only. The hook compares each value (same type, same bytes) before it shares. A stale or missing entry costs a copy, never a wrong value.
- Old image (update, delete): when every column is equal to the prior image, it is the prior image (`Arc` clone, counts 0). Else it is a new image: an equal column is a clone of the prior value; any other column is a copy.
- New image of an update: compared column by column with the old image of the same event, by the same rule.
- New image of an insert: all values are copies.
- Count: a copied text or blob counts its length; a copied number counts 8; null and each shared value count 0.
- The count is made before any copy. Once the count is over the cap, the hook copies nothing (as today).
- After the push: the entry of `(table, rowid after the change)` is this event; for a delete, the entry stays (it names the delete, so it gives no prior image). `prev` is the entry before.
- `truncate(len)`: for each removed event, last first, put `prev` back when it is below `len`, else remove the entry; subtract its `bytes`. No entry can name an index at or past the length.
- `clear` and `take` empty the index.

- [ ] **Step 1: Write the failing tests** in `capture.rs`, on an in-memory connection (`crate::connection::open_in_memory`), table `demo_items("id" TEXT NOT NULL UNIQUE, "name" TEXT, "done" INTEGER, "_version" INTEGER)`, one row with a `name` of 10,000 bytes and `_version` 1, made before `capture.install`:

  - `an_update_counts_the_row_once_and_its_changed_values`: `UPDATE ... SET done = 1` gives `counted() == 26 + 10_000 + 8 + 8` (old image; `done` was an integer) `+ 8`. Then `UPDATE ... SET _version = 2` adds 8 only. The `name` of the two images of event 0 is one allocation (`Arc::ptr_eq`), and `old` of event 1 is `new` of event 0 (`Arc::ptr_eq` of the images).
  - `a_delete_after_an_update_shares_the_image`: update then delete: the `old` of the delete is the `new` of the update; the delete adds 0.
  - `an_insert_then_an_update_counts_the_row_once`.
  - `a_truncate_puts_the_count_and_the_index_back`: update (event 0), `let mark = recorded()`, update again, `truncate(mark)`: `counted()` is the value after event 0; a third update has `old` that is `new` of event 0.
  - `a_change_while_recording_is_off_is_not_shared`: update `done`; `set_enabled(false)`; `UPDATE ... SET name = 'b'`; `set_enabled(true)`; update `done` again: the `old` of the last event has `name` `b`.
  - `to_changes_of_shared_images_gives_the_first_old_row_and_the_last_new_row`: null one column and raise `_version` in two statements; `to_changes(capture.take(), ...)` is one change with the row before and the row after.

- [ ] **Step 2: Run them; they fail**

Run: `cargo test -p ferrobase-data --lib capture::`
Expected: compile errors (`counted`, `Arc` payloads do not exist).

- [ ] **Step 3: Build it** by the rule above. Remove `change_bytes`. Update the module comments and the comment of `Options::max_change_bytes` (`database.rs:366`): the count is of the values that the capture copies.

- [ ] **Step 4: Run the tests of the crate that read the capture**

Run: `cargo test -p ferrobase-data --lib` then `cargo test -p ferrobase-data --test integration change_cap`
Expected: PASS, the old tests of `capture.rs` and `change_cap.rs` included (30 rows of 100 KiB are 3 MiB as one image each, still over the 2 MiB cap).

- [ ] **Step 5: Commit** (`perf(data): the capture shares the equal values of a row's images`)

### Task 2: The bars of the write path

**Files:**
- Modify: `crates/ferrobase-data/tests/change_cap.rs`
- Create: `crates/ferrobase-data/tests/set_null_memory.rs` (own binary, as `tests/reassign_memory.rs`)
- Modify: `crates/ferrobase-data/Cargo.toml` (a `[[test]]` entry `set_null_memory`)
- Modify: the README section "What bounds the memory of one write" (added by G118): what the cap counts now, and the measured factor.

**Interfaces:**
- Consumes: Task 1 only through `Database`.

- [ ] **Step 1: Write the tests.** Each is red on the base (`3569d9f67`) and green after Task 1; show the red on a scratch worktree of the base.

  In `change_cap.rs` (cap 2 MiB, fixture `Fx::new()`):
  - `a_set_null_action_that_changes_small_values_commits`: 15 `links` of 100 KiB with `folder` = `f1`; the delete of `f1` commits; each link has `folder` null and `_version` 2. (Base: 6 MiB counted.)
  - `a_raw_update_of_a_small_column_counts_each_row_once`: the same 15 links; `db.sql(origin, "UPDATE demo_links SET folder = NULL", &[])` commits. (Base: the stamp update counts each row again.)

  In `set_null_memory.rs` (allocator and helpers as `reassign_memory.rs`; `on_commit` drops the commit; default cap):
  - `a_set_null_of_wide_rows_adds_at_most_three_times_their_bytes`: 200 `links` of 100 KiB (20 MiB); `reset_peak`; delete the folder; added peak heap `< 60 * 1024 * 1024`. Print the added bytes.

- [ ] **Step 2: Run them**

Run: `cargo test -p ferrobase-data --test integration change_cap` and `cargo test -p ferrobase-data --test set_null_memory -- --nocapture`
Expected: PASS. If the memory test fails, find the extra copy and remove it at its source. If 3x cannot be reached with no design change, stop and report the measured factor and its cause. Do not raise the bar.

- [ ] **Step 3: Update the README section** with the new count rule and the measured factor (worst case of one write: cap x factor).

- [ ] **Step 4: Commit** (`test(data): a set-null of wide rows counts and holds each row once`)

### Task 3: One statement for the direct setNull relations

**Files:**
- Modify: `crates/ferrobase-data/src/database.rs` (`Op::Delete` at :2968-2972, a new function next to `version_set_null_rows` at :2341)
- Test: the file under `crates/ferrobase-data/tests/` that holds the set-null tests today (`grep -l setNull tests/*.rs`); the package test in `tests/package_scope.rs`

**Interfaces:**
- Produces: `fn null_direct_relations(w: &Writer<'_>, target: &CollectionName, id: &RowId) -> Result<usize, WriteError>` (use the type of `w` in `Op::Delete`; the result is the number of rows changed).

**The rule:**

- For each collection of the writer's schema, in name order, that has one or more fields `Relation { target, on_delete: SetNull }` with this `target` and whose table columns are known (`feed.columns`): one statement. For the fields `a`, `b`:
  `UPDATE "<table>" SET "a" = CASE WHEN "a" = ?2 THEN NULL ELSE "a" END, "b" = CASE WHEN "b" = ?2 THEN NULL ELSE "b" END, "_version" = "_version" + 1, "_seq" = ?1 WHERE "a" = ?2 OR "b" = ?2`
  With one field: `SET "a" = NULL, ... WHERE "a" = ?2`.
- Each statement runs under `RecordLayer::push(conn, feed, &child)` and ends with `finish_record(feed, layer.finish(...))`: it is a record write of the child table, and the cap is checked after it.
- Order in `Op::Delete`: the before hooks, then `null_direct_relations`, then `let start = capture.recorded()`, then `delete_row`, then `version_set_null_rows(start)`. So the pass sees only the changes of the `DELETE` itself: the rows that a nested cascade nulls.
- The hook does not set the raw mark for these statements: the changes are `by_record`, as the changes of the foreign-key action are today.
- The debug event "a delete ran its relations' actions" gets the fields `direct` (rows of this function) and `set_null` (rows of the pass).
- Accepted: a row that this function nulls and that a nested action of the same delete nulls in another field gets two raises of `_version`.

- [ ] **Step 1: Write the tests** (schema as `change_cap.rs`, plus the collections that each test names):

  - `a_delete_nulls_its_direct_rows_with_no_version_pass`: 15 links; after the delete the log event has `direct = 15` and `set_null = 0` (log capture of `ferrobase-testlog`, as `tests/dry_run.rs`). Red before the change.
  - `a_row_with_two_set_null_fields_to_the_deleted_row_changes_once`: `_version` 2, both fields null, one change in the commit (`on_commit`).
  - `a_row_that_a_nested_cascade_nulls_still_gets_its_version`: `folders` <- `items` (cascade) <- `notes.item` (setNull): delete the folder; each note has `item` null, `_version` 2 and the `_seq` of the commit.
  - `a_self_relation_with_set_null_is_nulled`: `folders.parent` (setNull to `folders`): delete the parent; the child has `parent` null, `_version` 2.
  - `a_restrict_failure_puts_the_nulled_rows_back`: a `restrict` relation to the same folder fails the delete; each link still has its `folder` and `_version` 1.
  - `a_before_commit_hook_gets_one_update_for_each_nulled_row`: the hook of `links` gets 15 `Update` changes, each with `old.folder` = `f1` and `record.folder` null.
  - `a_delete_nulls_the_rows_of_a_peer_package` (in `package_scope.rs`): a child collection of a package that can address the target's package; the delete commits. If a relation across packages cannot be declared, write the test that shows the refusal of the schema and note it in the PR.
  - `a_delete_nulls_a_set_null_field_of_users`, only if a `users` field can be such a relation (`schema.rs:1316`): the auth guard lets the statement through (it names no guarded column).

- [ ] **Step 2: Run them; the first fails**

Run: `cargo test -p ferrobase-data --test integration set_null`
Expected: `a_delete_nulls_its_direct_rows_with_no_version_pass` FAILS (no field `direct`).

- [ ] **Step 3: Build `null_direct_relations`** and the new order in `Op::Delete`. Update the comment of `version_set_null_rows` and of `stamp.rs:6-8`.

- [ ] **Step 4: Run the targeted tests**

Run: `cargo test -p ferrobase-data --test integration set_null` and `cargo test -p ferrobase-data --test integration change_cap` and `cargo test -p ferrobase-data --test set_null_memory`
Expected: PASS.

- [ ] **Step 5: Commit** (`perf(data): a delete nulls its direct set-null rows with one statement`)

---

## Part 2: the setNull drain

### Task 4: The relation option `drain`

**Files:**
- Modify: `client/src/schema.ts` (the relation options at :528-547, the compiled field at :72-74, a refusal next to `offboardRefusal` at :1104)
- Modify: `crates/ferrobase-data/src/schema.rs` (`FieldType::Relation` at :222, the parse at :1285-1300, the field check at :1370)
- Not changed: the mailproto schema. Mailproto keeps `delivered_to` and `sent_by` with no `drain` (owner decision for G226, 2027-01-01: lane mail-gaps builds the closed address). No package of this repository sets `drain` yet.
- Test: the schema tests of the client and of `ferrobase-data` that hold the `offboard` option tests

**Interfaces:**
- Produces:
  - TypeScript: `relation(target, { onDelete: 'setNull', drain: true })`; compiled key `"drain": true` (left out when false).
  - Rust: `FieldType::Relation { target: CollectionName, on_delete: OnDelete, drain: bool }`.
  - `Schema::drains(&self, target: &CollectionName) -> Vec<DrainPath>` and
    `pub(crate) struct DrainPath { pub child: CollectionName, pub field: String, pub via: Vec<(CollectionName, String)> }`.
    `via` is the chain of `cascade` relations from `target` down to the collection that `field` points to; empty for a direct relation. Example, delete of a `domains` row: `child = messages`, `field = delivered_to`, `via = [(addresses, domain)]`.

**The rule:**
- `drain` is refused on a relation whose `onDelete` is not `setNull`, by the client compiler and by the server, with the same text: `drain is only for a relation with onDelete setNull`.
- Add the key as the `offboard` key was added, the `formatVersion` rule of `schema.rs:25-33` included.
- `drains` follows `cascade` relations only, in name order. A collection that a cascade chain reaches a second time (a cycle) ends that chain: its rows stay with the atomic delete.
- The DDL does not change: the column keeps `ON DELETE SET NULL`, which does the rest in the last step.

- [ ] **Step 1: Write the failing tests:** `drain` compiles to the key; it is refused with `cascade` and with `restrict` (client and server, same text); `drains` of the example above gives the one path; a direct relation gives an empty `via`; a cascade cycle ends.
- [ ] **Step 2: Run them; they fail** (`cargo test -p ferrobase-data --lib schema::` and the client schema test).
- [ ] **Step 3: Build it.** The set of drain fields is kept in the `Schema`, apart from `FieldType`, as the `offboard` fields are.
- [ ] **Step 4: Run the tests of Step 2.** Expected: PASS.
- [ ] **Step 5: Commit** (`feat(schema): the relation option drain for onDelete setNull`)

### Task 5: The table `_drains`, the accept and the steps

**Files:**
- Create: `crates/ferrobase-data/src/drain.rs` (the DDL, the count, the statements of a step)
- Modify: `crates/ferrobase-data/src/database.rs` (`Op::Delete` at :2944, `Options`, the writer loop at :5990-6590, the open path)
- Modify: `crates/ferrobase/src/server_code_settings.rs`, `config_command.rs` (the setting, as `writes.maxChangeBytes`)
- Test: `crates/ferrobase-data/tests/drain.rs` (a module of `tests/main.rs`)

**Interfaces:**
- Consumes: `Schema::drains` and `DrainPath` (Task 4); `null_direct_relations` is not used here.
- Produces:
  - `pub(crate) const DRAINS_DDL: &str` = `CREATE TABLE IF NOT EXISTS _drains (id TEXT PRIMARY KEY, collection TEXT NOT NULL, row TEXT NOT NULL, origin TEXT, created_at INTEGER NOT NULL, UNIQUE (collection, row)) STRICT;` made where `JOBS_DDL` is made.
  - `Options::drain_chunk_rows: usize`, default `DEFAULT_DRAIN_CHUNK_ROWS = 1000`; setting `writes.drainChunkRows`, flag `--writes-drain-chunk-rows`, minimum 1.
  - `Database::drain_step(&self) -> Result<DrainStep, WriteError>` with `pub enum DrainStep { Idle, Nulled { rows: usize }, Deleted, Failed { code: String }, Dropped }`: it runs one step now. The tests use it; the writer runs the same function by itself.
  - Log events: `drain_started`, `drain_step` (rows), `drain_done`, `drain_failed` (code), `drain_dropped`.

**The rule of the accept** (in `Op::Delete`, after `check_version` and `authorize_delete`, before the before hooks):
- When `schema.drains(&collection)` is not empty, count the rows that the paths name, with `LIMIT chunk + 1` over all paths. The set of a path is nested: `"field" IN (SELECT "id" FROM "<c1>" WHERE "<f1>" IN (... WHERE "<f0>" = ?id))`.
- More than `chunk` rows: `INSERT INTO _drains ... ON CONFLICT (collection, row) DO NOTHING`, with a new ULID and the origin of the write; run no hook; delete nothing; the op answers as a delete does (`Ok(None)`). The transaction counts as a change (as an enqueue of a job does, `jobs::commits`), so it commits.
- Else: the delete runs as today.
- The rule, the guards and the version were checked at the accept. The last step runs with `Authority::Full` and the stored origin.

**The rule of a step** (one call of `drain_step`, on the writer thread):
1. Take the oldest row of `_drains`. None: `Idle`.
2. The collection is not in the schema, or its table columns are not known: delete the row of `_drains`; `Dropped`.
3. The target row is gone: delete the row of `_drains`; `Deleted`.
4. For the first path that still has rows: one transaction with
   `UPDATE "<child>" SET "<field>" = NULL, "_version" = "_version" + 1, "_seq" = ?1 WHERE rowid IN (SELECT rowid FROM "<child>" WHERE "<field>" IN (<set of the path>) LIMIT ?2)`.
   It commits as the `reassign` statement of the offboard commits (`offboard.rs:192-218`): capture, `beforeCommit` hooks, audit, stamp, `after` rows, publish. `Nulled { rows }`.
5. No path has more than `chunk` rows left: one transaction that runs the usual `Op::Delete` body (hooks, `null_direct_relations`, `delete_row`, `version_set_null_rows`) with no accept check, and deletes the row of `_drains`. `Deleted`.
6. An error in 4 or 5 (a `restrict`, a hook refusal, `write_too_large`): the transaction rolls back; a second transaction deletes the row of `_drains`; `Failed { code }`. The rows that earlier steps nulled stay nulled.

**The rule of the writer:**
- As built: the writer does not start a step itself, because a step needs a hook session, and a wait for a runtime on the writer thread would hold each write. A drain runner thread of the database (`Options::drain_runner`) calls `Database::drain_step`, which takes the session from the attached server code and sends the step to the end of the writer's queue. So each command that waited runs before the next step.
- The writer wakes the runner after a command that accepted a delete, and at open when `_drains` has a row. The runner runs no step before a code source is attached (`Database::attach_seat_code`).
- In read-only mode no step runs; the end of read-only mode wakes the runner.
- A delete of a row of `users` never drains: the offboard of a user delete is one transaction.
- A step never runs in an open transaction of another command.

- [ ] **Step 1: Write the failing tests** in `tests/drain.rs`. Schema: `folders`; `links.folder` (setNull, drain); `items.folder` (cascade); `notes.item` (setNull, drain, to `items`); `holds.folder` (restrict). `drain_chunk_rows: 10`. Each test calls `db.drain_step()`; no test waits.

  - `a_delete_under_one_chunk_is_atomic`: 10 links; the delete removes the folder in its own commit; `_drains` is empty.
  - `a_delete_over_one_chunk_is_accepted_and_leaves_the_row`: 25 links; the write is `Ok`; the folder is there; no link changed; `_drains` has 1 row; `on_commit` got no row change.
  - `the_steps_null_one_chunk_for_each_commit_then_delete`: steps give `Nulled { rows: 10 }`, `Nulled { rows: 10 }`, `Deleted`, `Idle`; each commit has at most 10 changes; at the end the folder is gone, each link has `folder` null and `_version` 2, and the folder has a tombstone.
  - `a_nested_path_is_drained`: 3 items, 25 notes on them; the delete of the folder drains the notes, then deletes folder and items.
  - `rows_that_arrive_during_the_drain_are_nulled_by_the_last_step`: after the first step, insert 3 links on the folder; the end state has all 28 null.
  - `a_second_delete_of_a_draining_row_adds_nothing`: `Ok`; `_drains` has 1 row.
  - `a_restrict_in_the_last_step_fails_the_drain`: 25 links and 1 `holds` row: the last step is `Failed { code: "restricted" }` (use the code that a restrict delete gives today); the folder is there; the links are null; `_drains` is empty.
  - `a_drain_continues_after_a_new_open`: accept, one step, close the database, open it, run the steps to `Deleted`.
  - `a_drain_of_a_collection_that_the_schema_lost_is_dropped`: accept, open with a schema with no `folders`: the step is `Dropped`.
  - `a_delete_rule_refusal_starts_no_drain`: a user that the delete rule refuses gets the usual error; `_drains` is empty.
  - `a_before_commit_hook_of_the_child_runs_for_each_step`: the hook of `links` gets 10, 10 and 5 changes.
  - `the_writer_runs_the_steps_by_itself`: accept with no call of `drain_step`; wait on `Database::commit_wake` for the commit that deletes the folder (no poll, no time bound).

- [ ] **Step 2: Run them; they fail**

Run: `cargo test -p ferrobase-data --test integration drain`
Expected: compile errors (`drain_step`, `drain_chunk_rows`).

- [ ] **Step 3: Build `drain.rs`, the accept, the step and the writer rule.**

- [ ] **Step 4: Run the tests**

Run: `cargo test -p ferrobase-data --test integration drain` and `cargo test -p ferrobase-data --test integration set_null` and `cargo test -p ferrobase --lib server_code_settings`
Expected: PASS.

- [ ] **Step 5: Commit** (`feat(data): a delete drains its set-null rows in chunks`)

### Task 6: The client, the mail case and the documents

**Files:**
- Test: a client test next to the delete tests of `client/tests` (server fixture with a `drain` relation and `--writes-drain-chunk-rows 2`)
- No mailproto test: mailproto does not set `drain`. The nested path (domain, addresses, messages) is a test of Task 5 on a fixture schema.
- Modify: the README of `ferrobase-data` (section "What bounds the memory of one write"), the design spec section of the relations, the TypeScript doc comment of `drain`

- [ ] **Step 1: Write the tests.**
  - Client, `a_delete_that_drains_shows_the_row_until_its_delete_event`: the `delete` promise resolves; the row is in the live list after the answer; the row leaves the list when the delete event comes; no error is raised.
- [ ] **Step 2: Run them.** If the client test fails, fix the client at the cause (the row must come back from the server state with no error).
- [ ] **Step 3: Write the documents:** what `drain` does, the 3 accepted costs of the Global Constraints, the unique-value case (Review Focus 9), the setting `writes.drainChunkRows`, and that the user delete of the offboard does not drain.
- [ ] **Step 4: Run the full checks one time**

Run: `cargo fmt --check`, `cargo clippy --workspace --all-targets`, `cargo test --workspace`, and the client test suite
Expected: no warning, no failure.

- [ ] **Step 5: Commit** (`test: the drain in the client; docs`), push, open the PR with a short description.
