# Seat refusal before the auth write (TinyCld gap G62)

Lane: seat-refusal. Branch `seat-refusal`, worktree `/Users/nas/code/ferrobase-seat-refusal`. Builds and tests run on
the Mac. Every cargo command, in the same command:
`CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only
CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache
SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-seat-refusal/target CARGO_BUILD_JOBS=6`.
Node: `source ~/.nvm/nvm.sh && nvm use 26 && <cmd>`. Foreground commands only (Bash timeout 600000).

## Gap

An app must refuse a seat BEFORE the auth write. An invite, a create, an enable, a role change or a superuser grant
that breaks the app's seat rule must be refused in the same transaction, and nothing is written. Today the system
write (`system_batch`, `crates/ferrobase-data/src/database.rs`) runs no hook: ops have `Authority::Full` and no
session. An app can only react after the commit. TinyCld needs a plan's user cap before its production switch. Its
rule today (`tinycld/core/server/quota/seats.go`): a seat is a `users` row whose role is not `guest` and that is not
disabled; a write that moves a row into a seat is refused when no seat is free (HTTP 402).

## Facts (checked against origin/main b2088dee)

- F1. `system_batch(conn, schema, feed, tools, (first, ops, also, at), quiet_unchanged)`: `begin_batch`, then
  `first(&tx)`, then each op through `apply(&mut w, None, &Authority::Full, &place, op, None)`, then `also(&tx)`, then
  `finish_batch`. An `Err` anywhere rolls the transaction back. It runs on the one writer thread
  (`WriterCommand::System { in_scope, quiet_unchanged, first, ops, also, span, reply }`), so two system writes never
  overlap.
- F2. Public entry points: `Database::system_write(ops, also)`, `system_write_checked(first, ops, also)` (both
  `in_scope = true`), `package_write(work)` (`in_scope = false`, no ops), and `seed_put(env, run, collection, id, scope,
  work)` (`in_scope = false`, `quiet_unchanged = true`, no ops; `database.rs` ~6533). All go through
  `system_write_job((in_scope, quiet_unchanged), first, ops, also)` (`database.rs` ~6995), which runs on the caller's
  thread and sends `WriterCommand::System`; the writer loop arm is at `database.rs` ~4744 and enters the auth scope
  (`scope.enter()`) around `system_batch` (~3025), inside `catch_unwind`.
- F2a. Inside `system_batch` the writer state is `w = tools.writing(&tx, schema, feed, Batch::new(seq), None)`
  (`Tools::writing`, ~2061): `w.limits: HookLimits` and `w.timer: &Arc<dyn HookTimer>` are there, so a seat deadline is
  `Deadline::after(&**w.timer, w.limits.record, Limit::Seat)` (~1909). The origin is `plain_origin(None)`. The old row of
  an update is read with `read_row(tx, &name, spec, &id)` (as `seed_put` does). The writer has no access to `Database`
  fields: a session must come in the `WriterCommand::System` (taken in `system_write_job`, before the send). The
  existing `call_hook` (~2333) builds a `TxScope::for_hook` (a real `TxServer` on the transaction) and maps errors with
  `write_error`; a seat call needs its own small `call_seat` with a refuse-all `TxServer` and its own error map (Rejected
  → `SeatRefused`, each other → `SeatCheckFailed`). `HookSession::call(call, &mut dyn TxServer, deadline)` takes any
  `TxServer`, so a refuse-all one works; `HookCall` needs `collection` (use `users`) and `origin`.
- F3. Users writes that can put a row into a seat, all system writes in the auth scope:
  Every production write of a `users` row is an `Op` in the `ops` of a system write; no auth path writes `users` with
  raw SQL in `first` or `also` (checked by grep for `users SET` / `INTO users`).
  - insert: `Auth::invite_from` (`invite.rs` ~150, op ~189; callers: R40 `http/admin_routes.rs::create_user` ~282, and
    `ops::user_create` with `invite: true` via `Auth::invite`), `ops::user_create` (`ops.rs` ~590, op ~699; callers: the
    control op `user.create` `control.rs` ~569, which serves the socket AND the no-server direct CLI path
    `ferrobase/src/auth_command.rs::direct` ~1028; the seed `ferrobase/src/seed_run.rs::create_user_of` ~790 with
    `Actor::System`, which the JS seed `ctx.users.create` and the Rust seed `SeedContext::create_user` (fbtest) reach;
    `ferrobase/src/test_server.rs` ~298; a test in `ferrobase/src/backend.rs` ~1851), first-run setup
    (`Auth::setup`, `setup.rs` ~150, op ~195). Test support: `ferrobase-auth/src/test_support.rs` ~823,
    `ferrobase-pkg-mailproto/src/test_support.rs` ~284 (system write) and ~260 (`write_as(Authority::Full)`, outside the
    auth scope, R9).
  - update that can grant a seat: `Auth::update_user` / `update_user_with` (`ops.rs` ~421, op ~521; callers: R43 PATCH,
    `ops::user_set_role` ~935, `user_set_superuser` ~946, `user_set_disabled` ~957, each also a control op
    `control.rs` ~580-591), `ops::seed_user_reset` (`ops.rs` ~765, op ~836; it sets `disabled = false`, `role`,
    `superuser`; caller `seed_run.rs::create_user_of` ~851).
  - updates that never grant a seat (the check must pass them with no hook call): `Auth::rename` (`account.rs` ~250),
    `email_verify_confirm_from` (~832), `email_change_confirm_from` (~957), `otp_proved_address` (`otp.rs` ~368),
    `invite_accept` (`invite.rs` ~355, op ~391), `accept_with_provider` (`oidc/flow.rs` ~876, op ~920) (only `name`,
    `email`, `email_verified`); `disable_with_reason` (`ops.rs` ~974, the package `users()` handle
    `ferrobase-packages/src/package_handles.rs::PackageUsers`, disable only); `user_delete_from` (`ops.rs` ~1036, the
    deleted state). The JS seed `ctx.users.*` (`ferrobase-js/src/seed.rs` trait, served by `seed_run.rs`) only creates
    (above), deletes and purges.
  - writes outside `system_batch` (not checked by R1): the direct CLI path writes through the same ops but on a
    `Database` that `auth_command.rs::open_database` (~1047) opens with the core schema and no JS pool, so no seat code
    is attached there (see the FACT-CHECK NOTE under R8); a seed snapshot restore (`ferrobase/src/seed_snapshot.rs`) and
    a backup restore copy the database file; `ferrobase-sync/src/test_support.rs` (~447, ~456, ~1772) inserts with raw
    SQL through `with_writer` (test only).
- F4. There is no open sign-up (spec 1c section 2 and 16.1) and a provider never makes a user (README Auth, spec 20.2).
  So "sign-up" and "OAuth first sign-in" do not exist today.
- F5. Deleted is final (spec 6a): trigger `users_deleted_final` refuses each change of `deleted`, `disabled`, `role`,
  `superuser` of a deleted row. So there is no restore of a deleted user, and `role` `''` (the deleted state) never
  changes to a role.
- F6. Outside the auth scope the guard denies an UPDATE of `users.superuser`, `disabled`, `deleted`, `email`,
  `username` (`AUTH_GUARD.users_columns`, `ferrobase-auth/src/schema.rs` ~357), and the trigger
  `users_auth_columns_insert` refuses a new row with `superuser`, `disabled`, `email`, `username` or `deleted`. It
  does NOT deny an UPDATE of `users.role`, nor an INSERT of a row with only `name` and `role` (spec 1c 5.5).
- F7. Hooks: `ServerCode::session(ops) -> Result<Option<Box<dyn HookSession>>, Busy>` (`session.rs`);
  `HookSession::call(HookCall, &mut dyn TxServer, deadline) -> Result<HookReply, HookError>`; `HookTable` holds
  `guard`, `before`, `before_commit`, `after`; `HookKind` is `Guard | Before | BeforeCommit`; `HookLimits::record`
  (100 ms default) is the limit of the `before` hooks of one op; `write_error(HookError, Limit, collection)` maps
  `Rejected` to `WriteError::Rejected`, `Timeout` to `HookTimeout`. `HookKind`, `HookInput` and `Limit` are NOT
  `#[non_exhaustive]`: a new variant breaks the exhaustive matches in `ferrobase-js/src/lease.rs` (`span_of` ~224,
  `result_of` ~455-463, `input_text` ~509-525, ~382) and `call.rs::CallTarget::parts` (~92), plus `Limit::as_str` and
  `HookKind::as_str`. Hook limits on main are wall-clock deadlines only: there is no CPU limit (the `hook-limit-cpu`
  work is on the unmerged branch `origin/hook-limit-cpu`). At a deadline the session returns `Timeout` and does not
  wait for the JS; the pool watchdog (`ferrobase-js/src/watchdog.rs`) replaces a stuck thread.
- F8. The JS registration API is `hooks.guard/before/beforeCommit/after` in `crates/ferrobase-js/src/server_module.js`
  (`hooksOf`), typed in `client/src/server.d.ts`. `reject(code, message, { field })` makes `HookError::Rejected`. Package
  settings are readable in server code as `config` (`pkg.<package>.<key>`). The Rust side of a registration is
  `ferrobase-js/src/table.rs` (`RegistrationKind`, `of_name`, `function_name`, `Registrations::add` ~450, which fills
  `HookTable`), NOT `registries.rs` (that is the 3c registries feature). JS `runCall` (`server_module.js` ~2036) sets
  `callKind` and gives `ctx.db` from `dbFor(P, kind)` (~1814). `fetch`, `files`, `mail`, `push` already throw
  `unavailable_here` in any hook (side requests of a write runtime are refused, `side.rs` ~254); `kv` and
  `jobs.enqueue` in a hook go to the `TxServer` (`TxRequest::Kv`, `TxRequest::Enqueue`). The pool's `ServerCode` impl
  is `ferrobase-js/src/pool.rs` ~1953 (`session` uses `needs_session` ~1933 and `take_lease(Kind::Client, ...)`); the
  `HookSession` impl is `lease.rs` ~171 (`Lease`).
- F9. Server code reaches other parts through a code source closure: `ferrobase_packages::package_data::CodeSource =
  Arc<dyn Fn() -> Option<Arc<dyn ServerCode>> + Send + Sync>`; the binary's `listener_service::CodeSource::live`
  (gives pools, not a `ServerCode`). The hub's server code in `serve` is `live::LiveCode(Weak<Live>)` (`live.rs` ~308,
  an `Arc<dyn ServerCode>`), attached at `lib.rs` ~1782 after `backend::finish_backend`; `finish_backend`
  (`backend.rs` ~987) first attaches the pool itself (~1010). `dev` (via `start_backend_with` ~696), the fresh seed run
  (`seed_run.rs::fresh` ~243) and `start_backend` all go through `finish_backend`. The pool holds `Arc<Database>`
  (`Pool::attach`), so a seat source held by `Database` must hold a `Weak` (as `LiveCode` and
  `listener_service::CodeSource::pool` do) or it makes a cycle.
- F10. Auth error mapping: `ops::map_guard(WriteError) -> AuthError` (`ops.rs` ~147: trigger aborts, `NotFound`,
  `Conflict`), else `sessions::storage` (500). The paths with a `first` check use `refusal.or(error, map_guard)`
  (`Refusal`, which keeps an `AuthError` that `first`/`also` raised); `user_create` and `seed_user_reset` use
  `.map_err(map_guard)`; the seed maps `AuthError` to `SeedServiceError` by code (`seed_run.rs::refusal` ~720).
  `WriteError` (`database.rs` ~815) is `#[non_exhaustive]`: crates outside `ferrobase-data` already have wildcards; in
  `ferrobase-data` the exhaustive matches are `WriteError::code` (~962) and `is_decided` (~1008); `field`, `reason`
  and `impl From<&WriteError> for DbError` (`session.rs` ~301) use wildcards. A refusal is stored only for a keyed
  batch (`store_refusal` ~3075); a system write has no key, so a seat error is never stored, but `is_decided` must list
  it, or a stored code missing from `STORED_CODES` (~1032) cannot be read back. The sync wire uses `code()` and
  `to_string()` generically (`ferrobase-sync/src/server.rs`, `protocol.rs`). Client: auth HTTP errors are `FerrobaseError` with `code` (`client/src/auth/http.ts`); the
  admin API is `client/src/auth/admin.ts`.

## Design and rulings

Each ruling: the choice, why, and the cost if wrong.

- R1. **Where the check runs: in the data layer, in `system_batch`.** Before each op on `users` (insert or update) of
  a system write in the auth scope, the writer decides whether the op is seat-granting, and if so runs the seat hooks
  in the same transaction, before `apply`. So the count, the hook and the write are under the one write lock, and each
  present and future auth path is covered with no per-path code. Ops of a write outside the auth scope
  (`package_write`) are not checked (they cannot touch the seat columns except `role`, see R9). — Cost if wrong: low;
  moving the call into the auth crate keeps the hook API.
  FACT-CHECK NOTE: "each future path covered" holds only for paths that write `users` as an `Op`. The check sees only
  `ops`; a future auth path that writes `users` with SQL in `first`/`also` (both run in the auth scope) skips it. Today
  no path does (F3). A test or a comment at `system_batch` should state the rule.
- R2. **Seat-granting, decided by the server.** "Live" = `deleted = 0 AND disabled = 0`. An op is seat-granting when
  the row after the op is live AND (it was not live before, or there was no row, OR its `role` changes, OR its
  `superuser` goes from false to true). A superuser removal never calls the hook; a role change in either direction
  does, because only the app knows which roles are seats (ruling after the fact-check). The app decides whether that is a seat (TinyCld: guests are free). Deleted rows are never live.
  Invited rows are live (TinyCld counts them), so `invite_accept` is not seat-granting. — Cost if wrong: a cap that is
  lowered after an invite does not stop its accept (same as TinyCld today).
- R3. **Kinds.** Insert: the kind comes from the caller (`SeatKind`): `invite`, `create`, `setup`, `seed`; a system
  write with no cause gives `create`. Update: derived from the change, first match: `enable` (disabled true to false),
  `role`, `superuser`. Not built (F4): `signup`, `oauth`; the kind set is open text so a later path adds a kind. No
  `restore` (F5). — Cost if wrong: new kind names, additive.
- R4. **Hook shape: a dedicated hook, not the `users` before hook.** JS: `hooks.beforeSeat(run)`. Reason: the
  `before` hook can change the record (a superuser flag!) and its `db` would run inside the auth scope; the system write
  must keep no hook that writes. `run(ctx)` gets `ctx = { kind, user, old, actor, seats }`:
  - `user`: `{ id, role, superuser, disabled, email, username, name }` after the op; `old`: the same before, or `null`.
  - `actor`: `{ kind: 'user', id } | { kind: 'package', name } | { kind: 'cli' } | { kind: 'system' }`, from the auth
    op; `{ kind: 'system' }` when the write gives none.
  - `seats`: `{ live, superusers, byRole: { <role>: n } }`, counted in the transaction over live rows, the target row
    left out. Earlier ops of the same batch are counted.
  - The return value is ignored. `throw reject(code, message)` refuses: the write gets `seat_refused` with the app's
    message (the app's code is logged, not sent). Each other throw, a timeout, the memory limit, or no free runtime
    refuses with `seat_check_failed` and one `error` log line (fail closed).
  - Every `db` call, `fetch`, `mail`, `push`, `jobs.enqueue`, `kv` write throws `unavailable_here`: the hook is pure.
    `config` and `log` work. — Cost if wrong: an app that needs a DB-held limit; read access can be added later.
  - Several packages may register; they run in registration order; the first refusal wins.
  — Cost if wrong for the shape: the JS API is new and public, so a rename is a breaking change for apps (low today:
  TinyCld is the only user).
- R5. **Limits.** All seat hooks of one op share one deadline of `HookLimits::record` (a new `Limit::Seat` named
  `seat`, with the record duration; the CPU limit of the session applies as for any hook). Timeout = fail closed.
  — Cost if wrong: one more config key.
  FACT-CHECK NOTE: there is no CPU limit of a session on main (F7); `hook-limit-cpu` is unmerged. Today the seat
  deadline is wall time only, like every other hook. If `hook-limit-cpu` merges first, `Limit::Seat` must get its
  CPU budget there too.
- R6. **Errors.** `WriteError::SeatRefused { message }` (code `seat_refused`) and `WriteError::SeatCheckFailed`
  (code `seat_check_failed`, fixed message). Auth maps them to `AuthError` `seat_refused` (402, the app's message,
  capped as a stored refusal) and `seat_check_failed` (503). 402 matches TinyCld today. — Cost if wrong: a status
  number; clients use the code.
  FACT-CHECK NOTE: a system write has no write key, so no refusal of it is stored; "capped as a stored refusal" means
  only the cap `MAX_STORED_MESSAGE` (`database.rs` ~1025). Add both variants to the not-decided list of
  `WriteError::is_decided`, or add `seat_refused` to `STORED_CODES`; else a future keyed path would store a code that
  cannot be read back.
- R7. **Race.** The writer is one thread and the count is read in the write's transaction (F1), so two invites at once
  cannot both pass a cap of N. A test proves it with parallel writers.
- R8. **Wiring.** `ServerCode::seat_session() -> Result<Option<Box<dyn HookSession>>, Busy>` (default `Ok(None)`;
  the pool gives a session only when its bundle has a seat hook). `Database::attach_seat_code(source)` (a code source
  closure, instance state, set once by the binary). `system_write_job` asks the source for a session only when an op
  is an insert or update of `users` and the write is in the auth scope. Busy = `seat_check_failed`. No source, or no
  seat hook: no check. The session's `TxServer` answers each request `unavailable_here`.
  FACT-CHECK NOTE (set once): in `serve`, `finish_backend` runs first with the bare pool, then `lib.rs` ~1782 swaps
  the hub to `LiveCode`. If `attach_seat_code` is set once, set it at `lib.rs` ~1782 with a source over `LiveCode`
  for `serve`, and in `finish_backend` only when the backend is not `serve`'s (its `source` argument is `None`), or let
  `attach_seat_code` replace. The source must hold a `Weak` (F9).
  FACT-CHECK NOTE (direct CLI): with no server running, `ferrobase auth user create|set-role|set-superuser|enable`
  runs the same ops on a `Database` that `auth_command.rs::open_database` opens with no JS pool (F3). As written, R8
  gives "no source: no check", so the CLI then grants a seat past the cap with no refusal. This is also the path of
  the first superuser by CLI (spec 16.3). Owner decision (see the report).
  RULING (provisional, sent to the caller with R9): a direct CLI op on a stopped server is not checked. The operator
  has the data directory and can change the database anyway; the CLI prints nothing new. README and spec say so. With
  a running server the CLI goes through the control socket and is checked. `attach_seat_code` replaces (not set once):
  `finish_backend` attaches the pool source and `serve` replaces it with the `LiveCode` source; both hold a `Weak`.
  RULING (setup and seeds): fail closed as every kind; the app's hook sees `kind` and may allow `setup` or `seed`.
  — Cost if wrong: a hook bug blocks first-run setup until fixed; an exemption is a one-line change.
- R9. **Server code outside the auth scope** (a full-authority op or raw SQL that sets `users.role`, or inserts a row
  with only `name` and `role`) is not checked (F6). Server code is full trust for the app's data (spec 1c 5.5).
  SECURITY QUESTION sent to the caller; default: not closed, later item "guard `users.role` and the `users` insert
  outside the auth scope". — Cost if wrong: a package can grant a seat past the cap.
  CALLER RULING 2026-12-22 (replaces the default of R9 and widens R1): close it in this lane with no new guard. The
  same seat check runs on EVERY data-layer write op on `users` that grants a seat, whatever the scope: an auth-scope
  system write, a full-authority op, a package write (`package_scope::write_for_user`, `package_write` ops), a write of
  a hook's `db`, a client write, seeds. Same transaction, same hook, same fail-closed rule. An insert with only `name`
  and `role` is seat-granting when the row is live. The check therefore lives where every op on `users` is applied
  (the shared `apply` path of `database.rs`), not only in `system_batch`. Its session: for a normal write, the write's
  own `HookSession` (`ServerCode::session(ops)` must give one when an op is on `users` and the bundle has a seat hook);
  for a nested write of a hook, the session that serves it; for a system write or a package write with no session,
  `seat_session()` from the attached source. Raw SQL stays outside (a reviewed exception): the spec says so next to the
  raw-SQL rule (spec 1c 5.5). Tests: a full-authority op that sets a role over the cap is refused; server code under
  the cap passes; a hook's `db.update('users', …)` over the cap is refused.
  CALLER RULING 2026-12-22 (direct CLI): accepted as provisional above. The direct CLI (stopped server) prints one
  warning line `seat rule not checked: server not running` when the app declares a seat hook. T4 finds how the direct
  CLI learns that (the built server bundle or its registrations), without starting a JS pool.
- R10. **Rust packages: later item.** No Rust package needs a seat rule today. The data layer takes any `ServerCode`,
  so a Rust registration adds a `ServerCode` (or a `RustPackage` hook) later with no change to the auth paths.
- R11. **Client.** `client/src/auth/admin.ts` documents `seat_refused` and `seat_check_failed` on `invite`, `create`
  and `update`, and exports `SEAT_CODES` / `isSeatRefused(error)`. README and the spec give the codes of R40, R41
  (no: R41 sends a new invite token for an existing row, not seat-granting), R43, and the CLI.

As built (where the final code differs from the rulings above):

- R1/R8: the seat session for a write with no session is taken on the caller's thread in `Database::enqueue` and
  the system write (`SeatSlot`), not only in `system_write_job`. A write with its own session never asks the source.
- R5: `hook-limit-cpu` merged first. The seat rules of one op share one CPU budget of the record limit (`Limit::Seat`),
  within the rest of the transaction limit and the wall limit for hooks; a nested write uses its hook's deadline.
- R6: `seat_refused` is a decided code and is in `STORED_CODES`; `seat_check_failed` is not stored.
- R8 (direct CLI): the CLI learns of a seat rule from the `_meta` key `seat_rule`, which the server writes at each
  backend start, and under `serve` at each generation change and orderly stop (not from the build). It can be old
  after a crash right after a code swap. It is missing for a build that was never started, so no line is printed; an
  unreadable mark prints the line.
- R9: `Database::package_write` and `PackageDb::write` take raw SQL (no ops), so they fall under the raw-SQL exception.
  `PackageDb::write_for_user` is checked; its actor is the user, not the package. Migrations and their data steps
  (also `migrate down`) are not checked (trusted code).
- R2/R3: setup checks "a superuser exists" in `first`, so a late R21 is `not_found` before any seat check.

## Security checklist (each implementer brief carries it; each review checks it)

1. Threads and races: the count and the write share one transaction on the writer thread; no read of the count outside
   it; the session is taken before the command and given to the writer; no lock is held across the JS call other than
   the writer's own transaction.
2. Scope and authority: the seat hook gets no `db`, no SQL, no write, no KV, no network; its `TxServer` refuses each
   request. It cannot change the record. It runs while the writer is in the auth scope: nothing it does may reach the
   connection. A hook cannot turn a refusal into a pass of another check (`first`, triggers still run).
3. Limits: one deadline per op (`record`); the message of a refusal is capped (`MAX_STORED_MESSAGE`); the app's code
   is capped in the log (`MAX_STORED_NAME`); the counts query is one bound, static SQL statement (no SQL text from a
   variable); `byRole` has at most one entry per distinct role.
4. Fail closed: Busy, throw, timeout, out of memory, a panic of the session, a failed count read: all refuse the write
   with `seat_check_failed` and log one `error` line with the kind and the cause (no user email in the log).
5. Durability: on refusal the transaction rolls back: no `users`, `_credentials`, `_auth_tokens`, `_auth_events`
   row, no mail, no commit number. Tests compare the tables before and after.
6. No new process-wide state; the code source is a field of `Database`. No `unwrap`/`expect` on production paths.
   Tasks start with `ferrobase_spawn` helpers. Temp dirs 0700.

## Tasks

Each task: red test on an assertion first, then the code, then a mutation check (revert the key line, see the test
fail, restore). Locally run only the task's own tests, `cargo fmt --all --check` and `cargo clippy` on the changed
crates; workspace clippy (`cargo clippy --workspace --all-targets -- -D warnings`) before a push when a shared type
changes (T1 does).

- **T1. Data layer.** In `ferrobase-data`: the types `SeatKind`, `SeatActor`, `SeatCause`, `SeatCounts`,
  `SeatInput`; `HookKind::Seat`, `HookInput::Seat`, `HookTable::seat: Vec<usize>`, `Limit::Seat`;
  `WriteError::SeatRefused`/`SeatCheckFailed` with codes; `ServerCode::seat_session`; `Database::attach_seat_code`;
  `Database::system_write_seated(cause, first, ops, also)` (the existing system writes pass no cause);
  the check in `system_batch` (R1, R2, R3, R4 counts, R5, R8). Where: `WriterCommand::System` (`database.rs` ~3365)
  gets the seat session and cause (or the `Busy` answer) from `system_write_job` (~6995); the writer arm (~4744) hands
  them to `system_batch` (~3025); in the op loop, before `apply`, read the old row (`read_row`), decide R2, run the
  counts query and a new `call_seat` (modelled on `call_hook` ~2333, but with a refuse-all `TxServer`, the deadline
  `Deadline::after(&**w.timer, w.limits.record, Limit::Seat)`, `catch_unwind`, and its own error map). Exhaustive
  matches to extend: `WriteError::code`, `is_decided`, `Limit::as_str`, `HookKind::as_str`, and in `ferrobase-js`
  `lease.rs` / `call.rs` (F7) — so T1 alone breaks the `ferrobase-js` build until T3 adds the arms (give them a
  placeholder in T1). A test-support `ServerCode` that runs a Rust closure as the seat hook (feature `test-support`,
  in `src/` under the `#[cfg(any(test, feature = "test-support"))]` blocks of `lib.rs`; model it on
  `tests/support/scripted.rs`, which `ferrobase-auth` tests cannot reach), for T1 and T2. Tests (`crates/ferrobase-data/tests/seat.rs`): insert and each
  update kind refused and allowed; a rename, a disable and a delete do not call the hook; the counts (live, superusers,
  byRole, target left out, earlier op of the batch counted); no hook attached = no check;
  CALLER RULING (R9): the check is in the shared op path (`apply`), so it also runs for `Database::write` /
  `write_as` with `Authority::Full`, client writes, `package_scope` writes and a hook's nested `db` write; T1 carries
  the session through `Writing` (the write's own session when it has one, else the seat session that
  `system_write_job` / the write entry took from the attached source when an op is on `users`). Extra tests: a
  full-authority `Database::write` op that sets a role over the cap is refused; under the cap passes; a `package_write`
  op on `users` over the cap is refused; a raw SQL `UPDATE users SET role` is not checked (documented exception);
  fail closed on `Rejected` (seat_refused, message kept), `Threw`, `Timeout`, `OutOfMemory`, `Busy`; no write on
  refusal (compare `users` and a private table written by `also` before and after; no commit number); race: 8 threads
  insert with a cap of 3 and exactly 3 commit.
- **T2. Auth.** Each auth users write passes a `SeatCause` with its actor and kind (F3); `map_guard` and the setup,
  create and seed error paths map the seat errors (R6). The sites: `invite.rs::invite_from` op ~189 (`invite`);
  `ops.rs::user_create` op ~699 (`create`, but `seed` when called from `seed_run.rs::create_user_of` ~822 — so
  `user_create` needs the kind as an argument or a field of `UserCreate`; other callers `control.rs` ~569,
  `test_server.rs` ~298, `backend.rs` ~1851 test); `setup.rs::setup` op ~195 (`setup`); `ops.rs::update_user_with` op
  ~521 and `ops.rs::seed_user_reset` op ~836 (update: kind derived, actor from the caller; `seed_user_reset` is
  `Actor::System`). `Actor` (`service.rs` ~79: `User`, `Cli`, `System`, `Package`) maps to `SeatActor` in the auth
  crate. Error paths: `map_guard` (`ops.rs` ~147) covers `refusal.or(error, map_guard)` and `.map_err(map_guard)`;
  `seed_run.rs::refusal` keeps the code. Non-granting updates of F3 are test cases for "no hook call". Tests (`crates/ferrobase-auth/tests/seat.rs`, with the T1
  test-support code): invite (R40 op), create-user, setup, seed create, enable, role change, superuser grant — each
  refused (`seat_refused` 402 with the app's message, `seat_check_failed` 503 on throw) and allowed; the users,
  `_credentials`, `_auth_tokens`, `_auth_events` tables equal before and after a refusal; no mail on refusal; the actor
  the hook gets; invite accept, rename, disable, delete do not call the hook.
- **T3. JS runtime.** `hooks.beforeSeat(run)`; the registry fills `HookTable::seat`; the pool's `seat_session`; the
  call of kind `seat` with `ctx` (R4); `db`, `fetch`, `mail`, `push`, `jobs.enqueue`, KV writes throw
  `unavailable_here`; types in `client/src/server.d.ts`. Where: `server_module.js::hooksOf` (~395) adds
  `beforeSeat(run)` → `register(P, 'seat', 'hooks.beforeSeat', null, ...)` (check that `register` ~229 takes a hook with
  no collection); `table.rs` `RegistrationKind::Seat`, `of_name("seat")`, `function_name`, `Registrations::add` (~450)
  pushes to `hooks.seat`; `call.rs::CallTarget::parts` (`"seat"`); `lease.rs` `span_of`, `input_text` (the R4 ctx),
  `result_of` (return value ignored → `Done`); `runCall` (~2036) and `dbFor` (~1814): a stub `db` for `seat` (as
  `routeStubDb`), and `checkScope` (~1546) must refuse the module's global `db` in a `seat` call too; `kv` writes and
  `jobs.enqueue` hit the refuse-all `TxServer`; `fetch`/`mail`/`push` already refuse in a hook (F8). `pool.rs`:
  `seat_session` in `impl ServerCode for Pool` (~1953) — `Busy` when retired, `Ok(None)` when `hooks.seat` is empty,
  else `take_lease(Kind::Client, queue_wait)`; `LiveCode` (`ferrobase/src/live.rs` ~310) forwards `seat_session` to
  the current pool; `pool.rs` ~1710 `no_hooks_session` and `needs_session` / `transaction_needs_session` must ignore
  `seat` (a client batch never runs it). Tests in `ferrobase-js`: the ctx shape, `reject` gives
  `SeatRefused` with the message, a throw and an endless loop (the record limit) give `SeatCheckFailed`, `db.get` throws
  `unavailable_here`, two packages run in order.
- **T4. Binary.** `ferrobase` attaches the live code source to the database at the start of `serve` and of `dev`
  (and at a backend restart if the code source is not live). Where: `backend.rs::finish_backend` (~1008, after
  `hub.attach_server_code(pool.clone())`; covers `dev`, `start_backend` and the fresh seed run) with a `Weak` of the
  pool, and `lib.rs` ~1782 for `serve` with `LiveCode` (see the FACT-CHECK NOTE under R8). The in-place seed run
  (`seed_run.rs::in_place`) uses the live backend's database, so the live source covers it. The direct CLI
  (`auth_command.rs::open_database` ~1047) has no pool: handle per the owner's decision. End-to-end test in `crates/ferrobase/tests/` with a JS app
  whose `beforeSeat` reads a cap from `config`: R40 over the cap answers 402 `seat_refused` with the app's message and
  writes nothing; under the cap passes; R43 enable and role change over the cap refused; parallel R40 requests with one
  seat left: exactly one passes. CALLER RULINGS: (a) `ServerCode::session(ops)` of the pool (T3) gives a session when
  an op is on `users` and the bundle has a seat hook, and the hook `db` path passes its session to the nested write; the
  e2e test also proves a JS route or hook `db.update('users', id, { role })` over the cap is refused and under the cap
  passes. (b) The direct CLI (`auth_command.rs`, stopped server) prints one warning line on stderr
  `seat rule not checked: server not running` before a seat-granting op (create-user, invite, set-role,
  set-superuser, enable) when the app declares a seat hook; find how without a JS pool (the built server bundle's
  registrations, or a static marker the build writes); test it.
- **T5. Client and docs.** `client/src/auth/admin.ts` (R11) and a client test against the test server if its
  harness can load a seat hook; README (Auth: the seat hook, the codes; server code: `hooks.beforeSeat`); spec 1c (a
  section 6b "Seats" and the codes in 11.3 and 12.7; next to the raw-SQL rule in 5.5: raw SQL is not seat-checked);
  packages spec 4 (the hook); the direct-CLI rule and its warning; the later item R10.

## Later items

- L1 (R10). A Rust package registration of a seat rule.

## SDD ledger

| When | Item | Ruling / result |
|---|---|---|
