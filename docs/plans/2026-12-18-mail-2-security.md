# mail-2: security checklist

Part of each implementer brief of `docs/plans/2026-12-18-mail-2.md`. Each task review checks the items of its task. "T<n>" is the task; the test id holds the item. Names are those of the owner decision of 2026-12-21 (package `mailproto`, plan ruling 60).

## Threads and races

- [ ] T1e: the join collection is in `RowRule::dependencies()`. If it is missing, a revoked user keeps the live rows. Tests J4 (delete of `group_members`, of `members`, of the group), J5.
- [ ] T2, T8a: `Mail.made` belongs to one context. A second start (a reload, another org of a shard) never gets the instance of another context (`Arc::ptr_eq`). Test I1.
- [ ] T6: `ensure_special` after a unique conflict reads the winner's rows; no second set. Test T7.
- [ ] T7: the duplicate check, the thread lookup and the mailbox read are all inside the retry loop. Else two copies make two threads or two rows. Tests S3, S4.
- [ ] T7: the counters are written only with the `_version` of the mailbox that the loop read. No read-modify-write without a version. Test S4 (mutation: no version check).
- [ ] T-S5: the sweep reads the writers of the mailbox again just before each delete (a member through a group counts), and `delete_draft` refuses a row that is not a draft or has another `_version`. An author who is a writer again before the delete keeps the draft. Tests `sweep::an_author_who_is_back_before_the_delete_keeps_the_draft`, `sweep::an_author_who_is_a_member_by_a_group_keeps_the_draft`, `sweep::the_sweep_delete_refuses_a_changed_row`.
- [ ] S3: the thread task ignores a state delete, so each path that deletes a state row writes its summary in the same transaction. Test `follow::a_state_delete_needs_no_full_pass`.
- [ ] T9: one reconcile at a time; a request during a run sets a flag for one more run. Test C7.
- [ ] T10: two first reads of `/html` leave one attached cache file. Test H6.
- [ ] T11a: a background call never waits; the org gate and the background pool are apart from the foreground pool. Tests CV4, CV5.
- [ ] T11a: each org has its own `BackgroundGate`, made one time for each backend; a reload keeps it; two orgs of a shard do not share it. Test CV8.
- [ ] T12: `Busy` leaves `attachment_text` NULL; the job waits on `background_freed`, not on a timer. Test E7.
- [ ] T8b: the cursor is written after the summaries. `thread_states` is a recompute, never a delta. Tests F2, F7.
- [ ] T8b: a stop aborts each task that waits in `Follow::next` (it does not end by itself) and waits for it. Test I2 (8a frame), F2.
- [ ] All: nextest runs each test in its own process; no test uses a fixed directory or a process-local lock.

## Scope and authority

- [ ] T1c: the marker is filled only in `{"_user": {"role": {"_in": ["$managerRoles"]}}}`; a marker in another place stops the start; no marker is no change. Tests M1-M3; R5.
- [ ] T1d: no bearer gives 401; a bad bearer 401; two headers 400; an API token without the scope 403; an ended session 401 and `recheck()` fails. The handle never gives the token or `User::server`. Tests B1-B5.
- [ ] T1e: a join pair is null-safe; each mail join pair has one side that cannot be null (`group_members.group_id`). A direct member row (`group_id` NULL) does not match a group. Test J1.
- [ ] T1e: join values are bound parameters; no SQL text from a value. Test J2.
- [ ] T3: an `exists` pair on `mailbox` or `group_id` has one side that cannot be null. Tests R1, R2.
- [ ] T3: an admin rule is false when `auth.managerRoles` is empty. Test R5.
- [ ] T3: a member owner cannot move a row to another mailbox (old and new row checks). Test R9.
- [ ] T3: the last owner: an update needs another owner row; a delete needs `role != owner`. Test R6.
- [ ] T3: a collection with no write rule denies all clients; each server field has the write rule `or()`. Tests R5, R7.
- [ ] T3: `source = 'rule'` never from a client; an identity's mailbox equals its address's mailbox, and the user is an owner or member. Test R8.
- [ ] T3: a folder that holds state rows keeps its mailbox (the new-row check of an update). Test R11.
- [ ] T3: an owner of a shared mailbox who is not a manager cannot write the address `*`, `postmaster`, `abuse`, or a local part that is a profile's `email_name`; a manager can. An owner of a personal mailbox writes no address of it. Test R12.
- [ ] T3: a client makes only a shared mailbox; no client sets `kind` or `owner` or deletes a personal mailbox. Test R13.
- [ ] mail-4: `_mailproto_dkim_keys` goes into `DECL.wrapped_tables` (spec 9.3; mail-4 ruling 20, label `dkim`), so that a master key rotation seals the keys again and `secrets.reset` removes them. mail-2 keeps `wrapped_tables: []`. Test: mail-4 Task 8.
- [ ] T3: an app package `mail` and `mailproto` share no table name. Test SC4.
- [ ] T2: a JS package `mail` beside `mailproto` passes `package check`; a directory `mailproto` is still refused. Test D6.
- [ ] T9: the exact path `/mail/config-v1.1.xml` hides only itself; other `/mail/` paths go to the app. Test C8.
- [ ] T6, T7, T8a, T9, T10, T12, T8b: each `system()` call has the comment and a check of the caller before it (review).
- [ ] T6: a `reader`, a guest and an ex-member cannot send. Test T5.
- [ ] T6: `resolve` and `send_as` make the whole address lower case (local part and domain) and look it up with an exact `eq` only (no `COLLATE NOCASE`, no `LOWER(column)`). A stored local part with an upper-case letter (e.g. `Postmaster`, which a shared owner can write) never matches. Test: an owner's `Postmaster` row; mail to `postmaster@` goes to the admins, and `send_as(..., "Postmaster@…")` is `Denied` (twin: a lower-case row matches).
- [ ] T9: `POST /api/mailproto/reconcile` checks the bearer, then the manager role. Test C6.
- [ ] T10: the row is read with `as_user` before `files().open`. No access and no row give the same 404. Test H5.
- [ ] T10: verdict `virus` blocks `/raw`, `/parts` and `/html`. Test H7.
- [ ] T10: a `cid` link names a part of the same message only. Test H3.
- [ ] T12: `mailproto.extract` gets the bytes of one part, its type, name and size. No address. Test E3 (review of the input).
- [ ] T13: the route `_test/deliver` is under `cfg(feature = "test-support")` and loopback only (review; Q1 uses it).
- [ ] T-S2a: each `exists` pair of the mailproto schema has one side that cannot be null. Test `rules::each_exists_pair_has_a_side_that_is_not_null` (walks the parsed rules).
- [ ] S2: a guest with a `members` row reads no message, state, folder or thread summary and writes nothing; a `reader` reads and writes nothing; a member who leaves reads no state. Tests SS3, SS4, SS11, SG1, SR-leave.
- [ ] S2: a draft is private to its author (`messages.read`, `states.read`), keeps its folder, and a shared row never moves into `drafts` or out of its mailbox. Tests SS5, SS6, SS7. Privacy is decided from `direction` or `states.user`, never from the `draft` flag (F6, review).
- [ ] S2, S3: `states.user = messages.sent_by` exactly when `direction = 'draft'`; a draft needs its author and the `drafts` folder. Tests DS4, DS6.
- [ ] T-S5: the sweep deletes only drafts (asserted by `direction`), and each draft whose author is not a writer (left, a `reader`, a guest) or has no author. Tests `sweep::the_sweep_deletes_only_drafts`, FS3, FS3b, `sweep::a_draft_with_no_author_is_deleted`. Only a Start or an Hourly run sweeps: `sweep::only_a_start_or_an_hourly_run_sweeps`.
- [ ] I1 (whole-branch review): a guest with an `owner` row of a shared mailbox adds, changes and deletes no `members` row and makes, changes and deletes no address of it; a non-guest owner does each. Test `rules::a_guest_owner_writes_no_member_or_address` (mutation-checked on the `members` create rule and on `sharedOwner`).
- [ ] S5: a guest with a `members` row makes no identity. Test `rules::a_guest_member_makes_no_identity`.
- [ ] S8: another member and a guest get the 404 of a missing message on `/parts`, `/raw` and `/html` of a draft, with the CSP and `nosniff`, and no blob is opened; search finds no word of another member's draft. Tests HS1 (`http::a_draft_and_a_guest_member_read_nothing`, `mailproto_reads::a_draft_and_a_guest_member_read_nothing`), HS2 (`mailproto_search::a_draft_and_a_guest_member_find_nothing`), HS3.
- [ ] S8: the test route option `direction=draft` is test-support only; another value is 400 `mail_bad_direction` (review).
- [ ] S3, S5: no client deletes a message (no client delete rule on `messages`) until a user delete has a real actor (spec 34, open item). Test F5 (b) `rules::a_client_writes_no_summary_and_deletes_no_message`.

## Limits on size, time and count

- [ ] T1e: an `exists` with a join counts 2; at most 8 in a rule; at most 8 pairs in `_on` and in `_through._on`. Tests J0, J3.
- [ ] T-S2b: each rule of the mailproto schema is at most 8 `exists`, with the exact cost table of S2 (`states.update` and `folders.update` at 8). Test `rules::each_rule_is_at_most_8_exists`.
- [ ] S5: the sweep reads drafts in pages through the index `messages(direction, id)` (review).
- [ ] T4: DNS answers have a limit on records and a time limit (the resolver's). Test N1 (fake), review of `HickoryDns`.
- [ ] T5: message size before the parse; `max_parts` set on the parser; depth; header block; text bytes; no panic on any offset (checked add, `get(range)`). Tests P2, P5, P6, P7.
- [ ] T5: `Subject` 1,000 characters, ids 998, `to_text`/`cc_text` 4,000, the last 20 references, `keywords` 32. Test P1.
- [ ] T7: the duplicate scan reads at most 64 candidates. Test S3.
- [ ] T7: at most 32 retries, then `Stale`. Test S4 (bound held).
- [ ] T9: the `email_name` suffix search has an end (review).
- [ ] T10: the HTML input to the sanitizer has a size limit; it runs on `spawn_blocking`; the output of a decode is a stream. Tests H4, H9.
- [ ] T10: each header from a mail (`filename*`, `Content-Type`) is encoded; no CR, LF or NUL goes through. Test H4.
- [ ] T11a: the background call's wall time is `min(extract.timeout, convert.timeoutMs)`; the service kills the worker. Test CV6.
- [ ] T11a: `convert.backgroundWorkers` is 1 to 64. Test CV7.
- [ ] T11b: `extract.maxInputBytes` before the call (no call above it); the text is cut at `maxIndexedTextBytes` at a character boundary. Test X5.
- [ ] T12: queue of 1,024 ids; a full queue loses nothing (the start scan); `rfc822` one level; a registry answer above 1 MiB gives no registry text. Tests E3, E6, E8.

## Durability across restarts

- [ ] T3: `0001_mail.sql` does not change after the merge (review at each later task). The shared-state tasks S2 and S5 changed it before the merge (no release; owner decision 2026-12-22).
- [ ] S3: a delete by one member deletes the message for each member and frees `used_bytes` at once, with the summary in the same transaction. Test DS5 (`deliver::a_delete_removes_the_message_for_each_member_and_frees_the_quota`; QS1).
- [ ] T7: message, states, counters, thread and `extra` rows in one transaction (`batch_also`). Test S10.
- [ ] T7: `_mailproto_after_commit.user` is `''` for none, so a repeat is ignored. Test S10.
- [ ] T7: a blob whose copy did not commit stays unattached, and the files trim removes it. Tests S5, S11.
- [ ] T12: NULL `attachment_text` is the durable work list; `''` is done; a failed part is `''` so that it does not run at each start. Tests E2, E5.
- [ ] T8b: a restart below the horizon, after `CollectionsChanged`, or after a `database_id` change (a restore) does a full pass. Test F3.
- [ ] T8b: a write with no `_seq` (fix item A) is not missed. Test F7. Task 8b starts only after fix item A is merged.

## Descriptors and temp files

- [ ] All: production temp directories come from the crate's `private_tempdir` (0700); `tools/check-private-tempdir.sh` passes in CI.
- [ ] T7: `put_raw(File)` streams into a bounded channel and closes the file on each error path. The temp path never comes from the mail. Test S11.
- [ ] T10: a client that goes away drops the blob stream. Test H9.
- [ ] T11a/T11b: mailproto opens no child; the convert worker closes inherited fds (the approved `close_inherited`, unchanged) and has its own 0700 directory. Existing convert tests; review that no new `unsafe` is added.
- [ ] T2, T8b: a stop ends each listener and each task. Tests D5, I2.

## Fail-closed defaults

- [ ] T2: no `hostname` or `outbound`: inactive, no listener. A bad value stops the start and names the key, never a secret value. Tests D3, D4.
- [ ] T2: placeholder listeners accept no command and no credential, and never call `start_tls`. Test D5.
- [ ] T6: a database fault is `Lookup` (451), never `Unknown` (550). Test T8.
- [ ] T10: an unknown type is an attachment; HTML and SVG are never inline; CSP and `nosniff` are on error answers too. Test H4.
- [ ] T11a: the deny list adds signals to other processes (`kill`, `tgkill`, `rt_sigqueueinfo`, `rt_tgsigqueueinfo` with another pid; `tkill`, `pidfd_*` always), `ptrace`, `process_vm_*`, `bpf`, `perf_event_open` and the other rare calls of ruling 22, with `EPERM`; `abort()` still works. Tests CV1-CV3 (Linux, CI).
- [ ] T11a: a name with no number on the architecture stops the worker (exit 3), not a filter with a hole. Test CV1.
- [ ] T11b, T12: `convert.requireLandlock` stays true. No `cx.convert()` is a `PackageError` at start; there is never a parse of an attachment in the server process. Review; E-tests use the fake only.
- [ ] All: no log line holds an address, subject, file name, body byte, password or token. Tests B5, E2 (line content), C5.
