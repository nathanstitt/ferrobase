# mail-drafts-shared: drafts are shared by the members of the mailbox

**Goal:** A mail draft is shared, as in TinyCld (owner decision 2026-12-22, reversing the mail-2 ruling "a draft is
private to its author until it is sent"). Each writer (`owner` or `member`, not a guest) of a mailbox reads and edits
each draft of it; each `reader` member reads each draft and edits none; a guest reads nothing (spec 11.3, unchanged).

**Spec:** `docs/specs/2026-12-17-mail-package-design.md` (sections 9.1, 9.4, 11.3, 15, 16.10, 18.3, 18.4, 34).
**Reference:** TinyCld `mail/pb-migrations/1830000007_require_login_on_mailbox_rules.js`: one rule for all
`mail_messages`, a member of the mailbox reads and edits each message, drafts included.

**Crate:** `crates/ferrobase-pkg-mailproto` only, plus the tests in `crates/ferrobase/tests/mailproto*.rs`, the spec,
the README, and the text of the later mail plans (`docs/plans/2026-12-18-mail-4.md`, `-mail-7.md`).

## Design

1. `messages.read` = `member(row.mailbox)` [3]. No `sent_by` term.
2. `states.user` is removed (the field, the column in `migrations/0001_mail.sql`, its index, the store and seed code).
   An author on the state row has no use now; `messages.sent_by` keeps who wrote the draft. Its `onDelete: cascade`
   would also take a shared draft's state row away when the author's user row is deleted. The draft marker of a state
   row is `thread` null: the server writes `thread`, and it is null exactly for a draft (a draft gets no thread until it
   is sent; a thread delete cascades and never sets null).
   Other readers of `user` to change: `SLIM_FIELDS` in `src/follower.rs` (remove `"user"`: no task reads it; it now
   passes only `group_members.user`), the `changes()` doc in `src/instance.rs`, the copy of `SLIM_FIELDS` in
   `tests/follow.rs`, the `threads_batch` doc in `src/follower.rs` ("the delete of a user takes only the state rows of
   its drafts" is no longer true), the schema header comment and the `folders.delete` comment. No other crate and no
   client code reads `states.user`.
3. `states.read` = `member(row.mailbox)` [3].
   `states.update` = `and(writer(row.mailbox), exists(folder of the same mailbox), or(isNull(row.thread),
   not(exists(Drafts folder))))` [8]. Field rule `folder: { write: (row) => not(isNull(row.thread)) }`: a draft stays in
   Drafts until it is sent.
4. The sweep of orphan drafts is removed: `sweep_drafts`, `delete_draft`, `StoreError::DraftChanged`, the sweep fields
   of `ReconcileGate` (`sweep`, `sweep_through`, `sweep_hook`, `set_sweep_hook`, `SweepHook`), the `run_blocking` sweep
   argument, `ReconcileCount::drafts`, the `"drafts"` key of the route answer (`src/http/mod.rs`), the
   `(direction, id)` index of `messages`, and `tests/sweep.rs`. `Start` and `Hourly` runs stay (other steps).
5. Duplicate check (`store/deliver.rs`): a draft copy is a duplicate only of a draft of the same mailbox (any author);
   a copy that is not a draft only of a row that is not a draft.
6. A new draft still needs `sent_by` (`author_of` / `StoreError::Draft` stays as the "who wrote it" check). When the
   author is deleted (core spec 6a), the user row stays and `sent_by` keeps its id; when a seed purges the user row,
   `sent_by` goes null. In both cases the draft stays, shared.
7. IMAP is not built yet (mail-7). The Drafts UID map becomes one per mailbox: the map key is the Drafts folder id, as
   for each real folder. Change the migration comment, spec 18.3/18.4 and rulings 24-25, and the mail-7 plan text
   (remove the F7 "Drafts step filters user = U" carry; add test "IMAP Drafts lists every draft of the mailbox for each
   member" to its plan).
8. Kept: the send-time check F2 (the sender is a writer and not a guest at send time; any writer can send any draft),
   no thread for a draft until it is sent.
9. `delete_message` doc and spec open item (section 34): the gate of a user delete is `writer(mailbox)` only, no draft
   author term. The mail-4 plan W6 / mutation check "the owner of the draft" becomes "a writer of the mailbox".

## Security checklist (every implementer brief and every review)

- S1 Scope and authority: every read rule has `member` (which has `notAGuest`); every write rule has `writer`. A guest
  reads and writes no draft. A `reader` member edits nothing. Each rule term has a mutation check (remove it, a named
  test goes red).
- S2 Fail closed: no new route, no new server write path; `states.update` stays at most 8 `exists`. The draft marker
  `thread` is server-only (`serverOnly` field rule stays).
- S3 Invariants: `thread` null exactly for a draft (store, seed, test route); a draft stays in Drafts; a non-draft never
  goes into Drafts; the folder is of the same mailbox.
- S4 Threads/races: removal of the sweep must leave the reconcile gate logic (counters, coverage) correct; no new
  shared state.
- S5 Limits, durability, temp files: no change. Search and the `/parts`, `/raw`, `/html` reads follow the read rule.
- S6 No SQL text from a variable; no unwrap/expect on production paths; no `unsafe`.

## Global constraints

- TDD: each changed behavior gets a test red on an assertion first. Mutation-check each rule term.
- Mac env for every cargo command (from the lane dispatch). Locally run only the changed tests, `cargo fmt --all
  --check`, and `cargo clippy -p ferrobase-pkg-mailproto --all-targets --all-features -- -D warnings`.
- Refresh `schema.compiled.json` with `FERROBASE_BLESS=1` on the `tests/schema.rs` test.
- Unreleased migration: edit `0001_mail.sql` in place; no data migration. Its collection part is generated: refresh it
  with `FERROBASE_BLESS=1` on `crates/ferrobase/tests/mailproto_migration.rs`
  (`the_migration_is_what_the_generator_gives`); edit the private part (the UID map comment) by hand.
- Tests that list keys compare sets. Edit files with Edit/Write only. Stage named paths. Each commit compiles.
- Never `git stash`. No bare `npx`. Foreground commands.

## Task 1: shared draft rules and store

Files: `schema.ts`, `schema.compiled.json`, `migrations/0001_mail.sql`, `src/store/deliver.rs` (module doc,
`StateTarget`/`StateFields` docs, `state_row`: `draft` from the thread, not the author; `author_of`; `same_kind`),
`src/seed.rs` (the `STATES` table columns and statements, `demo_draft`, module doc), `src/follower.rs` (`SLIM_FIELDS`,
`threads_batch` doc), `src/instance.rs` (`changes()` doc), `tests/rules.rs` (also the null-pair test that names
`states.user`, the `user` server-only test, SS5, SS6 and `a_reader_author_keeps_the_draft_until_the_sweep`),
`tests/http.rs` (`a_draft_and_a_guest_member_read_nothing`), `tests/deliver.rs`, `tests/seed.rs`, `tests/follow.rs`
(`SLIM_FIELDS`), `crates/ferrobase/tests/mailproto_reads.rs`, `crates/ferrobase/tests/mailproto_search.rs`
(`a_draft_and_a_guest_member_find_nothing`). Bless run only: `crates/ferrobase/tests/mailproto_migration.rs`.

Do design items 1, 2, 3, 5, 6. Tests (red first):
- D1 a writer who is not the author (e.g. dan as `member` of bob's mailbox) reads the draft's `messages` and `states`
  rows, and updates the state row's flags/keywords.
- D2 a `reader` member reads both rows; its update of the state row is refused.
- D3 a guest with a `member` row reads neither row and its update is refused.
- D4 a writer cannot move a draft out of Drafts; a writer cannot move a non-draft into Drafts; a folder of another
  mailbox is refused (keep or adapt the existing tests).
- D5 duplicate: a draft stored by another author with the same Message-ID and bytes in the same mailbox is a duplicate.
- D6 the author's user row is purged (`sent_by` null), and D6b the author is deleted (`sent_by` kept): in both, the
  draft's message and state row stay and a writer still reads them.
- D7 invariant: after storing an `in`, an `out` and a `draft` copy (and running the seed), every state row has
  `thread IS NULL` exactly when its message has `direction = 'draft'` (compare sets of ids).
- Tests `a_draft_and_a_guest_member_read_nothing` (`tests/http.rs`, `mailproto_reads.rs`) and
  `a_draft_and_a_guest_member_find_nothing` (`mailproto_search.rs`) become "a member reads the draft; a guest reads
  nothing".
- Mutation checks: `member` in `messages.read`, `member` in `states.read`, `writer` in `states.update`, the same-mailbox
  `exists`, the Drafts exclusion term, the `folder` field rule. Record each (term, test that went red) in the report.

## Task 2: remove the sweep of orphan drafts

Files: `src/reconcile.rs` (also the module doc, the `ReconcileReason` doc "two exceptions" becomes one, the imports),
`src/store/deliver.rs` (`delete_draft`, `DraftChanged`, the `draft_version` argument of `try_delete` and
`delete_checked`, the `delete_message` doc "its one system caller is the sweep"), `src/http/mod.rs` (`count_body`),
`src/members.rs` (`mailbox_users` doc), `schema.ts` (the index and its comment), `schema.compiled.json`,
`migrations/0001_mail.sql` (the index; bless run), `tests/sweep.rs` (delete), `tests/main.rs` (module list),
`tests/reconcile.rs` (the new "draft stays" test), `crates/ferrobase/tests/mailproto.rs` (line 175: the route answer
without `"drafts"`). `src/store/mod.rs` has no re-exports: no change.

Do design item 4. Tests: the route answer of `POST /api/mailproto/reconcile` has no `drafts` key (red first: assert
the exact key set); a draft of an author who left the mailbox stays after a `Start` and an `Hourly` run and a writer
reads it (red first on the current code). The coverage and counters tests of the gate stay green (the `Route` ticket
and `counters_through` logic stays).

## Task 3: docs

Files: `docs/specs/2026-12-17-mail-package-design.md` (also sections 3 "State row", 4 parity table, 9.3
`_mailproto_imap_folders` row, 10.7 quota line, 15.2 steps 1 and 4, 18.3 "Drafts shows to each writer only…",
16.10 "Only the author can replace or send a draft", ruling 8, and in 34 the cost note, the `members.writes` gap note,
the carries F6/F7 and the open item of `delete_message`), `README.md` (mail section: "Drafts are private", the
writer/author text, the reconciler text on guests and drafts, the seed text "one private draft"),
`crates/ferrobase-pkg-mailproto/migrations/0001_mail.sql` (UID map comment), `docs/plans/2026-12-18-mail-7.md`
(Architecture, rulings 7 and 20 (the wake by `user`), A8, B7), `docs/plans/2026-12-18-mail-4.md` (W6 "not the
caller's draft → 404" and its mutation check). No client file names draft privacy or `states`.

Do design items 7, 8, 9 and replace every "draft is private", "only its author", "orphan draft", "sweep",
"drafts:<mailbox>:<user>" and "making a user a guest sweeps drafts" text with the shared rule. Add to spec section 34
a short entry: owner decision 2026-12-22, drafts are shared (this plan). ASD-STE100 style, as the rest of the spec.
