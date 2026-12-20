# Sync Part 2d-2: Channels Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A package declares named channels with `channels.define('<package>.<name>', { subscribe, publish?, maxBytes?, publishPerSecond? })`. A client subscribes with `chsub` to `<package>.<name>` or `<package>.<name>:<key>`, gets `chmsg` frames that server code (`channels.publish`) or other allowed clients (`chpub`) send, and gets `chgap` when its queue dropped messages and `chclosed` when a row rule no longer passes. Nothing is stored.

**Architecture:** `ferrobase-sync` gets the channel frames under protocol 8, a module `channels.rs` with the channel table of the hub (subscriptions by channel and key, held by the `Hub`, which the app object owns), a bounded queue for each connection with drop-oldest and `chgap`, the three rule kinds, the client publish checks and rate, and the row-rule recheck after commits (in `on_commit`, with `commit_scope`). A trait `ChannelService` that the binary implements gives the hub the channel definitions of the live generation and runs function rules. `ferrobase-js` gets the registration kind `Channel`, the channel table of a generation, the top-level target `ChannelRule` (a function rule), the primitive request `Publish` (held to the commit inside `db.transaction`), a trait `AppChannels` that the pool calls to deliver, and `channels` in `ferrobase:server`. The binary wires both traits to the hub and the pool and adds the four `channels.*` settings. The client gets `connection.channel(...)` with resubscribe at reconnect.

**Tech Stack:** Rust (edition 2024, toolchain 1.100.1), tokio, serde/serde_json, rquickjs (through `ferrobase-js`), TypeScript (`client/`), vitest. No new crate and no new dependency.

**Spec:** `docs/specs/2026-12-17-sync-2d-design.md` (approved, commit `867843c2`): sections 3 (decisions 1, 3), 6 (row 2d-2 and the notes below it), 7 (all), 9 (all), 19 (`channels.*`, `maxChannels`, `maxChannelBytes`), 21 (channels), 22.2, 23 (rulings 8-11, 38), 24 (`id_in_use`, `unknown_channel`, `invalid_channel_key`, `too_many_channels`, `not_subscribed`, `message_too_large`, `channel_name_taken`, `channel_name_package`), 25 (risk 6).

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: work in a new worktree `/Users/nas/code/ferrobase-2d-2` on the branch `sync-2d-2`, made from `origin/main` (`6a95f738`) — the spec worktree is at `e74bbaa5` plus docs and the local `main` is older; the facts were read at `6a95f738` — a moved fact is found by the implementer.
2. Ruling: Task 1 of this plan has the same protocol 8 bump as Task 1 of 2d-1 (`PROTOCOL_VERSION` and `MIN_PROTOCOL_VERSION` 8, same doc text); the part that merges second drops its copy at the rebase. **Merge order: 2d-1 first, then 2d-2** — spec 6 — none.
3. Ruling: this plan adds only the channel keys of `ready.limits` (`maxChannels`, `maxChannelBytes`) — a key whose feature is not built tells of a limit that is not enforced — none.
4. Ruling: the hub reads channel definitions through a trait `ferrobase_sync::channels::ChannelService` that the binary implements over the live pool; the pool delivers server publishes through a trait `ferrobase_js::channels::AppChannels` that the binary implements over the hub — `ferrobase-sync` and `ferrobase-js` do not depend on each other outside tests (as `ServerCode`/`LiveCode` and `AppMail`) — two small trait objects.
5. Ruling: `channels.publish` is a primitive request of the call (`Request::Publish` in `primitives.rs`), not a side request — side requests throw inside a transaction (`web/files.js:45`), and spec 9.1 needs a publish inside `db.transaction` to wait for its commit; the primitive path knows the call's scope (`CallScope::InTransaction`) — none known.
6. Ruling: a publish inside `db.transaction` is held in the call's transaction scope and handed to `AppChannels` after `TxReply::Committed`; a rollback or the drop of the scope drops it — spec 9.1 and ruling 11 of the spec — a message comes a little later than the write.
7. Ruling: `maxBytes` bounds server publishes too (`message_too_large` thrown by `channels.publish`) — a `chmsg` must fit in a frame and a define's bound is the channel's — server code cannot send a larger message on that channel.
8. Ruling: the queue of a connection holds `channels.queueMessages` messages of all its channel subscriptions together; a full queue drops its oldest message and adds one to the dropped count of that message's subscription; before the next `chmsg` of a subscription with a count, one `chgap { id, dropped }` goes out and the count goes to 0 — spec 9.3 — a busy channel can push out the messages of a quiet one on the same connection.
9. Ruling: the channel queue is drained by its own arm of `serve`'s `select!`, after the commits arm, and its frames go through `send_all` with the other frames; it never blocks the commit feed — spec 9.3 ("never slows the commit feed") — none.
10. Ruling: a `row` rule's key must parse as a `RowId` (else `invalid_channel_key`); the subscribe check is `Database::check(user, CheckOperation::{Read|Update}, collection, row with the id, None)`; `false` is `not_allowed`. The recheck after a commit runs only for a subscription whose collection is in `commit_scope`'s touched or affected sets; a row that `get_record(Authority::Full, …)` does not find gives `chclosed` `not_found`, else a failed check gives `chclosed` `not_allowed` — spec 9.1 and 9.2 step 5; the same scope rule as a live subscription — risk 6 of the spec (one rule query for each subscription and relevant commit).
11. Ruling: a `row` rule names `'<package>/<collection>'`; at `define` the collection must exist in the generation's schema, else a load error with the code that a bad registration option gives today (fact B4) — spec silent — none.
12. Ruling: a function rule runs as a top-level call of the class `Route` on the route places, with `ctx = { user, key, db }` (`db` acts for the user), and its `true` holds for the life of the subscription; a throw or a non-boolean result is `not_allowed` with a log line — spec 9.1 table and ruling 8 of the spec — a rule that throws refuses.
13. Ruling: a `publish` function rule runs at the first `chpub` of a subscription; until it answers, later `chpub` frames of that subscription wait in order behind it (no reorder) — spec 9.1 ("at the first chpub") and 9.3 order — a slow rule delays the first messages.
14. Ruling: a share connection (spec 14.5) is 2d-3's; 2d-2 refuses `chsub` and `chpub` before `hello` (`not_ready`) as each frame, and 2d-3 adds the share refusal — spec 25 risk 9 — 2d-3's plan must name it.
15. Ruling: `chpub` frames take a token of the message bucket, as each JSON frame; `chunsub` is free, as `unsub` (spec 9.2 step 4) — spec 7.1 — none.
16. Ruling: the channel subscriptions of a connection end with its socket; the hub's table holds `Weak` links to each connection's queue, and a publish removes a dead link — no leak when a connection drops with no `chunsub` — none.
17. Ruling (controller, owner rule "never skip features"): Rust packages define and publish channels. `RustPackage` gets a default method `fn channels(&self) -> Vec<RustChannel>` (the name, the `subscribe` and `publish` rules, `max_bytes`, `publish_per_second`); a rule is `RustChannelRule::{SignedIn, Row { collection, can }, Function(handler)}` with the same meaning and checks as JS; `PackageContext::channels()` gives a `PackageChannels` handle with `publish(channel, key, data)` — one model for both kinds of package — none known.
18. Ruling: a Rust `publish` goes out at once; a Rust package that writes and then publishes calls `publish` after its `PackageDb::write` returns (the write is committed then), so "wait for the commit" (spec 9.1) holds by order, with no held list — a Rust write is one closure with no open transaction across an `.await` — none.
19. Ruling: a Rust function rule runs as a tokio task under the route call limit (`serverCode.callLimitMs`), as a Rust function of 2d-1 (its ruling 15); a timeout, a panic or an `Err` is `false` with a log line (as ruling 12) — no JS place is needed — a rule that blocks a thread is not stopped (`spawn_blocking` is the documented way).
20. Ruling: the same name and option checks as JS (`channel_name_taken`, `channel_name_package`, the bounds of `maxBytes` and `publishPerSecond`, a row collection that exists) run at the start of the Rust package and stop it with that code — spec 9.1 — none.

### Owner questions

None open.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-2d-2` on the branch `sync-2d-2` (ruling 1). Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase`, `/Users/nas/code/ferrobase-2d` or another worktree. Start no container.
- Edit files only with the Edit and Write tools, or `cargo fmt` (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. No task uses the network and no task adds a crate.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: a new name first gets a body that gives a wrong answer, the assertion fails, then the code is written. `todo!()` is not permitted. **Each refusal path is mutation-checked:** the implementer removes the check, runs its test, sees it fail on the assertion, and puts the check back (the commit body names each check so tested).
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (60 s, on a failure path only). A test waits on an event (a frame, a gate of the pool, a process exit). A test that proves that a frame did NOT come sends a later probe frame (`ping`) and reads `pong` first. No fixed port: each server binds port 0. No random test input. No test sets an env variable of its own process. A rate test uses the test clock of the hub (`TestClock`, `start_with_clock`), never the wall clock.
- **Private directories and files in tests.** Data and app directories are `tempfile::tempdir()` with mode 0700 set by the test; a configuration file has mode 0600.
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X is refused" has a twin that sees X pass.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()`, no `unreachable!()` and no `#[allow]` on a production path. No `unsafe`. Each public item has a doc comment. A lock that can be poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`.
- **SQL text is never built from a variable, also in tests.** Each statement is a static text with bound values.
- **No new process-wide state.** The channel table is a field of the `Hub`; each queue is a field of its connection; the channel service and `AppChannels` are attached to the hub and the pool.
- **Partial stages compile.** Each task ends with the workspace building and every test target compiling; a name that a later task fills has a body that gives a refusal (`unknown_channel`), never a `todo!()`.
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red, and fixes each.
- No backward compatibility and no upgrade path: the product is not live.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its step "Run"); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase/test-support,ferrobase-auth/test-support,ferrobase-backup/test-support,ferrobase-build/test-support,ferrobase-config/test-support,ferrobase-data/test-support,ferrobase-js/test-support,ferrobase-log/test-support,ferrobase-mail/test-support,ferrobase-packages/test-support,ferrobase-push/test-support,ferrobase-react-compiler/test-support,ferrobase-s3/test-support,ferrobase-sync/test-support,ferrobase-tls/test-support -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo test --workspace --no-run`. A task that changes `client/` also runs `pnpm --dir client exec tsc --noEmit` and the vitest files that it names.
- **Full suites only at the end of the plan** (Task 9), run by the controller on the Linux machine.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent and deletes each scratch directory that it makes.
- **Security review.** A task marked **[Security]** is reviewed on the strongest model after the task and before the next task starts. The implementer lists in the commit body each check that keeps a message from a user who may not read it (the subscribe rule, the recheck after a commit, the publish rule, the `from` stamp) with the test that holds it.

## Review Focus

1. **A user who subscribes to `boards.cursors:<board>` and then loses read access to the board, and a board that is deleted.** The first gets `chclosed` `not_allowed` after the commit of the rule change and no later `chmsg`; the second gets `chclosed` `not_found`; another subscriber of the same board who keeps access still gets messages. [Task 4: W1, W2, W3]
2. **A client that publishes faster than `publishPerSecond`, a message over `maxBytes`, and a `chpub` with a `from` field in `data`.** The fast ones get `rate_limited`; the large one `message_too_large`; `from` of the delivered `chmsg` is the server's stamp of the sender's user id, and the `data` holds the client's field unchanged under `data`. [Task 3: P2, P3, P4]
3. **A slow reader with 300 queued messages on one channel and a write that it subscribed to.** It gets the newest 256 messages after one `chgap` with `dropped: 44`; the `commit` of the write is not delayed by the channel queue and the socket stays open. [Task 3: Q1, Q2]
4. **`channels.publish` inside a `db.transaction` that throws, and one that commits.** No subscriber gets the message of the rollback; the message of the commit arrives after the `commit` frame of its write. [Task 6: T1, T2]
5. **A function rule that throws, and a `publish` function rule while three `chpub` frames arrive.** The throw refuses the `chsub` with `not_allowed`; the three messages arrive in their order after the rule passes. [Task 5: F2, F3]
6. **A Rust package's channel with a row rule, a Rust function rule that panics, and a Rust publish after a write.** The row rule refuses and closes as for JS; the panic refuses the `chsub`; the subscriber gets the `commit` of the write before the `chmsg`. [Task 8: V1-V4]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | — | `crates/ferrobase-sync/src/{protocol.rs,limits.rs,server.rs}` (frames, limits, `wire_limits`), `client/src/protocol.ts`, `client/tests/protocol.test.ts`, the tests that pin protocol 7 |
| 2 | `crates/ferrobase-sync/src/channels.rs`, `crates/ferrobase-sync/tests/channels.rs` | `crates/ferrobase-sync/src/{lib.rs,server.rs,test_support.rs}` |
| 3 | — | `crates/ferrobase-sync/src/{channels.rs,server.rs}`, `crates/ferrobase-sync/tests/channels.rs` |
| 4 | — | `crates/ferrobase-sync/src/{channels.rs,server.rs}` (`on_commit`), `crates/ferrobase-sync/tests/channels.rs` |
| 5 | `crates/ferrobase-js/src/channels.rs`, `crates/ferrobase-js/tests/channels.rs` | `crates/ferrobase-js/src/{lib.rs,table.rs,shared.rs,call.rs,pool.rs,server_module.js}`, `client/src/server.d.ts` |
| 6 | — | `crates/ferrobase-js/src/{primitives.rs,channels.rs,server_module.js}`, `crates/ferrobase-js/tests/channels.rs` |
| 7 | `crates/ferrobase/src/channel_service.rs`, `crates/ferrobase/src/channel_settings.rs`, `crates/ferrobase/tests/channels.rs`, `crates/ferrobase/tests/fixtures/channels/` | `crates/ferrobase/src/{lib.rs,backend.rs,serve_settings.rs,config_command.rs,main.rs}` |
| 8 | `crates/ferrobase-packages/src/package_channels.rs`, `crates/ferrobase-pkg-fbtest/src/channels.rs`, `crates/ferrobase/tests/rust_channels.rs` | `crates/ferrobase-packages/src/{lib.rs,rust_package.rs}` (the default method `channels`; `PackageContext::{with_channels, channels}` in its own `impl` block at the end), `crates/ferrobase-pkg-fbtest/src/lib.rs` (one `mod` line, `channels`), `crates/ferrobase/src/{channel_service.rs,rust_runtime.rs}` (the table of Rust channels; `.with_channels(…)` in the chain at :399-406) |
| 9 | `client/src/channel.ts`, `client/tests/channel.test.ts` | `client/src/{connection.ts,index.ts}`, `README.md`, `client/README.md`, `docs/specs/2026-12-17-sync-2d-design.md`, this plan |

## Where the parts meet

2d-1, 2d-2 and 2d-4 are built in parallel in separate worktrees. **Merge order: 2d-1, then 2d-2; 2d-4 at any time.** The full table of shared files is in `docs/plans/2026-12-17-sync-2d-1-rpc.md`, "Where the parts meet". For 2d-2:

- `crates/ferrobase-sync/src/protocol.rs`: the bump (same text as 2d-1; dropped at the rebase if 2d-1 merged first), the variants `ChSub`, `ChUnsub`, `ChPub`, `ChReady`, `ChMsg`, `ChGap`, `ChClosed`, the `WireLimits` keys `max_channels`, `max_channel_bytes`.
- `crates/ferrobase-sync/src/server.rs`: `Connection` fields of channels, three arms in `on_text`'s match, one arm in `serve`'s `select!` (after 2d-1's call arm), a block at the end of `on_commit` (after 2d-1's release of held answers).
- `crates/ferrobase-sync/src/{lib.rs,limits.rs}`: `pub mod channels;`, the `Limits` channel fields.
- `crates/ferrobase-js/src/{table.rs,shared.rs,call.rs,primitives.rs,pool.rs,lib.rs,server_module.js}`: `RegistrationKind::Channel`, `Registrations::channels`, `TopTarget::ChannelRule`, `CallTarget::ChannelRule`, `Request::Publish`, `Pool::{find_channel, channel_rule, attach_channels}`, `channels` in `bind()`, `runCall` kind `channelRule`.
- `client/src/{protocol.ts,connection.ts,server.d.ts}`, `README.md` sections "Sync protocol", exports, "Limits and flags", "Sync errors".
- `crates/ferrobase/src/{serve_settings.rs,config_command.rs,main.rs,lib.rs,backend.rs}`: the chain of `ChannelSettings` beside 2d-1's `rpc.maxInFlight` and 2d-4's `ConvertSettings`.
- `crates/ferrobase-packages/src/rust_package.rs`, `crates/ferrobase/src/rust_runtime.rs:399-406`, `crates/ferrobase-pkg-fbtest/src/lib.rs`: 2d-2 adds the default method `RustPackage::channels`, the field `channels: Option<PackageChannels>` after the last field of `PackageContext`, `with_channels`/`channels` in its own `impl` block at the end of the file, one `.with_channels(…)` in the chain, and `mod channels;` in fbtest. 2d-1 (`RustPackage::functions`, `mod rpc;`), 2d-4 (`with_convert`) and the dav parts (dav-1a, dav-1b, dav-1c) change the same files in their own blocks. A rebase is an adjacent-line merge.

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `ClientMessage::{ChSub { id, channel }, ChUnsub { id }, ChPub { id, data }}`, `ServerMessage::{ChReady { id }, ChMsg { id, data, from, at }, ChGap { id, dropped }, ChClosed { id, code, message }}`, `WireLimits::{max_channels, max_channel_bytes}`, `Limits::{max_channels, channel_message_bytes, channel_publish_per_second, channel_queue}`, `MAX_CHANNELS = 64`, `CHANNEL_MESSAGE_BYTES = 16_384`, `MAX_CHANNEL_MESSAGE_BYTES = 65_536`, `CHANNEL_PUBLISH_PER_SECOND = 10`, `MAX_CHANNEL_PUBLISH_PER_SECOND = 50`, `CHANNEL_QUEUE = 256`, `MAX_CHANNEL_KEY_BYTES = 128` | Task 1 | 2-8 |
| `channels::{ChannelService, ChannelDef, ChannelRule, RuleUse, RuleRequest, ChannelTable, ChannelQueue, NoChannels}`, `Hub::{attach_channels, publish}`, `test_support::FakeChannels`, `start_with_channels` | Task 2 | 3-7 |
| `Connection::channel_subs` (the live channel subscriptions with their rule, bucket and publish state) | Tasks 2, 3 | 4 |
| `RegistrationKind::Channel`, `Registrations::channels`, `ferrobase_js::channels::{ChannelEntry, ChannelRuleSpec, AppChannels, PublishError}`, `Pool::{find_channel, channel_rule, attach_channels}`, `TopTarget::ChannelRule` | Task 5 | 6, 7 |
| `Request::Publish` | Task 6 | 7 |
| `channel_service::{LiveChannels, HubChannels}`, `channel_settings::{ChannelSettings, KEYS, FLAGS}` | Task 7 | 8, 9 |
| `ferrobase_packages::package_channels::{RustChannel, RustChannelRule, RustRuleCall, PackageChannels, ChannelPublisher}`, `RustPackage::channels`, `PackageContext::{with_channels, channels}` | Task 8 | 9 |
| `Connection.channel(name, key, handlers)`, `ChannelHandle { publish, close }` | Task 9 | — |

## Facts of the built code

Checked at `6a95f738` (`origin/main`) on 2026-12-17. A fact that turns out different is not a reason to guess: the implementer writes the difference below the item and reports the tasks that it changes.

- **A1-A16.** As facts A1-A16 of `docs/plans/2026-12-17-sync-2d-1-rpc.md` (protocol, limits, the connection, auth, test support, the crate dependencies, the registrations, `server_module.js`, `shared.rs`, `route_call.rs`, `primitives.rs`, `pool.rs`, `routes_http.rs`, the settings files, `types_command.rs`, the client). This plan reads them there; it does not copy them.
- **A17.** `crates/ferrobase-data/src/authority.rs`: `Authority::{Full, User(User)}` (:21); `CheckOperation::{Read, Create, Update, Delete}` (:41); `Database::check(&self, user: &User, operation: CheckOperation, collection: &CollectionName, record: &Row, set: Option<&Row>) -> Result<bool, WriteError>` (:242; for `Read` and `Update` only the id of `record` is read; a row that does not exist, or that the user cannot read, is `false`; `WriteError::Busy` is `server_busy`). `crates/ferrobase-data/src/server_read.rs:226` `Database::get_record(&self, authority: &Authority, collection, id) -> Result<Option<Row>, QueryError>`.
- **A18.** `crates/ferrobase-sync/src/server.rs:3741` `commit_scope(database, commit, dependents) -> (touched, affected)`: `touched` is the collections of the commit's changes, `affected` the `schema.dependents_of` each (the collections whose rules read them). `requery_for` (:3754) is the model of the scope rule of ruling 10.
- **A19.** `crates/ferrobase-sync/src/test_support.rs`: `TestClock::{at, advance, set}` (:279-292), `start_with_clock(schema_json, clock, tombstone_retention)` (:1229), `TestServer::{add_users, write_as, write_full}` (:379-423).
- **A20.** `crates/ferrobase-js/src/web/files.js:45-46`: `files.put` calls `checkTimers('files.put')`, which throws at the load, in a hook and in a transaction (the reason of ruling 5).
- **A22.** Rust packages: as fact A17 of `docs/plans/2026-12-17-sync-2d-1-rpc.md` (`RustPackage` :359-375 with the default method `seed`; `PackageContext` :99-120; `PackageDb::write`; `Fbtest` :150; `rust_runtime.rs:399`; `crates/ferrobase/tests/rust_packages.rs`).
- **A21.** `crates/ferrobase-js/src/side.rs:20-67` `SideKind` (the side requests); `crates/ferrobase-js/src/mail.rs` is the model of a service trait that the pool calls (`AppMail`), attached with `Pool::attach_mail` (`pool.rs:1249`).

## Facts to verify (Part B)

Each is answered by a test before the code that depends on it. The implementer writes the answer below the item.

- **B1 (Task 6).** The Rust half of `Request::Commit` in `serve_parsed` has the call's `CallScope::InTransaction` in reach when `TxReply::Committed` comes, so the held publishes of the scope can be handed on there, and the drop of the scope at a rollback drops them. Test **T1** and **T2** in `crates/ferrobase-js/tests/channels.rs`. When the scope is out of reach, the implementer stops and reports (the fallback is a list on the `TxHandle`).
  - Answer (Task 6): YES. The Commit arm of `serve_parsed` (`primitives.rs`, `(Some(tx), View::Transaction, Request::Commit)`) has `scope: &mut CallScope` in reach. It takes the held publishes out of the scope before the commit request, and hands them to `AppChannels::publish` only when the reply is `TxReply::Committed`. A rollback, or the drop of the scope, drops them. The fallback on the `TxHandle` was not necessary. Tests T1 and T2.
- **B2 (Task 4).** `on_commit` gets every commit of the hub, also one that touches none of the connection's query subscriptions, so a channel-only connection sees the commit of a rule change. Test **W4 `a_channel_only_connection_sees_a_rule_change`**.
  - Answer (Task 4): YES. `Hub::on_commit` sends each commit to each feed, and `on_commit` of the connection always pushes the `commit` frame and runs the recheck. Test W4.
- **B3 (Task 5).** A function rule can run as a top-level call of the class `Route` with `TopTarget::ChannelRule` and no `RouteChannels` (as 2d-1's B3 for `Rpc`). Test **F1**.
  - Answer (Task 5): YES, with one difference: the call needs `route: Some(RouteChannels::for_caller(identity))`, as the built `rpc` of 2d-1 has. With `route: None` the primitives refuse `ctx.db`. `RouteChannels::for_caller` has no body and no head, so `respond` stays refused (ruling S). Test F1 (with `route_calls: 1` and the place taken, the next run is `server_busy`).
- **B4 (Task 5).** The load error code of a bad registration option (the code that `routes.get` with a bad option gives). The implementer names it below this item and uses it for a bad channel option and a row rule of an unknown collection (ruling 11). Test **D4**.
  - Answer (Task 5): `registration` (`LoadError::Registration { code: "registration" }`, as `routes.get` with a bad option gives). It is used for a bad `maxBytes` or `publishPerSecond`, a bad rule, a missing `subscribe`, a bad name, an unknown option key (ruling T) and a row rule of a collection that does not exist or that the package cannot address. Test D4.
- **B6 (Task 8).** A Rust `PackageDb::write` has committed when it returns, so a publish after it reaches a subscriber after the `commit` frame of the write. Test **V3**.
  - Answer (Task 8): YES. When `PackageDb::write` returns, the write has committed and the hub has the commit in the feeds. Test V3 (`a_rust_publish_after_a_write`, on the binary) reads the `change` of the row and its `commit` before the `chmsg` (`from: null`). No held list is necessary (ruling 18).
- **B5 (Task 2).** The hub has a clock that a test controls (`TestClock` through `start_with_clock`) and that the connection reads for `at` and for the publish buckets. Test **P2** uses it.
  - Answer (Task 2): NO. `start_with_clock` gave the `TestClock` to the database writer only; the hub had no clock, and the message bucket of a connection reads `Instant`. Task 3 added the hub clock (ruling I): `Hub::attach_clock`, `Hub::now_ms`, `Hub::bucket_time`; `test_support::start_with_options` attaches the writer's clock to the hub, so `start_with_clock(TestClock)` drives `at` and the publish buckets. Test P2 uses it. The message bucket of the connection still reads `Instant` (no task asked for it).

---

### Task 1: Protocol 8 and the channel frames

**Files:** see the File Map.

**Interfaces:**
- Consumes: facts A1, A2, A3, A16.
- Produces:

```rust
// crates/ferrobase-sync/src/protocol.rs (the bump: as Task 1 of 2d-1, same text)
// ClientMessage gets:
ChSub { id: String, channel: String },
ChUnsub { id: String },
ChPub { id: String, data: serde_json::Value },
// ServerMessage gets (camelCase):
ChReady { id: String },
ChMsg { id: String, data: serde_json::Value, from: Option<String>, at: i64 },   // from: null for server code
ChGap { id: String, dropped: u64 },
ChClosed { id: String, code: String, message: String },
// WireLimits gets: max_channels: usize, max_channel_bytes: usize   (maxChannels, maxChannelBytes)
// crates/ferrobase-sync/src/limits.rs: the constants of "Names that the tasks share"; Limits gets
//   max_channels, channel_message_bytes, channel_publish_per_second, channel_queue (defaults: the constants).
```

```ts
// client/src/protocol.ts: PROTOCOL_VERSION = 8 (same as 2d-1); the client and server channel frames;
// WireLimits: maxChannels, maxChannelBytes; ServerErrorCode gets 'unknown_channel' | 'invalid_channel_key' |
// 'too_many_channels' | 'not_subscribed' | 'message_too_large' | 'id_in_use'
```

**Rules:**
- `chsub`, `chunsub` and `chpub` join the id checks of `on_text`; `chunsub` is free of the bucket (ruling 15). In this task each `chsub` gets `error` `unknown_channel` with its id (the wrong body that Task 2 replaces); `chpub` gets `not_subscribed`; `chunsub` is ignored.

- [ ] **Step 1: Write the failing tests:** in `protocol.rs` unit tests **T1** (each client channel frame of spec 7.2 parses; `chpub` with no `data` and any extra key fail) and **T2** (each server frame of spec 7.2 gives the exact JSON text; `chmsg` with `from: None` gives `"from":null`); in the envelope test **T3 `ready_limits_have_the_channel_keys`** (`maxChannels == 64`, `maxChannelBytes == 16384`) and **T4 `protocol_seven_is_refused`** (as 2d-1); in `client/tests/protocol.test.ts` **T5** (the parse of the four server frames and the two limit keys).
- [ ] **Step 2: Wrong bodies** (`WireLimits` sends 0); run `cargo test -p ferrobase-sync --features test-support --lib protocol`, the envelope test, `pnpm --dir client exec vitest run tests/protocol.test.ts` — Expected: FAIL on the assertions.
- [ ] **Step 3: Implement.** Mutation-check T4.
- [ ] **Step 4: Run** as Task 1 of 2d-1, Step 4 (the same known-breakable list) — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-sync client crates/ferrobase/tests e2e
git commit -m "sync: protocol 8 with the channel frames"
```

### Task 2: The channel table, `chsub`, `chunsub` and the subscribe rules **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 1; facts A3, A4, A5, A17; B5.
- Produces:

```rust
// crates/ferrobase-sync/src/channels.rs
/// Who may subscribe or publish (spec 9.1).
pub enum ChannelRule { SignedIn, Row { collection: CollectionName, operation: CheckOperation /* Read | Update */ }, Function }
/// One channel of the live generation.
pub struct ChannelDef { pub name: String, pub subscribe: ChannelRule, pub publish: Option<ChannelRule>, pub max_bytes: Option<usize>, pub publish_per_second: Option<u32> }
/// The use of a function rule.
pub enum RuleUse { Subscribe, Publish }
/// One run of a function rule. `Debug` leaves out `token`.
pub struct RuleRequest { pub channel: String, pub key: Option<String>, pub rule: RuleUse, pub user: User, pub scopes: Option<Scopes>, pub mark: CommitMark, pub token: Zeroizing<String>, pub request_id: String }
/// The bridge from the hub to the channel definitions of the server code.
pub trait ChannelService: Send + Sync {
    fn channel(&self, name: &str) -> Option<ChannelDef>;
    fn decide(&self, request: RuleRequest) -> Pin<Box<dyn Future<Output = Result<bool, ErrorBody>> + Send>>;
}
pub struct NoChannels;
/// The subscriptions of all connections by channel and key (a field of the Hub, ruling 16).
pub(crate) struct ChannelTable { /* Mutex<HashMap<(String, Option<String>), HashMap<(u64 /* connection id */, String /* sub id */), Weak<ChannelQueue>>>> */ }
/// The bounded queue of one connection (ruling 8).
pub(crate) struct ChannelQueue { /* Mutex<{ deque: VecDeque<(String, Arc<ChMsgBody>)>, dropped: HashMap<String, u64>, cap: usize }>, Notify */ }
// crates/ferrobase-sync/src/server.rs
impl Hub {
    pub fn attach_channels(&self, service: Arc<dyn ChannelService>);
    /// A message of server code (`from` None) or a client (`from` Some, with the origin to leave out: ruling 9 of the spec).
    pub fn publish(&self, channel: &str, key: Option<&str>, data: serde_json::Value, from: Option<String>, origin: Option<(u64, String)>);
}
// test_support: FakeChannels (definitions by name; a gate and an answer for each function rule; a count of decide calls),
// start_with_channels(schema_json, service) -> TestServer
```

**Rules:**
- `chsub` (spec 9.2 step 1): the bucket, the id checks, `not_ready`, `actor_refusal`; the id must not be live in the space of `sub`, `agg` and `chsub` (`id_in_use`, spec 7.3); the channel text splits at the first `:` into name and key; `channel(name)` `None` → `unknown_channel`; a key of 0 bytes after a `:`, over `MAX_CHANNEL_KEY_BYTES`, or with a control character → `invalid_channel_key`; a `row` rule with no key or a key that is not a `RowId` → `invalid_channel_key` (ruling 10); `channel_subs.len() >= limits.max_channels` → `too_many_channels`; then the `subscribe` rule: `SignedIn` passes; `Row` runs `Database::check` on `blocking()`; `Function` runs `decide` (an `Err` or `false` → `not_allowed`). Each refusal is an `error` frame with the id. On a pass: add to the table and to `channel_subs`, send `chready`.
- A function rule's `decide` runs as a spawned future (as 2d-1's calls); the `chready` or the refusal goes out from a `serve` arm when it ends; until then the id is live (a `chunsub` of it cancels the decision and nothing goes out).
- `chunsub` of an unknown id: no answer (as `unsub`).
- The drop of the connection removes its entries from the table (and ruling 16 covers a missed removal).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-sync/tests/channels.rs` (with `start_with_channels` and `FakeChannels`; the schema of `hooks.rs` with `notes` whose read rule is `owner = _user.id`):
  - **S1 `signed_in_subscribe_gets_chready`**; **S2 `an_unknown_channel_is_refused`** (twin S1); **S3 `the_key_rules`** (`notes.feed:` empty, 129 bytes, `\u{1}` → `invalid_channel_key`; 128 bytes passes); **S4 `a_row_rule_needs_a_row_id`** (no key, `abc` → `invalid_channel_key`); **S5 `a_row_rule_checks_the_row`** (alice's own note passes; bob's note and a missing id → `not_allowed`); **S6 `the_sixty_fifth_is_refused`** (64 pass, 65th `too_many_channels`; after a `chunsub`, one more passes); **S7 `a_chsub_id_meets_a_sub_id`** (a `sub` with id `x`, then `chsub` `x` → `id_in_use`); **S8 `a_function_rule_decides`** (`true` → `chready`, `false` → `not_allowed`, an error → `not_allowed`; the fake saw the user, the key and `Subscribe`); **S9 `chunsub_before_a_decision_ends_it`** (gated rule; `chunsub`; open the gate; a `ping` then `pong` with no `chready` before it).
- [ ] **Step 2: Wrong bodies** (`NoChannels`; the table refuses each name); run `cargo test -p ferrobase-sync --features test-support --test channels` — Expected: FAIL on the assertions.
- [ ] **Step 3: Implement** by the rules. Mutation-check S2, S3, S4, S5 (drop the rule check: S5 fails), S6, S7, S8.
- [ ] **Step 4: Run** `cargo test -p ferrobase-sync --features test-support` — Expected: PASS. Known-breakable: tests that build a `Hub` field list or count connection fields; the id space tests of `sub`/`agg`. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-sync
git commit -m "sync: channel subscriptions with signedIn, row and function rules"
```

### Task 3: Delivery, the queue and `chgap`, and client publishes **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 2; B5.
- Produces: `Hub::publish` delivers; `ChannelQueue` with drop-oldest; `chpub` handling; each live channel subscription holds a `TokenBucket::new(rate, 2 × rate, now)` (spec 9.1) and its publish state (`Unchecked`, `Deciding(VecDeque<Value>)`, `Allowed`, `Refused`).

**Rules:**
- `Hub::publish` reads the table under its lock, collects the live queues of `(channel, key)` (and drops dead links), and pushes `(sub id, message)` into each queue, except the origin's own subscription (spec 9.2 step 2; ruling 9 of the spec). `at` is the hub clock's ms; `from` as given.
- `chpub` (spec 9.2 step 3): the bucket and id checks; the id must be a live channel subscription (`not_subscribed`); the JSON text of `data` must be at most `max_bytes` of the channel (else the setting) (`message_too_large`); the subscription's bucket (`rate_limited`, the error frame of the existing rate refusal with the id); the `publish` rule: `None` → `not_allowed`; `SignedIn` passes; `Row` runs the check with the subscription's key; `Function` runs `decide` once (ruling 13: later `chpub` frames wait in the subscription's list, in order). Then `Hub::publish(channel, key, data, Some(user id), Some((connection id, sub id)))`.
- `serve` gets one arm: `self.channel_queue.notified()`; it drains the queue and queues `chgap` then `chmsg` frames (ruling 8). A `chmsg` of a subscription that ended in between is dropped.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-sync/tests/channels.rs`:
  - **D1 `a_server_publish_reaches_each_subscriber`** (two connections of alice and one of bob on `notes.feed`: each gets `chmsg` with `from: null` and the `at` of the test clock).
  - **D2 `no_echo_to_the_publishing_subscription`:** alice's connection 1 publishes; connection 2 of alice and bob get it; connection 1 sends `ping` and reads `pong` with no `chmsg` before it. A second subscription of connection 1 to the same channel (another id) gets it.
  - **D3 `keys_do_not_mix`:** `notes.feed:a` does not get a message of `notes.feed:b` (the `ping` probe).
  - **P1 `no_publish_rule_is_not_allowed`**; **P2 `the_publish_rate`** (B5: `publishPerSecond: 2`, burst 4: four pass, the fifth `rate_limited`; `TestClock::advance(1 s)`; two more pass); **P3 `message_too_large`** (`maxBytes: 100`: 101 bytes of JSON text refused, 100 passes); **P4 `from_is_stamped`** (`data` `{ "from": "bob" }` from alice: the `chmsg` has `from: "alice-id"` and `data.from == "bob"`); **P5 `not_subscribed`**; **P6 `a_publish_function_rule_keeps_order`** (gated rule; three `chpub`; open the gate; the receiver gets three `chmsg` in order; the fake counted one decision).
  - **Q1 `a_full_queue_drops_the_oldest_and_sends_chgap`:** with `channel_queue` 256 and a reader that does not read (the test sends 300 publishes before it reads), the reader gets `chgap { dropped: 44 }`, then 256 `chmsg` with the last 256 payloads in order.
  - **Q2 `the_commit_feed_is_not_slowed`:** with the reader of Q1 subscribed to `notes` too, a write during the 300 publishes: the reader's frames hold the `commit` of the write, and the socket stays open (a `ping` gets `pong`).
- [ ] **Step 2: Wrong bodies** (`publish` does nothing); run the test — Expected: FAIL on the assertions.
- [ ] **Step 3: Implement** by the rules. Mutation-check D2 (no origin filter), P1, P2, P3, P4 (take `from` from `data`), P6 (no wait list), Q1 (drop the newest).
- [ ] **Step 4: Run** `cargo test -p ferrobase-sync --features test-support` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-sync
git commit -m "sync: channel delivery with a bounded queue, chgap and checked client publishes"
```

### Task 4: The row-rule recheck after commits **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 2, 3; facts A17, A18; B2.
- Produces: a block in `on_commit` that rechecks the `Row` rules of the connection's channel subscriptions (ruling 10) and the `publish` state of a `Row` publish rule.

**Rules:**
- For each channel subscription whose `subscribe` rule is `Row { collection, … }` with `collection` in the commit's touched or affected sets (`commit_scope(database, commit, true)`): read `get_record(Authority::Full, collection, key)`; none → remove the subscription and send `chclosed` `not_found`; else `check(user, operation, …)` `false` → remove and send `chclosed` `not_allowed`. The reads run on `blocking()`, in one blocking task for all subscriptions of the commit.
- A `Row` `publish` rule is checked at each `chpub` (Task 3), so it needs no recheck.
- `chclosed` comes after the frames of the commit that caused it.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-sync/tests/channels.rs`:
  - **W1 `a_lost_right_closes_the_subscription`:** alice subscribes to `notes.feed:<note>` (rule `{ row: notes, can: 'read' }`); a write gives the note to bob (`owner` changes); alice gets the `commit` and then `chclosed` `not_allowed`; a later server publish does not reach her (the `ping` probe); bob's new subscription gets it.
  - **W2 `a_deleted_row_is_not_found`.**
  - **W3 `an_unrelated_commit_does_not_close`:** a write of another collection: no `chclosed` (the probe), and the subscription still gets a publish.
  - **W4 `a_channel_only_connection_sees_a_rule_change`** (B2).
  - **W5 `an_affected_collection_rechecks`:** a rule that reads another collection (`schema.dependents_of`; the implementer makes the schema with a rule that reads `members`); a change of `members` closes the subscription.
- [ ] **Step 2: Wrong body** (no recheck); run the test — Expected: FAIL on W1, W2, W5.
- [ ] **Step 3: Implement.** Mutation-check W1 (skip the check), W2 (`not_allowed` for a missing row), W5 (only `touched`).
- [ ] **Step 4: Run** `cargo test -p ferrobase-sync --features test-support` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-sync
git commit -m "sync: channel row rules are checked again after each relevant commit"
```

### Task 5: `channels.define`, the channel table of a generation and function rules **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: facts A7-A12; B3, B4.
- Produces:

```rust
// crates/ferrobase-js/src/table.rs: RegistrationKind::Channel (of_name "channel"); Registrations::channels: BTreeMap<String, ChannelEntry>
// Load errors: "channel_name_taken", "channel_name_package", and B4's code for a bad option.
// crates/ferrobase-js/src/channels.rs
pub enum ChannelRuleSpec { SignedIn, Row { collection: CollectionName, operation: CheckOperation }, Function { index: usize } }
pub struct ChannelEntry { pub package: PackageName, pub name: String, pub subscribe: ChannelRuleSpec, pub publish: Option<ChannelRuleSpec>, pub max_bytes: Option<usize>, pub publish_per_second: Option<u32> }
impl Pool {
    pub fn find_channel(&self, name: &str) -> Option<ChannelEntry>;
    /// Runs a function rule with ctx { user, key, db } on a route place (ruling 12).
    pub async fn channel_rule(&self, name: &str, rule: RuleUse /* ferrobase_js::channels::RuleUse, the twin of the sync enum */, key: Option<String>, identity: RouteIdentity, request_id: String, limits: RouteLimits) -> Result<bool, CallError>;
}
// shared.rs: TopTarget::ChannelRule { index }; call.rs: CallTarget::ChannelRule { index }
```

```js
// server_module.js bind() gets channels: freeze({ define, publish }); define(name, options) registers kind 'channel'
// with the rule specs (a function rule is registered as a function index); runCall kind 'channelRule':
// input { user, key } → rule(ctx) with ctx = { user, key, db: makeView(P, 'route', caller, 'ctx.db') }; a result that is not
// a boolean is a throw (ruling 12).
```

```ts
// client/src/server.d.ts
export type ChannelRule = 'signedIn' | { row: `${string}/${string}`; can: 'read' | 'update' } | ((ctx: { user: { id: string; role: string }; key: string | null; db: Db }) => boolean | Promise<boolean>)
export const channels: {
    define(name: `${string}.${string}`, options: { subscribe: ChannelRule; publish?: ChannelRule; maxBytes?: number; publishPerSecond?: number }): void
    publish(channel: string, data: unknown): Promise<void>
}
```

**Rules:**
- The name rules are those of `rpc.define` (spec 8.1, 9.1): `<package>.<name>`, `<name>` `^[a-z][a-zA-Z0-9]{0,63}$`, the package of the module. `subscribe` is required. `maxBytes` an integer 1 to 65,536; `publishPerSecond` an integer 1 to 50 (B4's code for each bad value).
- A `row` text is `<package>/<collection>` of a collection of the generation's schema (ruling 11).
- `channels.publish` in this task is a wrong body that throws `unavailable_here` (Task 6 makes it).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/channels.rs`: **D1 `define_registers_each_rule_kind`** (`find_channel` gives the three kinds and the options); **D2 `a_second_define_is_channel_name_taken`**; **D3 `another_package_is_channel_name_package`**; **D4 `bad_options_are_refused`** (B4: `maxBytes: 65537`, `publishPerSecond: 51`, `row: 'notes/none'`, no `subscribe`; twins at 65,536 and 50); **F1 `a_function_rule_runs_on_a_route_place`** (B3; it gets `ctx.user.id` and `ctx.key`); **F2 `a_throwing_rule_is_false`**; **F3 `a_non_boolean_result_is_false`**; **F4 `ctx_db_acts_for_the_user`** (the rule reads a note of another user: `null`).
- [ ] **Step 2: Wrong bodies** (`find_channel` gives `None`); run `cargo test -p ferrobase-js --features test-support --test channels` — Expected: FAIL on the assertions.
- [ ] **Step 3: Implement.** Mutation-check D2, D3, D4, F4.
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support`, `pnpm --dir client exec tsc --noEmit`, `pnpm --dir client exec vitest run tests/server-types.test.ts` — Expected: PASS. Known-breakable: as 2d-1 Task 4. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-js client/src/server.d.ts client/tests
git commit -m "js: channels.define with signedIn, row and function rules"
```

### Task 6: `channels.publish`, held to the commit inside a transaction

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 5; facts A11, A20, A21; B1.
- Produces:

```rust
// crates/ferrobase-js/src/channels.rs
/// The delivery of a server publish (the binary implements it over the hub).
pub trait AppChannels: Send + Sync { fn publish(&self, channel: &str, key: Option<&str>, data: serde_json::Value); }
impl Pool { pub fn attach_channels(&self, channels: Arc<dyn AppChannels>); }
// primitives.rs: Request::Publish { channel: String, data: serde_json::Value }; CallScope::InTransaction holds
// `published: Vec<(String, Option<String>, Value)>` (ruling 6).
```

**Rules:**
- The Rust half checks again: the channel exists (`unknown_channel`), its package is the package of the call (`channel_name_package`), the key rules of Task 2, the JSON text of `data` within `max_bytes` (ruling 7, `message_too_large`). With no `AppChannels` attached: `unavailable_here`.
- Outside a transaction: deliver at once and answer. Inside `db.transaction`: push to the scope's list and answer; at `TxReply::Committed`, deliver the list in order; a rollback and the drop of the scope drop it (B1).
- `channels.publish` is allowed in a hook, a job, a route, a function and a rule (spec 9.1); at the load it throws as other primitives do at the load.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/channels.rs` with a recording `AppChannels`: **T0 `a_publish_outside_a_transaction_is_delivered`**; **T1 `a_publish_in_a_transaction_waits_for_the_commit`** (B1: the recorder has nothing while the transaction is open, which the test proves with a gate inside the callback; after the commit it has the message); **T2 `a_rollback_drops_the_publish`**; **T3 `another_package_is_refused`**; **T4 `too_large_is_refused`**; **T5 `no_service_is_unavailable_here`**.
- [ ] **Step 2: Wrong body** (deliver at once in each case); run the test — Expected: FAIL on T1, T2.
- [ ] **Step 3: Implement.** Mutation-check T1, T2, T3, T4.
- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support` — Expected: PASS. Known-breakable: tests of `serve_parsed` that match each `Request` variant. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-js
git commit -m "js: channels.publish waits for the commit inside a transaction"
```

### Task 7: The binary: the channel service and the `channels.*` settings **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 2-6; facts A13, A14.
- Produces:

```rust
// crates/ferrobase/src/channel_service.rs
pub(crate) struct LiveChannels { /* Weak<Live>, Arc<dyn Authenticator>, RouteSettings */ }  // ChannelService over the live pool
pub(crate) struct HubChannels(Weak<Hub>);                                                       // AppChannels over the hub
// crates/ferrobase/src/channel_settings.rs
pub(crate) struct ChannelSettings { pub max_subscriptions: usize, pub max_message_bytes: usize, pub publish_per_second: u32, pub queue_messages: usize }
pub(crate) const KEYS: [KeySpec; 4];   // channels.maxSubscriptions, channels.maxMessageBytes, channels.publishPerSecond, channels.queueMessages
pub(crate) const FLAGS: [(&str, &str); 4]; // --channels-max-subscriptions, --channels-max-message-bytes, --channels-publish-per-second, --channels-queue-messages
```

**Rules:**
- `LiveChannels::channel` maps `ChannelEntry` to `ChannelDef`; `decide` builds the `RouteIdentity` with the `TokenCheck` recheck (as 2d-1's `LiveCalls`, ruling 4 of 2d-1) and runs `pool.channel_rule` with the route limits; `server_busy` and `timeout` give `Err` (so `not_allowed` at the hub, with a log line).
- The settings: `channels.maxSubscriptions` 1 to 1,000 (default 64); `channels.maxMessageBytes` 1 to 65,536 (default 16,384); `channels.publishPerSecond` 1 to 50 (default 10); `channels.queueMessages` 1 to 65,536 (default 256). Each chained in `registry_with`, `dev_registry`'s list, `flag_names`, `config_command::default_of`, `main.rs`, `SyncSettings`, and `backend.rs` into `Limits`. `backend.rs` calls `hub.attach_channels(LiveChannels)` and `pool.attach_channels(HubChannels)` for each pool of the live generation (where it calls `attach_mail`).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/channels.rs` (a served app from `crates/ferrobase/tests/fixtures/channels/` with `notes` and its `channels.define` lines): **E1 `a_route_publishes_to_subscribers`** (a route calls `channels.publish`; a subscriber gets `chmsg` with `from: null`); **E2 `a_function_rule_from_the_app`**; **E3 `the_settings_reach_ready_and_the_bounds`** (`--channels-max-subscriptions 2`: `ready.limits.maxChannels == 2`, the third `chsub` is `too_many_channels`; `ferrobase config` lists the four keys and their defaults); **E4 `a_swap_keeps_live_subscriptions`** (a subscription made before a swap that keeps the channel still gets messages after it; a `chsub` of a channel that the new generation removed is `unknown_channel`).
- [ ] **Step 2: Wrong bodies** (`LiveChannels::channel` gives `None`); run `cargo test -p ferrobase --features test-support --test channels` — Expected: FAIL on the assertions.
- [ ] **Step 3: Implement.** Mutation-check E3 (the setting not passed to `Limits`).
- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test channels` and the settings and config tests (as 2d-1 Task 5) — Expected: PASS. Known-breakable: as 2d-1 Task 5. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase
git commit -m "serve: the channel service over the live pool and the channels settings"
```

### Task 8: Channels of Rust packages **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 2-7; facts A17, A22; B6.
- Produces:

```rust
// crates/ferrobase-packages/src/package_channels.rs
/// One channel of a Rust package (ruling 17). `name` is the short name; the full name is "<package>.<name>".
pub struct RustChannel { pub name: &'static str, pub subscribe: RustChannelRule, pub publish: Option<RustChannelRule>, pub max_bytes: Option<usize>, pub publish_per_second: Option<u32> }
pub enum RustChannelRule {
    SignedIn,
    Row { collection: &'static str /* "<package>/<collection>" */, can: CheckOperation /* Read | Update */ },
    /// Server code decides (ruling 19). Use `spawn_blocking` for blocking work.
    Function(Arc<dyn Fn(RustRuleCall) -> PackageFuture<'static, Result<bool, PackageError>> + Send + Sync>),
}
/// What a function rule gets: the user, the key, and a `CallerDb` that acts for the user (2d-1 Task 8 when it merged first;
/// else a read-only view through `Database::get_record(&Authority::User(user), …)` with the same name).
pub struct RustRuleCall { /* user, key, cx, db */ }
/// The publish side that the binary gives a Rust package (over `Hub::publish`).
pub trait ChannelPublisher: Send + Sync { fn publish(&self, channel: &str, key: Option<&str>, data: serde_json::Value); }
/// The handle of `PackageContext::channels()`.
#[derive(Clone)] pub struct PackageChannels { /* package, Arc<dyn ChannelPublisher>, the table of its channels */ }
impl PackageChannels {
    /// Publishes to a channel of this package (ruling 18). Refusals: `unknown_channel`, `channel_name_package`,
    /// `invalid_channel_key`, `message_too_large` (as `channels.publish` of JS, Task 6).
    pub fn publish(&self, channel: &str, key: Option<&str>, data: serde_json::Value) -> Result<(), PackageError>;
}
// rust_package.rs: RustPackage gets `fn channels(&self) -> Vec<RustChannel> { Vec::new() }`; PackageContext gets
// `channels: Option<PackageChannels>` and, in its own impl block, `with_channels(self, PackageChannels) -> PackageContext`
// and `channels(&self) -> Option<&PackageChannels>`.
// channel_service.rs: LiveChannels also holds the table of Rust channels of the active packages; HubChannels implements
// ChannelPublisher.
```

**Rules:**
- Rulings 17-20. `LiveChannels::channel(name)` reads the JS table first, then the Rust table; `decide` runs a Rust function rule with `tokio::time::timeout(call_limit, …)` on a spawned task.
- A Rust row rule maps to `ChannelRule::Row` and gets the recheck of Task 4 with no other code.
- A Rust channel of an inactive package does not exist (`unknown_channel`).
- fbtest gets the channels `fbtest.feed` (`SignedIn` both ways), `fbtest.notes` (`Row` on its collection, `Read`), `fbtest.gated` (a `Function` rule that returns `true` for the key `open`, `false` for `shut`, and panics for `boom`), and a route `POST /api/fbtest/feed` that writes one row and then publishes `{ id }` to `fbtest.feed`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/rust_channels.rs` (an app with `fbtest`, as `crates/ferrobase/tests/rust_packages.rs`):
  - **V1 `a_rust_row_rule_refuses_and_closes`** (alice subscribes to `fbtest.notes:<her row>`; bob's `chsub` to the same is `not_allowed`; a write that takes alice's read right gives her `chclosed` `not_allowed`).
  - **V2 `a_rust_function_rule_decides`** (`open` gets `chready`; `shut` and `boom` get `not_allowed`; the server keeps serving after the panic: a `ping` gets `pong`).
  - **V3 `a_rust_publish_after_a_write`** (B6: alice subscribes to `fbtest.feed` and to the fbtest collection; the route writes and publishes; alice reads the `commit` of the write before the `chmsg` with `from: null`).
  - **V4 `client_publishes_to_a_rust_channel`** (two clients on `fbtest.feed`: no echo, `from` stamped).
  - **V5 `rust_publish_refusals`** (an unknown channel, a channel of another package, a key of 129 bytes, data over `max_bytes`: each its code; twin: a valid publish passes).
  - In `crates/ferrobase-packages/tests/rust_packages.rs`: **V6 `bad_channel_declarations_stop_the_start`** (two `feed` channels: `channel_name_taken`; `max_bytes: Some(65_537)` and `publish_per_second: Some(51)`: B4's code; a `Row` on `fbtest/none`; twins at 65,536 and 50 start).
- [ ] **Step 2: Wrong bodies** (`LiveChannels` reads no Rust table; `PackageChannels::publish` does nothing); run `cargo test -p ferrobase --features test-support --test rust_channels` and `cargo test -p ferrobase-packages --features test-support --test rust_packages` — Expected: FAIL on the assertions.
- [ ] **Step 3: Implement** by the rules. Mutation-check V1 (no row check), V2 (a panic taken as `true`), V5, V6.
- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test rust_channels --test rust_packages --test channels`, `cargo test -p ferrobase-packages --features test-support` — Expected: PASS. Known-breakable: tests that list the routes or parts of `fbtest`; tests that build a `PackageContext` field by field. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-packages crates/ferrobase-pkg-fbtest crates/ferrobase
git commit -m "packages: Rust packages define and publish channels with the same rules as JS"
```

### Task 9: The client `channel()`, docs and the full suites

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 1, 7; fact A16.
- Produces:

```ts
// client/src/channel.ts
export interface ChannelMessage { data: unknown; from: string | null; at: number }
export interface ChannelHandlers { onMessage(message: ChannelMessage): void; onGap?(dropped: number): void; onClose?(error: FerrobaseError): void }
export interface ChannelHandle { publish(data: unknown): Promise<void>; close(): void }
// Connection gets: channel(name: string, key: string | null, handlers: ChannelHandlers): ChannelHandle
```

**Rules:**
- `channel()` sends `chsub` (through the paced queue) and, after each later `ready`, sends it again with a new id (spec 9.3: no replay). A refusal (`error` with the id) or `chclosed` calls `onClose` once and ends the handle.
- `publish()` sends `chpub` and resolves when the frame is sent; an `error` frame of that id with `rate_limited` or `message_too_large` rejects the publish that the server refused (the client keeps a list of sent publishes for each subscription, matched in order). A closed handle rejects with `not_subscribed`; with no open socket: `offline`.
  - Built (controller ruling AC): the server answers no `chpub` that passes, so a server refusal cannot be tied to one publish. `publish()` resolves when the frame goes out and rejects at once only on a fault of the client (`not_subscribed`, `offline`, `message_too_large` over 65,536 bytes, `frame_too_large`, `invalid_message`). A server refusal (`rate_limited`, `message_too_large`, `not_allowed`, `insufficient_scope`) goes to the new handler `onPublishError` and does not end the handle. The handlers also get `onReady` (the subscription is live, so `publish` can send).
- `close()` sends `chunsub` and ends the handle; no handler runs after it.

- [ ] **Step 1: Write the failing tests** in `client/tests/channel.test.ts` (fake socket): **C1 `messages_and_gaps_reach_the_handlers`**; **C2 `a_reconnect_subscribes_again`** (a new `chsub` with a new id after `ready`); **C3 `chclosed_calls_on_close_once`**; **C4 `publish_rejects_with_the_server_code`**; **C5 `close_sends_chunsub_and_stops_handlers`**; and **E1 `two_clients_talk_through_a_channel`** against `startServer()` (the fixture gets `channels.define('notes.feed', { subscribe: 'signedIn', publish: 'signedIn' })`).
- [ ] **Step 2: Wrong body** (`channel()` sends nothing); run `pnpm --dir client exec vitest run tests/channel.test.ts` — Expected: FAIL on the assertions.
- [ ] **Step 3: Implement.** Mutation-check C2, C5.
- [ ] **Step 4: Docs.** `README.md`: "Sync protocol" (the channel frames and examples of spec 7.2, delivery rules of 9.3), exports (`channels.define`, `channels.publish`, the rule kinds, the recheck), "Limits and flags" (the four keys and flags), "Sync errors" (the codes of this part, the load errors), the Rust package part (`RustPackage::channels`, `RustChannelRule`, `PackageContext::channels()`, publish after a write). `client/README.md`: `channel()`. `docs/specs/2026-12-17-sync-2d-design.md`: under 22.2 "Built (plan `docs/plans/2026-12-17-sync-2d-2-channels.md`)" and rulings 3-20 of this plan in a short list. This plan: the answers of B1-B6.
- [ ] **Step 5: Run** `pnpm --dir client exec tsc --noEmit`, `pnpm --dir client exec vitest run tests/channel.test.ts tests/connection.test.ts tests/reconnect.test.ts`, then the full suites on the Linux machine (the controller): `CARGO_BUILD_WARNINGS=deny cargo test --workspace --features ferrobase/test-support,ferrobase-sync/test-support,ferrobase-js/test-support,ferrobase-packages/test-support`, `pnpm --dir client test`, and the last commands of the Global Constraints. Expected: PASS.
- [ ] **Step 6: Commit**

```bash
git add client README.md docs/specs/2026-12-17-sync-2d-design.md docs/plans/2026-12-17-sync-2d-2-channels.md
git commit -m "client: channel() with resubscribe; docs of channels (2d-2)"
```

## Self-review

- **Spec coverage (sections 7, 9, 19, 22.2, 24 for 2d-2):** frames and limit keys (Task 1); 9.2 step 1, the three rule kinds at subscribe, 7.3 shared id space, the 64 bound (Task 2); 9.2 steps 2-4, 9.3 queue, gap, order, no echo, size and rate (Task 3); 9.2 step 5 (Task 4); 9.1 define and function rules (Task 5); 9.1 publish and ruling 11 of the spec (Task 6); settings of 19 and the app object (Task 7); channels of Rust packages with the same rules (Task 8, by the controller ruling, owner rule "never skip features"); the client of 21 and resubscribe (Task 9). 22.2 tests: the three rule kinds (S1-S8, F1-F4), no echo (D2), size and rate (P2, P3), gap (Q1), `chclosed` after a rule change and a delete (W1, W2), the 64 bound (S6). The share refusal is 2d-3's (ruling 14).
- **Placeholders:** none in the steps; B4 names the one load error code that the implementer reads from the code.
- **Type consistency:** `ChannelRule` (sync) and `ChannelRuleSpec` (js) are separate by design (the binary maps them, ruling 4); `RuleUse`, `ChannelDef`, `ChannelEntry`, `AppChannels` are the same in each task.
- **Review Focus:** each line has its tests (W1-W3; P2-P4; Q1, Q2; T1, T2; F2, P6; V1-V4).
